#![allow(clippy::unwrap_used)]
//! End to end: a synthetic EZVIZ / Hik-Connect cloud relay through the relay client, its
//! loopback RTSP server and the production media pipeline.

use std::time::{Duration, Instant};

use vms_domain::{DeviceId, DeviceProblem, SessionState, StreamQuality, VendorAccountId, VmsError};
use vms_media::{LiveConfig, LiveSession, MediaSource};
use vms_security::SecretString;
use vms_simulator::vtm::{Payload, VideoCodec, VtmConfig, VtmServer};
use vms_vendors::{
    RelayKey, RelayState, RelayTicket, close_relays, open_relay, relay_report, running_relay,
};

const CODE: &str = "ABCDEF";

fn key() -> RelayKey {
    RelayKey {
        account: VendorAccountId::new(),
        device: DeviceId::new(),
        channel: 1,
        quality: StreamQuality::Main,
    }
}

fn start(cfg: VtmConfig) -> VtmServer {
    vms_media::init().unwrap();
    VtmServer::start(cfg).unwrap()
}

fn open(server: &VtmServer, key: &RelayKey, code: Option<&str>) -> Result<String, VmsError> {
    let ticket = RelayTicket {
        host: "127.0.0.1".into(),
        port: server.port,
        biz_url: "biz=4".into(),
        serial: "SIM000001".into(),
        channel: 1,
        token: SecretString::new("sim-token"),
        loopback: true,
    };
    let code = code.map(SecretString::new);
    open_relay(key.clone(), ticket, code.as_ref(), None)
}

fn until(secs: u64, f: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    f()
}

/// Plays `url` and returns the session once it shows a decoded picture.
fn play(url: &str) -> LiveSession {
    let source = MediaSource::Rtsp {
        uri: url.into(),
        username: None,
        password: None,
        prefer_tcp: true,
    };
    let session = LiveSession::start(source, LiveConfig::default());
    let shown = until(20, || {
        session.state() == SessionState::Playing && session.latest_frame().is_some()
    });
    assert!(
        shown,
        "{:?} {:?}",
        session.state(),
        session.stats().last_error
    );
    session
}

fn stops_playing(session: &LiveSession) -> bool {
    let generation = session.frame_generation();
    until(15, || session.state() != SessionState::Playing)
        && until(5, || {
            let before = session.frame_generation();
            std::thread::sleep(Duration::from_millis(500));
            session.frame_generation() == before
        })
        && session.frame_generation() >= generation
}

fn problem(result: Result<String, VmsError>) -> DeviceProblem {
    match result {
        Err(VmsError::Device { problem, .. }) => problem,
        other => panic!("expected a device error, got {other:?}"),
    }
}

#[test]
fn a_ticket_becomes_a_decoded_picture_clear_or_encrypted() {
    let mut cases = vec![
        (Payload::Ps, VideoCodec::H264, None, false),
        (Payload::Ps, VideoCodec::H264, Some(CODE), false),
        (Payload::Rtp, VideoCodec::H264, Some(CODE), true),
    ];
    if VideoCodec::H265.available() {
        cases.push((Payload::Ps, VideoCodec::H265, Some(CODE), false));
        cases.push((Payload::Rtp, VideoCodec::H265, None, false));
    } else {
        eprintln!("x265enc is missing: H.265 is not exercised");
    }
    for (payload, codec, code, redirect) in cases {
        let case = format!(
            "{payload:?} {codec:?} code={} redirect={redirect}",
            code.is_some()
        );
        let server = start(VtmConfig {
            payload,
            codec,
            code: code.map(Into::into),
            redirect,
            ..VtmConfig::default()
        });
        let key = key();
        let url = open(&server, &key, code).unwrap_or_else(|e| panic!("{case}: {e:?}"));
        assert!(url.starts_with("rtsp://127.0.0.1:"), "{case}: {url}");
        let session = play(&url);
        let frame = session.latest_frame().unwrap();
        assert_eq!((frame.width, frame.height), (640, 360), "{case}");

        let report = relay_report(&key.device).unwrap();
        let container = match payload {
            Payload::Ps => "mpeg_ps",
            Payload::Rtp => "rtp",
        };
        let name = match codec {
            VideoCodec::H264 => "h264",
            VideoCodec::H265 => "h265",
        };
        let encryption = if code.is_some() {
            "header_clear"
        } else {
            "clear"
        };
        assert_eq!(report.state, RelayState::Live, "{case}");
        assert_eq!(
            (report.container, report.codec, report.encryption),
            (Some(container), Some(name), Some(encryption)),
            "{case}"
        );
        assert_eq!(report.redirects, u32::from(redirect), "{case}");
        assert_eq!(server.requests().len(), 1 + usize::from(redirect), "{case}");
        let request = &server.requests()[0];
        assert!(
            request.contains("dev=SIM000001") && request.contains("ssn=sim-token"),
            "{case}: {request}"
        );
        session.stop();
        close_relays(|k| k == &key);
    }
}

#[test]
fn two_readers_share_one_relay() {
    let server = start(VtmConfig::default());
    let key = key();
    let url = open(&server, &key, None).unwrap();
    let first = play(&url);
    let second = play(&url);
    assert!(until(5, || relay_report(&key.device).unwrap().readers == 2));
    assert_eq!(open(&server, &key, None).unwrap(), url, "a caller joins");
    assert_eq!(server.requests().len(), 1, "one relay connection");
    first.stop();
    assert_eq!(second.state(), SessionState::Playing);
    second.stop();
    close_relays(|k| k == &key);
}

#[test]
fn a_wrong_or_missing_code_is_named_and_refusals_are_classified() {
    let server = start(VtmConfig {
        code: Some(CODE.into()),
        ..VtmConfig::default()
    });
    assert_eq!(
        problem(open(&server, &key(), Some("ZZZZZZ"))),
        DeviceProblem::CredentialsRejected { tries_left: None }
    );
    assert_eq!(
        problem(open(&server, &key(), None)),
        DeviceProblem::PasswordMissing
    );
    for (result, expected) in [
        (6106, DeviceProblem::Unreachable),
        (6103, DeviceProblem::DeviceBusy),
    ] {
        let server = start(VtmConfig {
            refuse: Some(result),
            ..VtmConfig::default()
        });
        assert_eq!(problem(open(&server, &key(), None)), expected, "{result}");
    }
}

#[test]
fn the_relay_going_away_ends_playback() {
    let server = start(VtmConfig::default());
    let key = key();
    let url = open(&server, &key, None).unwrap();
    let session = play(&url);
    server.disconnect();
    assert!(stops_playing(&session), "{:?}", session.state());
    assert!(until(5, || running_relay(&key).is_none()));
    assert_eq!(relay_report(&key.device).unwrap().outcome, Some("ended"));
    session.stop();
}

#[test]
fn closing_the_relay_ends_playback() {
    let server = start(VtmConfig::default());
    let key = key();
    let url = open(&server, &key, None).unwrap();
    let session = play(&url);
    close_relays(|k| k.device == key.device);
    assert_eq!(running_relay(&key), None);
    assert!(stops_playing(&session), "{:?}", session.state());
    assert_eq!(relay_report(&key.device).unwrap().outcome, Some("closed"));
    session.stop();
}

#[test]
fn a_stalled_camera_ends_the_relay() {
    let server = start(VtmConfig::default());
    let key = key();
    let url = open(&server, &key, None).unwrap();
    let session = play(&url);
    server.stall();
    assert!(until(25, || running_relay(&key).is_none()));
    assert_eq!(relay_report(&key.device).unwrap().outcome, Some("silent"));
    assert!(server.keepalives() >= 2, "keepalives went on while stalled");
    session.stop();
}

#[test]
fn an_unwatched_relay_ends() {
    let server = start(VtmConfig::default());
    let key = key();
    let url = open(&server, &key, None).unwrap();
    assert_eq!(running_relay(&key), Some(url));
    assert!(until(20, || running_relay(&key).is_none()));
    assert_eq!(relay_report(&key.device).unwrap().outcome, Some("idle"));
}
