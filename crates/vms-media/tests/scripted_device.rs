#![allow(clippy::unwrap_used)]
//! Live sessions against a scripted RTSP device: cameras and recordings the account may not
//! open fail alone, however long after another camera opened and however many there are; a
//! password changed on the device reaches it at most twice, and once however often the
//! timeline of a recording that played is clicked; a device that closes the connection after
//! each challenge reads the password once; so does a device that was silent for a while; and
//! a tile stopped right after a refusal still holds the password back.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use vms_domain::{FailureKind, SessionState};
use vms_media::{AuthRefusal, LiveConfig, LiveSession, MediaSource};
use vms_security::SecretString;

const USER: &str = "operator";
const PASS: &str = "Right-Passw0rd";

/// A request as the device read it.
#[derive(Clone, Debug)]
struct Request {
    method: String,
    uri: String,
    cseq: String,
    credentialed: bool,
}

/// The device's answer, and whether it then closes the connection.
struct Answer {
    text: String,
    close: bool,
}

type Script = Arc<dyn Fn(&Request) -> Answer + Send + Sync>;

/// An RTSP device on a local port that answers each request it reads as its script says.
struct Device {
    port: u16,
    log: Arc<Mutex<Vec<Request>>>,
}

impl Device {
    fn start(script: impl Fn(&Request) -> Answer + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let log = Arc::new(Mutex::new(Vec::new()));
        let script: Script = Arc::new(script);
        let requests = log.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                let (script, requests) = (script.clone(), requests.clone());
                std::thread::spawn(move || serve(stream, &script, &requests));
            }
        });
        Self { port, log }
    }

    fn url(&self, channel: u32) -> String {
        format!("rtsp://127.0.0.1:{}/ch{channel}/main", self.port)
    }

    /// Requests with `method` on camera `channel` the device read, with credentials only.
    fn read(&self, method: &str, channel: u32, credentialed: bool) -> usize {
        let path = format!("/ch{channel}/");
        self.log
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.method == method && r.uri.contains(&path))
            .filter(|r| r.credentialed || !credentialed)
            .count()
    }

    /// Requests with `method` and credentials the device read for a URI containing `path`.
    fn sent(&self, method: &str, path: &str) -> usize {
        self.log
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.method == method && r.uri.contains(path) && r.credentialed)
            .count()
    }

    /// Requests with credentials the device read before it described a stream.
    fn credentialed_sign_ins(&self) -> usize {
        let log = self.log.lock().unwrap();
        let described = log
            .iter()
            .position(|r| r.method == "SETUP")
            .unwrap_or(log.len());
        log[..described].iter().filter(|r| r.credentialed).count()
    }
}

fn serve(stream: TcpStream, script: &Script, log: &Mutex<Vec<Request>>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut out = stream;
    while let Some(request) = read_request(&mut reader) {
        log.lock().unwrap().push(request.clone());
        let answer = script(&request);
        if out.write_all(answer.text.as_bytes()).is_err() {
            return;
        }
        if answer.close {
            // The device is done with the connection: what the client sends on it is never
            // read as a request.
            let _ = out.shutdown(Shutdown::Write);
            let _ = std::io::copy(&mut reader, &mut std::io::sink());
            return;
        }
    }
}

fn read_request(reader: &mut BufReader<TcpStream>) -> Option<Request> {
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
    let header = |name: &str| {
        head.iter().skip(1).find_map(|l| {
            let (key, value) = l.split_once(':')?;
            key.trim()
                .eq_ignore_ascii_case(name)
                .then(|| value.trim().to_string())
        })
    };
    let length: usize = header("content-length").map_or(0, |v| v.parse().unwrap_or(0));
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body).ok()?;
    let mut line = head[0].split_whitespace();
    Some(Request {
        method: line.next().unwrap_or_default().to_string(),
        uri: line.next().unwrap_or_default().to_string(),
        cseq: header("cseq").unwrap_or_default(),
        credentialed: header("authorization").is_some(),
    })
}

const SDP: &str = "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=cam\r\nc=IN IP4 0.0.0.0\r\nt=0 0\r\n\
                   m=video 0 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\na=control:track1\r\n";

fn status(req: &Request, line: &str, extra: &str) -> String {
    format!(
        "RTSP/1.0 {line}\r\nCSeq: {}\r\n{extra}Content-Length: 0\r\n\r\n",
        req.cseq
    )
}

fn challenge(req: &Request, extra: &str) -> String {
    let digest = "WWW-Authenticate: Digest realm=\"cam\", nonce=\"0123456789abcdef\"\r\n";
    status(req, "401 Unauthorized", &format!("{digest}{extra}"))
}

/// The answer to a request the device lets through.
fn accept(req: &Request) -> String {
    match req.method.as_str() {
        "DESCRIBE" => format!(
            "RTSP/1.0 200 OK\r\nCSeq: {}\r\nContent-Type: application/sdp\r\n\
             Content-Base: {}/\r\nContent-Length: {}\r\n\r\n{SDP}",
            req.cseq,
            req.uri,
            SDP.len()
        ),
        "SETUP" => status(
            req,
            "200 OK",
            "Transport: RTP/AVP/TCP;unicast;interleaved=0-1\r\nSession: 12345678;timeout=60\r\n",
        ),
        "OPTIONS" => status(
            req,
            "200 OK",
            "Public: OPTIONS, DESCRIBE, SETUP, PLAY, TEARDOWN\r\n",
        ),
        _ => status(req, "200 OK", "Session: 12345678\r\n"),
    }
}

fn live(uri: String, password: &str) -> LiveSession {
    live_with(uri, password, LiveConfig::default())
}

fn live_with(uri: String, password: &str, config: LiveConfig) -> LiveSession {
    vms_media::init().unwrap();
    LiveSession::start(
        MediaSource::Rtsp {
            uri,
            username: Some(USER.into()),
            password: Some(SecretString::new(password)),
            prefer_tcp: true,
        },
        config,
    )
}

fn offline(s: &LiveSession, secs: u64) -> SessionState {
    let until = Instant::now() + Duration::from_secs(secs);
    loop {
        let st = s.state();
        if matches!(st, SessionState::Offline { .. }) || Instant::now() > until {
            return st;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Waits until `done` holds, for up to `secs` seconds.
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

/// A device that refuses every password: the saved one is outdated.
fn refusing() -> Device {
    Device::start(|req| Answer {
        text: if req.method == "OPTIONS" {
            accept(req)
        } else {
            challenge(req, "")
        },
        close: false,
    })
}

fn assert_offline(s: &LiveSession, failure: FailureKind) {
    let st = offline(s, 20);
    assert!(
        matches!(&st, SessionState::Offline { failure: f, .. } if *f == failure),
        "{st:?}"
    );
}

/// A recorder that lets the account open every camera but cameras 5 and 6, and play back no
/// recording: their credentialed requests get `refusal`.
fn recorder(refusal: fn(&Request) -> String) -> Device {
    Device::start(move |req| {
        let restricted = ["/ch5/", "/ch6/", "/Streaming/tracks/"]
            .iter()
            .any(|path| req.uri.contains(path));
        let text = if req.method == "OPTIONS" {
            accept(req)
        } else if !req.credentialed {
            challenge(req, "")
        } else if restricted {
            refusal(req)
        } else {
            accept(req)
        };
        Answer { text, close: false }
    })
}

/// A recorder that lets the account open everything until `changed`: from then on it
/// refuses the saved password, as after someone changed it on the device.
fn changing(changed: Arc<AtomicBool>) -> Device {
    Device::start(move |req| {
        let text = if req.method == "OPTIONS" {
            accept(req)
        } else if !req.credentialed || changed.load(Ordering::SeqCst) {
            challenge(req, "")
        } else {
            accept(req)
        };
        Answer { text, close: false }
    })
}

/// A recording of camera 2 from `hour` to the next hour, as Hikvision plays it back.
fn playback(device: &Device, hour: u32) -> String {
    format!(
        "rtsp://127.0.0.1:{}/Streaming/tracks/201?starttime=20261201T{hour:02}0000Z\
         &endtime=20261201T{:02}0000Z",
        device.port,
        hour + 1
    )
}

/// A connect timeout that stands in for frames: the scripted device sends none.
fn long() -> LiveConfig {
    LiveConfig {
        connect_timeout: Duration::from_secs(120),
        ..LiveConfig::default()
    }
}

/// Camera 1 gets its stream description, then its tile closes.
fn watch_camera_1(nvr: &Device) {
    let camera1 = live(nvr.url(1), PASS);
    assert!(
        eventually(10, || nvr.read("SETUP", 1, true) > 0),
        "camera 1 got its description: {:?}",
        camera1.state()
    );
    // The session reports the description to the breaker within a poll.
    std::thread::sleep(Duration::from_millis(400));
    camera1.stop();
}

/// Camera 1 opens again and signs in to the device.
fn camera_1_opens_again(nvr: &Device) {
    let before = nvr.read("SETUP", 1, true);
    let again = live(nvr.url(1), PASS);
    assert!(
        eventually(10, || nvr.read("SETUP", 1, true) > before),
        "camera 1 reached the device again: {:?} refusal={:?}",
        again.state(),
        again.refusal()
    );
    assert_eq!(again.refusal(), None);
}

#[test]
fn a_camera_the_account_may_not_open_fails_alone() {
    let nvr = recorder(|req| challenge(req, ""));
    watch_camera_1(&nvr);
    let camera5 = live(nvr.url(5), PASS);
    let st = offline(&camera5, 20);
    assert!(
        matches!(
            st,
            SessionState::Offline {
                failure: FailureKind::NotFound,
                ..
            }
        ),
        "{st:?}"
    );
    assert_eq!(camera5.refusal(), None, "the password isn't refused");
    assert_eq!(
        nvr.read("DESCRIBE", 5, true),
        1,
        "camera 5 sent the password once"
    );
    camera_1_opens_again(&nvr);
}

#[test]
fn a_forbidden_camera_is_an_access_problem() {
    let nvr = recorder(|req| status(req, "403 Forbidden", ""));
    watch_camera_1(&nvr);
    let camera5 = live(nvr.url(5), PASS);
    let st = offline(&camera5, 20);
    assert!(
        matches!(
            st,
            SessionState::Offline {
                failure: FailureKind::AccessDenied,
                ..
            }
        ),
        "{st:?}"
    );
    assert_eq!(camera5.refusal(), None);
    assert_eq!(nvr.read("DESCRIBE", 5, true), 1);
    camera_1_opens_again(&nvr);
}

/// A device that closes the connection after every challenge (`says_so`: with
/// `Connection: close`), and after refusing `right` credentials when they aren't. Without
/// `says_so` it answers OPTIONS without a challenge, like many cameras.
fn closing_device(says_so: bool, right: bool) -> Device {
    Device::start(move |req| {
        if req.credentialed && right {
            return Answer {
                text: accept(req),
                close: false,
            };
        }
        if req.method == "OPTIONS" && !says_so {
            return Answer {
                text: accept(req),
                close: false,
            };
        }
        let extra = if says_so { "Connection: close\r\n" } else { "" };
        Answer {
            text: challenge(req, extra),
            close: true,
        }
    })
}

#[test]
fn a_device_that_closes_after_a_challenge_reads_the_right_password_once() {
    for says_so in [true, false] {
        let device = closing_device(says_so, true);
        let s = live(device.url(1), PASS);
        assert!(
            eventually(15, || device.read("SETUP", 1, true) > 0),
            "says so: {says_so}: {:?} refusal={:?}",
            s.state(),
            s.refusal()
        );
        assert_eq!(s.refusal(), None, "says so: {says_so}");
        assert_eq!(device.read("DESCRIBE", 1, true), 1, "says so: {says_so}");
    }
}

#[test]
fn a_device_that_closes_after_a_challenge_reads_a_wrong_password_once() {
    for says_so in [true, false] {
        let device = closing_device(says_so, false);
        let s = live(device.url(1), "Wrong-Passw0rd");
        let st = offline(&s, 20);
        assert!(
            matches!(
                st,
                SessionState::Offline {
                    failure: FailureKind::Authentication,
                    ..
                }
            ),
            "says so: {says_so}: {st:?}"
        );
        assert_eq!(
            s.refusal(),
            Some(AuthRefusal::Rejected),
            "says so: {says_so}"
        );
        assert_eq!(s.stats().wrong_passwords, 1, "says so: {says_so}");
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(device.credentialed_sign_ins(), 1, "says so: {says_so}");
    }
}

#[test]
fn cameras_the_account_may_not_open_fail_alone_long_after_another_one_opened() {
    let nvr = recorder(|req| challenge(req, ""));
    // Camera 1 plays on.
    let camera1 = live_with(nvr.url(1), PASS, long());
    assert!(
        eventually(10, || nvr.read("SETUP", 1, true) > 0),
        "camera 1 got its description: {:?}",
        camera1.state()
    );
    // Cameras 5 and 6 open one after the other, once camera 1's description no longer counts
    // as fresh (10 s): a grid that just keeps playing. Each refusal is re-proved on camera 1,
    // and each camera fails alone, however many there are.
    std::thread::sleep(Duration::from_secs(11));
    for ch in [5, 6] {
        let camera = live(nvr.url(ch), PASS);
        assert_offline(&camera, FailureKind::NotFound);
        assert_eq!(
            camera.refusal(),
            None,
            "camera {ch}: the password isn't refused"
        );
        assert_eq!(camera.stats().wrong_passwords, 0, "camera {ch}");
        assert!(
            !vms_media::is_rejected("127.0.0.1", nvr.port, USER, PASS),
            "camera {ch}"
        );
        // Again: it fails at once, without contacting the device.
        assert_offline(&live(nvr.url(ch), PASS), FailureKind::NotFound);
        assert_eq!(
            nvr.read("DESCRIBE", ch, true),
            1,
            "camera {ch} sent it once"
        );
    }
    // The account may not play recordings back: every time range of one recording is one
    // stream, so the next click on the timeline fails at once.
    for hour in [8, 9, 10] {
        assert_offline(&live(playback(&nvr, hour), PASS), FailureKind::NotFound);
    }
    assert_eq!(
        nvr.sent("DESCRIBE", "/Streaming/tracks/"),
        1,
        "one range sent it"
    );
    assert_eq!(
        nvr.read("DESCRIBE", 1, true),
        1 + 3,
        "camera 1, and one re-proof per refused stream"
    );
    eprintln!(
        "[probe 5] restricted cameras (401/403): cam5_describe={} cam6_describe={} track_describe={}",
        nvr.read("DESCRIBE", 5, true),
        nvr.read("DESCRIBE", 6, true),
        nvr.sent("DESCRIBE", "/Streaming/tracks/")
    );
    // Another camera opens.
    let camera2 = live(nvr.url(2), PASS);
    assert!(
        eventually(10, || nvr.read("SETUP", 2, true) > 0),
        "camera 2 reached the device: {:?} refusal={:?}",
        camera2.state(),
        camera2.refusal()
    );
    drop(camera1);
}

#[test]
fn a_password_changed_while_a_camera_plays_reaches_the_device_at_most_twice() {
    let changed = Arc::new(AtomicBool::new(false));
    let nvr = changing(changed.clone());
    let camera1 = live_with(nvr.url(1), PASS, long());
    assert!(
        eventually(10, || nvr.read("SETUP", 1, true) > 0),
        "camera 1 got its description: {:?}",
        camera1.state()
    );
    // The session reports the description to the breaker within a poll.
    std::thread::sleep(Duration::from_millis(400));
    changed.store(true, Ordering::SeqCst);
    let before = nvr.sent("DESCRIBE", "/");
    // Cameras that never played go on camera 1's proof. The first refusal is re-proved on
    // camera 1, which the device refuses too: the password counts as refused for the device.
    // The sessions say what they cost the device's lockout counter.
    let mut wrong = 0;
    for ch in [5, 6, 7] {
        let camera = live(nvr.url(ch), PASS);
        assert_offline(&camera, FailureKind::Authentication);
        assert_eq!(camera.refusal(), Some(AuthRefusal::Rejected), "camera {ch}");
        wrong += camera.stats().wrong_passwords;
    }
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        nvr.sent("DESCRIBE", "/") - before,
        2,
        "camera 5 and the re-proof on camera 1"
    );
    assert_eq!(wrong, 2, "the sessions count both");
    eprintln!(
        "[probe 4] password changed while playing: describe={} wrong_passwords={wrong}",
        nvr.sent("DESCRIBE", "/") - before
    );
    drop(camera1);
}

#[test]
fn a_password_changed_while_a_recording_plays_reaches_the_device_once_per_timeline() {
    let changed = Arc::new(AtomicBool::new(false));
    let nvr = changing(changed.clone());
    let camera1 = live_with(nvr.url(1), PASS, long());
    assert!(eventually(10, || nvr.read("SETUP", 1, true) > 0));
    // One time range of camera 2's recording plays; the password changes on the device right
    // after, and the user clicks on the timeline five times.
    let first = live_with(playback(&nvr, 8), PASS, long());
    assert!(
        eventually(10, || nvr.sent("SETUP", "/Streaming/tracks/") > 0),
        "the recording got its description: {:?}",
        first.state()
    );
    std::thread::sleep(Duration::from_millis(400));
    changed.store(true, Ordering::SeqCst);
    drop(first);
    let before = nvr.sent("DESCRIBE", "/");
    let mut wrong = 0;
    for hour in 9..14 {
        let seek = live(playback(&nvr, hour), PASS);
        assert_offline(&seek, FailureKind::Authentication);
        assert_eq!(seek.refusal(), Some(AuthRefusal::Rejected), "{hour}:00");
        wrong += seek.stats().wrong_passwords;
    }
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        nvr.sent("DESCRIBE", "/") - before,
        1,
        "the first click, on a recording that played"
    );
    assert_eq!(wrong, 1, "the sessions count it once");
    drop(camera1);
}

/// A link to a device that holds every connection without a word until it comes back up: a
/// site's VPN still connecting, a router rebooting.
struct Link {
    port: u16,
    up: Arc<AtomicBool>,
}

impl Link {
    fn start(device: u16) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let up = Arc::new(AtomicBool::new(false));
        let flag = up.clone();
        std::thread::spawn(move || {
            for client in listener.incoming() {
                let Ok(client) = client else { return };
                let flag = flag.clone();
                std::thread::spawn(move || {
                    while !flag.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    let Ok(server) = TcpStream::connect(("127.0.0.1", device)) else {
                        return;
                    };
                    let (mut from_client, mut to_server) =
                        (client.try_clone().unwrap(), server.try_clone().unwrap());
                    std::thread::spawn(move || {
                        let _ = std::io::copy(&mut from_client, &mut to_server);
                        let _ = to_server.shutdown(Shutdown::Write);
                    });
                    let (mut from_server, mut to_client) = (server, client);
                    let _ = std::io::copy(&mut from_server, &mut to_client);
                    let _ = to_client.shutdown(Shutdown::Write);
                });
            }
        });
        Self { port, up }
    }

    fn restore(&self) {
        self.up.store(true, Ordering::SeqCst);
    }
}

#[test]
fn a_device_silent_for_longer_than_the_breakers_patience_reads_a_wrong_password_once() {
    // Nine tiles with an outdated password open while the device is silent, and it stays
    // silent for 25 s: longer than a pre-check waits (10 s) and than a session may hold the
    // breaker's check (20 s). One tile at a time still checks the password, so it reaches the
    // device once.
    let device = refusing();
    let link = Link::start(device.port);
    let tiles: Vec<_> = (1..=9)
        .map(|ch| {
            let uri = format!("rtsp://127.0.0.1:{}/ch{ch}/main", link.port);
            live(uri, "Old-Passw0rd")
        })
        .collect();
    std::thread::sleep(Duration::from_secs(25));
    link.restore();
    let mut wrong = 0;
    for tile in &tiles {
        let st = offline(tile, 60);
        assert!(
            matches!(
                st,
                SessionState::Offline {
                    failure: FailureKind::Authentication,
                    ..
                }
            ),
            "{st:?}"
        );
        assert_eq!(tile.refusal(), Some(AuthRefusal::Rejected));
        wrong += tile.stats().wrong_passwords;
    }
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(device.credentialed_sign_ins(), 1, "credentialed requests");
    assert_eq!(wrong, 1, "the sessions count it once");
    eprintln!(
        "[probe 7] 25s silent device (9 tiles wrong password): credentialed={}",
        device.credentialed_sign_ins()
    );
}

#[test]
fn a_basic_only_device_never_receives_the_password() {
    let basic = Device::start(|req| Answer {
        text: if req.method == "OPTIONS" {
            accept(req)
        } else {
            status(
                req,
                "401 Unauthorized",
                "WWW-Authenticate: Basic realm=\"cam\"\r\n",
            )
        },
        close: false,
    });
    let t1 = live(basic.url(1), PASS);
    assert_offline(&t1, FailureKind::Authentication);
    assert_eq!(t1.refusal(), Some(AuthRefusal::Basic));
    assert_eq!(t1.stats().wrong_passwords, 0);
    assert_eq!(basic.credentialed_sign_ins(), 0);
    let reqs_after_first = basic.log.lock().unwrap().len();
    let t2 = live(basic.url(2), PASS);
    assert_offline(&t2, FailureKind::Authentication);
    assert_eq!(t2.refusal(), Some(AuthRefusal::Basic));
    assert_eq!(basic.credentialed_sign_ins(), 0);
    assert_eq!(basic.log.lock().unwrap().len(), reqs_after_first);
    eprintln!("[probe 3] basic-only device: credentialed=0");
}

#[test]
fn playback_seeks_treat_hikvision_clip_params_and_dahua_times_as_one_stream() {
    let hik_uri = |device: &Device, hour: u32| {
        format!(
            "rtsp://127.0.0.1:{}/Streaming/tracks/201?starttime=20261201T{hour:02}0000Z\
             &endtime=20261201T{:02}0000Z&name=ch02_00000{hour:02}00000&size={}",
            device.port,
            hour + 1,
            1024 * hour
        )
    };
    let changed_hik = Arc::new(AtomicBool::new(false));
    let hik = changing(changed_hik.clone());
    let cam_hik = live_with(hik.url(1), PASS, long());
    assert!(eventually(10, || hik.read("SETUP", 1, true) > 0));
    let first_hik = live_with(hik_uri(&hik, 8), PASS, long());
    assert!(eventually(10, || {
        hik.sent("SETUP", "/Streaming/tracks/") > 0
    }));
    std::thread::sleep(Duration::from_millis(400));
    changed_hik.store(true, Ordering::SeqCst);
    drop(first_hik);
    let before_hik = hik.sent("DESCRIBE", "/");
    let mut wrong_hik = 0;
    for hour in 9..14 {
        let seek = live(hik_uri(&hik, hour), PASS);
        assert_offline(&seek, FailureKind::Authentication);
        assert_eq!(seek.refusal(), Some(AuthRefusal::Rejected));
        wrong_hik += seek.stats().wrong_passwords;
    }
    assert_eq!(hik.sent("DESCRIBE", "/") - before_hik, 1);
    assert_eq!(wrong_hik, 1);
    drop(cam_hik);

    let dahua_uri = |device: &Device, hour: u32| {
        format!(
            "rtsp://127.0.0.1:{}/cam/playback?channel=2&subtype=0\
             &starttime=2026_12_01_{hour:02}_00_00&endtime=2026_12_01_{:02}_00_00",
            device.port,
            hour + 1
        )
    };
    let changed_dahua = Arc::new(AtomicBool::new(false));
    let dahua = changing(changed_dahua.clone());
    let cam_dahua = live_with(dahua.url(1), PASS, long());
    assert!(eventually(10, || dahua.read("SETUP", 1, true) > 0));
    std::thread::sleep(Duration::from_millis(400));
    let first_dahua = live_with(dahua_uri(&dahua, 8), PASS, long());
    assert!(eventually(10, || dahua.sent("PLAY", "/cam/playback") > 0));
    std::thread::sleep(Duration::from_millis(400));
    changed_dahua.store(true, Ordering::SeqCst);
    drop(first_dahua);
    let before_dahua = dahua.sent("DESCRIBE", "/");
    let mut wrong_dahua = 0;
    for hour in 9..14 {
        let seek = live(dahua_uri(&dahua, hour), PASS);
        assert_offline(&seek, FailureKind::Authentication);
        assert_eq!(seek.refusal(), Some(AuthRefusal::Rejected));
        wrong_dahua += seek.stats().wrong_passwords;
    }
    assert_eq!(dahua.sent("DESCRIBE", "/") - before_dahua, 1);
    assert_eq!(wrong_dahua, 1);
    drop(cam_dahua);
    eprintln!(
        "[probe 6] timeline seeks (Hikvision name/size + Dahua): wrong_after_change={wrong_hik} / {wrong_dahua}"
    );
}

#[test]
fn stopping_nine_tiles_on_a_silent_device_returns_immediately() {
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = silent.local_addr().unwrap().port();
    let tiles: Vec<_> = (1..=9)
        .map(|ch| live(format!("rtsp://127.0.0.1:{port}/ch{ch}/main"), PASS))
        .collect();
    std::thread::sleep(Duration::from_millis(300));
    let started = Instant::now();
    for tile in tiles {
        tile.stop_in_background();
    }
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_millis(50), "took {elapsed:?}");
    eprintln!(
        "[probe 7b] stop_in_background of 9 silent tiles: {}us",
        elapsed.as_micros()
    );
    drop(silent);
}

#[test]
fn a_tile_stopped_right_after_the_refusal_still_holds_the_password_back() {
    // The tile closes before its session looked at the refusal, which it does about every
    // 100 ms.
    for after in [20, 40, 60] {
        let device = refusing();
        let tile = live(device.url(1), "Old-Passw0rd");
        let until = Instant::now() + Duration::from_secs(10);
        while device.read("DESCRIBE", 1, true) == 0 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(device.read("DESCRIBE", 1, true), 1, "{:?}", tile.state());
        std::thread::sleep(Duration::from_millis(after));
        tile.stop();
        assert!(
            vms_media::is_rejected("127.0.0.1", device.port, USER, "Old-Passw0rd"),
            "stopped {after} ms after the device read the password"
        );
        // The next tile of the device fails at once, without contacting it.
        assert_offline(
            &live(device.url(2), "Old-Passw0rd"),
            FailureKind::Authentication,
        );
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(
            device.credentialed_sign_ins(),
            1,
            "stopped {after} ms after"
        );
    }
}
