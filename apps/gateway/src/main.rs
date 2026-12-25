#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::{
    env,
    ffi::OsString,
    fs,
    io::Cursor,
    path::{Path, PathBuf},
    sync::Arc,
    sync::atomic::AtomicBool,
};
use tracing_subscriber::prelude::*;
use unified_vms_gateway::{Gateway, SiteLinkListener};
use vms_application::AppService;
use vms_storage::Database;
use zeroize::{Zeroize, Zeroizing};

type StartupError = Box<dyn std::error::Error + Send + Sync>;

fn main() -> Result<(), StartupError> {
    let telemetry = unified_vms_gateway::init_telemetry();
    let result = run();
    unified_vms_gateway::shutdown_telemetry(telemetry);
    result
}

fn run() -> Result<(), StartupError> {
    let mut listen = env::var("VMS_GATEWAY_LISTEN").unwrap_or_else(|_| "127.0.0.1:8080".into());
    let mut site_link = env::var("VMS_SITELINK_LISTEN")
        .ok()
        .filter(|address| !address.is_empty());
    let mut data_dir = vms_security::default_data_dir();
    let mut ephemeral = false;
    let mut secure_cookies = false;
    let mut tls_cert = None;
    let mut tls_key = None;
    let mut args = env::args_os().skip(1);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--listen") => {
                listen = args
                    .next()
                    .and_then(|value| value.into_string().ok())
                    .ok_or("--listen requires an address")?;
            }
            Some("--site-link-listen") => {
                site_link = Some(
                    args.next()
                        .and_then(|value| value.into_string().ok())
                        .ok_or("--site-link-listen requires an address")?,
                );
            }
            Some("--data-dir") => data_dir = path_arg(&mut args, "--data-dir")?,
            Some("--ephemeral-secrets") => ephemeral = true,
            Some("--secure-cookies") => secure_cookies = true,
            Some("--tls-cert") => tls_cert = Some(path_arg(&mut args, "--tls-cert")?),
            Some("--tls-key") => tls_key = Some(path_arg(&mut args, "--tls-key")?),
            Some("--help" | "-h") => {
                println!(
                    "Usage: unified-vms-gateway [--listen ADDR] [--site-link-listen LOOPBACK_ADDR] [--data-dir PATH] [--ephemeral-secrets] [--secure-cookies] [--tls-cert PEM --tls-key PEM]"
                );
                return Ok(());
            }
            _ => return Err(format!("unknown argument: {}", arg.to_string_lossy()).into()),
        }
    }
    let tls = match (tls_cert, tls_key) {
        (Some(cert), Some(key)) => Some(read_tls_config(&cert, &key)?),
        (None, None) => None,
        _ => return Err("--tls-cert and --tls-key must be supplied together".into()),
    };
    secure_cookies |= tls.is_some();
    let site_link = site_link
        .as_deref()
        .map(SiteLinkListener::bind)
        .transpose()?;
    let filter = ["ureq=info", "ureq_proto=off"]
        .into_iter()
        .filter_map(|directive| directive.parse().ok())
        .fold(
            tracing_subscriber::EnvFilter::from_default_env(),
            tracing_subscriber::EnvFilter::add_directive,
        );
    let stopping = Arc::new(AtomicBool::new(false));
    install_shutdown_handlers(&stopping)?;
    let diagnostics = vms_diagnostics::Journal::default();
    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer().with_filter(filter))
        .with(diagnostics.layer())
        .init();
    vms_media::init()?;
    let db = Database::open(data_dir.join("vms.sqlite3"))?;
    let secrets: Arc<dyn vms_security::SecretStore> = if ephemeral {
        Arc::new(vms_security::MemorySecretStore::default())
    } else {
        vms_security::platform_store(&data_dir)
    };
    let (server, scheme) = match tls {
        Some(config) => (tiny_http::Server::https(&listen, config)?, "https"),
        None => (tiny_http::Server::http(&listen)?, "http"),
    };
    tracing::info!(name: "gateway.started", address = %server.server_addr(), scheme, "gateway listening");
    if let Some(site_link) = &site_link {
        tracing::info!(name: "gateway.site_link_started", address = %site_link.server_addr(), "Site Link listener serving cameras read-only without a sign-in");
    }
    Gateway::new(
        AppService::new(db, secrets.clone())
            .with_vendor_accounts()
            .with_diagnostics(diagnostics),
        secure_cookies,
        &data_dir,
        secrets.as_ref(),
    )
    .serve_until(server, site_link, &stopping)?;
    Ok(())
}

#[cfg(unix)]
fn install_shutdown_handlers(stopping: &Arc<AtomicBool>) -> std::io::Result<()> {
    use signal_hook::consts::signal::{SIGINT, SIGTERM};

    signal_hook::flag::register(SIGINT, stopping.clone())?;
    signal_hook::flag::register(SIGTERM, stopping.clone())?;
    Ok(())
}

#[cfg(not(unix))]
fn install_shutdown_handlers(stopping: &Arc<AtomicBool>) -> Result<(), ctrlc::Error> {
    let stopping = stopping.clone();
    ctrlc::set_handler(move || stopping.store(true, std::sync::atomic::Ordering::Release))
}

fn path_arg(
    args: &mut impl Iterator<Item = OsString>,
    flag: &str,
) -> Result<PathBuf, StartupError> {
    args.next()
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| format!("{flag} requires a path").into())
}

fn read_tls_config(cert: &Path, key: &Path) -> Result<tiny_http::SslConfig, StartupError> {
    let certificate = fs::read(cert)
        .map_err(|error| format!("could not read --tls-cert {}: {error}", cert.display()))?;
    let mut private_key = Zeroizing::new(
        fs::read(key)
            .map_err(|error| format!("could not read --tls-key {}: {error}", key.display()))?,
    );
    if !has_supported_key(&private_key) {
        return Err("--tls-key must contain an unencrypted PKCS#8 or RSA PEM private key".into());
    }
    Ok(tiny_http::SslConfig {
        certificate,
        private_key: std::mem::take(&mut *private_key),
    })
}

fn has_supported_key(key: &[u8]) -> bool {
    // tiny_http 0.12's rustls backend panics on unexpected private-key PEM.
    let keys = match rustls_pemfile::pkcs8_private_keys(&mut Cursor::new(key)) {
        Ok(keys) if keys.is_empty() => rustls_pemfile::rsa_private_keys(&mut Cursor::new(key)),
        result => result,
    };
    keys.is_ok_and(|mut keys| {
        let has_key = !keys.is_empty();
        keys.zeroize();
        has_key
    })
}

#[cfg(test)]
mod tests {
    use super::has_supported_key;

    #[test]
    fn rejects_unusable_pem_before_tiny_http_parses_it() {
        assert!(!has_supported_key(b""));
        assert!(!has_supported_key(
            b"-----BEGIN ENCRYPTED PRIVATE KEY-----\nAA==\n-----END ENCRYPTED PRIVATE KEY-----"
        ));
        assert!(!has_supported_key(
            b"-----BEGIN PRIVATE KEY-----\n!invalid!\n-----END PRIVATE KEY-----"
        ));
    }
}
