//! `sitelink-agent`: runs at the shop, dials out to the hub over TLS, pairs once with a
//! one-time code, and copies every connection the center opens through the hub to the
//! shop gateway's Site Link listener (docs/SITE_LINK_DEPLOY.md). It trusts only the hub
//! certificate whose fingerprint it is given.
//!
//! NO SESSION RECONNECT. The agent pairs once. If its session to the hub drops, because
//! the hub restarted or the network was gone for long enough, the hub forgets the session
//! and the agent stops serving, though the process keeps running. Restarting it with the
//! same code does not help, because a code works only once: restart it WITH A NEW CODE
//! from the center. Durable reconnect is a later unit.

use std::env;
use std::error::Error;
use std::net::{SocketAddr, ToSocketAddrs};
use std::path::PathBuf;
use std::process::ExitCode;
use unified_vms_sitelink::{flag_value, init_tracing, read_secret, wait_for_shutdown};
use vms_sitelink::{Agent, CertPin, Code, proxy_to};
use zeroize::Zeroizing;

const USAGE: &str = "\
Usage: sitelink-agent --hub ADDR --hub-fingerprint HEX (--code-file PATH | --code CODE)
                      [--gateway ADDR]

  --hub ADDR              the hub's agent address   (SITELINK_HUB, required)
  --hub-fingerprint HEX   the fingerprint=HEX line the hub prints
                          (SITELINK_HUB_FINGERPRINT, required). The agent trusts only
                          the hub certificate it names.
  --code-file PATH        file holding the one-time pairing code, or set SITELINK_CODE
  --code CODE             the pairing code on the command line, for convenience
  --gateway ADDR          the shop gateway's Site Link listener
                          (SITELINK_GATEWAY, default 127.0.0.1:8081)
  --insecure-plaintext    DEVELOPMENT ONLY, in place of --hub-fingerprint: talk to a
                          plaintext hub without TLS. Anyone on the network path can read
                          and change the code and every camera stream.

A code works once. If the agent loses its session, restart it with a new code.";

fn main() -> ExitCode {
    init_tracing();
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("sitelink-agent: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let mut hub = env::var("SITELINK_HUB").ok();
    let mut fingerprint = env::var("SITELINK_HUB_FINGERPRINT").ok();
    let mut plaintext = false;
    let mut gateway = env::var("SITELINK_GATEWAY").unwrap_or_else(|_| "127.0.0.1:8081".into());
    let mut code = None;
    let mut code_file = None;
    let mut args = env::args_os().skip(1);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--hub") => hub = Some(flag_value(&mut args, "--hub")?),
            Some("--hub-fingerprint") => {
                fingerprint = Some(flag_value(&mut args, "--hub-fingerprint")?);
            }
            Some("--insecure-plaintext") => plaintext = true,
            Some("--code") => code = Some(Zeroizing::new(flag_value(&mut args, "--code")?)),
            Some("--code-file") => {
                code_file = Some(PathBuf::from(flag_value(&mut args, "--code-file")?));
            }
            Some("--gateway") => gateway = flag_value(&mut args, "--gateway")?,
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
    let pin = match (fingerprint, plaintext) {
        (Some(_), true) => {
            return Err("--insecure-plaintext cannot be used with a hub fingerprint".into());
        }
        (Some(fingerprint), false) => Some(CertPin::parse(&fingerprint)?),
        (None, true) => None,
        (None, false) => {
            return Err(
                "no hub fingerprint: pass --hub-fingerprint HEX, the fingerprint=HEX \
                 line the hub prints, or set SITELINK_HUB_FINGERPRINT"
                    .into(),
            );
        }
    };
    let hub = resolve_addr(&hub.ok_or("no hub: pass --hub ADDR or set SITELINK_HUB")?)?;
    let gateway = resolve_addr(&gateway)?;
    let code = match code {
        Some(code) => code,
        None => read_secret("SITELINK_CODE", code_file.as_deref())?
            .ok_or("no pairing code: pass --code-file PATH or --code CODE, or set SITELINK_CODE")?,
    };
    let code = Code::parse(&code)?;
    if pin.is_none() {
        tracing::warn!(
            name: "sitelink_agent.plaintext",
            %hub,
            "talking to the hub without TLS (--insecure-plaintext), for development only"
        );
    }
    let agent = Agent::connect(hub, pin.as_ref(), &code, proxy_to(gateway))
        .map_err(|error| format!("could not pair with the hub at {hub}: {error}"))?;
    tracing::info!(
        name: "sitelink_agent.paired",
        %hub,
        %gateway,
        tls = pin.is_some(),
        "paired with the hub, serving the gateway"
    );
    wait_for_shutdown()?;
    drop(agent);
    tracing::info!(name: "sitelink_agent.stopped", "agent stopped, session ended");
    Ok(())
}

/// The first address `address` resolves to, such as a hub's DNS name.
fn resolve_addr(address: &str) -> Result<SocketAddr, String> {
    address
        .to_socket_addrs()
        .map_err(|error| format!("could not resolve {address}: {error}"))?
        .next()
        .ok_or_else(|| format!("{address} resolves to no address"))
}
