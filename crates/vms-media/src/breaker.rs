//! Per-device lockout breaker for video sessions (live view, playback and clip export).
//!
//! Sessions that sign in to the same device with the same saved password share one entry,
//! keyed by host, RTSP port, username and a keyed hash of the password (never the password
//! itself). One session at a time holds "the check": it signs in to check the password, and
//! the others wait for its result. A waiting session never goes alongside the check: once the
//! check has been held for [`PATIENCE`] (its session hangs, or the device is very slow), one
//! waiting session takes it over and the others keep waiting. So apart from sessions that go
//! on a proof (below) and a session whose check was taken over, at most one session has the
//! password out without a result:
//!
//! - the stream description arrived: the password works. Sessions that start within [`FRESH`]
//!   of the latest stream description go straight on, as long as a session that got one still
//!   runs. Otherwise one session checks the password first again, so a password changed on the
//!   device after the sessions ended is refused once, not once per camera;
//! - the device refused the password (or asked for Basic sign-in): every waiting and later
//!   session fails at once without contacting the device, until [`clear_rejections`] runs
//!   for the device (once its password changed or a connection check passed). A session that
//!   was let in looks again after its pre-check, before rtspsrc gets the password;
//! - anything else: the next session signs in first.
//!
//! A refused password counts for the whole device, unless it was refused on a stream that
//! never worked with it while another stream did (its description arrived in a video session,
//! or in a connection check, see [`note_proven`]). Then the device either no longer takes the
//! password, or refused that stream alone: an account that may not open every camera, or a
//! path the device answers with a challenge. The refused session tells them apart with a
//! re-proof: holding the check, it signs in once more, to the stream that worked last (see
//! `proof`). Until it has the answer, sessions don't go on a proof; they wait for the check.
//!
//! - The device describes that stream, or any stream's description arrives with the password
//!   after the refusal: the stream alone is refused. The session fails alone, and later
//!   sessions on that stream fail at once without contacting the device until
//!   [`clear_rejections`] runs.
//! - The device refuses the re-proof too: the refusal counts for the device. A password
//!   changed on the device reaches it at most twice, sessions that went on a proof aside.
//! - The re-proof gets no answer (the device is unreachable, the session stops): the session
//!   fails alone, and nothing is recorded.
//!
//! Without a stream that worked there is nothing to re-prove with: a refusal counts for the
//! device, except the first one after a connection check's sign-in accepted the password (see
//! [`note_acceptance`]), which counts for that stream alone.
//!
//! A refusal on a stream that worked with the password means the password changed on the
//! device, so while the sessions wait, one on a stream that worked checks the password first:
//! sessions on other streams let it for [`GRACE`].
//!
//! Streams are told apart by path and query, leaving out the time range of a recording (see
//! [`stream_of`]): every time range of one recording is one stream.
//!
//! Connection checks and recording searches use the same entries: they report a password
//! the device refused with [`note_rejection`], accepted with [`note_acceptance`], or used to
//! describe a stream with [`note_proven`], and ask [`is_rejected`] before sending it.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};
use ring::hmac;

use crate::{AuthRefusal, Refused};

/// How long a session may hold the check before a waiting session takes it over. A session
/// holds it for its pre-check and until its stream description arrives or it fails, and for
/// a re-proof; a live session gives each up within its connect timeout (10 s by default).
const PATIENCE: Duration = Duration::from_secs(20);
/// How long after a stream description arrived new sessions with that password go straight
/// on (a proof), while a session that got one still runs. The tiles of a grid open within a
/// second or two of each other.
const FRESH: Duration = Duration::from_secs(10);
/// How long a session on a stream that never worked with the password lets one on a stream
/// that did check the password first.
const GRACE: Duration = Duration::from_millis(250);
/// How often a waiting session checks whether it should stop.
const POLL: Duration = Duration::from_millis(50);

static REGISTRY: LazyLock<Registry> = LazyLock::new(|| Registry::new(PATIENCE, FRESH, GRACE));

/// Key of the password hashes. It is random per process and never leaves its memory.
static HASH_KEY: LazyLock<hmac::Key> =
    LazyLock::new(|| hmac::Key::new(hmac::HMAC_SHA256, &rand::random::<[u8; 32]>()));

/// The process-wide breaker that live view, playback and clip export share.
pub(crate) fn registry() -> &'static Registry {
    &REGISTRY
}

/// Lets video sessions sign in to the device at `host` and `rtsp_port` again after it refused
/// a password, for every username and password, and opens the streams it refused alone again.
/// Call it once the device's password was changed in the app or a connection check of the
/// device passed.
pub fn clear_rejections(host: &str, rtsp_port: u16) {
    REGISTRY.clear(host, rtsp_port);
}

/// Records that the device at `host` and `rtsp_port` refused `username` and `password`
/// outside a video session (a connection check, a recording search). Video sessions with them
/// then fail at once without contacting the device, and [`is_rejected`] says so, until
/// [`clear_rejections`] runs for the device.
pub fn note_rejection(host: &str, rtsp_port: u16, username: &str, password: &str) {
    if let Some(key) = Key::at(host, rtsp_port, username, password) {
        REGISTRY.reject(&key);
    }
}

/// Records that the device at `host` and `rtsp_port` accepted `username` and `password`
/// outside a video session, where no stream was described: a connection check's or a
/// recording search's sign-in to the web API. Until a stream works with them, the first video
/// session the device then refuses on a stream fails alone (see the module documentation)
/// instead of holding the password back from the whole device.
pub fn note_acceptance(host: &str, rtsp_port: u16, username: &str, password: &str) {
    if let Some(key) = Key::at(host, rtsp_port, username, password) {
        REGISTRY.accept(&key);
    }
}

/// Records that the device at `host` and `rtsp_port` described the stream at `uri` (an RTSP
/// URI without credentials) to `username` and `password` outside a video session: a
/// connection check signed in to it. A video session the device then refuses on another
/// stream re-proves the password on this one before the refusal counts for the device.
pub fn note_proven(host: &str, rtsp_port: u16, username: &str, password: &str, uri: &str) {
    if let Some(key) = Key::at(host, rtsp_port, username, password) {
        REGISTRY.prove(&key, uri);
    }
}

/// Whether the device at `host` and `rtsp_port` refused `username` and `password`, in a video
/// session or as [`note_rejection`] recorded, since [`clear_rejections`] last ran for it.
/// Nothing should send them to the device then.
pub fn is_rejected(host: &str, rtsp_port: u16, username: &str, password: &str) -> bool {
    Key::at(host, rtsp_port, username, password).is_some_and(|key| REGISTRY.is_rejected(&key))
}

/// Whether `username` and `password` worked on the device at `host` and `rtsp_port` in this
/// process: a stream's description arrived with them (in a video session or a connection
/// check), or [`note_acceptance`] recorded an acceptance that no refusal used up since. A
/// refusal of a request that worked for other cameras may then be about this account's
/// rights rather than the password.
pub fn has_worked(host: &str, rtsp_port: u16, username: &str, password: &str) -> bool {
    Key::at(host, rtsp_port, username, password).is_some_and(|key| REGISTRY.has_worked(&key))
}

/// Which sessions share a breaker entry: same device, port, username and password.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct Key {
    host: String,
    port: u16,
    user: String,
    /// HMAC-SHA256 of the password under [`HASH_KEY`].
    password: [u8; 32],
}

impl Key {
    /// The key for signing in to `uri` as `user` with `password`; None when the URI names no
    /// host.
    pub(crate) fn new(uri: &str, user: &str, password: &str) -> Option<Self> {
        let (host, port) = host_port(uri)?;
        Self::at(&host, port, user, password)
    }

    /// The key for signing in to the device at `host` and `port`; None without a host or
    /// port.
    fn at(host: &str, port: u16, user: &str, password: &str) -> Option<Self> {
        let host = normalize_host(host);
        if host.is_empty() || port == 0 {
            return None;
        }
        let tag = hmac::sign(&HASH_KEY, password.as_bytes());
        Some(Self {
            host,
            port,
            user: user.to_string(),
            password: tag.as_ref().try_into().ok()?,
        })
    }
}

/// A host as keys hold it: trimmed, lower case, without IPv6 brackets.
fn normalize_host(host: &str) -> String {
    let host = host.trim();
    let host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    host.to_lowercase()
}

/// Host and port of an RTSP URI. The port defaults to 554, or 322 for `rtsps`.
pub(crate) fn host_port(uri: &str) -> Option<(String, u16)> {
    let (scheme, rest) = uri.trim().split_once("://")?;
    let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    let authority = authority.rsplit_once('@').map_or(authority, |(_, a)| a);
    let (host, port) = match authority.strip_prefix('[') {
        Some(bracketed) => {
            let (host, after) = bracketed.split_once(']')?;
            (host, after.strip_prefix(':'))
        }
        None => match authority.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        },
    };
    let host = normalize_host(host);
    if host.is_empty() {
        return None;
    }
    let port = match port {
        Some(port) => port.parse().ok().filter(|p| *p != 0)?,
        None if scheme.eq_ignore_ascii_case("rtsps") => 322,
        None => 554,
    };
    Some((host, port))
}

/// The stream an RTSP URI opens on its device: its path and query (some devices name the
/// channel in the query), without the host, credentials or fragment, and without the
/// `starttime` and `endtime` of a recording (any case) or Hikvision `/Streaming/tracks/`
/// clip `name` and `size` parameters: every time range of one recording is one stream.
pub(crate) fn stream_of(uri: &str) -> String {
    let uri = uri.trim();
    let rest = uri.split_once("://").map_or(uri, |(_, rest)| rest);
    let tail = &rest[rest.find(['/', '?', '#']).unwrap_or(rest.len())..];
    let tail = tail.split_once('#').map_or(tail, |(tail, _)| tail);
    let (path, query) = tail.split_once('?').unwrap_or((tail, ""));
    let mut stream = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    };
    let hikvision_track = stream
        .to_ascii_lowercase()
        .starts_with("/streaming/tracks/");
    let kept: Vec<&str> = query
        .split('&')
        .filter(|param| !param.is_empty() && !is_playback_param(param, hikvision_track))
        .collect();
    if !kept.is_empty() {
        stream.push('?');
        stream.push_str(&kept.join("&"));
    }
    stream
}

/// Whether a query parameter is the start/end time of a recording, or a per-clip Hikvision
/// playback parameter (`name` / `size`).
fn is_playback_param(param: &str, hikvision_track: bool) -> bool {
    let name = param.split_once('=').map_or(param, |(name, _)| name);
    name.eq_ignore_ascii_case("starttime")
        || name.eq_ignore_ascii_case("endtime")
        || (hikvision_track
            && (name.eq_ignore_ascii_case("name") || name.eq_ignore_ascii_case("size")))
}

/// What the breaker knows about one password on one device.
#[derive(Debug, Default)]
struct Entry {
    /// The ticket of the session that signs in to check the password (or re-proves it), and
    /// since when.
    checking: Option<(u64, Instant)>,
    /// The device refused the password, or asks for Basic sign-in.
    refused: Option<AuthRefusal>,
    /// When the latest stream description arrived with the password (a session's or a
    /// re-proof's). None while a refusal is being re-proved.
    proven_at: Option<Instant>,
    /// The streams (see [`stream_of`]) whose description arrived with the password, in a
    /// video session or a connection check.
    streams: HashSet<String>,
    /// The URI (without credentials) of the stream whose description arrived last: what a
    /// re-proof signs in to.
    proof: Option<String>,
    /// Sessions that got their stream description and still run.
    running: u32,
    /// A sign-in outside video accepted the password (see [`note_acceptance`]), and no
    /// refusal was put down to the account on the strength of it since.
    accepted: bool,
    /// Streams the device refused the password for while it worked on the device: the
    /// account may not open them. Sessions on them fail at once.
    denied: HashSet<String>,
}

impl Entry {
    /// A stream description arrived with the password within `fresh`.
    fn fresh(&self, now: Instant, fresh: Duration) -> bool {
        self.proven_at
            .is_some_and(|at| now.saturating_duration_since(at) < fresh)
    }

    /// What is held back from a session on `stream`: the password, or this stream.
    fn held(&self, stream: &str) -> Option<Refused> {
        match self.refused {
            Some(refusal) => Some(Refused::Device(refusal)),
            None if self.denied.contains(stream) => Some(Refused::Stream),
            None => None,
        }
    }

    /// Ticket `id` no longer checks the password, if it did.
    fn release(&mut self, id: u64) {
        if self.checking.is_some_and(|(checker, _)| checker == id) {
            self.checking = None;
        }
    }

    /// The device described the stream at `uri` with the password.
    fn proven(&mut self, uri: &str, stream: &str) {
        self.streams.insert(stream.to_string());
        self.denied.remove(stream);
        self.proof = Some(uri.to_string());
    }
}

#[derive(Default)]
struct Inner {
    entries: HashMap<Key, Entry>,
    tickets: u64,
}

pub(crate) struct Registry {
    patience: Duration,
    fresh: Duration,
    grace: Duration,
    inner: Mutex<Inner>,
    changed: Condvar,
}

/// The answer to a session that asks to sign in.
pub(crate) enum Admission<'a> {
    /// Sign in, then report the result on the ticket.
    Go(Ticket<'a>),
    /// Don't: the device refused this password (or asks for Basic sign-in), or refused it for
    /// this stream.
    Refused(Refused),
    /// Asked to stop while waiting.
    Stopped,
}

/// What the breaker makes of a refusal (see [`Ticket::rejected`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// The refusal holds for this.
    Held(Refused),
    /// Sign in once to the stream at this URI, which worked with the password, and report
    /// what that showed with [`Ticket::reproved`]. The session holds the check meanwhile.
    Reprove(String),
    /// Asked to stop while waiting for the check: nothing was recorded.
    Stopped,
}

/// What a re-proof of the password showed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Proof {
    /// The device described the stream: it still takes the password.
    Works,
    /// The device refused the password, or asks for Basic sign-in.
    Refused(AuthRefusal),
    /// No answer either way: unreachable, timed out, another failure, or asked to stop.
    Unknown,
}

impl Registry {
    /// A breaker whose waiting sessions take over a check held for `patience`, go straight on
    /// within `fresh` of a stream description while a session that got one runs, and let a
    /// session on a stream that worked check the password first for `grace`.
    pub(crate) fn new(patience: Duration, fresh: Duration, grace: Duration) -> Self {
        Self {
            patience,
            fresh,
            grace,
            inner: Mutex::new(Inner::default()),
            changed: Condvar::new(),
        }
    }

    /// Whether the session for `key`, opening `uri`, may sign in. Answers at once when the
    /// password or this stream was refused, or the password was proven within the registry's
    /// freshness by a session that still runs; otherwise one session signs in to check the
    /// password, and the others wait for its result while `stop` is false. One of them takes
    /// the check over once it has been held for the registry's patience.
    pub(crate) fn admit(&self, key: Key, uri: &str, stop: &dyn Fn() -> bool) -> Admission<'_> {
        let stream = stream_of(uri);
        let defer_until = Instant::now() + self.grace;
        let mut inner = self.inner.lock();
        inner.tickets += 1;
        let id = inner.tickets;
        loop {
            if stop() {
                return Admission::Stopped;
            }
            let now = Instant::now();
            let entry = inner.entries.entry(key.clone()).or_default();
            if let Some(held) = entry.held(&stream) {
                return Admission::Refused(held);
            }
            if entry.running > 0 && entry.fresh(now, self.fresh) {
                break;
            }
            let wait_until = match entry.checking {
                Some((_, since)) if now < since + self.patience => since + self.patience,
                Some(_) => {
                    tracing::info!(
                        "another video session has been signing in to the device for too \
                         long; taking over its check"
                    );
                    entry.checking = Some((id, now));
                    break;
                }
                // A refusal on a stream that worked tells a changed password from a stream
                // this account may not open: let a session on one check first.
                None if now < defer_until
                    && !entry.streams.is_empty()
                    && !entry.streams.contains(&stream) =>
                {
                    defer_until
                }
                None => {
                    entry.checking = Some((id, now));
                    break;
                }
            };
            let left = wait_until.saturating_duration_since(now);
            self.changed.wait_for(&mut inner, left.min(POLL));
        }
        drop(inner);
        Admission::Go(Ticket {
            registry: self,
            key,
            uri: uri.to_string(),
            stream,
            id,
            proved: false,
        })
    }

    fn update(&self, key: &Key, change: impl FnOnce(&mut Entry)) {
        let mut inner = self.inner.lock();
        change(inner.entries.entry(key.clone()).or_default());
        drop(inner);
        self.changed.notify_all();
    }

    /// The device refused the password outside a video session. A refusal already recorded
    /// stays as it is.
    fn reject(&self, key: &Key) {
        self.update(key, |entry| {
            entry.refused.get_or_insert(AuthRefusal::Rejected);
        });
    }

    /// The device accepted the password outside a video session, without describing a stream.
    fn accept(&self, key: &Key) {
        self.update(key, |entry| entry.accepted = true);
    }

    /// The device described the stream at `uri` with the password outside a video session.
    fn prove(&self, key: &Key, uri: &str) {
        self.update(key, |entry| entry.proven(uri, &stream_of(uri)));
    }

    /// Whether the device refused the password (a Basic finding doesn't count: it is about
    /// video only).
    fn is_rejected(&self, key: &Key) -> bool {
        self.inner
            .lock()
            .entries
            .get(key)
            .is_some_and(|entry| entry.refused == Some(AuthRefusal::Rejected))
    }

    /// Whether the password worked on the device: a stream's description arrived with it, or
    /// an acceptance not used up since.
    fn has_worked(&self, key: &Key) -> bool {
        self.inner
            .lock()
            .entries
            .get(key)
            .is_some_and(|entry| entry.proof.is_some() || entry.accepted)
    }

    /// Lifts every refusal at the device, of the password and of single streams.
    fn clear(&self, host: &str, port: u16) {
        let host = normalize_host(host);
        let mut inner = self.inner.lock();
        for (key, entry) in inner.entries.iter_mut() {
            if key.host == host && key.port == port {
                entry.refused = None;
                entry.denied.clear();
            }
        }
        drop(inner);
        self.changed.notify_all();
    }

    #[cfg(test)]
    fn peek<T>(&self, key: &Key, read: impl FnOnce(&Entry) -> T) -> Option<T> {
        self.inner.lock().entries.get(key).map(read)
    }
}

/// A session's leave to sign in, and where it reports the result. Dropping it unreported
/// lets the next session sign in; dropping it after the stream description ends the session's
/// part in the proof of the password.
pub(crate) struct Ticket<'a> {
    registry: &'a Registry,
    key: Key,
    /// The URI the session opens, without credentials.
    uri: String,
    /// The stream it opens (see [`stream_of`]).
    stream: String,
    id: u64,
    /// The stream description arrived: the session counts as running with the password.
    proved: bool,
}

impl Ticket<'_> {
    /// The stream description arrived: the password works, for this stream too. A refusal of
    /// the password stays.
    pub(crate) fn proven(&mut self) {
        let first = !self.proved;
        self.proved = true;
        let now = Instant::now();
        let (id, uri, stream) = (self.id, &self.uri, &self.stream);
        self.registry.update(&self.key, |entry| {
            entry.proven_at = Some(now);
            entry.proven(uri, stream);
            if first {
                entry.running += 1;
            }
            entry.release(id);
        });
    }

    /// What is held back from this session now: the device refused the password (or asks
    /// for Basic sign-in), or refused it for this stream, since the session was let in.
    pub(crate) fn held(&self) -> Option<Refused> {
        let inner = self.registry.inner.lock();
        inner.entries.get(&self.key)?.held(&self.stream)
    }

    /// The device refused the password, or asks for Basic sign-in. Says what that holds for,
    /// or that the session must re-prove the password first (see the module documentation).
    /// A Rejected refusal on a stream that never worked, while another one did, waits for the
    /// check while `stop` is false: another session's check or re-proof may decide for it. A
    /// refusal recorded first stays.
    pub(crate) fn rejected(&self, refusal: AuthRefusal, stop: &dyn Fn() -> bool) -> Verdict {
        let at = Instant::now();
        let registry = self.registry;
        let mut inner = registry.inner.lock();
        let verdict = loop {
            let now = Instant::now();
            let entry = inner.entries.entry(self.key.clone()).or_default();
            if let Some(recorded) = entry.refused {
                break Verdict::Held(Refused::Device(recorded));
            }
            if refusal == AuthRefusal::Basic || entry.streams.contains(&self.stream) {
                entry.refused = Some(refusal);
                break Verdict::Held(Refused::Device(refusal));
            }
            // Another session had this stream refused while the password worked, or the
            // password worked after this refusal: the account may not open this stream.
            if entry.denied.contains(&self.stream) || entry.proven_at.is_some_and(|p| p > at) {
                entry.denied.insert(self.stream.clone());
                break Verdict::Held(Refused::Stream);
            }
            let Some(uri) = entry.proof.clone() else {
                if std::mem::take(&mut entry.accepted) {
                    entry.denied.insert(self.stream.clone());
                    break Verdict::Held(Refused::Stream);
                }
                entry.refused = Some(refusal);
                break Verdict::Held(Refused::Device(refusal));
            };
            // The password may have changed: no session goes on a proof until it is known.
            entry.proven_at = None;
            if stop() {
                break Verdict::Stopped;
            }
            match entry.checking {
                Some((checker, _)) if checker == self.id => break Verdict::Reprove(uri),
                None => {
                    entry.checking = Some((self.id, now));
                    break Verdict::Reprove(uri);
                }
                Some((_, since)) if now >= since + registry.patience => {
                    tracing::info!(
                        "another video session has been signing in to the device for too \
                         long; taking over its check"
                    );
                    entry.checking = Some((self.id, now));
                    break Verdict::Reprove(uri);
                }
                Some((_, since)) => {
                    if stop() {
                        break Verdict::Stopped;
                    }
                    let left = (since + registry.patience).saturating_duration_since(now);
                    registry.changed.wait_for(&mut inner, left.min(POLL));
                }
            }
        };
        if !matches!(verdict, Verdict::Reprove(_))
            && let Some(entry) = inner.entries.get_mut(&self.key)
        {
            entry.release(self.id);
        }
        drop(inner);
        registry.changed.notify_all();
        verdict
    }

    /// Reports what the re-proof that [`Ticket::rejected`] asked for showed, and returns what
    /// the refusal holds for: this stream when the password still works or nothing could be
    /// learned (then nothing is recorded), the device when the re-proof was refused too. A
    /// refusal recorded first stays.
    pub(crate) fn reproved(&self, proof: Proof) -> Refused {
        let (id, stream) = (self.id, &self.stream);
        let now = Instant::now();
        let mut held = Refused::Stream;
        self.registry.update(&self.key, |entry| {
            entry.release(id);
            if let Some(recorded) = entry.refused {
                held = Refused::Device(recorded);
                return;
            }
            match proof {
                Proof::Works => {
                    entry.proven_at = Some(now);
                    entry.denied.insert(stream.clone());
                }
                Proof::Refused(refusal) => {
                    entry.refused = Some(refusal);
                    held = Refused::Device(refusal);
                }
                Proof::Unknown => {}
            }
        });
        held
    }

    /// The session failed for another reason: whoever asks next signs in first.
    pub(crate) fn failed(&self) {
        let id = self.id;
        self.registry.update(&self.key, |entry| entry.release(id));
    }
}

impl Drop for Ticket<'_> {
    fn drop(&mut self) {
        let (id, proved) = (self.id, self.proved);
        self.registry.update(&self.key, |entry| {
            entry.release(id);
            if proved {
                entry.running = entry.running.saturating_sub(1);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;

    use super::*;

    const URI: &str = "rtsp://192.168.1.64:554/Streaming/Channels/101";
    const CH1: &str = "rtsp://192.168.1.64/Streaming/Channels/101";
    const CH2: &str = "rtsp://192.168.1.64/Streaming/Channels/201";
    const CH5: &str = "rtsp://192.168.1.64/Streaming/Channels/501";
    const CH6: &str = "rtsp://192.168.1.64/Streaming/Channels/601";
    const LONG: Duration = Duration::from_secs(60);
    const REFUSED: Refused = Refused::Device(AuthRefusal::Rejected);
    const BASIC: Refused = Refused::Device(AuthRefusal::Basic);

    fn key(password: &str) -> Key {
        Key::new(URI, "admin", password).unwrap()
    }

    fn never() -> bool {
        false
    }

    /// A breaker without grace.
    fn breaker(patience: Duration, fresh: Duration) -> Registry {
        Registry::new(patience, fresh, Duration::ZERO)
    }

    fn go<'a>(reg: &'a Registry, k: Key, uri: &str) -> Ticket<'a> {
        match reg.admit(k, uri, &never) {
            Admission::Go(t) => t,
            _ => panic!("the session may sign in"),
        }
    }

    /// What the breaker answers a session on `uri` at once, if it doesn't let it go.
    fn refused_at_once(reg: &Registry, k: Key, uri: &str) -> Option<Refused> {
        match reg.admit(k, uri, &never) {
            Admission::Refused(refused) => Some(refused),
            _ => None,
        }
    }

    /// A session on `uri` whose description arrived.
    fn proven<'a>(reg: &'a Registry, k: Key, uri: &str) -> Ticket<'a> {
        let mut t = go(reg, k, uri);
        t.proven();
        t
    }

    /// The device refused `t`'s password with Digest; a re-proof, if the breaker asks for
    /// one, shows `proof`. What the refusal holds for, and the URI re-proved.
    fn refuse(t: &Ticket<'_>, proof: Proof) -> (Refused, Option<String>) {
        match t.rejected(AuthRefusal::Rejected, &never) {
            Verdict::Held(held) => (held, None),
            Verdict::Reprove(uri) => (t.reproved(proof), Some(uri)),
            Verdict::Stopped => panic!("not stopped"),
        }
    }

    fn checking(reg: &Registry, k: &Key) -> Option<u64> {
        reg.peek(k, |e| e.checking.map(|(id, _)| id)).flatten()
    }

    fn refused(reg: &Registry, k: &Key) -> Option<AuthRefusal> {
        reg.peek(k, |e| e.refused).flatten()
    }

    fn running(reg: &Registry, k: &Key) -> u32 {
        reg.peek(k, |e| e.running).unwrap_or(0)
    }

    #[test]
    fn keys_follow_device_port_user_and_password() {
        assert!(key("a") == key("a"));
        assert!(key("a") != key("b"));
        let other_user = Key::new(URI, "operator", "a").unwrap();
        assert!(key("a") != other_user);
        let other_channel = Key::new("rtsp://192.168.1.64/Streaming/Channels/201", "admin", "a");
        assert!(
            other_channel.unwrap() == key("a"),
            "554 is the default port"
        );
        let other_port = Key::new("rtsp://192.168.1.64:8554/x", "admin", "a").unwrap();
        assert!(key("a") != other_port);
        assert!(Key::new("rtsp:///x", "admin", "a").is_none());
        // A device's host and video port name the same key as its stream URIs.
        assert!(Key::at(" 192.168.1.64 ", 554, "admin", "a").unwrap() == key("a"));
        assert!(
            Key::at("[FE80::1]", 554, "admin", "a") == Key::new("rtsp://[fe80::1]/x", "admin", "a")
        );
        assert!(Key::at("", 554, "admin", "a").is_none());
        assert!(Key::at("cam", 0, "admin", "a").is_none());
        // The password itself is never kept.
        assert_ne!(key("hunter2").password.as_slice(), b"hunter2".as_slice());
    }

    #[test]
    fn host_and_port_come_from_the_uri() {
        let hp = |uri: &str| host_port(uri);
        assert_eq!(hp(URI), Some(("192.168.1.64".into(), 554)));
        assert_eq!(hp("rtsp://Cam.Local/x"), Some(("cam.local".into(), 554)));
        assert_eq!(hp("rtsps://cam/x"), Some(("cam".into(), 322)));
        assert_eq!(
            hp("rtsp://[FE80::1]:8554/x"),
            Some(("fe80::1".into(), 8554))
        );
        assert_eq!(hp("rtsp://[fe80::1]/x?a=b"), Some(("fe80::1".into(), 554)));
        assert_eq!(
            hp("rtsp://u:p@10.0.0.5:10554"),
            Some(("10.0.0.5".into(), 10554))
        );
        assert_eq!(
            hp("rtsp://10.0.0.5:554/Streaming/tracks/101?starttime=20260101T000000Z"),
            Some(("10.0.0.5".into(), 554))
        );
        assert_eq!(hp("rtsp://10.0.0.5:0/x"), None);
        assert_eq!(hp("rtsp://10.0.0.5:x/x"), None);
        assert_eq!(hp("10.0.0.5/x"), None);
    }

    #[test]
    fn streams_are_path_and_query_without_the_time_range() {
        assert_eq!(stream_of(URI), "/Streaming/Channels/101");
        assert_eq!(
            stream_of("rtsp://u:p@cam:554/cam/realmonitor?channel=2&subtype=0#x"),
            "/cam/realmonitor?channel=2&subtype=0"
        );
        assert_eq!(stream_of("rtsp://[fe80::1]:554?x=1"), "/?x=1");
        assert_eq!(stream_of("rtsp://cam"), "/");
        // Every time range of one recording is one stream: Hikvision and Dahua playback.
        for uri in [
            "rtsp://nvr/Streaming/tracks/201?starttime=20261201T080000Z&endtime=20261201T090000Z",
            "rtsp://nvr/Streaming/tracks/201?StartTime=20261201T100000Z&EndTime=20261201T110000Z",
            "rtsp://nvr/Streaming/tracks/201?starttime=20261201T120000Z",
            "rtsp://nvr/Streaming/tracks/201",
        ] {
            assert_eq!(stream_of(uri), "/Streaming/tracks/201", "{uri}");
        }
        for uri in [
            "rtsp://nvr/cam/playback?channel=2&subtype=0&starttime=2026_12_01_08_00_00&endtime=2026_12_01_09_00_00",
            "rtsp://nvr/cam/playback?starttime=2026_12_01_10_00_00&channel=2&endtime=2026_12_01_11_00_00&subtype=0",
        ] {
            assert_eq!(stream_of(uri), "/cam/playback?channel=2&subtype=0", "{uri}");
        }
        // Another channel, or the live stream, is another stream.
        assert_eq!(
            stream_of("rtsp://nvr/cam/playback?channel=3&subtype=0&starttime=2026_12_01_08_00_00"),
            "/cam/playback?channel=3&subtype=0"
        );
        assert_ne!(
            stream_of("rtsp://nvr/Streaming/tracks/201?starttime=20261201T080000Z"),
            stream_of(CH2)
        );
    }

    #[test]
    fn one_session_signs_in_while_the_others_wait() {
        let reg = breaker(Duration::from_secs(10), LONG);
        let (tx, rx) = mpsc::channel();
        std::thread::scope(|s| {
            let mut first = go(&reg, key("pw"), CH1);
            for _ in 0..4 {
                let (reg, tx) = (&reg, tx.clone());
                s.spawn(move || {
                    let admitted = matches!(reg.admit(key("pw"), CH5, &never), Admission::Go(_));
                    // On the proof: none of them checks the password.
                    tx.send(admitted && checking(reg, &key("pw")).is_none())
                        .unwrap();
                });
            }
            std::thread::sleep(Duration::from_millis(300));
            assert!(rx.try_recv().is_err(), "the others wait");
            assert_eq!(checking(&reg, &key("pw")), Some(first.id));
            first.proven();
            for _ in 0..4 {
                assert!(rx.recv_timeout(Duration::from_secs(5)).unwrap());
            }
            assert_eq!(checking(&reg, &key("pw")), None);
            assert_eq!(running(&reg, &key("pw")), 1);
        });
    }

    #[test]
    fn a_rejection_fails_the_others_without_signing_in() {
        let reg = breaker(Duration::from_secs(10), LONG);
        let (tx, rx) = mpsc::channel();
        std::thread::scope(|s| {
            let first = go(&reg, key("wrong"), CH1);
            for _ in 0..3 {
                let (reg, tx) = (&reg, tx.clone());
                s.spawn(move || tx.send(refused_at_once(reg, key("wrong"), CH5)).unwrap());
            }
            std::thread::sleep(Duration::from_millis(100));
            assert_eq!(
                refuse(&first, Proof::Works),
                (REFUSED, None),
                "nothing proved it: nothing to re-prove"
            );
            for _ in 0..3 {
                assert_eq!(
                    rx.recv_timeout(Duration::from_secs(5)).unwrap(),
                    Some(REFUSED)
                );
            }
        });
        // Later sessions too, at once.
        assert_eq!(refused_at_once(&reg, key("wrong"), CH1), Some(REFUSED));
        assert!(matches!(
            reg.admit(key("right"), CH1, &never),
            Admission::Go(_)
        ));
    }

    #[test]
    fn a_rejection_stays_until_cleared() {
        // No patience: the second session takes the check over at once.
        let reg = breaker(Duration::ZERO, LONG);
        let first = go(&reg, key("pw"), CH1);
        let mut straggler = go(&reg, key("pw"), CH1);
        assert_eq!(
            first.rejected(AuthRefusal::Basic, &never),
            Verdict::Held(BASIC)
        );
        straggler.proven();
        straggler.failed();
        assert_eq!(refuse(&straggler, Proof::Works), (BASIC, None));
        drop((first, straggler));
        assert_eq!(refused(&reg, &key("pw")), Some(AuthRefusal::Basic));
        assert_eq!(refused_at_once(&reg, key("pw"), CH1), Some(BASIC));
    }

    #[test]
    fn another_password_is_another_key() {
        let reg = breaker(Duration::from_secs(10), LONG);
        refuse(&go(&reg, key("old"), CH1), Proof::Works);
        go(&reg, key("new"), CH1).proven();
        assert_eq!(refused(&reg, &key("new")), None);
        assert_eq!(refused(&reg, &key("old")), Some(AuthRefusal::Rejected));
    }

    #[test]
    fn clearing_lifts_rejections_of_that_device_only() {
        let reg = breaker(Duration::from_secs(10), LONG);
        let elsewhere = Key::new("rtsp://192.168.1.65/x", "admin", "pw").unwrap();
        for (k, refusal) in [
            (key("pw"), AuthRefusal::Rejected),
            (key("basic"), AuthRefusal::Basic),
            (elsewhere.clone(), AuthRefusal::Rejected),
        ] {
            go(&reg, k, CH1).rejected(refusal, &never);
        }
        reg.clear(" 192.168.1.64 ", 8554);
        assert!(refused_at_once(&reg, key("pw"), CH1).is_some());
        reg.clear(" 192.168.1.64 ", 554);
        assert!(matches!(
            reg.admit(key("pw"), CH1, &never),
            Admission::Go(_)
        ));
        assert!(matches!(
            reg.admit(key("basic"), CH1, &never),
            Admission::Go(_)
        ));
        assert!(refused_at_once(&reg, elsewhere, CH1).is_some());
    }

    #[test]
    fn clear_rejections_reaches_the_shared_breaker() {
        let uri = "rtsp://Clear-Test.invalid:10554/x";
        let k = Key::new(uri, "admin", "pw").unwrap();
        let Admission::Go(t) = registry().admit(k.clone(), uri, &never) else {
            panic!()
        };
        t.rejected(AuthRefusal::Rejected, &never);
        drop(t);
        assert!(matches!(
            registry().admit(k.clone(), uri, &never),
            Admission::Refused(_)
        ));
        clear_rejections("clear-test.INVALID", 10554);
        assert!(matches!(registry().admit(k, uri, &never), Admission::Go(_)));
    }

    #[test]
    fn refusals_seen_outside_video_count_for_video_too() {
        let (host, port) = ("Note-Test.invalid", 10555);
        let uri = "rtsp://note-test.invalid:10555/Streaming/Channels/101";
        assert!(!is_rejected(host, port, "admin", "old"));
        note_rejection(host, port, "admin", "old");
        assert!(is_rejected(" note-test.INVALID ", port, "admin", "old"));
        assert!(!is_rejected(host, port, "admin", "new"), "another password");
        assert!(!is_rejected(host, port, "viewer", "old"), "another user");
        let k = Key::new(uri, "admin", "old").unwrap();
        assert_eq!(refused_at_once(registry(), k.clone(), uri), Some(REFUSED));
        clear_rejections(host, port);
        assert!(!is_rejected(host, port, "admin", "old"));
        // A Basic finding stops video only.
        let Admission::Go(t) = registry().admit(k.clone(), uri, &never) else {
            panic!()
        };
        assert_eq!(t.rejected(AuthRefusal::Basic, &never), Verdict::Held(BASIC));
        drop(t);
        assert!(!is_rejected(host, port, "admin", "old"));
        // A refusal recorded first stays.
        note_rejection(host, port, "admin", "old");
        assert_eq!(refused_at_once(registry(), k, uri), Some(BASIC));
        clear_rejections(host, port);
    }

    #[test]
    fn waiting_ends_on_stop() {
        let reg = breaker(LONG, LONG);
        let first = go(&reg, key("pw"), CH1);
        let stop = AtomicBool::new(false);
        std::thread::scope(|s| {
            let waiter = s.spawn(|| {
                matches!(
                    reg.admit(key("pw"), CH1, &|| stop.load(Ordering::SeqCst)),
                    Admission::Stopped
                )
            });
            std::thread::sleep(Duration::from_millis(100));
            stop.store(true, Ordering::SeqCst);
            assert!(waiter.join().unwrap());
        });
        assert_eq!(checking(&reg, &key("pw")), Some(first.id));
    }

    #[test]
    fn a_check_held_too_long_is_taken_over_by_one_waiting_session() {
        let patience = Duration::from_millis(300);
        let reg = breaker(patience, LONG);
        let started = Instant::now();
        let first = go(&reg, key("pw"), CH1);
        let (tx, rx) = mpsc::channel();
        std::thread::scope(|s| {
            for _ in 0..4 {
                let (reg, tx) = (&reg, tx.clone());
                s.spawn(move || {
                    let admitted = match reg.admit(key("pw"), CH1, &never) {
                        Admission::Go(ticket) => Ok(ticket),
                        Admission::Refused(refused) => Err(Some(refused)),
                        Admission::Stopped => Err(None),
                    };
                    tx.send(admitted).unwrap();
                });
            }
            std::thread::sleep(Duration::from_millis(150));
            assert!(rx.try_recv().is_err(), "the others wait");
            // Once the check was held for the patience, one session takes it over and the
            // others keep waiting: never more than one goes alongside the check.
            let Ok(Ok(next)) = rx.recv_timeout(Duration::from_secs(5)) else {
                panic!("one session takes the check over")
            };
            assert!(started.elapsed() >= patience);
            assert_eq!(checking(&reg, &key("pw")), Some(next.id));
            assert!(
                rx.recv_timeout(Duration::from_millis(150)).is_err(),
                "the others keep waiting"
            );
            // The session that hung can't end the new check.
            first.failed();
            drop(first);
            assert_eq!(checking(&reg, &key("pw")), Some(next.id));
            // The new check decides for those still waiting.
            assert_eq!(refuse(&next, Proof::Works), (REFUSED, None));
            for _ in 0..3 {
                assert!(matches!(
                    rx.recv_timeout(Duration::from_secs(5)).unwrap(),
                    Err(Some(REFUSED))
                ));
            }
        });
    }

    #[test]
    fn a_session_sees_what_was_refused_after_it_was_let_in() {
        let reg = breaker(Duration::from_secs(10), LONG);
        let first = go(&reg, key("pw"), CH1);
        assert_eq!(first.held(), None);
        // A connection check (or another session) saw the password refused meanwhile.
        reg.reject(&key("pw"));
        assert_eq!(first.held(), Some(REFUSED));
        drop(first);
        reg.clear("192.168.1.64", 554);
        // Or the stream, for this account.
        let camera1 = proven(&reg, key("pw"), CH1);
        let camera5 = go(&reg, key("pw"), CH5);
        let again = go(&reg, key("pw"), CH5);
        assert_eq!(refuse(&camera5, Proof::Works).0, Refused::Stream);
        assert_eq!(again.held(), Some(Refused::Stream));
        assert_eq!(camera1.held(), None);
    }

    #[test]
    fn other_failures_hand_over_to_the_next_session() {
        let reg = breaker(Duration::from_secs(10), LONG);
        // An unreported ticket (the session stopped) lets the next one sign in.
        drop(go(&reg, key("pw"), CH1));
        assert_eq!(checking(&reg, &key("pw")), None);
        // A network failure before the description: the next session signs in first.
        let t = go(&reg, key("pw"), CH1);
        t.failed();
        assert_eq!(checking(&reg, &key("pw")), None);
        drop(t);
        let next = go(&reg, key("pw"), CH1);
        assert_eq!(checking(&reg, &key("pw")), Some(next.id));
        // A failure of a session that isn't the one checking changes nothing.
        let reg2 = breaker(Duration::ZERO, LONG);
        let first = go(&reg2, key("pw"), CH1);
        let taken_over = go(&reg2, key("pw"), CH1);
        first.failed();
        assert_eq!(checking(&reg2, &key("pw")), Some(taken_over.id));
    }

    #[test]
    fn a_proof_lets_sessions_go_at_once_only_while_fresh_and_running() {
        let reg = breaker(Duration::from_secs(10), Duration::from_millis(300));
        let first = proven(&reg, key("pw"), CH1);
        // While it runs and the proof is fresh: straight on, without checking again.
        let tile = go(&reg, key("pw"), CH5);
        assert_eq!(checking(&reg, &key("pw")), None);
        drop(tile);
        // A proof that went stale: one session checks first, even while the first one runs.
        std::thread::sleep(Duration::from_millis(400));
        let check = go(&reg, key("pw"), CH1);
        assert_eq!(checking(&reg, &key("pw")), Some(check.id));
        drop(check);
        // Fresh again, but the sessions that got it ended (a layout switch, the password may
        // have changed on the device since): one session checks first, the others wait.
        let again = proven(&reg, key("pw"), CH1);
        drop((first, again));
        assert_eq!(running(&reg, &key("pw")), 0);
        let check = go(&reg, key("pw"), CH1);
        assert_eq!(checking(&reg, &key("pw")), Some(check.id));
        let (tx, rx) = mpsc::channel();
        std::thread::scope(|s| {
            for uri in [CH1, CH5, CH1, CH5, CH1, CH5, CH1, CH5] {
                let (reg, tx) = (&reg, tx.clone());
                s.spawn(move || tx.send(refused_at_once(reg, key("pw"), uri)).unwrap());
            }
            std::thread::sleep(Duration::from_millis(100));
            assert!(rx.try_recv().is_err(), "the others wait");
            // Refused on a stream that worked with it: the password changed, once for all.
            assert_eq!(refuse(&check, Proof::Works), (REFUSED, None));
            for _ in 0..8 {
                assert_eq!(
                    rx.recv_timeout(Duration::from_secs(5)).unwrap(),
                    Some(REFUSED)
                );
            }
        });
    }

    #[test]
    fn a_stream_that_never_worked_is_re_proved_on_the_stream_that_worked_last() {
        // Cameras 1 and 2 play on; the proof went stale long ago (a steady grid).
        let reg = breaker(Duration::from_secs(10), Duration::from_millis(100));
        let camera1 = proven(&reg, key("pw"), CH1);
        let camera2 = proven(&reg, key("pw"), CH2);
        std::thread::sleep(Duration::from_millis(200));
        // The account may open neither camera 5 nor camera 6. Each refusal is re-proved on
        // camera 2, and counts for its own stream only, however many there are.
        for uri in [CH5, CH6] {
            let camera = go(&reg, key("pw"), uri);
            assert_eq!(
                refuse(&camera, Proof::Works),
                (Refused::Stream, Some(CH2.to_string())),
                "{uri}"
            );
        }
        assert_eq!(refused(&reg, &key("pw")), None);
        assert!(!reg.is_rejected(&key("pw")));
        // Later sessions on them fail at once, without contacting the device.
        assert_eq!(refused_at_once(&reg, key("pw"), CH5), Some(Refused::Stream));
        assert_eq!(refused_at_once(&reg, key("pw"), CH6), Some(Refused::Stream));
        // Another time range of a recording the account may not play back: the same stream.
        let track = "rtsp://192.168.1.64/Streaming/tracks/101?starttime=20261201T080000Z";
        let playback = go(&reg, key("pw"), track);
        assert_eq!(refuse(&playback, Proof::Works).0, Refused::Stream);
        drop(playback);
        assert_eq!(
            refused_at_once(
                &reg,
                key("pw"),
                "rtsp://192.168.1.64/Streaming/tracks/101?starttime=20261201T120000Z"
            ),
            Some(Refused::Stream)
        );
        // Camera 1 still goes.
        assert!(matches!(
            reg.admit(key("pw"), CH1, &never),
            Admission::Go(_)
        ));
        // A passing check lifts what was held back: camera 5 is asked again, re-proved, and
        // refused alone again.
        reg.clear("192.168.1.64", 554);
        let camera5 = go(&reg, key("pw"), CH5);
        assert_eq!(refuse(&camera5, Proof::Works).0, Refused::Stream);
        drop((camera1, camera2));
    }

    #[test]
    fn a_re_proof_the_device_refuses_holds_the_password_back() {
        // The password changed on the device while camera 1 plays.
        let reg = breaker(Duration::from_secs(10), Duration::from_millis(100));
        let camera1 = proven(&reg, key("pw"), CH1);
        std::thread::sleep(Duration::from_millis(200));
        let camera5 = go(&reg, key("pw"), CH5);
        let refusal = AuthRefusal::Rejected;
        assert_eq!(
            refuse(&camera5, Proof::Refused(refusal)),
            (REFUSED, Some(CH1.to_string()))
        );
        assert!(reg.is_rejected(&key("pw")));
        assert_eq!(refused_at_once(&reg, key("pw"), CH6), Some(REFUSED));
        drop(camera1);
        // A re-proof that asks for Basic: the device's problem too.
        let camera1 = proven(&reg, key("basic"), CH1);
        std::thread::sleep(Duration::from_millis(200));
        let camera5 = go(&reg, key("basic"), CH5);
        assert_eq!(
            refuse(&camera5, Proof::Refused(AuthRefusal::Basic)).0,
            BASIC
        );
        drop(camera1);
    }

    #[test]
    fn a_re_proof_without_an_answer_records_nothing() {
        let reg = breaker(Duration::from_secs(10), Duration::from_millis(100));
        let camera1 = proven(&reg, key("pw"), CH1);
        std::thread::sleep(Duration::from_millis(200));
        let camera5 = go(&reg, key("pw"), CH5);
        assert_eq!(refuse(&camera5, Proof::Unknown).0, Refused::Stream);
        drop(camera5);
        assert_eq!(refused(&reg, &key("pw")), None);
        assert_eq!(checking(&reg, &key("pw")), None);
        // Camera 5 may try again.
        assert!(matches!(
            reg.admit(key("pw"), CH5, &never),
            Admission::Go(_)
        ));
        drop(camera1);
    }

    #[test]
    fn a_re_proof_holds_the_check_and_decides_for_every_refusal_before_it() {
        let reg = breaker(Duration::from_secs(10), LONG);
        let camera1 = proven(&reg, key("pw"), CH1);
        // Cameras 5 and 6 went on the proof; the device refused both.
        let (camera5, camera6) = (go(&reg, key("pw"), CH5), go(&reg, key("pw"), CH6));
        let Verdict::Reprove(uri) = camera5.rejected(AuthRefusal::Rejected, &never) else {
            panic!("camera 5 re-proves")
        };
        assert_eq!(uri, CH1);
        assert_eq!(checking(&reg, &key("pw")), Some(camera5.id));
        std::thread::scope(|s| {
            // Camera 6 waits for camera 5's re-proof, and so does a new session: the proof
            // no longer lets it straight on.
            let six = s.spawn(|| camera6.rejected(AuthRefusal::Rejected, &never));
            let next = s.spawn(|| matches!(reg.admit(key("pw"), CH2, &never), Admission::Go(_)));
            std::thread::sleep(Duration::from_millis(200));
            assert!(!six.is_finished() && !next.is_finished());
            // The device describes camera 1: neither refusal was about the password.
            assert_eq!(camera5.reproved(Proof::Works), Refused::Stream);
            assert_eq!(
                six.join().unwrap(),
                Verdict::Held(Refused::Stream),
                "no second re-proof"
            );
            assert!(next.join().unwrap());
        });
        assert_eq!(refused(&reg, &key("pw")), None);
        drop(camera1);
    }

    #[test]
    fn a_description_after_the_refusal_explains_it() {
        let reg = breaker(Duration::from_secs(10), LONG);
        let camera1 = proven(&reg, key("pw"), CH1);
        // Cameras 5, 6 and 2 went on the proof; the device refused cameras 5 and 6.
        let (camera5, camera6) = (go(&reg, key("pw"), CH5), go(&reg, key("pw"), CH6));
        let mut camera2 = go(&reg, key("pw"), CH2);
        let Verdict::Reprove(_) = camera5.rejected(AuthRefusal::Rejected, &never) else {
            panic!("camera 5 re-proves")
        };
        std::thread::scope(|s| {
            let six = s.spawn(|| camera6.rejected(AuthRefusal::Rejected, &never));
            std::thread::sleep(Duration::from_millis(100));
            assert!(!six.is_finished(), "camera 6 waits for the check");
            // Camera 2's description arrives after camera 6 was refused: the password works.
            camera2.proven();
            assert_eq!(six.join().unwrap(), Verdict::Held(Refused::Stream));
        });
        // Camera 5's re-proof got no answer: camera 5 is recorded nowhere.
        assert_eq!(camera5.reproved(Proof::Unknown), Refused::Stream);
        assert_eq!(refused(&reg, &key("pw")), None);
        assert_eq!(refused_at_once(&reg, key("pw"), CH6), Some(Refused::Stream));
        assert!(matches!(
            reg.admit(key("pw"), CH5, &never),
            Admission::Go(_)
        ));
        drop((camera1, camera2));
    }

    #[test]
    fn a_stopped_session_records_nothing_while_it_waits_to_re_prove() {
        let reg = breaker(LONG, LONG);
        let camera1 = proven(&reg, key("pw"), CH1);
        let (camera5, camera6) = (go(&reg, key("pw"), CH5), go(&reg, key("pw"), CH6));
        let Verdict::Reprove(_) = camera5.rejected(AuthRefusal::Rejected, &never) else {
            panic!()
        };
        let stop = AtomicBool::new(true);
        assert_eq!(
            camera6.rejected(AuthRefusal::Rejected, &|| stop.load(Ordering::SeqCst)),
            Verdict::Stopped
        );
        assert_eq!(checking(&reg, &key("pw")), Some(camera5.id));
        assert_eq!(camera5.reproved(Proof::Works), Refused::Stream);
        assert_eq!(refused_at_once(&reg, key("pw"), CH6), None);
        drop(camera1);
    }

    #[test]
    fn without_a_stream_that_worked_an_acceptance_lets_one_refusal_count_for_its_stream() {
        let reg = breaker(Duration::from_secs(10), LONG);
        // Nothing says the password works on the device.
        assert_eq!(
            refuse(&go(&reg, key("new"), CH5), Proof::Works),
            (REFUSED, None)
        );
        // A connection check's sign-in accepted it, but described no stream.
        reg.accept(&key("checked"));
        assert!(reg.has_worked(&key("checked")));
        assert_eq!(
            refuse(&go(&reg, key("checked"), CH5), Proof::Works),
            (Refused::Stream, None)
        );
        assert!(!reg.has_worked(&key("checked")), "used up");
        assert_eq!(
            refuse(&go(&reg, key("checked"), CH6), Proof::Works),
            (REFUSED, None)
        );
        // Once a stream worked, refusals are re-proved instead, however many.
        reg.clear("192.168.1.64", 554);
        reg.accept(&key("checked"));
        assert_eq!(
            refuse(&go(&reg, key("checked"), CH5), Proof::Works).0,
            Refused::Stream
        );
        drop(proven(&reg, key("checked"), CH2));
        for uri in [CH6, "rtsp://192.168.1.64/Streaming/Channels/701"] {
            assert_eq!(
                refuse(&go(&reg, key("checked"), uri), Proof::Works),
                (Refused::Stream, Some(CH2.to_string()))
            );
        }
    }

    #[test]
    fn a_stream_a_connection_check_described_is_re_proved_on() {
        let (host, port) = ("Proof-Test.invalid", 10557);
        let base = "rtsp://proof-test.invalid:10557";
        let checked = format!("{base}/Streaming/Channels/101");
        assert!(!has_worked(host, port, "admin", "pw"));
        note_proven(host, port, "admin", "pw", &checked);
        assert!(has_worked(host, port, "admin", "pw"));
        assert!(!has_worked(host, port, "admin", "other"));
        // Camera 3, which the account may not open, is the first video session.
        let camera3 = format!("{base}/Streaming/Channels/301");
        let k = Key::new(&camera3, "admin", "pw").unwrap();
        let Admission::Go(t) = registry().admit(k.clone(), &camera3, &never) else {
            panic!()
        };
        assert_eq!(
            refuse(&t, Proof::Works),
            (Refused::Stream, Some(checked.clone()))
        );
        drop(t);
        assert!(!is_rejected(host, port, "admin", "pw"));
        // A refusal on the checked stream itself: the password changed.
        let Admission::Go(t) = registry().admit(k, &checked, &never) else {
            panic!()
        };
        assert_eq!(refuse(&t, Proof::Works), (REFUSED, None));
        drop(t);
        clear_rejections(host, port);
    }

    #[test]
    fn note_acceptance_reaches_the_shared_breaker() {
        let (host, port) = ("Accept-Test.invalid", 10556);
        let uri = "rtsp://accept-test.invalid:10556/Streaming/Channels/101";
        note_acceptance(host, port, "admin", "pw");
        assert!(has_worked(host, port, "admin", "pw"));
        let k = Key::new(uri, "admin", "pw").unwrap();
        let Admission::Go(t) = registry().admit(k, uri, &never) else {
            panic!()
        };
        assert_eq!(refuse(&t, Proof::Works), (Refused::Stream, None));
        drop(t);
        assert!(!is_rejected(host, port, "admin", "pw"));
        clear_rejections(host, port);
    }

    #[test]
    fn a_refusal_on_a_stream_that_worked_counts_for_the_device() {
        let reg = breaker(Duration::from_secs(10), LONG);
        let camera1 = proven(&reg, key("pw"), CH1);
        // Camera 1 in another layout, on the proof: the password changed on the device.
        let again = go(&reg, key("pw"), CH1);
        assert_eq!(checking(&reg, &key("pw")), None, "on the proof");
        assert_eq!(refuse(&again, Proof::Works), (REFUSED, None));
        assert_eq!(refused_at_once(&reg, key("pw"), CH5), Some(REFUSED));
        // So does a later time range of a recording that played.
        let track = |hour: u32| {
            format!("rtsp://192.168.1.64/Streaming/tracks/201?starttime=20261201T{hour:02}0000Z")
        };
        drop(proven(&reg, key("track"), &track(8)));
        assert_eq!(
            refuse(&go(&reg, key("track"), &track(9)), Proof::Works),
            (REFUSED, None)
        );
        drop(camera1);
    }

    #[test]
    fn a_session_on_a_stream_that_worked_checks_first() {
        let reg = Registry::new(Duration::from_secs(10), LONG, Duration::from_millis(500));
        go(&reg, key("pw"), CH1).proven();
        std::thread::scope(|s| {
            // Camera 5 never worked with the password: it lets camera 1 check first.
            let camera5 = s.spawn(|| refused_at_once(&reg, key("pw"), CH5));
            std::thread::sleep(Duration::from_millis(100));
            assert_eq!(checking(&reg, &key("pw")), None);
            let camera1 = go(&reg, key("pw"), CH1);
            assert_eq!(checking(&reg, &key("pw")), Some(camera1.id));
            // The password changed on the device: refused once, for camera 5 too.
            assert_eq!(refuse(&camera1, Proof::Works), (REFUSED, None));
            assert_eq!(camera5.join().unwrap(), Some(REFUSED));
        });
        // Without such a session camera 5 checks itself after the grace.
        let reg = Registry::new(Duration::from_secs(10), LONG, Duration::from_millis(200));
        go(&reg, key("pw"), CH1).proven();
        let started = Instant::now();
        let camera5 = go(&reg, key("pw"), CH5);
        assert!(started.elapsed() >= Duration::from_millis(150));
        assert_eq!(checking(&reg, &key("pw")), Some(camera5.id));
        // Nobody waits for the grace before the first proof.
        let started = Instant::now();
        let first = go(&reg, key("other"), CH5);
        assert!(started.elapsed() < Duration::from_millis(100));
        assert_eq!(checking(&reg, &key("other")), Some(first.id));
    }

    #[test]
    fn stopped_rejection_does_not_ask_for_reproof() {
        let reg = breaker(Duration::from_secs(10), LONG);
        let camera1 = proven(&reg, key("pw"), CH1);
        let camera5 = go(&reg, key("pw"), CH5);
        assert_eq!(
            camera5.rejected(AuthRefusal::Rejected, &|| true),
            Verdict::Stopped
        );
        assert!(reg.peek(&key("pw"), |e| e.proven_at.is_none()).unwrap());
        assert_eq!(checking(&reg, &key("pw")), None);
        drop(camera1);
    }

    #[test]
    fn stream_of_treats_hikvision_clip_params_and_dahua_times_as_one_stream() {
        let hik_a = "rtsp://192.168.1.64:554/Streaming/tracks/201?starttime=20261201T080000Z&endtime=20261201T090000Z&name=ch02_0000000100&size=1024";
        let hik_b = "rtsp://192.168.1.64:554/Streaming/tracks/201?starttime=20261201T100000Z&endtime=20261201T110000Z&name=ch02_0000000200&size=4096";
        assert_eq!(stream_of(hik_a), "/Streaming/tracks/201");
        assert_eq!(stream_of(hik_b), "/Streaming/tracks/201");

        let dahua_a = "rtsp://192.168.1.65:554/cam/playback?channel=2&subtype=0&starttime=2026_12_01_08_00_00&endtime=2026_12_01_09_00_00";
        let dahua_b = "rtsp://192.168.1.65:554/cam/playback?channel=2&subtype=0&starttime=2026_12_01_10_00_00&endtime=2026_12_01_11_00_00";
        let dahua_c = "rtsp://192.168.1.65:554/cam/playback?channel=3&subtype=0&starttime=2026_12_01_10_00_00&endtime=2026_12_01_11_00_00";
        assert_eq!(stream_of(dahua_a), "/cam/playback?channel=2&subtype=0");
        assert_eq!(stream_of(dahua_b), "/cam/playback?channel=2&subtype=0");
        assert_eq!(stream_of(dahua_c), "/cam/playback?channel=3&subtype=0");

        assert_ne!(
            stream_of("rtsp://192.168.1.66:554/live?name=cam1"),
            stream_of("rtsp://192.168.1.66:554/live?name=cam2")
        );
    }
}
