//! `vms-simulator [--port N] [--cameras N] [--listen ADDR] [--isapi-port N]`
//!
//! Set `VMS_SIM_USER` and `VMS_SIM_PASSWORD` to require RTSP Digest auth and to start the
//! mock Hikvision ISAPI recorder on 127.0.0.1 (default port 8580). Credentials are
//! read from the environment so they do not appear in process listings.

use vms_simulator::isapi::{IsapiConfig, IsapiServer};
use vms_simulator::{SimConfig, SimServer};

fn main() {
    let mut cfg = SimConfig::default();
    let mut isapi_port: u16 = 8580;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut val = || args.next().unwrap_or_default();
        match a.as_str() {
            "--port" => cfg.port = val().parse().unwrap_or(cfg.port),
            "--cameras" => cfg.cameras = val().parse().unwrap_or(cfg.cameras),
            "--listen" => cfg.address = val(),
            "--width" => cfg.width = val().parse().unwrap_or(cfg.width),
            "--height" => cfg.height = val().parse().unwrap_or(cfg.height),
            "--isapi-port" => isapi_port = val().parse().unwrap_or(isapi_port),
            _ => {
                eprintln!(
                    "usage: vms-simulator [--port N] [--cameras N] [--listen ADDR] [--width W] [--height H] [--isapi-port N]"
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
    let _isapi = match &cfg.credentials {
        Some((u, p)) => match IsapiServer::start(IsapiConfig {
            port: isapi_port,
            cameras: cfg.cameras,
            username: u.clone(),
            password: p.clone(),
        }) {
            Ok(s) => {
                println!(
                    "mock Hikvision ISAPI recorder on http://127.0.0.1:{}",
                    s.port
                );
                Some(s)
            }
            Err(e) => {
                eprintln!("ISAPI mock failed: {e}");
                None
            }
        },
        None => None,
    };
    for ch in 1..=cfg.cameras {
        println!("  {}  {}", server.url(ch, false), server.url(ch, true));
    }
    loop {
        std::thread::park();
    }
}
