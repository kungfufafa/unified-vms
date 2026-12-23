//! Startup shared by the `sitelink-hub` and `sitelink-agent` binaries
//! (docs/SITE_LINK_DEPLOY.md).

use std::ffi::OsString;
use std::io::IsTerminal;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use std::{env, fs, io, thread};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::filter::LevelFilter;
use zeroize::Zeroizing;

/// Logs to stderr, so stdout carries only what a binary prints for scripts to read. Info
/// and above unless `RUST_LOG` says otherwise.
pub fn init_tracing() {
    let filter = EnvFilter::builder()
        .with_default_directive(LevelFilter::INFO.into())
        .from_env_lossy();
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(io::stderr)
        .with_ansi(io::stderr().is_terminal())
        .init();
}

/// The value after `flag` on the command line.
pub fn flag_value(args: &mut impl Iterator<Item = OsString>, flag: &str) -> Result<String, String> {
    args.next()
        .and_then(|value| value.into_string().ok())
        .ok_or_else(|| format!("{flag} requires a value"))
}

/// A secret read from `file` when one is given, otherwise from the environment variable
/// `env_name`, and `None` when neither is set. A secret never comes from the command
/// line, where other local users can read it in the process list.
pub fn read_secret(env_name: &str, file: Option<&Path>) -> io::Result<Option<Zeroizing<String>>> {
    match file {
        Some(path) => fs::read_to_string(path)
            .map(|secret| Some(Zeroizing::new(secret)))
            .map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!("could not read {}: {error}", path.display()),
                )
            }),
        None => Ok(env::var(env_name).ok().map(Zeroizing::new)),
    }
}

/// Blocks until the process is asked to stop with Ctrl+C, or with SIGINT or SIGTERM on
/// Unix.
pub fn wait_for_shutdown() -> io::Result<()> {
    let stopping = Arc::new(AtomicBool::new(false));
    install_shutdown_handlers(&stopping)?;
    while !stopping.load(Ordering::Acquire) {
        thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

#[cfg(unix)]
fn install_shutdown_handlers(stopping: &Arc<AtomicBool>) -> io::Result<()> {
    use signal_hook::consts::signal::{SIGINT, SIGTERM};

    signal_hook::flag::register(SIGINT, stopping.clone())?;
    signal_hook::flag::register(SIGTERM, stopping.clone())?;
    Ok(())
}

#[cfg(not(unix))]
fn install_shutdown_handlers(stopping: &Arc<AtomicBool>) -> io::Result<()> {
    let stopping = stopping.clone();
    ctrlc::set_handler(move || stopping.store(true, Ordering::Release)).map_err(io::Error::other)
}
