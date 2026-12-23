//! `sitelink-hub`: the reachable relay that shop agents dial out to and the center dials
//! in to (docs/SITE_LINK_DEPLOY.md). It keeps pairings and links in memory only, so a
//! restart forgets every site and code.

use std::env;
use std::error::Error;
use std::path::PathBuf;
use std::process::ExitCode;
use unified_vms_sitelink::{flag_value, init_tracing, read_secret, wait_for_shutdown};
use vms_sitelink::{Hub, OwnerToken};

const USAGE: &str = "\
Usage: sitelink-hub [--agent-listen ADDR] [--center-listen ADDR] [--owner-token-file PATH]

  --agent-listen ADDR       where shop agents connect   (SITELINK_AGENT_LISTEN, default 127.0.0.1:7700)
  --center-listen ADDR      where the center connects   (SITELINK_CENTER_LISTEN, default 127.0.0.1:7701)
  --owner-token-file PATH   file holding the owner token, or set SITELINK_OWNER_TOKEN.
                            The token is never taken on the command line.

Prints agent_addr=ADDR and center_addr=ADDR on stdout once both listeners are bound.";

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
    let mut token_file = None;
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
    let hub = Hub::bind(&*agent_listen, &*center_listen, owner).map_err(|error| {
        format!("could not listen on {agent_listen} and {center_listen}: {error}")
    })?;
    println!("agent_addr={}", hub.agent_addr());
    println!("center_addr={}", hub.center_addr());
    tracing::info!(
        name: "sitelink_hub.started",
        agent_addr = %hub.agent_addr(),
        center_addr = %hub.center_addr(),
        "hub listening"
    );
    wait_for_shutdown()?;
    drop(hub);
    tracing::info!(name: "sitelink_hub.stopped", "hub stopped");
    Ok(())
}
