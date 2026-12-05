//! `vms-simulator [--port N] [--cameras N] [--listen ADDR]`
//!
//! Set `VMS_SIM_USER` and `VMS_SIM_PASSWORD` to require RTSP Digest auth. Credentials are
//! read from the environment so they do not appear in process listings.

use vms_simulator::{SimConfig, SimServer};

fn main() {
    let mut cfg = SimConfig::default();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut val = || args.next().unwrap_or_default();
        match a.as_str() {
            "--port" => cfg.port = val().parse().unwrap_or(cfg.port),
            "--cameras" => cfg.cameras = val().parse().unwrap_or(cfg.cameras),
            "--listen" => cfg.address = val(),
            "--width" => cfg.width = val().parse().unwrap_or(cfg.width),
            "--height" => cfg.height = val().parse().unwrap_or(cfg.height),
            _ => {
                eprintln!(
                    "usage: vms-simulator [--port N] [--cameras N] [--listen ADDR] [--width W] [--height H]"
                );
                std::process::exit(2);
            }
        }
    }
    if let (Ok(u), Ok(p)) = (
        std::env::var("VMS_SIM_USER"),
        std::env::var("VMS_SIM_PASSWORD"),
    ) {
        cfg.credentials = Some((u, p));
    }
    let server = match SimServer::start(&cfg) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("simulator failed: {e}");
            std::process::exit(1);
        }
    };
    println!(
        "serving {} synthetic cameras on {}:{} (auth: {})",
        cfg.cameras,
        cfg.address,
        server.port,
        if cfg.credentials.is_some() {
            "digest"
        } else {
            "none"
        }
    );
    for ch in 1..=cfg.cameras {
        println!("  {}  {}", server.url(ch, false), server.url(ch, true));
    }
    loop {
        std::thread::park();
    }
}
