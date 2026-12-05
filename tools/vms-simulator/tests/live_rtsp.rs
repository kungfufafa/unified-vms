#![allow(clippy::unwrap_used)]
//! End-to-end: real RTSP/RTP/H.264 over loopback through the production media pipeline.

use std::time::{Duration, Instant};

use vms_domain::{FailureKind, SessionState};
use vms_media::{LiveConfig, LiveSession, MediaSource};
use vms_security::SecretString;
use vms_simulator::{SimConfig, SimServer};

fn wait(s: &LiveSession, secs: u64, f: impl Fn(&SessionState) -> bool) -> SessionState {
    let until = Instant::now() + Duration::from_secs(secs);
    loop {
        let st = s.state();
        if f(&st) || Instant::now() > until {
            return st;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn src(url: String, pw: &str) -> MediaSource {
    MediaSource::Rtsp {
        uri: url,
        username: Some("operator".into()),
        password: Some(SecretString::new(pw)),
        prefer_tcp: true,
    }
}

#[test]
fn rtsp_digest_auth_live_and_rejection() {
    vms_media::init().unwrap();
    let cfg = SimConfig {
        port: 0,
        cameras: 2,
        width: 640,
        height: 360,
        credentials: Some(("operator".into(), "Sim-Passw0rd!".into())),
        ..SimConfig::default()
    };
    let server = SimServer::start(&cfg).unwrap();
    assert_ne!(server.port, 0);

    let ok = LiveSession::start(
        src(server.url(1, false), "Sim-Passw0rd!"),
        LiveConfig::default(),
    );
    let sub = LiveSession::start(
        src(server.url(2, true), "Sim-Passw0rd!"),
        LiveConfig::default(),
    );
    assert_eq!(
        wait(&ok, 20, |s| *s == SessionState::Playing),
        SessionState::Playing
    );
    assert_eq!(
        wait(&sub, 20, |s| *s == SessionState::Playing),
        SessionState::Playing
    );
    std::thread::sleep(Duration::from_millis(500));
    let f = ok.latest_frame().unwrap();
    assert!(f.width <= 960 && f.width >= 320, "{f:?}");

    let bad = LiveSession::start(src(server.url(1, false), "wrong"), LiveConfig::default());
    let st = wait(&bad, 20, |s| matches!(s, SessionState::Offline { .. }));
    assert!(
        matches!(
            st,
            SessionState::Offline {
                failure: FailureKind::Authentication,
                ..
            }
        ),
        "{st:?} last_error={:?}",
        bad.stats().last_error
    );
    assert_eq!(
        ok.state(),
        SessionState::Playing,
        "auth failure must not affect other tiles"
    );
}
