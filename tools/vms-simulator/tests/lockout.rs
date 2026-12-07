#![allow(clippy::unwrap_used)]
//! End-to-end lockout guard: live sessions with a saved password, through a TCP proxy in
//! front of the simulator that counts the requests carrying credentials; and a recorder whose
//! video sign-in refuses one camera to an account its web sign-in accepts.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use vms_application::{AppService, CredentialChange, DeviceCredential, RtspStatus};
use vms_domain::{
    ChannelId, Device, DeviceProblem, FailureKind, SessionState, Site, StreamQuality, TimeRange,
    Vendor,
};
use vms_media::{AuthRefusal, LiveConfig, LiveSession, MediaSource};
use vms_security::{MemorySecretStore, SecretString};
use vms_simulator::isapi::{IsapiConfig, IsapiServer};
use vms_simulator::{SimConfig, SimServer, path};
use vms_storage::Database;

const USER: &str = "operator";
const PASS: &str = "Sim-Passw0rd!";

/// Forwards every connection to the simulator and counts what passes.
struct Proxy {
    port: u16,
    upstream: Arc<AtomicU16>,
    connections: Arc<AtomicUsize>,
    credentialed: Arc<AtomicUsize>,
}

impl Proxy {
    fn start(upstream: u16) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let upstream = Arc::new(AtomicU16::new(upstream));
        let connections = Arc::new(AtomicUsize::new(0));
        let credentialed = Arc::new(AtomicUsize::new(0));
        let (target, conns, creds) = (upstream.clone(), connections.clone(), credentialed.clone());
        std::thread::spawn(move || {
            for client in listener.incoming() {
                let Ok(client) = client else { return };
                conns.fetch_add(1, Ordering::SeqCst);
                let Ok(server) = TcpStream::connect(("127.0.0.1", target.load(Ordering::SeqCst)))
                else {
                    continue;
                };
                let (mut from_client, mut to_server) =
                    (client.try_clone().unwrap(), server.try_clone().unwrap());
                let creds = creds.clone();
                std::thread::spawn(move || {
                    let mut seen = Vec::new();
                    let mut counted = 0;
                    let mut buf = [0u8; 16 * 1024];
                    loop {
                        let n = match from_client.read(&mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => n,
                        };
                        if seen.len() < 1 << 20 {
                            seen.extend_from_slice(&buf[..n]);
                            let now = authorization_headers(&seen);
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
        Self {
            port,
            upstream,
            connections,
            credentialed,
        }
    }

    /// From now on new connections go to the simulator at `port`: the same device, after
    /// someone changed its password.
    fn switch(&self, port: u16) {
        self.upstream.store(port, Ordering::SeqCst);
    }

    fn url(&self, channel: u32) -> String {
        format!("rtsp://127.0.0.1:{}{}", self.port, path(channel, false))
    }

    fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    /// Requests that reached the device with an Authorization header.
    fn credentialed(&self) -> usize {
        self.credentialed.load(Ordering::SeqCst)
    }
}

fn authorization_headers(bytes: &[u8]) -> usize {
    const HEADER: &[u8] = b"\nauthorization:";
    bytes
        .windows(HEADER.len())
        .filter(|w| w.eq_ignore_ascii_case(HEADER))
        .count()
}

fn simulator() -> SimServer {
    simulator_with(PASS)
}

/// A simulator whose account has `password`.
fn simulator_with(password: &str) -> SimServer {
    vms_media::init().unwrap();
    SimServer::start(&SimConfig {
        port: 0,
        cameras: 2,
        width: 320,
        height: 240,
        credentials: Some((USER.into(), password.into())),
        ..SimConfig::default()
    })
    .unwrap()
}

/// A service signed in as its system owner.
fn service() -> AppService {
    let svc = AppService::new(
        Database::open_in_memory().unwrap(),
        Arc::new(MemorySecretStore::default()),
    );
    svc.bootstrap_admin("admin", "Admin", "Correct-horse-9")
        .unwrap();
    svc.login("admin", "Correct-horse-9").unwrap();
    svc
}

/// An EZVIZ camera behind `proxy`, added after its connection check passed with the
/// simulator's password, and its camera.
fn added_camera(svc: &AppService, proxy: &Proxy) -> (Device, ChannelId) {
    let site = Site::new("Rumah", "Asia/Jakarta").unwrap();
    let mut cam = Device::new(site.id.clone(), "Teras", Vendor::Ezviz, "127.0.0.1");
    cam.rtsp_port = proxy.port;
    let credential = DeviceCredential::new(USER, PASS);
    let probe = svc.test_device(&cam, Some(&credential), None).unwrap();
    assert_eq!(probe.rtsp, RtspStatus::Verified, "{probe:?}");
    let channels = svc
        .add_device(Some(&site), &mut cam, Some(&credential), &probe)
        .unwrap();
    (cam, channels[0].id.clone())
}

/// A tile of `channel` with its saved password, the way the desktop opens one.
fn tile(svc: &AppService, channel: &ChannelId) -> LiveSession {
    let d = svc.live_stream(channel, StreamQuality::Main).unwrap();
    LiveSession::start(
        MediaSource::Rtsp {
            uri: d.uri,
            username: d.username,
            password: d.password,
            prefer_tcp: d.prefer_tcp,
        },
        LiveConfig::default(),
    )
}

fn live(uri: String, password: &str) -> LiveSession {
    LiveSession::start(
        MediaSource::Rtsp {
            uri,
            username: Some(USER.into()),
            password: Some(SecretString::new(password)),
            prefer_tcp: true,
        },
        LiveConfig::default(),
    )
}

fn wait(s: &LiveSession, secs: u64, f: impl Fn(&SessionState) -> bool) -> SessionState {
    let until = Instant::now() + Duration::from_secs(secs);
    loop {
        let st = s.state();
        if f(&st) || Instant::now() > until {
            return st;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn offline(st: &SessionState) -> bool {
    matches!(st, SessionState::Offline { .. })
}

fn assert_refused(s: &LiveSession) {
    let st = wait(s, 15, offline);
    assert!(
        matches!(
            st,
            SessionState::Offline {
                failure: FailureKind::Authentication,
                ..
            }
        ),
        "{st:?} last_error={:?}",
        s.stats().last_error
    );
    assert_eq!(s.refusal(), Some(AuthRefusal::Rejected));
}

#[test]
fn a_wrong_password_reaches_the_device_once() {
    let server = simulator();
    let proxy = Proxy::start(server.port);
    let started = Instant::now();
    // Nine tiles of one device, two cameras, the same wrong saved password.
    let sessions: Vec<_> = (0..9)
        .map(|i| live(proxy.url(i % 2 + 1), "wrong"))
        .collect();
    for s in &sessions {
        assert_refused(s);
    }
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "took {:?}",
        started.elapsed()
    );
    // rtspsrc would have answered every challenge again, up to 8 times per tile.
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(proxy.credentialed(), 1, "credentialed requests");
    eprintln!(
        "[probe 1] 9 tiles wrong password: credentialed={} elapsed={}ms",
        proxy.credentialed(),
        started.elapsed().as_millis()
    );
    // The pre-check and one rtspsrc: the other tiles never connected.
    assert!(
        proxy.connections() <= 2,
        "{} connections",
        proxy.connections()
    );
    let st = sessions[0].state();
    assert!(
        matches!(&st, SessionState::Offline { detail, .. } if !detail.contains("wrong")),
        "{st:?}"
    );

    // A tile opened later fails at once, without contacting the device.
    let connections = proxy.connections();
    let later = live(proxy.url(1), "wrong");
    assert_refused(&later);
    assert_eq!(proxy.connections(), connections);
    assert_eq!(proxy.credentialed(), 1);

    // Once the device's connection check passes (or its password changes), it may try once.
    vms_media::clear_rejections("127.0.0.1", proxy.port);
    let retried = live(proxy.url(2), "wrong");
    assert_refused(&retried);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(proxy.credentialed(), 2);
}

#[test]
fn the_right_password_plays_through_the_guard() {
    let server = simulator();
    let proxy = Proxy::start(server.port);
    let sessions: Vec<_> = (1..=2).map(|ch| live(proxy.url(ch), PASS)).collect();
    for s in &sessions {
        assert_eq!(
            wait(s, 20, |st| *st == SessionState::Playing),
            SessionState::Playing,
            "{:?}",
            s.stats().last_error
        );
    }
    std::thread::sleep(Duration::from_millis(500));
    for s in &sessions {
        let frame = s.latest_frame().expect("a frame");
        assert!(frame.width > 0 && frame.height > 0);
        assert!(s.stats().frames > 0);
        assert_eq!(s.refusal(), None);
    }
    assert!(proxy.credentialed() >= 2, "both tiles signed in");
}

#[test]
fn a_3x3_grid_opens_with_the_right_password() {
    vms_media::init().unwrap();
    let server = SimServer::start(&SimConfig {
        port: 0,
        cameras: 9,
        width: 320,
        height: 240,
        fps: 15,
        credentials: Some((USER.into(), PASS.into())),
        ..SimConfig::default()
    })
    .unwrap();
    let proxy = Proxy::start(server.port);
    let started = Instant::now();
    let sessions: Vec<_> = (1..=9).map(|ch| live(proxy.url(ch), PASS)).collect();
    for s in &sessions {
        assert_eq!(
            wait(s, 20, |st| *st == SessionState::Playing),
            SessionState::Playing,
            "{:?}",
            s.stats().last_error
        );
        assert!(s.stats().frames > 0);
        assert_eq!(s.refusal(), None);
    }
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(20), "took {elapsed:?}");
    eprintln!(
        "[probe 2] 3x3 grid (9 tiles) opened and playing in {}ms (credentialed={})",
        elapsed.as_millis(),
        proxy.credentialed()
    );
    for s in sessions {
        s.stop();
    }
}

#[test]
fn a_password_changed_after_the_tiles_closed_reaches_the_device_once() {
    let server = simulator();
    let proxy = Proxy::start(server.port);
    // The password works: a tile plays, then closes (a layout switch).
    let first = live(proxy.url(1), PASS);
    assert_eq!(
        wait(&first, 20, |st| *st == SessionState::Playing),
        SessionState::Playing,
        "{:?}",
        first.stats().last_error
    );
    first.stop();
    // Someone changes the password on the device.
    let changed = simulator_with("Changed-Passw0rd!");
    proxy.switch(changed.port);
    let before = proxy.credentialed();
    // A grid of both cameras opens with the outdated password: one tile signs in first, and
    // its refusal fails the others.
    let tiles: Vec<_> = (0..9).map(|i| live(proxy.url(i % 2 + 1), PASS)).collect();
    for s in &tiles {
        assert_refused(s);
    }
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(proxy.credentialed() - before, 1, "credentialed requests");
}

#[test]
fn a_password_a_connection_check_saw_refused_stays_off_the_device() {
    let server = simulator();
    let proxy = Proxy::start(server.port);
    let svc = service();
    let (cam, channel) = added_camera(&svc, &proxy);
    // The password changes on the device, and the camera's connection check is refused.
    let changed = simulator_with("Changed-Passw0rd!");
    proxy.switch(changed.port);
    let err = svc.probe_device(&cam.id).unwrap_err();
    assert!(
        matches!(
            err.device_problem(),
            DeviceProblem::CredentialsRejected { .. }
        ),
        "{err:?}"
    );
    // A tile of the camera then fails at once, without contacting the device.
    let (connections, credentialed) = (proxy.connections(), proxy.credentialed());
    assert_refused(&tile(&svc, &channel));
    assert_eq!(proxy.connections(), connections);
    assert_eq!(proxy.credentialed(), credentialed);
}

#[test]
fn an_edit_that_keeps_a_refused_password_keeps_it_off_the_device() {
    let server = simulator();
    let proxy = Proxy::start(server.port);
    let svc = service();
    let (cam, channel) = added_camera(&svc, &proxy);
    let changed = simulator_with("Changed-Passw0rd!");
    proxy.switch(changed.port);
    let before = proxy.credentialed();
    assert_refused(&tile(&svc, &channel));
    // Edit connection, saved without a new password: only the name changes.
    let mut renamed = cam.clone();
    renamed.name = "Teras depan".into();
    svc.update_device(&renamed, CredentialChange::Keep, None)
        .unwrap();
    let connections = proxy.connections();
    assert_refused(&tile(&svc, &channel));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(proxy.connections(), connections, "the tile never connected");
    assert_eq!(proxy.credentialed() - before, 1, "credentialed requests");
}

#[test]
fn a_passing_connection_check_lets_video_sign_in_again() {
    let server = simulator();
    let proxy = Proxy::start(server.port);
    let svc = service();

    // A tile with an outdated password is refused, and the next one isn't sent at all.
    assert_refused(&live(proxy.url(1), "outdated"));
    assert_refused(&live(proxy.url(1), "outdated"));
    assert_eq!(proxy.credentialed(), 1);

    // The camera's connection check passes: video may try once more.
    let site = Site::new("Rumah", "Asia/Jakarta").unwrap();
    let mut cam = Device::new(site.id.clone(), "Teras", Vendor::Ezviz, "127.0.0.1");
    cam.rtsp_port = proxy.port;
    let probe = svc
        .test_device(&cam, Some(&DeviceCredential::new(USER, PASS)), None)
        .unwrap();
    assert_eq!(probe.rtsp, RtspStatus::Verified, "{probe:?}");
    let before = proxy.credentialed();
    assert_refused(&live(proxy.url(1), "outdated"));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(proxy.credentialed(), before + 1);
}

/// What a recorder's video port read: method, URI and whether it carried credentials.
type Requests = Arc<Mutex<Vec<(String, String, bool)>>>;

/// A recorder's video port that lets the account watch every camera but camera `refused`,
/// whose credentialed requests it answers with `refusal`: 401 (a challenge again) or 403.
/// A connection check describes camera 1.
fn video_port(refused: u32, refusal: u16) -> (u16, Requests) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let log: Requests = Arc::default();
    let requests = log.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            let requests = requests.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut out = stream;
                while let Some(head) = read_head(&mut reader) {
                    let header = |name: &str| {
                        head.iter().skip(1).find_map(|l| {
                            let (key, value) = l.split_once(':')?;
                            key.trim()
                                .eq_ignore_ascii_case(name)
                                .then(|| value.trim().to_string())
                        })
                    };
                    let mut line = head[0].split_whitespace();
                    let method = line.next().unwrap_or_default().to_string();
                    let uri = line.next().unwrap_or_default().to_string();
                    let credentialed = header("authorization").is_some();
                    let cseq = header("cseq").unwrap_or_default();
                    requests
                        .lock()
                        .unwrap()
                        .push((method.clone(), uri.clone(), credentialed));
                    let denied = uri.contains(&format!("/Streaming/Channels/{refused}"));
                    let challenge = "401 Unauthorized\r\nWWW-Authenticate: Digest realm=\"nvr\", \
                                     nonce=\"0123456789abcdef\"";
                    let (status, extra, body) = match (method.as_str(), credentialed) {
                        ("OPTIONS", _) => (
                            "200 OK",
                            "Public: OPTIONS, DESCRIBE, SETUP, PLAY, TEARDOWN\r\n".to_string(),
                            "",
                        ),
                        ("DESCRIBE", false) => (challenge, String::new(), ""),
                        ("DESCRIBE", true) if denied && refusal == 401 => {
                            (challenge, String::new(), "")
                        }
                        ("DESCRIBE", true) if denied => ("403 Forbidden", String::new(), ""),
                        ("DESCRIBE", true) => (
                            "200 OK",
                            format!("Content-Type: application/sdp\r\nContent-Base: {uri}/\r\n"),
                            SDP,
                        ),
                        ("SETUP", _) => (
                            "200 OK",
                            "Transport: RTP/AVP/TCP;unicast;interleaved=0-1\r\n\
                             Session: 12345678;timeout=60\r\n"
                                .to_string(),
                            "",
                        ),
                        _ => ("200 OK", "Session: 12345678\r\n".to_string(), ""),
                    };
                    let answer = format!(
                        "RTSP/1.0 {status}\r\nCSeq: {cseq}\r\n{extra}Content-Length: {}\r\n\r\n{body}",
                        body.len()
                    );
                    if out.write_all(answer.as_bytes()).is_err() {
                        return;
                    }
                }
            });
        }
    });
    (port, log)
}

const SDP: &str = "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=nvr\r\nc=IN IP4 0.0.0.0\r\nt=0 0\r\n\
                   m=video 0 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\na=control:track1\r\n";

/// The request line and headers of the next request; its body is skipped.
fn read_head(reader: &mut BufReader<TcpStream>) -> Option<Vec<String>> {
    let mut head = Vec::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        if line.trim().is_empty() {
            if head.is_empty() {
                continue;
            }
            break;
        }
        head.push(line.trim_end().to_string());
    }
    let length = head
        .iter()
        .filter_map(|l| l.split_once(':'))
        .find(|(key, _)| key.trim().eq_ignore_ascii_case("content-length"))
        .map_or(0, |(_, value)| value.trim().parse().unwrap_or(0));
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body).ok()?;
    Some(head)
}

/// How many `method` requests with credentials for a URI containing `path` the port read.
fn read(requests: &Requests, method: &str, path: &str) -> usize {
    requests
        .lock()
        .unwrap()
        .iter()
        .filter(|(m, uri, credentialed)| m == method && uri.contains(path) && *credentialed)
        .count()
}

fn eventually(secs: u64, done: impl Fn() -> bool) -> bool {
    let until = Instant::now() + Duration::from_secs(secs);
    while !done() {
        if Instant::now() > until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

/// Camera `channel`'s tile fails alone: the device refused that camera to this account
/// (`refusal`), not the password.
fn fails_alone(svc: &AppService, channel: &ChannelId, refusal: u16) {
    let camera = tile(svc, channel);
    let st = wait(&camera, 20, offline);
    let expected = match refusal {
        401 => FailureKind::NotFound,
        _ => FailureKind::AccessDenied,
    };
    assert!(
        matches!(&st, SessionState::Offline { failure, .. } if *failure == expected),
        "{refusal}: {st:?}"
    );
    assert_eq!(camera.refusal(), None, "{refusal}");
}

/// The tile of camera `index` (`channel`) gets its stream description from the recorder's
/// video port.
fn plays(svc: &AppService, channel: &ChannelId, index: u32, requests: &Requests) {
    let path = format!("/Streaming/Channels/{index}");
    let before = read(requests, "SETUP", &path);
    let camera = tile(svc, channel);
    assert!(
        eventually(10, || read(requests, "SETUP", &path) > before),
        "camera {index}: {:?} refusal={:?}",
        camera.state(),
        camera.refusal()
    );
}

#[test]
fn a_check_whose_video_sign_in_refuses_camera_1_holds_the_password_back_from_nothing() {
    vms_media::init().unwrap();
    for refusal in [401, 403] {
        let web = IsapiServer::start(IsapiConfig {
            port: 0,
            cameras: 4,
            username: USER.into(),
            password: PASS.into(),
        })
        .unwrap();
        let (rtsp_port, requests) = video_port(1, refusal);
        let held = || vms_media::is_rejected("127.0.0.1", rtsp_port, USER, PASS);
        let svc = service();
        let site = Site::new("Toko", "Asia/Jakarta").unwrap();
        let mut nvr = Device::new(site.id.clone(), "NVR", Vendor::Hikvision, "127.0.0.1");
        nvr.http_port = web.port;
        nvr.rtsp_port = rtsp_port;
        let credential = DeviceCredential::new(USER, PASS);

        // The web sign-in accepts the password; the video sign-in refuses camera 1 to this
        // account. The test passes with a warning, and holds the password back from nothing.
        let probe = svc.test_device(&nvr, Some(&credential), None).unwrap();
        assert_eq!(probe.rtsp, RtspStatus::CredentialsRejected, "{refusal}");
        assert!(!held(), "{refusal}: held back after the test");
        let channels = svc
            .add_device(Some(&site), &mut nvr, Some(&credential), &probe)
            .unwrap();
        let channel = |index: u32| {
            let found = channels.iter().find(|c| c.index == index);
            found.unwrap().id.clone()
        };

        // Camera 1 opens first, before any video played: it fails alone, as the test's
        // sign-in proved the password. Camera 2 plays, and its recordings can be searched.
        fails_alone(&svc, &channel(1), refusal);
        assert!(!held(), "{refusal}: held back after camera 1");
        plays(&svc, &channel(2), 2, &requests);
        let range = TimeRange::new(Utc::now() - chrono::Duration::minutes(10), Utc::now()).unwrap();
        svc.search_recordings(&channel(2), range).unwrap();

        // Check connection finds the same, and holds nothing back either. Camera 1 may try
        // again: it fails alone again, and camera 2 still plays.
        let probe = svc.probe_device(&nvr.id).unwrap();
        assert_eq!(probe.rtsp, RtspStatus::CredentialsRejected, "{refusal}");
        assert!(!held(), "{refusal}: held back after the check");
        fails_alone(&svc, &channel(1), refusal);
        plays(&svc, &channel(2), 2, &requests);
        assert!(!held(), "{refusal}");
        assert_eq!(
            read(&requests, "DESCRIBE", "/Streaming/Channels/101"),
            2 + 2,
            "{refusal}: two checks and two tiles of camera 1 sent the password"
        );
    }
}

#[test]
fn a_camera_the_account_may_not_watch_fails_alone_when_it_opens_first_after_a_check() {
    vms_media::init().unwrap();
    let web = IsapiServer::start(IsapiConfig {
        port: 0,
        cameras: 4,
        username: USER.into(),
        password: PASS.into(),
    })
    .unwrap();
    let (rtsp_port, requests) = video_port(3, 401);
    let held = || vms_media::is_rejected("127.0.0.1", rtsp_port, USER, PASS);
    let svc = service();
    let site = Site::new("Toko", "Asia/Jakarta").unwrap();
    let mut nvr = Device::new(site.id.clone(), "NVR", Vendor::Hikvision, "127.0.0.1");
    nvr.http_port = web.port;
    nvr.rtsp_port = rtsp_port;
    let credential = DeviceCredential::new(USER, PASS);

    // The test describes camera 1 with the password. Camera 3, which this account may not
    // watch, opens first, before any video played: it fails alone, after one more sign-in to
    // camera 1 proved the password still works. Cameras 1 and 2 play.
    let probe = svc.test_device(&nvr, Some(&credential), None).unwrap();
    assert_eq!(probe.rtsp, RtspStatus::Verified);
    let channels = svc
        .add_device(Some(&site), &mut nvr, Some(&credential), &probe)
        .unwrap();
    let channel = |index: u32| {
        let found = channels.iter().find(|c| c.index == index);
        found.unwrap().id.clone()
    };
    fails_alone(&svc, &channel(3), 401);
    assert!(!held(), "held back after camera 3");
    assert_eq!(read(&requests, "DESCRIBE", "/Streaming/Channels/101"), 2);
    plays(&svc, &channel(1), 1, &requests);
    plays(&svc, &channel(2), 2, &requests);

    // Check connection lets camera 3 try again: it fails alone again, and holds nothing back.
    let probe = svc.probe_device(&nvr.id).unwrap();
    assert_eq!(probe.rtsp, RtspStatus::Verified);
    fails_alone(&svc, &channel(3), 401);
    assert!(!held(), "held back after the check");
    plays(&svc, &channel(1), 1, &requests);
    assert_eq!(
        read(&requests, "DESCRIBE", "/Streaming/Channels/3"),
        2,
        "each tile of camera 3 sent the password once"
    );
}

/// Request lines a recorder's web port read, and whether each carried credentials.
type WebRequests = Arc<Mutex<Vec<(String, bool)>>>;

/// One HTTP message from `reader`: its head (request or status line and headers) and body.
fn read_message(reader: &mut BufReader<TcpStream>) -> Option<(String, Vec<u8>)> {
    let mut head = String::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        head.push_str(&line);
        if line == "\r\n" {
            break;
        }
    }
    let length = head
        .lines()
        .filter_map(|l| l.split_once(':'))
        .find(|(key, _)| key.trim().eq_ignore_ascii_case("content-length"))
        .map_or(0, |(_, value)| value.trim().parse().unwrap_or(0));
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body).ok()?;
    Some((head, body))
}

/// A recorder's web port in front of `upstream` (the ISAPI simulator), for an account that
/// may search camera 1's recordings but not camera 2's: it answers the credentialed search of
/// track 201 with 401, as Hikvision answers an account without that right. Once `changed` is
/// set, the device no longer takes the password: it answers every credentialed request so.
fn web_port(upstream: u16, changed: Arc<AtomicBool>) -> (u16, WebRequests) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let log: WebRequests = Arc::default();
    let requests = log.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            let (requests, changed) = (requests.clone(), changed.clone());
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut out = stream;
                while let Some((head, body)) = read_message(&mut reader) {
                    let line = head.lines().next().unwrap_or_default().to_string();
                    let credentialed = authorization_headers(head.as_bytes()) > 0;
                    let camera2 = line.starts_with("POST /ISAPI/ContentMgmt/search")
                        && String::from_utf8_lossy(&body).contains("<trackID>201</trackID>");
                    requests.lock().unwrap().push((line, credentialed));
                    let refused = credentialed && (camera2 || changed.load(Ordering::SeqCst));
                    let answer = if refused {
                        "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Digest realm=\"vms-sim\", \
                         qop=\"auth\", nonce=\"0123456789abcdef\", algorithm=MD5\r\n\
                         Content-Length: 0\r\n\r\n"
                            .as_bytes()
                            .to_vec()
                    } else {
                        let mut up = TcpStream::connect(("127.0.0.1", upstream)).unwrap();
                        up.write_all(head.as_bytes()).unwrap();
                        up.write_all(&body).unwrap();
                        let Some((head, body)) = read_message(&mut BufReader::new(up)) else {
                            return;
                        };
                        [head.into_bytes(), body].concat()
                    };
                    if out.write_all(&answer).is_err() {
                        return;
                    }
                }
            });
        }
    });
    (port, log)
}

/// How many requests with credentials whose request line starts with `start` the web port
/// read.
fn sent(requests: &WebRequests, start: &str) -> usize {
    requests
        .lock()
        .unwrap()
        .iter()
        .filter(|(line, credentialed)| *credentialed && line.starts_with(start))
        .count()
}

#[test]
fn a_search_the_account_may_not_run_fails_alone() {
    vms_media::init().unwrap();
    let isapi = IsapiServer::start(IsapiConfig {
        port: 0,
        cameras: 4,
        username: USER.into(),
        password: PASS.into(),
    })
    .unwrap();
    let changed = Arc::new(AtomicBool::new(false));
    let (web, searches) = web_port(isapi.port, changed.clone());
    let (rtsp_port, video) = video_port(9, 401);
    let held = || vms_media::is_rejected("127.0.0.1", rtsp_port, USER, PASS);
    let svc = service();
    let site = Site::new("Toko", "Asia/Jakarta").unwrap();
    let mut nvr = Device::new(site.id.clone(), "NVR", Vendor::Hikvision, "127.0.0.1");
    nvr.http_port = web;
    nvr.rtsp_port = rtsp_port;
    let credential = DeviceCredential::new(USER, PASS);
    let probe = svc.test_device(&nvr, Some(&credential), None).unwrap();
    assert_eq!(probe.rtsp, RtspStatus::Verified);
    let channels = svc
        .add_device(Some(&site), &mut nvr, Some(&credential), &probe)
        .unwrap();
    let channel = |index: u32| {
        let found = channels.iter().find(|c| c.index == index);
        found.unwrap().id.clone()
    };
    let range = TimeRange::new(Utc::now() - chrono::Duration::minutes(10), Utc::now()).unwrap();
    const SEARCH: &str = "POST /ISAPI/ContentMgmt/search";
    const SIGN_IN: &str = "GET /ISAPI/System/deviceInfo";

    // The device refuses camera 2's search to this account, and takes the password for the
    // sign-in after it: the search fails alone, and holds nothing back.
    svc.search_recordings(&channel(1), range).unwrap();
    let sign_ins = sent(&searches, SIGN_IN);
    let err = svc.search_recordings(&channel(2), range).unwrap_err();
    assert_eq!(err.device_problem(), DeviceProblem::AccessDenied, "{err}");
    assert_eq!(sent(&searches, SIGN_IN), sign_ins + 1);
    assert!(!held(), "held back after camera 2's search");
    svc.search_recordings(&channel(1), range).unwrap();
    plays(&svc, &channel(3), 3, &video);

    // Once the device no longer takes the password, a search sends it twice: the search and
    // the sign-in. Then nothing sends it again.
    changed.store(true, Ordering::SeqCst);
    let before = (sent(&searches, SEARCH), sent(&searches, SIGN_IN));
    let (err, attempts) = svc.search_recordings_with_attempts(&channel(2), range);
    let err = err.unwrap_err();
    assert_eq!(
        err.device_problem(),
        DeviceProblem::CredentialsRejected { tries_left: None },
        "{err}"
    );
    assert_eq!(attempts, 2, "search and sign_in");
    assert!(held(), "not held back after the sign-in was refused");
    let (err2, attempts2) = svc.search_recordings_with_attempts(&channel(1), range);
    err2.unwrap_err();
    assert_eq!(attempts2, 0, "held back locally");
    assert_eq!(
        (sent(&searches, SEARCH), sent(&searches, SIGN_IN)),
        (before.0 + 1, before.1 + 1)
    );
    vms_media::clear_rejections("127.0.0.1", rtsp_port);
}

#[test]
fn a_successful_search_lets_a_restricted_search_fail_alone_after_restart() {
    vms_media::init().unwrap();
    let isapi = IsapiServer::start(IsapiConfig {
        port: 0,
        cameras: 4,
        username: USER.into(),
        password: PASS.into(),
    })
    .unwrap();
    let changed = Arc::new(AtomicBool::new(false));
    let (web, searches) = web_port(isapi.port, changed.clone());
    let (rtsp_port, _) = video_port(9, 401);
    let svc = service();
    let site = Site::new("Toko", "Asia/Jakarta").unwrap();
    let mut nvr = Device::new(site.id.clone(), "NVR", Vendor::Hikvision, "127.0.0.1");
    nvr.http_port = web;
    nvr.rtsp_port = rtsp_port;
    let credential = DeviceCredential::new(USER, PASS);
    let probe = svc.test_device(&nvr, Some(&credential), None).unwrap();
    let channels = svc
        .add_device(Some(&site), &mut nvr, Some(&credential), &probe)
        .unwrap();
    let channel = |index: u32| {
        channels
            .iter()
            .find(|c| c.index == index)
            .unwrap()
            .id
            .clone()
    };
    // Simulate a fresh process where only search_recordings has run so far (no video proof yet),
    // by using a distinct device port not yet in the breaker.
    let (web2, searches2) = web_port(isapi.port, changed.clone());
    let (rtsp_fresh, _) = video_port(9, 401);
    let mut nvr2 = Device::new(site.id.clone(), "NVR2", Vendor::Hikvision, "127.0.0.1");
    nvr2.http_port = web2;
    nvr2.rtsp_port = rtsp_fresh;
    let mut probe2 = probe.clone();
    probe2.verified_stream = None;
    let channels2 = svc
        .add_device(None, &mut nvr2, Some(&credential), &probe2)
        .unwrap();
    let ch_fresh = |index: u32| {
        channels2
            .iter()
            .find(|c| c.index == index)
            .unwrap()
            .id
            .clone()
    };
    let range = TimeRange::new(Utc::now() - chrono::Duration::minutes(10), Utc::now()).unwrap();
    const SIGN_IN: &str = "GET /ISAPI/System/deviceInfo";

    // Camera 1's search passes and marks the password accepted on this port.
    svc.search_recordings(&ch_fresh(1), range).unwrap();
    let sign_ins = sent(&searches2, SIGN_IN);
    // Restricted camera 2 gets plain 401 -> runs sign_in -> AccessDenied, holds nothing back.
    let err = svc.search_recordings(&ch_fresh(2), range).unwrap_err();
    assert_eq!(err.device_problem(), DeviceProblem::AccessDenied);
    assert_eq!(sent(&searches2, SIGN_IN), sign_ins + 1);
    assert!(!vms_media::is_rejected("127.0.0.1", rtsp_fresh, USER, PASS));
    let _ = (channel, searches);
}
