#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::{env, path::PathBuf, sync::Arc};
use tracing_subscriber::prelude::*;
use unified_vms_gateway::Gateway;
use vms_application::AppService;
use vms_storage::Database;

fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut listen = env::var("VMS_GATEWAY_LISTEN").unwrap_or_else(|_| "127.0.0.1:8080".into());
    let mut data_dir = vms_security::default_data_dir();
    let mut ephemeral = false;
    let mut secure_cookies = false;
    let mut args = env::args_os().skip(1);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--listen") => {
                listen = args
                    .next()
                    .and_then(|value| value.into_string().ok())
                    .ok_or("--listen requires an address")?;
            }
            Some("--data-dir") => {
                data_dir = args
                    .next()
                    .filter(|path| !path.is_empty())
                    .map(PathBuf::from)
                    .ok_or("--data-dir requires a path")?;
            }
            Some("--ephemeral-secrets") => ephemeral = true,
            Some("--secure-cookies") => secure_cookies = true,
            Some("--help" | "-h") => {
                println!(
                    "Usage: unified-vms-gateway [--listen ADDR] [--data-dir PATH] [--ephemeral-secrets] [--secure-cookies]"
                );
                return Ok(());
            }
            _ => return Err(format!("unknown argument: {}", arg.to_string_lossy()).into()),
        }
    }
    let diagnostics = vms_diagnostics::Journal::default();
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_filter(tracing_subscriber::EnvFilter::from_default_env()),
        )
        .with(diagnostics.layer())
        .init();
    vms_media::init()?;
    let db = Database::open(data_dir.join("vms.sqlite3"))?;
    let secrets: Arc<dyn vms_security::SecretStore> = if ephemeral {
        Arc::new(vms_security::MemorySecretStore::default())
    } else {
        vms_security::platform_store(&data_dir)
    };
    let server = tiny_http::Server::http(&listen)?;
    tracing::info!(name: "gateway.started", address = %server.server_addr(), "gateway listening");
    Gateway::new(
        AppService::new(db, secrets.clone()).with_diagnostics(diagnostics),
        secure_cookies,
        &data_dir,
        secrets.as_ref(),
    )
    .serve(server)?;
    Ok(())
}
