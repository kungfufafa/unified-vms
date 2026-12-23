//! `sitelink-hub`: the reachable relay that shop agents dial out to and the center dials
//! in to (docs/SITE_LINK_DEPLOY.md). Both listeners speak only TLS, presenting a
//! certificate that agents and the center pin by fingerprint. It keeps pairings and links
//! in memory only, so a restart forgets every site and code.

use std::env;
use std::error::Error;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use unified_vms_sitelink::{flag_value, init_tracing, read_secret, wait_for_shutdown};
use vms_sitelink::{Hub, HubIdentity, IdentityPem, OwnerToken};
use zeroize::Zeroizing;

const USAGE: &str = "\
Usage: sitelink-hub [--agent-listen ADDR] [--center-listen ADDR] [--owner-token-file PATH]
                    [--data-dir PATH] [--tls-cert PEM --tls-key PEM]

  --agent-listen ADDR       where shop agents connect   (SITELINK_AGENT_LISTEN, default 127.0.0.1:7700)
  --center-listen ADDR      where the center connects   (SITELINK_CENTER_LISTEN, default 127.0.0.1:7701)
  --owner-token-file PATH   file holding the owner token, or set SITELINK_OWNER_TOKEN.
                            The token is never taken on the command line.
  --tls-cert PEM            the certificate both listeners present, with --tls-key
  --tls-key PEM             its unencrypted private key
  --data-dir PATH           where the hub keeps the self-signed certificate it makes when
                            no --tls-cert is given, so its fingerprint survives restarts
                            (SITELINK_DATA_DIR, default <app data>/UnifiedVMS/sitelink-hub)

Both listeners speak only TLS. Prints agent_addr=ADDR, center_addr=ADDR and
fingerprint=HEX on stdout once both listeners are bound. Agents and the center pin the
fingerprint to trust this hub.";

/// The files under the data folder that hold the hub's self-signed identity.
const CERT_FILE: &str = "hub-cert.pem";
const KEY_FILE: &str = "hub-key.pem";

fn main() -> ExitCode {
    init_tracing();
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("sitelink-hub: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let mut agent_listen =
        env::var("SITELINK_AGENT_LISTEN").unwrap_or_else(|_| "127.0.0.1:7700".into());
    let mut center_listen =
        env::var("SITELINK_CENTER_LISTEN").unwrap_or_else(|_| "127.0.0.1:7701".into());
    let mut data_dir = env::var_os("SITELINK_DATA_DIR")
        .filter(|dir| !dir.is_empty())
        .map_or_else(
            || vms_security::default_data_dir().join("sitelink-hub"),
            PathBuf::from,
        );
    let mut token_file = None;
    let (mut tls_cert, mut tls_key) = (None, None);
    let mut args = env::args_os().skip(1);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--agent-listen") => agent_listen = flag_value(&mut args, "--agent-listen")?,
            Some("--center-listen") => {
                center_listen = flag_value(&mut args, "--center-listen")?;
            }
            Some("--owner-token-file") => {
                token_file = Some(PathBuf::from(flag_value(&mut args, "--owner-token-file")?));
            }
            Some("--data-dir") => data_dir = PathBuf::from(flag_value(&mut args, "--data-dir")?),
            Some("--tls-cert") => {
                tls_cert = Some(PathBuf::from(flag_value(&mut args, "--tls-cert")?));
            }
            Some("--tls-key") => tls_key = Some(PathBuf::from(flag_value(&mut args, "--tls-key")?)),
            Some("--help" | "-h") => {
                println!("{USAGE}");
                return Ok(());
            }
            _ => {
                return Err(
                    format!("unknown argument: {} (see --help)", arg.to_string_lossy()).into(),
                );
            }
        }
    }
    let token = read_secret("SITELINK_OWNER_TOKEN", token_file.as_deref())?
        .ok_or("no owner token: set SITELINK_OWNER_TOKEN or pass --owner-token-file PATH")?;
    let owner = OwnerToken::parse(&token)?;
    drop(token);
    let identity = match (tls_cert, tls_key) {
        (Some(cert), Some(key)) => read_identity(&cert, &key)?,
        (None, None) => kept_identity(&data_dir)?,
        _ => return Err("--tls-cert and --tls-key must be given together".into()),
    };
    let hub =
        Hub::bind_tls(&*agent_listen, &*center_listen, owner, &identity).map_err(|error| {
            format!("could not listen on {agent_listen} and {center_listen}: {error}")
        })?;
    println!("agent_addr={}", hub.agent_addr());
    println!("center_addr={}", hub.center_addr());
    println!("fingerprint={}", identity.fingerprint());
    tracing::info!(
        name: "sitelink_hub.started",
        agent_addr = %hub.agent_addr(),
        center_addr = %hub.center_addr(),
        fingerprint = %identity.fingerprint(),
        "hub listening over TLS"
    );
    wait_for_shutdown()?;
    drop(hub);
    tracing::info!(name: "sitelink_hub.stopped", "hub stopped");
    Ok(())
}

fn read_identity(cert: &Path, key: &Path) -> Result<HubIdentity, Box<dyn Error>> {
    let read = |path: &Path| {
        fs::read_to_string(path)
            .map_err(|error| format!("could not read {}: {error}", path.display()))
    };
    let pem = IdentityPem {
        cert: read(cert)?,
        key: Zeroizing::new(read(key)?),
    };
    HubIdentity::from_pem(&pem)
        .map_err(|error| format!("{} with {}: {error}", cert.display(), key.display()).into())
}

/// The identity kept under `data_dir`, made on the first start. Agents pin its
/// fingerprint, so the hub never replaces it on its own: with one of its two files
/// missing, it stops and says so.
fn kept_identity(data_dir: &Path) -> Result<HubIdentity, Box<dyn Error>> {
    let (cert, key) = (data_dir.join(CERT_FILE), data_dir.join(KEY_FILE));
    match (cert.exists(), key.exists()) {
        (true, true) => read_identity(&cert, &key),
        (false, false) => {
            let pem = IdentityPem::generate()?;
            fs::create_dir_all(data_dir)
                .map_err(|error| format!("could not create {}: {error}", data_dir.display()))?;
            write_private(&key, &pem.key)
                .map_err(|error| format!("could not write {}: {error}", key.display()))?;
            fs::write(&cert, &pem.cert)
                .map_err(|error| format!("could not write {}: {error}", cert.display()))?;
            let identity = HubIdentity::from_pem(&pem)?;
            tracing::info!(
                name: "sitelink_hub.identity_created",
                cert = %cert.display(),
                fingerprint = %identity.fingerprint(),
                "made a self-signed certificate"
            );
            Ok(identity)
        }
        _ => Err(format!(
            "{} holds only one of {CERT_FILE} and {KEY_FILE}. Restore the other, or remove it \
             to make a new certificate that every agent and the center must then pin",
            data_dir.display()
        )
        .into()),
    }
}

/// Writes `secret` to a new file that only this user can read: mode 0600 on Unix. On
/// Windows the file takes the access of its folder, which under the user's app data is the
/// user's alone.
fn write_private(path: &Path, secret: &str) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(secret.as_bytes())
}
