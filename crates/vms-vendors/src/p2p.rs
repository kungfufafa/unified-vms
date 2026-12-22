//! Dahua P2P: reach a Dahua or Imou device by its serial number, username and password, the
//! way SmartPSS and DMSS do.
//!
//! The device is found through the Easy4IP P2P service, then a PTCP session (TCP carried in
//! UDP) is set up with it, directly or through the service's relay ([`handshake`]). [`Tunnel`]
//! listens on two loopback ports and carries each connection to the device's video (RTSP) and
//! web port over that session ([`ptcp`]), so the Dahua adapter and the player talk to
//! `127.0.0.1` as if the device were on this network.
//!
//! Dahua does not publish this protocol. The exchange follows the MIT-licensed
//! reverse-engineering work in `khoanguyen-3fc/dh-p2p` and is exercised against a synthetic
//! service and device only. Unlike that work, a request the service leaves unanswered is asked
//! again (one with the device password only by a new attempt), and PTCP sends again what the peer doesn't acknowledge, puts bodies that arrive out
//! of order back in order and drops repeated ones. `docs/P2P_AUDIT.md` lists what is proven
//! and what is not.
#[cfg(test)]
mod fake;
mod handshake;
mod ptcp;
#[cfg(test)]
mod tests;

use crate::*;
use handshake::{Connected, DeviceInfo, Failure, Stop, connect};
use parking_lot::{Mutex, MutexGuard};
use ptcp::Session;
use serde::Serialize;
use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{OnceLock, Weak};
use std::time::Instant;

/// Optional host-wide service identity for legacy installations. The app never
/// ships a vendor client's credentials or accepts them in the device wizard.
#[derive(Clone)]
pub(crate) struct Service {
    server: String,
    identity: DeviceCredential,
    info_key: SecretString,
}

/// Where the host's secret store keeps the two halves of the profile.
const SERVICE_REF: &str = "unified-vms/auth/easy4ip-service";
const INFO_REF: &str = "unified-vms/auth/easy4ip-info";

static SERVICE: OnceLock<Service> = OnceLock::new();

pub fn p2p_available() -> bool {
    SERVICE.get().is_some()
}

pub fn load_p2p_profile(store: &dyn vms_security::SecretStore) -> VmsResult<()> {
    let profile = Service::from_store(store)?;
    SERVICE
        .set(profile)
        .map_err(|_| VmsError::Validation("P2P is already configured.".into()))
}

/// Keeps a service identity that was issued to this host's owner. One that could never start
/// P2P is refused before anything is written.
pub fn save_p2p_profile(
    store: &dyn vms_security::SecretStore,
    identity: &DeviceCredential,
    info_key: &SecretString,
) -> VmsResult<()> {
    Service::new(identity.clone(), info_key.clone())?;
    store.put(&CredentialRef::from_raw(SERVICE_REF), identity)?;
    store
        .put(
            &CredentialRef::from_raw(INFO_REF),
            &DeviceCredential::new("info", info_key.expose()),
        )
        // Half a profile starts nothing and would only stay behind.
        .inspect_err(|_| drop(remove_p2p_profile(store)))
}

pub fn remove_p2p_profile(store: &dyn vms_security::SecretStore) -> VmsResult<()> {
    let service = store.delete(&CredentialRef::from_raw(SERVICE_REF));
    let info = store.delete(&CredentialRef::from_raw(INFO_REF));
    service.and(info)
}

#[cfg(test)]
pub(crate) fn require_live_profile() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        assert!(
            std::env::var("UVMS_ENABLE_LEGACY_P2P").as_deref() == Ok("1"),
            "Live P2P tests require an explicitly authorized host profile."
        );
        let store = vms_security::platform_store(&vms_security::default_data_dir());
        assert!(
            store.is_persistent() && load_p2p_profile(store.as_ref()).is_ok(),
            "The host P2P service profile is unavailable."
        );
    });
}

impl Service {
    fn from_store(store: &dyn vms_security::SecretStore) -> VmsResult<Self> {
        let read = |name| {
            store
                .get(&CredentialRef::from_raw(name))?
                .ok_or_else(unavailable)
        };
        Self::new(read(SERVICE_REF)?, read(INFO_REF)?.password)
    }

    fn new(identity: DeviceCredential, info_key: SecretString) -> VmsResult<Self> {
        if identity.username.is_empty()
            || !identity
                .username
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            || identity.password.is_empty()
            || info_key.expose().len() != 32
        {
            return Err(unavailable());
        }
        Ok(Self {
            server: "www.easy4ipcloud.com:8800".into(),
            identity,
            info_key,
        })
    }

    fn easy4ip() -> VmsResult<Self> {
        SERVICE.get().cloned().ok_or_else(unavailable)
    }
}

fn unavailable() -> VmsError {
    VmsError::unsupported(
        CapabilityKind::LiveView,
        "P2P is unavailable on this host. Connect on the device network or use a gateway at the site.",
    )
}

fn offline(detail: &str) -> VmsError {
    VmsError::device(DeviceProblem::Unreachable, detail)
}

fn protocol() -> VmsError {
    VmsError::Protocol("The P2P service returned an unexpected response".into())
}

/// How long the waits of one tunnel last.
#[derive(Clone, Copy, Debug)]
struct Timing {
    /// Time limit of one answer from the service.
    step: Duration,
    /// How long the device gets to answer the hole punch before the relay is used.
    punch: Duration,
    heartbeat: Duration,
    /// A session that heard nothing for this long is lost.
    silence: Duration,
    /// First wait before an unacknowledged body is sent again; doubles up to `resend_max`.
    resend: Duration,
    resend_max: Duration,
    /// How often the session looks for bodies to send again and for silence.
    tick: Duration,
    /// Wait after a failed handshake before another is tried; doubles with every failure in
    /// a row up to `backoff_max`.
    backoff: Duration,
    backoff_max: Duration,
}

impl Timing {
    const LIVE: Self = Self {
        step: Duration::from_secs(4),
        punch: Duration::from_secs(2),
        heartbeat: Duration::from_secs(5),
        silence: Duration::from_secs(25),
        resend: Duration::from_millis(400),
        resend_max: Duration::from_secs(3),
        tick: Duration::from_millis(100),
        backoff: Duration::from_secs(5),
        backoff_max: Duration::from_secs(80),
    };
}

// --- Diagnostics --------------------------------------------------------------------------

/// Where the latest attempt to reach the device is, or where it stopped.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum P2pStage {
    /// Nothing was tried yet.
    #[default]
    Idle,
    /// Reaching the P2P service. Stops here when the service can't be reached.
    Service,
    /// Asking whether the device is online. Stops here for an unknown serial number or a
    /// device that is offline.
    Device,
    /// Asking the device for a channel. Stops here when it refuses the username or password.
    SignIn,
    /// Opening a path: the hole punch and the relay. Stops here when neither gets through.
    Path,
    /// A session is up.
    Connected,
    /// A session was up and went silent. The next connection opens a new one.
    Lost,
}

/// How the session reaches the device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum P2pRoute {
    /// Straight to the device through a punched hole.
    Direct,
    /// Through the service's relay, for networks where the hole punch fails.
    Relay,
}

/// PTCP bodies of all sessions of a device, acknowledgements left out.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct P2pPackets {
    pub sent: u64,
    /// Bodies passed on in stream order.
    pub received: u64,
    pub resent: u64,
    pub duplicates: u64,
    /// Bodies that arrived ahead of a missing one.
    pub out_of_order: u64,
}

/// How a device's P2P connection is doing. Holds no serial number, address, username or key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct P2pReport {
    pub stage: P2pStage,
    /// The route of the running session.
    pub route: Option<P2pRoute>,
    /// [`DeviceProblem::code`] of what ended the latest attempt or session.
    pub last_problem: Option<&'static str>,
    /// Handshakes tried.
    pub attempts: u32,
    /// Seconds since a session last opened.
    pub seconds_since_success: Option<u64>,
    /// Sessions opened after the first.
    pub reconnects: u32,
    pub packets: P2pPackets,
}

#[derive(Default)]
struct PacketCounts {
    sent: AtomicU64,
    received: AtomicU64,
    resent: AtomicU64,
    duplicates: AtomicU64,
    out_of_order: AtomicU64,
}

#[derive(Default)]
struct Progress {
    stage: P2pStage,
    route: Option<P2pRoute>,
    problem: Option<&'static str>,
    attempts: u32,
    opened: Option<Instant>,
    sessions: u32,
}

/// What a tunnel tells about itself, shared with its sessions. Read without waiting for a
/// handshake.
#[derive(Default)]
struct Health {
    progress: Mutex<Progress>,
    packets: PacketCounts,
}

impl Health {
    fn attempt(&self) {
        let mut p = self.progress.lock();
        p.attempts += 1;
        p.stage = P2pStage::Service;
        p.route = None;
    }

    fn reached(&self, stage: P2pStage) {
        self.progress.lock().stage = stage;
    }

    fn connected(&self, route: P2pRoute) {
        let mut p = self.progress.lock();
        p.stage = P2pStage::Connected;
        p.route = Some(route);
        p.problem = None;
        p.opened = Some(Instant::now());
        p.sessions += 1;
    }

    fn failed(&self, e: &VmsError) {
        self.progress.lock().problem = Some(e.device_problem().code());
    }

    fn lost(&self) {
        let mut p = self.progress.lock();
        p.stage = P2pStage::Lost;
        p.route = None;
        p.problem = Some(DeviceProblem::Unreachable.code());
    }

    fn packets(&self) -> P2pPackets {
        let c = &self.packets;
        let n = |count: &AtomicU64| count.load(Ordering::Relaxed);
        P2pPackets {
            sent: n(&c.sent),
            received: n(&c.received),
            resent: n(&c.resent),
            duplicates: n(&c.duplicates),
            out_of_order: n(&c.out_of_order),
        }
    }

    fn report(&self) -> P2pReport {
        let p = self.progress.lock();
        P2pReport {
            stage: p.stage,
            route: p.route,
            last_problem: p.problem,
            attempts: p.attempts,
            seconds_since_success: p.opened.map(|at| at.elapsed().as_secs()),
            reconnects: p.sessions.saturating_sub(1),
            packets: self.packets(),
        }
    }
}

// --- Tunnel -------------------------------------------------------------------------------

struct State {
    session: Option<Arc<Session>>,
    credential: Option<DeviceCredential>,
    /// The device asked for the username and password last time.
    signs: bool,
    route: P2pRoute,
    info: DeviceInfo,
    /// The last failed handshake: not repeated within its delay, and a refused password
    /// isn't sent again at all until it changes.
    failed: Option<Failed>,
}

struct Failed {
    at: Instant,
    error: VmsError,
    /// Handshakes failed in a row.
    streak: u32,
}

impl Failed {
    fn holds(&self, timing: &Timing) -> bool {
        let delay = timing
            .backoff
            .saturating_mul(1 << (self.streak - 1).min(16))
            .min(timing.backoff_max);
        refused(&self.error) || self.at.elapsed() < delay
    }
}

/// The listener threads only hold weak references so cancelling a draft can free both ports.
pub(crate) struct Tunnel {
    serial: String,
    service: Service,
    timing: Timing,
    pub rtsp_port: u16,
    pub http_port: u16,
    state: Mutex<State>,
    health: Arc<Health>,
    /// Set once the tunnel is released: a handshake under way stops and none starts again.
    closed: AtomicBool,
    pub(crate) saved: AtomicBool,
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        if let Some(session) = self.state.get_mut().session.take() {
            session.close();
        }
        // Wake accept() after the last owner has gone away.
        for port in [self.rtsp_port, self.http_port] {
            let _ = TcpStream::connect_timeout(
                &SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
                Duration::from_millis(100),
            );
        }
    }
}

#[derive(Clone, Copy)]
enum Target {
    Rtsp,
    Http,
}

fn refused(e: &VmsError) -> bool {
    matches!(
        e.device_problem(),
        DeviceProblem::CredentialsRejected { .. } | DeviceProblem::Locked { .. }
    )
}

impl Tunnel {
    fn open(serial: &str, service: Service, timing: Timing) -> VmsResult<Arc<Self>> {
        let listen = || {
            TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
                .and_then(|l| l.local_addr().map(|a| (l, a.port())))
                .map_err(|e| VmsError::Network(format!("cannot open a local port: {e}")))
        };
        let (rtsp, rtsp_port) = listen()?;
        let (http, http_port) = listen()?;
        let tunnel = Arc::new(Self {
            serial: serial.to_string(),
            saved: AtomicBool::new(false),
            service,
            timing,
            rtsp_port,
            http_port,
            state: Mutex::new(State {
                session: None,
                credential: None,
                signs: false,
                route: P2pRoute::Direct,
                info: DeviceInfo::default(),
                failed: None,
            }),
            health: Arc::default(),
            closed: AtomicBool::new(false),
        });
        for (listener, target) in [(rtsp, Target::Rtsp), (http, Target::Http)] {
            let tunnel = Arc::downgrade(&tunnel);
            std::thread::Builder::new()
                .name("p2p-tunnel".into())
                .spawn(move || Self::serve(tunnel, listener, target))
                .map_err(|e| VmsError::Internal(format!("cannot start the P2P tunnel: {e}")))?;
        }
        Ok(tunnel)
    }

    fn serve(owner: Weak<Self>, listener: TcpListener, target: Target) {
        for stream in listener.incoming().flatten() {
            let Some(tunnel) = owner.upgrade() else { break };
            let _ = std::thread::Builder::new()
                .name("p2p-conn".into())
                .spawn(move || {
                    let _ = stream.set_nodelay(true);
                    let Ok((session, info)) = tunnel.session(None, None) else {
                        return;
                    };
                    // A carried connection doesn't keep a released tunnel's ports open.
                    drop(tunnel);
                    let port = match target {
                        Target::Rtsp => info.rtsp_port.unwrap_or(554),
                        Target::Http => info.http_port.unwrap_or(80),
                    };
                    session.carry(stream, port);
                });
        }
    }

    /// Stops a handshake under way and ends the session with its connections.
    fn close(&self) {
        self.closed.store(true, Ordering::Release);
        let session = self.state.lock().session.take();
        if let Some(session) = session {
            session.close();
        }
    }

    /// A connection to `port` of the device, carried over the running session.
    #[cfg(test)]
    pub(crate) fn dial(&self, port: u16) -> VmsResult<TcpStream> {
        let (session, _) = self.session(None, None)?;
        let local = |e: std::io::Error| VmsError::Network(format!("cannot open a local port: {e}"));
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(local)?;
        let ours = TcpStream::connect(listener.local_addr().map_err(local)?).map_err(local)?;
        let (theirs, _) = listener.accept().map_err(local)?;
        let _ = ours.set_nodelay(true);
        let _ = theirs.set_nodelay(true);
        std::thread::Builder::new()
            .name("p2p-conn".into())
            .spawn(move || session.carry(theirs, port))
            .map_err(|e| VmsError::Internal(format!("cannot start the P2P connection: {e}")))?;
        Ok(ours)
    }

    /// Whether the device reports a web port, or reports nothing about its ports.
    pub(crate) fn has_web_port(&self) -> bool {
        let state = self.state.lock();
        state.info == DeviceInfo::default() || state.info.http_port.is_some()
    }

    /// Makes sure a session with the device is up, signing in with `credential`. `cancel`
    /// ends the wait for a handshake.
    pub(crate) fn connect(
        &self,
        credential: &DeviceCredential,
        cancel: Option<&AtomicBool>,
    ) -> VmsResult<()> {
        self.session(Some(credential), cancel).map(drop)
    }

    /// [`Tunnel::connect`] for a connection check a person asked for: an earlier failure,
    /// a refused password included, doesn't stand in for the device's answer.
    pub(crate) fn check(
        &self,
        credential: &DeviceCredential,
        cancel: Option<&AtomicBool>,
    ) -> VmsResult<()> {
        self.lock_state(self.stop(cancel))?.failed = None;
        self.connect(credential, cancel)
    }

    fn stop<'a>(&'a self, cancel: Option<&'a AtomicBool>) -> Stop<'a> {
        Stop {
            closed: &self.closed,
            cancel,
        }
    }

    /// The state, held through a handshake: everyone else waits for its outcome, or until
    /// they are cancelled.
    fn lock_state(&self, stop: Stop) -> VmsResult<MutexGuard<'_, State>> {
        loop {
            stop.check()?;
            if let Some(state) = self.state.try_lock_for(Duration::from_millis(50)) {
                return Ok(state);
            }
        }
    }

    /// The running session, set up first when there is none. `credential` replaces the one
    /// used so far; connections arriving on the loopback ports reuse the last one.
    fn session(
        &self,
        credential: Option<&DeviceCredential>,
        cancel: Option<&AtomicBool>,
    ) -> VmsResult<(Arc<Session>, DeviceInfo)> {
        let stop = self.stop(cancel);
        let mut state = self.lock_state(stop)?;
        if let Some(given) = credential
            && state.credential.as_ref() != Some(given)
        {
            state.credential = Some(given.clone());
            state.failed = None;
            if let Some(old) = state.session.take() {
                old.close();
            }
        }
        if let Some(session) = state.session.as_ref().filter(|s| s.alive()) {
            return Ok((session.clone(), state.info.clone()));
        }
        state.session = None;
        if let Some(failed) = &state.failed
            && failed.holds(&self.timing)
        {
            return Err(failed.error.clone());
        }
        let Some(cred) = state.credential.clone() else {
            return Err(VmsError::device(
                DeviceProblem::PasswordMissing,
                "no password is known for this device yet",
            ));
        };
        let began = Instant::now();
        let connected = self
            .handshake(&mut state, &cred, stop)
            .and_then(|connected| stop.check().map(|()| connected));
        match connected {
            Ok(connected) => {
                tracing::info!(
                    route = ?connected.route,
                    took_ms = began.elapsed().as_millis() as u64,
                    "p2p session opened"
                );
                state.failed = None;
                state.info = connected.info;
                let session = Session::start(connected.link, self.timing, self.health.clone())?;
                self.health.connected(connected.route);
                state.session = Some(session.clone());
                Ok((session, state.info.clone()))
            }
            // A cancelled handshake says nothing about the device.
            Err(VmsError::Cancelled) => Err(VmsError::Cancelled),
            Err(e) => {
                let streak = state.failed.as_ref().map_or(0, |f| f.streak) + 1;
                state.failed = Some(Failed {
                    at: Instant::now(),
                    error: e.clone(),
                    streak,
                });
                self.health.failed(&e);
                Err(e)
            }
        }
    }

    /// Tries the route and sign-in that worked last, then the alternatives: the username and
    /// password once the device asks for them, the relay once the punched path fails.
    fn handshake(
        &self,
        state: &mut State,
        cred: &DeviceCredential,
        stop: Stop,
    ) -> VmsResult<Connected> {
        let mut retried = false;
        for _ in 0..4 {
            let credential = state.signs.then_some(cred);
            self.health.attempt();
            match connect(self, credential, state.route, stop) {
                Ok(connected) => {
                    state.route = connected.route;
                    return Ok(connected);
                }
                Err(Failure::AuthRequired) if !state.signs => state.signs = true,
                // The punched path didn't carry the link: the relay does from now on.
                Err(Failure::Direct(_)) if state.route == P2pRoute::Direct => {
                    state.route = P2pRoute::Relay;
                }
                // An attempt the service went silent in is made once more on the same route.
                Err(Failure::Error(e))
                    if !retried && e.device_problem() == DeviceProblem::Unreachable =>
                {
                    retried = true;
                }
                Err(Failure::Offline(e) | Failure::Direct(e) | Failure::Error(e)) => return Err(e),
                Err(Failure::AuthRequired) => break,
            }
        }
        Err(offline("The device didn't answer over P2P in time"))
    }
}

type TunnelKey = (DeviceId, String);
type TunnelMap = Mutex<HashMap<TunnelKey, Arc<Tunnel>>>;

fn tunnels() -> &'static TunnelMap {
    static TUNNELS: OnceLock<TunnelMap> = OnceLock::new();
    TUNNELS.get_or_init(Default::default)
}

fn tunnel_key(device: &Device) -> TunnelKey {
    (device.id.clone(), device.host.trim().to_ascii_uppercase())
}

pub fn discard_p2p_draft(device: &Device) {
    remove_tunnel(device, false);
}

pub fn release_p2p(device: &Device) {
    remove_tunnel(device, true);
}

fn remove_tunnel(device: &Device, include_saved: bool) {
    if !device.vendor.uses_p2p() {
        return;
    }
    let key = tunnel_key(device);
    let removed = {
        let mut all = tunnels().lock();
        if include_saved
            || all
                .get(&key)
                .is_some_and(|t| !t.saved.load(Ordering::Acquire))
        {
            all.remove(&key)
        } else {
            None
        }
    };
    if let Some(tunnel) = removed {
        tunnel.close();
    }
}

/// Distinct drafts for the same serial must never share a sign-in or cancel each other.
pub(crate) fn tunnel(device: &Device) -> VmsResult<Arc<Tunnel>> {
    let key = tunnel_key(device);
    let mut all = tunnels().lock();
    if let Some(found) = all.get(&key) {
        return Ok(found.clone());
    }
    let opened = Tunnel::open(&key.1, Service::easy4ip()?, Timing::LIVE)?;
    all.insert(key, opened.clone());
    Ok(opened)
}

pub(crate) fn local_rtsp_port(device: &Device) -> Option<u16> {
    tunnels()
        .lock()
        .get(&tunnel_key(device))
        .map(|t| t.rtsp_port)
}

/// How the P2P connection of `device` is doing; `None` when this process has none for it.
pub fn p2p_report(device: &Device) -> Option<P2pReport> {
    let health = tunnels()
        .lock()
        .get(&tunnel_key(device))
        .map(|t| t.health.clone())?;
    Some(health.report())
}
