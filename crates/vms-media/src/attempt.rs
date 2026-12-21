//! One RTSP connect of a video session or a clip export, guarded against device lockouts:
//! the per-device breaker's leave to sign in, the Basic pre-check, and the per-connection
//! guard that rtspsrc gets through [`crate::configure_rtspsrc`]. The attempt settles the
//! breaker with its result, re-proving the password when the breaker asks for it.

use std::time::Duration;

use vms_domain::{DeviceProblem, FailureKind};
use vms_security::SecretString;

use crate::breaker::{Admission, Key, Proof, Ticket, Verdict, registry};
use crate::preflight::{Preflight, preflight};
use crate::reproof::reprove;
use crate::{AuthRefusal, MediaSource, RtspGuard};

/// Why an attempt doesn't start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Denied {
    /// The device refused this password before (or asks for Basic sign-in), or refused it for
    /// this stream. Nothing was sent.
    Refused(Refused),
    /// The video port can't be reached; `detail` says how (redacted, no credentials).
    Unreachable {
        problem: DeviceProblem,
        detail: String,
    },
    /// Asked to stop while waiting.
    Stopped,
}

/// What the device refused when an attempt failed at sign-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// The saved password, or the sign-in method: nothing sends the password to the device
    /// again until it changes or a connection check passes.
    Device(AuthRefusal),
    /// This stream only. The password works on the device (a re-proof on a stream that
    /// worked, another stream's description or a connection check showed it), but the device
    /// refused it for this one: an account that may not open every camera, or a path the
    /// device answers with a challenge. Other streams go on, and this one isn't asked again
    /// until the password changes or a connection check passes. Also reported, with nothing
    /// recorded, when a re-proof got no answer or the session stopped while waiting for one.
    Stream,
}

impl Refused {
    /// Short text for logs and error details. It never holds credentials.
    pub fn detail(self) -> &'static str {
        match self {
            Self::Device(refusal) => refusal.detail(),
            Self::Stream => "the device refused this stream for the saved account",
        }
    }

    /// The device problem the refusal stands for.
    pub fn problem(self) -> DeviceProblem {
        match self {
            Self::Device(refusal) => refusal.problem(),
            Self::Stream => DeviceProblem::StreamNotFound,
        }
    }

    /// The failure to report: an authentication failure for the device, a missing stream
    /// for one stream. Both are permanent.
    pub fn failure(self) -> FailureKind {
        match self {
            Self::Device(_) => FailureKind::Authentication,
            Self::Stream => FailureKind::NotFound,
        }
    }

    /// The device's refusal, if the refusal holds for the whole device.
    pub fn device(self) -> Option<AuthRefusal> {
        match self {
            Self::Device(refusal) => Some(refusal),
            Self::Stream => None,
        }
    }
}

/// One connect to an RTSP source with a saved password. Start it with [`RtspAttempt::begin`],
/// give [`RtspAttempt::guard`] to [`crate::configure_rtspsrc`], call [`RtspAttempt::poll`]
/// while the pipeline runs and [`RtspAttempt::failed`] when it fails. Dropping it (after a
/// stop, say) reports what the guard saw since the last poll, like [`RtspAttempt::poll`]:
/// a refusal the guard saw still holds the password back.
///
/// A refusal the breaker can't put down to the password or the stream at once is re-proved
/// (see the breaker module): reporting it blocks for up to the attempt's timeout while the
/// attempt signs in once more to a stream that worked, unless `stop` turns true.
pub struct RtspAttempt<'s> {
    guard: RtspGuard,
    /// The breaker's leave; None for sources without a username and password.
    ticket: Option<Ticket<'static>>,
    /// What a re-proof signs in with: the source's username, password and transport.
    sign_in: Option<SignIn>,
    timeout: Duration,
    stop: &'s dyn Fn() -> bool,
    described: bool,
    /// What the device refused, once the attempt failed at sign-in.
    refused: Option<Refused>,
    /// Sign-ins with the password that the device refused as a wrong password (see
    /// [`RtspAttempt::wrong_passwords`]).
    wrong: u32,
}

/// The credentials and transport of the source, for a re-proof.
struct SignIn {
    user: String,
    password: SecretString,
    tcp: bool,
}

impl std::fmt::Debug for RtspAttempt<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RtspAttempt")
            .field("guard", &self.guard)
            .field("breaker", &self.ticket.is_some())
            .field("refused", &self.refused)
            .field("wrong", &self.wrong)
            .finish()
    }
}

impl<'s> RtspAttempt<'s> {
    /// Starts a connect to `source`. For an RTSP source with a username and password it
    /// waits for the device's breaker (see the breaker module) while `stop` is false, then
    /// checks without credentials, within `timeout`, that the device answers and doesn't ask
    /// for Basic sign-in, and then that the breaker still lets the password go out: a refusal
    /// recorded meanwhile ends it. Other sources start at once. Blocks: call it on a worker
    /// thread. `stop` also ends a re-proof (see [`RtspAttempt`]).
    pub fn begin(
        source: &MediaSource,
        timeout: Duration,
        stop: &'s dyn Fn() -> bool,
    ) -> Result<Self, Denied> {
        let mut attempt = Self {
            guard: RtspGuard::new(),
            ticket: None,
            sign_in: None,
            timeout,
            stop,
            described: false,
            refused: None,
            wrong: 0,
        };
        let Some(crate::RtspSource {
            uri,
            username: Some(user),
            password: Some(password),
            prefer_tcp,
            ..
        }) = source.rtsp()
        else {
            return Ok(attempt);
        };
        let Some(key) = Key::new(uri, user, password.expose()) else {
            return Ok(attempt);
        };
        attempt.sign_in = Some(SignIn {
            user: user.clone(),
            password: password.clone(),
            tcp: prefer_tcp,
        });
        attempt.ticket = match registry().admit(key, uri, stop) {
            Admission::Go(ticket) => Some(ticket),
            Admission::Refused(refused) => return Err(Denied::Refused(refused)),
            Admission::Stopped => return Err(Denied::Stopped),
        };
        match preflight(uri, timeout, stop) {
            Preflight::Proceed {
                closes_after_challenge,
            } => {
                // The pre-check may have taken a while: the device may have refused the
                // password (or this stream) to another session or a check meanwhile.
                if let Some(held) = attempt.ticket.as_ref().and_then(Ticket::held) {
                    return Err(Denied::Refused(held));
                }
                if closes_after_challenge {
                    attempt.guard.expect_reconnects();
                }
                Ok(attempt)
            }
            Preflight::Basic => Err(Denied::Refused(attempt.settle(AuthRefusal::Basic))),
            Preflight::Unreachable { problem, detail } => {
                attempt.failed(FailureKind::Transport);
                Err(Denied::Unreachable {
                    problem,
                    detail: detail.to_string(),
                })
            }
            Preflight::Stopped => Err(Denied::Stopped),
        }
    }

    /// The guard to give rtspsrc through [`crate::configure_rtspsrc`].
    pub fn guard(&self) -> &RtspGuard {
        &self.guard
    }

    /// Reports what the guard saw so far: once the stream description arrived, sessions with
    /// this password that start shortly after go straight on. Returns what the device
    /// refused, if the guard cancelled a request; the attempt has then failed (report
    /// [`Refused::failure`]), and nothing more should be asked of the device.
    pub fn poll(&mut self) -> Option<Refused> {
        if self.refused.is_some() {
            return self.refused;
        }
        if !self.described && self.guard.described() {
            self.described = true;
            if let Some(ticket) = &mut self.ticket {
                ticket.proven();
            }
        }
        let refusal = self.guard.refusal()?;
        Some(self.settle(refusal))
    }

    /// Reports that the attempt failed with `kind`. Returns what the device refused: the
    /// guard's refusal, or the password for an authentication failure (a 401) of a source
    /// with a saved password. Report it as [`Refused::failure`], whatever rtspsrc said.
    pub fn failed(&mut self, kind: FailureKind) -> Option<Refused> {
        if let Some(refused) = self.poll() {
            return Some(refused);
        }
        let ticket = self.ticket.as_ref()?;
        if kind == FailureKind::Authentication {
            return Some(self.settle(AuthRefusal::Rejected));
        }
        ticket.failed();
        None
    }

    /// How many of this attempt's sign-ins with the password the device refused as a wrong
    /// password: its own (a Digest challenge again, or a 401) when the refusal counts for the
    /// device, and the re-proof of the password when the device refused that too. A refusal
    /// put down to this stream alone, a Basic challenge (nothing is sent then) and a refusal
    /// the breaker answered before anything was sent don't count. So the sum over the
    /// sessions of a device is what they cost its lockout counter.
    pub fn wrong_passwords(&self) -> u32 {
        self.wrong
    }

    /// Reports `refusal` to the breaker, which says what it holds for, re-proving the
    /// password first when the breaker asks for that. A password refused after this stream's
    /// description arrived with it was refused for a later request of this stream only.
    fn settle(&mut self, refusal: AuthRefusal) -> Refused {
        let refused = match &self.ticket {
            Some(_) if self.described && refusal == AuthRefusal::Rejected => Refused::Stream,
            Some(ticket) => match ticket.rejected(refusal, self.stop) {
                Verdict::Held(refused) => refused,
                Verdict::Stopped => Refused::Stream,
                Verdict::Reprove(uri) => {
                    let proof = match &self.sign_in {
                        Some(s) => reprove(
                            &uri,
                            &s.user,
                            s.password.expose(),
                            s.tcp,
                            self.timeout,
                            self.stop,
                        ),
                        None => Proof::Unknown,
                    };
                    if proof == Proof::Refused(AuthRefusal::Rejected) {
                        self.wrong += 1;
                    }
                    ticket.reproved(proof)
                }
            },
            None => Refused::Device(refusal),
        };
        // A Rejected refusal is always one the device gave this attempt's own password.
        if self.ticket.is_some()
            && refusal == AuthRefusal::Rejected
            && matches!(refused, Refused::Device(_))
        {
            self.wrong += 1;
        }
        self.refused = Some(refused);
        refused
    }
}

impl Drop for RtspAttempt<'_> {
    /// Reports what the guard saw since the last poll: a session stopped right after the
    /// device refused the password still holds it back from the next session.
    fn drop(&mut self) {
        self.poll();
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::Arc;

    use parking_lot::Mutex;

    use gstreamer_rtsp::ffi::GST_RTSP_DESCRIBE;
    use vms_security::SecretString;

    use super::*;
    use crate::guard::Authorization;

    const BASIC: &str = "RTSP/1.0 401 Unauthorized\r\nCSeq: 1\r\n\
                         WWW-Authenticate: Basic realm=\"cam\"\r\n\r\n";
    const DIGEST: &str = "RTSP/1.0 401 Unauthorized\r\nCSeq: 1\r\n\
                          WWW-Authenticate: Digest realm=\"cam\", nonce=\"n\"\r\n\r\n";

    fn rtsp(uri: &str, password: Option<&str>) -> MediaSource {
        MediaSource::Rtsp {
            uri: uri.into(),
            username: Some("admin".into()),
            password: password.map(SecretString::new),
            prefer_tcp: true,
        }
    }

    fn never() -> bool {
        false
    }

    /// A device that answers every request with `answer` and keeps the connection.
    fn device(answer: &'static str) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut out) = stream else { return };
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(out.try_clone().unwrap());
                    let mut line = String::new();
                    while reader.read_line(&mut line).unwrap_or(0) > 0 {
                        if line == "\r\n" && out.write_all(answer.as_bytes()).is_err() {
                            break;
                        }
                        line.clear();
                    }
                });
            }
        });
        port
    }

    fn begin(source: &MediaSource) -> Result<RtspAttempt<'static>, Denied> {
        RtspAttempt::begin(source, Duration::from_secs(5), &never)
    }

    /// A device that, before it answers a request with a Digest challenge, has `meanwhile`
    /// happen (another session or a check getting its answer while this one checks).
    fn device_where(meanwhile: impl Fn(u16) + Send + Sync + 'static) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let meanwhile = std::sync::Arc::new(meanwhile);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut out) = stream else { return };
                let meanwhile = meanwhile.clone();
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(out.try_clone().unwrap());
                    let mut line = String::new();
                    while reader.read_line(&mut line).unwrap_or(0) > 0 {
                        if line == "\r\n" {
                            meanwhile(port);
                            if out.write_all(DIGEST.as_bytes()).is_err() {
                                break;
                            }
                        }
                        line.clear();
                    }
                });
            }
        });
        port
    }

    #[test]
    fn sources_without_a_password_skip_the_breaker() {
        for source in [
            rtsp("rtsp://127.0.0.1:9/x", None),
            MediaSource::Uri("file:///x.mp4".into()),
        ] {
            let mut a = RtspAttempt::begin(&source, Duration::from_secs(1), &never).unwrap();
            assert!(a.ticket.is_none());
            assert_eq!(a.failed(FailureKind::Authentication), None);
        }
    }

    #[test]
    fn a_basic_only_device_refuses_this_and_later_attempts() {
        let port = device(BASIC);
        let source = rtsp(&format!("rtsp://127.0.0.1:{port}/ch1"), Some("pw"));
        assert_eq!(
            begin(&source).unwrap_err(),
            Denied::Refused(Refused::Device(AuthRefusal::Basic))
        );
        // The next session doesn't even check again.
        assert_eq!(
            begin(&source).unwrap_err(),
            Denied::Refused(Refused::Device(AuthRefusal::Basic))
        );
        crate::clear_rejections("127.0.0.1", port);
        assert_eq!(
            begin(&source).unwrap_err(),
            Denied::Refused(Refused::Device(AuthRefusal::Basic))
        );
    }

    #[test]
    fn an_unreachable_port_hands_over_to_the_next_session() {
        let free = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        let source = rtsp(&format!("rtsp://127.0.0.1:{port}/ch1"), Some("pw"));
        for _ in 0..2 {
            assert_eq!(
                begin(&source).unwrap_err(),
                Denied::Unreachable {
                    problem: DeviceProblem::RtspUnavailable,
                    detail: "the video port refused the connection".into()
                }
            );
        }
    }

    #[test]
    fn authentication_failures_reject_the_password() {
        let port = device(DIGEST);
        let source = rtsp(&format!("rtsp://127.0.0.1:{port}/ch1"), Some("pw"));
        let mut a = begin(&source).unwrap();
        assert_eq!(a.poll(), None);
        let refused = Refused::Device(AuthRefusal::Rejected);
        assert_eq!(a.failed(FailureKind::Authentication), Some(refused));
        assert_eq!(refused.failure(), FailureKind::Authentication);
        assert_eq!(a.wrong_passwords(), 1, "the device refused it once");
        drop(a);
        assert_eq!(
            begin(&source).unwrap_err(),
            Denied::Refused(Refused::Device(AuthRefusal::Rejected))
        );
        crate::clear_rejections("127.0.0.1", port);
        let mut a = begin(&source).unwrap();
        // Another failure keeps the password usable.
        assert_eq!(a.failed(FailureKind::Transport), None);
        assert_eq!(a.wrong_passwords(), 0);
        drop(a);
        assert!(begin(&source).is_ok());
    }

    /// A recorder that answers each request as rtspsrc expects: OPTIONS and SETUP pass, and
    /// DESCRIBE wants Digest credentials, then describes the stream when `describes` holds for
    /// its path, and challenges them again otherwise. Logs the paths of credentialed
    /// DESCRIBEs.
    fn recorder(describes: fn(&str) -> bool) -> (u16, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let log = Arc::new(Mutex::new(Vec::new()));
        let seen = log.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                let seen = seen.clone();
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut out = stream;
                    while let Some(head) = read_head(&mut reader) {
                        let header = |name: &str| {
                            head.iter().skip(1).find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.trim()
                                    .eq_ignore_ascii_case(name)
                                    .then(|| v.trim().to_string())
                            })
                        };
                        let mut line = head[0].split_whitespace();
                        let method = line.next().unwrap_or_default().to_string();
                        let uri = line.next().unwrap_or_default();
                        let path = crate::breaker::stream_of(uri);
                        let cseq = header("cseq").unwrap_or_default();
                        let credentialed = header("authorization").is_some();
                        if method == "DESCRIBE" && credentialed {
                            seen.lock().push(path.clone());
                        }
                        let answer = match method.as_str() {
                            "DESCRIBE" if credentialed && describes(&path) => format!(
                                "RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nContent-Type: application/sdp\r\n\
                                 Content-Base: {uri}/\r\nContent-Length: {}\r\n\r\n{SDP}",
                                SDP.len()
                            ),
                            "DESCRIBE" => format!(
                                "RTSP/1.0 401 Unauthorized\r\nCSeq: {cseq}\r\n\
                                 WWW-Authenticate: Digest realm=\"cam\", nonce=\"n\"\r\n\
                                 Content-Length: 0\r\n\r\n"
                            ),
                            "SETUP" => format!(
                                "RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\n\
                                 Transport: RTP/AVP/TCP;unicast;interleaved=0-1\r\n\
                                 Session: 12345678;timeout=60\r\nContent-Length: 0\r\n\r\n"
                            ),
                            _ => format!(
                                "RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nSession: 12345678\r\n\
                                 Public: OPTIONS, DESCRIBE, SETUP, PLAY, TEARDOWN\r\n\
                                 Content-Length: 0\r\n\r\n"
                            ),
                        };
                        if out.write_all(answer.as_bytes()).is_err() {
                            return;
                        }
                    }
                });
            }
        });
        (port, log)
    }

    const SDP: &str = "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=cam\r\nc=IN IP4 0.0.0.0\r\n\
                       t=0 0\r\nm=video 0 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\n\
                       a=control:track1\r\n";

    /// The request line and headers of the next request.
    fn read_head(reader: &mut BufReader<std::net::TcpStream>) -> Option<Vec<String>> {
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
                return Some(head);
            }
            head.push(line.trim_end().to_string());
        }
    }

    fn re_proofs(log: &Mutex<Vec<String>>, path: &str) -> usize {
        log.lock().iter().filter(|p| *p == path).count()
    }

    #[test]
    fn a_refusal_after_another_camera_worked_is_re_proved_and_fails_that_camera_only() {
        crate::init().unwrap();
        // The account may open every camera but cameras 5 and 6.
        let (port, log) = recorder(|path| !path.starts_with("/ch5") && !path.starts_with("/ch6"));
        let camera = |ch: u32| rtsp(&format!("rtsp://127.0.0.1:{port}/ch{ch}"), Some("pw"));
        // Camera 1 gets its stream description: the password works.
        let mut camera1 = begin(&camera(1)).unwrap();
        camera1.guard.state().describe();
        assert_eq!(camera1.poll(), None);
        // Camera 5 goes on that proof; the device refuses it. Camera 1, signed in to once
        // more, is described: the account may not open camera 5.
        let mut camera5 = begin(&camera(5)).unwrap();
        assert_eq!(
            camera5.failed(FailureKind::Authentication),
            Some(Refused::Stream)
        );
        assert_eq!(re_proofs(&log, "/ch1"), 1, "one re-proof on camera 1");
        assert_eq!(camera5.poll(), Some(Refused::Stream), "it stays failed");
        assert_eq!(camera5.wrong_passwords(), 0, "the password is right");
        assert_eq!(Refused::Stream.failure(), FailureKind::NotFound);
        assert_eq!(Refused::Stream.problem(), DeviceProblem::StreamNotFound);
        assert_eq!(Refused::Stream.device(), None);
        // The guard cancelled the repeated request of camera 6: the same, after a re-proof.
        let mut camera6 = begin(&camera(6)).unwrap();
        assert!(
            !camera6
                .guard
                .state()
                .allow(GST_RTSP_DESCRIBE, Authorization::Other)
        );
        assert_eq!(camera6.poll(), Some(Refused::Stream));
        assert_eq!(camera6.wrong_passwords(), 0);
        assert_eq!(re_proofs(&log, "/ch1"), 2);
        // Camera 5 again fails at once.
        assert_eq!(
            begin(&camera(5)).unwrap_err(),
            Denied::Refused(Refused::Stream)
        );
        // A 403 isn't a refused password.
        let mut camera7 = begin(&camera(7)).unwrap();
        assert_eq!(camera7.failed(FailureKind::AccessDenied), None);
        drop((camera5, camera6, camera7));
        // Camera 1 opens again.
        assert!(begin(&camera(1)).is_ok());
        // A 401 on a later request of a stream whose description arrived counts for that
        // stream only too, without a re-proof.
        camera1.failed(FailureKind::Transport);
        let mut a = begin(&camera(2)).unwrap();
        a.guard.state().describe();
        assert_eq!(a.failed(FailureKind::Authentication), Some(Refused::Stream));
        drop((camera1, a));
        assert!(begin(&camera(1)).is_ok());
        assert_eq!(re_proofs(&log, "/ch1"), 2);
        assert!(!crate::is_rejected("127.0.0.1", port, "admin", "pw"));
    }

    #[test]
    fn a_refusal_the_re_proof_confirms_holds_the_password_back() {
        crate::init().unwrap();
        // The password changed on the device after camera 1 worked: it refuses everything.
        let (port, log) = recorder(|_| false);
        let camera = |ch: u32| rtsp(&format!("rtsp://127.0.0.1:{port}/ch{ch}"), Some("pw"));
        let mut camera1 = begin(&camera(1)).unwrap();
        camera1.guard.state().describe();
        assert_eq!(camera1.poll(), None);
        let mut camera5 = begin(&camera(5)).unwrap();
        let refused = Refused::Device(AuthRefusal::Rejected);
        assert_eq!(camera5.failed(FailureKind::Authentication), Some(refused));
        assert_eq!(re_proofs(&log, "/ch1"), 1, "the re-proof sent it once");
        assert_eq!(
            camera5.wrong_passwords(),
            2,
            "camera 5's sign-in and the re-proof"
        );
        drop(camera5);
        // Nothing goes out any more.
        assert_eq!(begin(&camera(6)).unwrap_err(), Denied::Refused(refused));
        assert!(crate::is_rejected("127.0.0.1", port, "admin", "pw"));
        drop(camera1);
    }

    #[test]
    fn a_stopped_attempt_does_not_re_prove() {
        crate::init().unwrap();
        let (port, log) = recorder(|path| path.starts_with("/ch1"));
        let camera = |ch: u32| rtsp(&format!("rtsp://127.0.0.1:{port}/ch{ch}"), Some("pw"));
        let mut camera1 = begin(&camera(1)).unwrap();
        camera1.guard.state().describe();
        assert_eq!(camera1.poll(), None);
        // Camera 5's tile closes right after the guard cancelled its repeated request.
        let stop = std::sync::atomic::AtomicBool::new(false);
        let stopped = || stop.load(std::sync::atomic::Ordering::SeqCst);
        let camera5 = RtspAttempt::begin(&camera(5), Duration::from_secs(5), &stopped).unwrap();
        assert!(
            !camera5
                .guard
                .state()
                .allow(GST_RTSP_DESCRIBE, Authorization::Other)
        );
        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        drop(camera5);
        assert_eq!(re_proofs(&log, "/ch1"), 0);
        // Nothing was recorded: camera 5 may try again.
        assert!(begin(&camera(5)).is_ok());
        assert!(!crate::is_rejected("127.0.0.1", port, "admin", "pw"));
        drop(camera1);
    }

    #[test]
    fn a_refusal_recorded_during_the_pre_check_keeps_the_password_back() {
        // Another session or a check had the password refused while this one checked the
        // device without it: rtspsrc never gets the password.
        let port = device_where(|port| crate::note_rejection("127.0.0.1", port, "admin", "pw"));
        let source = rtsp(&format!("rtsp://127.0.0.1:{port}/ch1"), Some("pw"));
        assert_eq!(
            begin(&source).unwrap_err(),
            Denied::Refused(Refused::Device(AuthRefusal::Rejected))
        );
    }

    #[test]
    fn a_refusal_the_guard_saw_counts_when_the_attempt_is_dropped_unpolled() {
        // The session stopped right after the guard cancelled the repeated request, before
        // it polled the attempt.
        let port = device(DIGEST);
        let source = rtsp(&format!("rtsp://127.0.0.1:{port}/ch1"), Some("pw"));
        let a = begin(&source).unwrap();
        assert!(
            !a.guard
                .state()
                .allow(GST_RTSP_DESCRIBE, Authorization::Other)
        );
        drop(a);
        assert_eq!(
            begin(&source).unwrap_err(),
            Denied::Refused(Refused::Device(AuthRefusal::Rejected))
        );
        assert!(crate::is_rejected("127.0.0.1", port, "admin", "pw"));
    }
}
