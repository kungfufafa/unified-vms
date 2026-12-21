#![allow(clippy::unwrap_used)]
//! End-to-end: RTSP H.264 from the simulator is remuxed (not re-encoded) into a hashed MP4.

use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use vms_domain::DeviceProblem;
use vms_media::MediaSource;
use vms_recording::{ExportMetadata, export_clip, sha256_file};
use vms_security::SecretString;
use vms_simulator::{SimConfig, SimServer};

fn meta() -> ExportMetadata {
    ExportMetadata {
        export_id: "test".into(),
        channel_id: "ch".into(),
        channel_name: "Sim Camera 1".into(),
        device_name: "sim".into(),
        vendor: "generic_rtsp".into(),
        range_start_utc: "2026-01-01T00:00:00Z".into(),
        range_end_utc: "2026-01-01T00:00:03Z".into(),
        exported_by: Some("admin".into()),
        exported_at_utc: "2026-01-01T00:00:10Z".into(),
        application: "unified-vms test".into(),
    }
}

#[test]
fn exports_hashed_mp4_with_sidecar() {
    vms_media::init().unwrap();
    let cfg = SimConfig {
        port: 0,
        cameras: 1,
        width: 320,
        height: 240,
        ..SimConfig::default()
    };
    let server = SimServer::start(&cfg).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("clip.mp4");
    let src = MediaSource::Rtsp {
        uri: format!("rtsp://127.0.0.1:{}/ch1/main", server.port),
        username: None,
        password: None,
        prefer_tcp: true,
    };
    let res = export_clip(
        &src,
        &out,
        Duration::from_secs(3),
        &AtomicBool::new(false),
        &meta(),
    )
    .unwrap();
    assert!(res.bytes > 1000, "tiny export: {} bytes", res.bytes);
    assert!(!out.with_extension("mp4.partial").exists());
    let head = std::fs::read(&out).unwrap();
    assert_eq!(&head[4..8], b"ftyp", "not an MP4");
    assert_eq!(sha256_file(&out).unwrap().0, res.sha256);
    let sidecar: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&res.sidecar).unwrap()).unwrap();
    assert_eq!(sidecar["sha256"], res.sha256.as_str());
    assert_eq!(sidecar["metadata"]["exported_by"], "admin");
}

#[test]
fn unreachable_source_leaves_no_files() {
    vms_media::init().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("clip.mp4");
    let src = MediaSource::Rtsp {
        uri: "rtsp://127.0.0.1:9/none".into(),
        username: None,
        password: None,
        prefer_tcp: true,
    };
    assert!(
        export_clip(
            &src,
            &out,
            Duration::from_secs(3),
            &AtomicBool::new(false),
            &meta()
        )
        .is_err()
    );
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

/// Forwards every connection to `upstream`: returns its port, and counts the connections and
/// the requests with credentials that pass.
fn counting_proxy(upstream: u16) -> (u16, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    const HEADER: &[u8] = b"\nauthorization:";
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let connections = Arc::new(AtomicUsize::new(0));
    let credentialed = Arc::new(AtomicUsize::new(0));
    let (conns, creds) = (connections.clone(), credentialed.clone());
    std::thread::spawn(move || {
        for client in listener.incoming() {
            let Ok(client) = client else { return };
            conns.fetch_add(1, Ordering::SeqCst);
            let Ok(server) = TcpStream::connect(("127.0.0.1", upstream)) else {
                continue;
            };
            let (mut from_client, mut to_server) =
                (client.try_clone().unwrap(), server.try_clone().unwrap());
            let creds = creds.clone();
            std::thread::spawn(move || {
                let (mut seen, mut counted) = (Vec::new(), 0);
                let mut buf = [0u8; 16 * 1024];
                loop {
                    let n = match from_client.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    if seen.len() < 1 << 20 {
                        seen.extend_from_slice(&buf[..n]);
                        let now = seen
                            .windows(HEADER.len())
                            .filter(|w| w.eq_ignore_ascii_case(HEADER))
                            .count();
                        creds.fetch_add(now - counted, Ordering::SeqCst);
                        counted = now;
                    }
                    if to_server.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
                let _ = to_server.shutdown(Shutdown::Write);
            });
            let (mut from_server, mut to_client) = (server, client);
            std::thread::spawn(move || {
                let _ = std::io::copy(&mut from_server, &mut to_client);
                let _ = to_client.shutdown(Shutdown::Write);
            });
        }
    });
    (port, connections, credentialed)
}

#[test]
fn a_refused_password_fails_the_export_and_is_not_sent_again() {
    vms_media::init().unwrap();
    let cfg = SimConfig {
        port: 0,
        cameras: 1,
        width: 320,
        height: 240,
        credentials: Some(("operator".into(), "Sim-Passw0rd!".into())),
        ..SimConfig::default()
    };
    let server = SimServer::start(&cfg).unwrap();
    let (port, connections, credentialed) = counting_proxy(server.port);
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("clip.mp4");
    let src = MediaSource::Rtsp {
        uri: format!("rtsp://127.0.0.1:{port}/ch1/main"),
        username: Some("operator".into()),
        password: Some(SecretString::new("wrong")),
        prefer_tcp: true,
    };
    let export = || {
        export_clip(
            &src,
            &out,
            Duration::from_secs(3),
            &AtomicBool::new(false),
            &meta(),
        )
        .unwrap_err()
    };
    let started = Instant::now();
    let e = export();
    assert_eq!(
        e.device_problem(),
        DeviceProblem::CredentialsRejected { tries_left: None },
        "{e}"
    );
    assert_eq!(e.to_string(), "the device refused the saved password");
    assert!(started.elapsed() < Duration::from_secs(8));
    assert_eq!(
        credentialed.load(Ordering::SeqCst),
        1,
        "the password went once"
    );
    assert!(vms_media::is_rejected(
        "127.0.0.1",
        port,
        "operator",
        "wrong"
    ));
    // The next export stops before contacting the device.
    let before = connections.load(Ordering::SeqCst);
    let started = Instant::now();
    let e = export();
    assert_eq!(
        e.device_problem(),
        DeviceProblem::CredentialsRejected { tries_left: None }
    );
    assert!(started.elapsed() < Duration::from_secs(1));
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(
        connections.load(Ordering::SeqCst),
        before,
        "it never connected"
    );
    assert_eq!(credentialed.load(Ordering::SeqCst), 1);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

/// The `mvhd` duration of an MP4, in seconds.
fn mp4_duration_secs(bytes: &[u8]) -> f64 {
    let at = bytes.windows(4).position(|w| w == b"mvhd").unwrap();
    let body = &bytes[at + 4..];
    let be32 = |range: std::ops::Range<usize>| u32::from_be_bytes(body[range].try_into().unwrap());
    if body[0] == 1 {
        let duration = u64::from_be_bytes(body[24..32].try_into().unwrap());
        duration as f64 / f64::from(be32(20..24))
    } else {
        f64::from(be32(16..20)) / f64::from(be32(12..16))
    }
}

#[test]
fn export_duration_matches_the_requested_length() {
    vms_media::init().unwrap();
    let cfg = SimConfig {
        port: 0,
        cameras: 1,
        width: 320,
        height: 240,
        ..SimConfig::default()
    };
    let server = SimServer::start(&cfg).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("clip.mp4");
    let src = MediaSource::Rtsp {
        uri: format!("rtsp://127.0.0.1:{}/ch1/main", server.port),
        username: None,
        password: None,
        prefer_tcp: true,
    };
    export_clip(
        &src,
        &out,
        Duration::from_secs(4),
        &AtomicBool::new(false),
        &meta(),
    )
    .unwrap();
    let secs = mp4_duration_secs(&std::fs::read(&out).unwrap());
    assert!(
        (3.0..=4.2).contains(&secs),
        "exported {secs:.2} s for a 4 s clip"
    );
}
