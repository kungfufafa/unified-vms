use crate::code::{Code, OwnerToken, Token};
use crate::proxy::splice;
use crate::throttle::PairThrottle;
use crate::tls::{HubIdentity, Wire};
use crate::wire::{self, Hello, Refusal, Request};
use parking_lot::{Condvar, Mutex};
use rustls::ServerConfig;
use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use vms_domain::SiteId;

/// How long an idle accept loop sleeps between looks for a new peer or a dropped owner.
const ACCEPT_POLL: Duration = Duration::from_millis(20);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkState {
    /// A code was issued and no agent has paired yet.
    Pending,
    Online,
    /// The paired agent went away. A fresh pairing brings the site back.
    Offline,
}

/// A reverse TCP proxy keyed by site. Agents dial `agent_addr` and pair with a code.
/// The center dials `center_addr` with the owner token, and names a site to get a raw
/// byte stream to its agent, a pairing code for it, or its link state. Bound with an
/// identity, both listeners speak only TLS. Dropping it stops both listeners and closes
/// every agent session and parked connection it holds.
pub struct Hub {
    agent_addr: SocketAddr,
    center_addr: SocketAddr,
    shared: Arc<Shared>,
    accepting: Vec<JoinHandle<()>>,
}

struct Shared {
    owner: OwnerToken,
    /// `None` for a plaintext hub.
    tls: Option<Arc<ServerConfig>>,
    registry: Mutex<Registry>,
    pooled: Condvar,
    closed: AtomicBool,
}

#[derive(Default)]
struct Registry {
    pairings: HashMap<Code, Pairing>,
    links: HashMap<SiteId, Link>,
    throttle: PairThrottle,
}

struct Pairing {
    site: SiteId,
    /// `None` for a TTL too long for the clock to count: the code never expires.
    expires_at: Option<Instant>,
}

enum Link {
    Pending,
    Online {
        token: Token,
        /// The session's TCP stream, held to shut it down. Its own thread reads it.
        session: TcpStream,
        idle: Vec<Wire>,
    },
    Offline,
}

impl Pairing {
    fn redeem(self, now: Instant) -> Result<SiteId, Refusal> {
        if self.expires_at.is_none_or(|expires_at| now < expires_at) {
            Ok(self.site)
        } else {
            Err(Refusal::Expired)
        }
    }
}

impl Link {
    fn state(&self) -> LinkState {
        match self {
            Self::Pending => LinkState::Pending,
            Self::Online { .. } => LinkState::Online,
            Self::Offline => LinkState::Offline,
        }
    }
}

impl Hub {
    /// A plaintext hub. Every request on `center_addr` must present `owner`.
    pub fn bind(
        agent_addr: impl ToSocketAddrs,
        center_addr: impl ToSocketAddrs,
        owner: OwnerToken,
    ) -> io::Result<Self> {
        Self::listen(agent_addr, center_addr, owner, None)
    }

    /// A hub whose listeners both speak only TLS and present `identity`. Agents and the
    /// center pin its fingerprint. Every request on `center_addr` must present `owner`.
    pub fn bind_tls(
        agent_addr: impl ToSocketAddrs,
        center_addr: impl ToSocketAddrs,
        owner: OwnerToken,
        identity: &HubIdentity,
    ) -> io::Result<Self> {
        let tls = Arc::clone(identity.config());
        Self::listen(agent_addr, center_addr, owner, Some(tls))
    }

    fn listen(
        agent_addr: impl ToSocketAddrs,
        center_addr: impl ToSocketAddrs,
        owner: OwnerToken,
        tls: Option<Arc<ServerConfig>>,
    ) -> io::Result<Self> {
        let agents = TcpListener::bind(agent_addr)?;
        let centers = TcpListener::bind(center_addr)?;
        let agent_addr = agents.local_addr()?;
        let center_addr = centers.local_addr()?;
        agents.set_nonblocking(true)?;
        centers.set_nonblocking(true)?;
        let shared = Arc::new(Shared {
            owner,
            tls,
            registry: Mutex::default(),
            pooled: Condvar::new(),
            closed: AtomicBool::new(false),
        });
        let accepting = vec![
            serve_each(agents, &shared, serve_agent),
            serve_each(centers, &shared, serve_center),
        ];
        Ok(Self {
            agent_addr,
            center_addr,
            shared,
            accepting,
        })
    }

    pub fn agent_addr(&self) -> SocketAddr {
        self.agent_addr
    }

    pub fn center_addr(&self) -> SocketAddr {
        self.center_addr
    }

    /// Issues a one-time code that pairs the next agent presenting it with `site`. The
    /// owner's app asks for one over the wire with `request_code`.
    pub fn pair(&self, site: SiteId, ttl: Duration) -> Code {
        self.shared.pair(site, ttl)
    }

    /// `None` for a site the hub never issued a code for.
    pub fn link_state(&self, site: &SiteId) -> Option<LinkState> {
        self.shared.link_state(site)
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.shared.close();
        for accepting in self.accepting.drain(..) {
            let _ = accepting.join();
        }
    }
}

impl Shared {
    fn pair(&self, site: SiteId, ttl: Duration) -> Code {
        let mut registry = self.registry.lock();
        let code = loop {
            let code = Code::generate();
            if !registry.pairings.contains_key(&code) {
                break code;
            }
        };
        registry.links.entry(site.clone()).or_insert(Link::Pending);
        let expires_at = Instant::now().checked_add(ttl);
        registry
            .pairings
            .insert(code.clone(), Pairing { site, expires_at });
        code
    }

    fn link_state(&self, site: &SiteId) -> Option<LinkState> {
        self.registry.lock().links.get(site).map(Link::state)
    }

    /// A peer past its failed-pairing limit is refused like a wrong code, so the reply
    /// never tells it that it is being limited, and its code stays unspent.
    fn redeem(
        &self,
        code: &Code,
        peer: IpAddr,
        session: TcpStream,
    ) -> Result<(SiteId, Token), Refusal> {
        let mut registry = self.registry.lock();
        let now = Instant::now();
        if !registry.throttle.allows(peer, now) {
            return Err(Refusal::UnknownCode);
        }
        let redeemed = registry
            .pairings
            .remove(code)
            .ok_or(Refusal::UnknownCode)
            .and_then(|pairing| pairing.redeem(now));
        let site = redeemed.inspect_err(|_| registry.throttle.fail(peer, now))?;
        let token = Token::generate();
        let link = Link::Online {
            token: token.clone(),
            session,
            idle: Vec::new(),
        };
        // A re-pair drops the old pool and shuts the old session, so its worker ends.
        // A connection already spliced to a center is in neither and runs until one end
        // closes. Ending live streams on a re-pair or a dropped agent is left to the
        // later liveness work (keepalive).
        if let Some(Link::Online { session: old, .. }) = registry.links.insert(site.clone(), link) {
            let _ = old.shutdown(Shutdown::Both);
        }
        Ok((site, token))
    }

    fn join(&self, token: &Token, conn: Wire) -> Result<(), Wire> {
        let mut registry = self.registry.lock();
        let pool = registry.links.values_mut().find_map(|link| match link {
            Link::Online {
                token: live, idle, ..
            } if live == token => Some(idle),
            _ => None,
        });
        let Some(idle) = pool else {
            return Err(conn);
        };
        idle.push(conn);
        self.pooled.notify_all();
        Ok(())
    }

    /// Waits until `deadline` for the site's pool to hold a connection.
    fn take(&self, site: &SiteId, deadline: Instant) -> Option<Wire> {
        let mut registry = self.registry.lock();
        loop {
            let Some(Link::Online { idle, .. }) = registry.links.get_mut(site) else {
                return None;
            };
            if let Some(conn) = idle.pop() {
                return Some(conn);
            }
            if self.pooled.wait_until(&mut registry, deadline).timed_out() {
                return None;
            }
        }
    }

    fn end(&self, site: &SiteId, token: &Token) {
        let mut registry = self.registry.lock();
        if let Some(link) = registry.links.get_mut(site)
            && matches!(link, Link::Online { token: live, .. } if live == token)
        {
            // Drops the pool. Connections already spliced run on (see `redeem`).
            *link = Link::Offline;
            self.pooled.notify_all();
        }
    }

    /// Stops the accept loops and lets go of every agent. Sessions are shut down so
    /// their threads end, pools close, and waiting centers are refused.
    fn close(&self) {
        self.closed.store(true, Ordering::Relaxed);
        let mut registry = self.registry.lock();
        registry.pairings.clear();
        for (_, link) in registry.links.drain() {
            if let Link::Online { session, .. } = link {
                let _ = session.shutdown(Shutdown::Both);
            }
        }
        self.pooled.notify_all();
    }

    /// Completes the TLS handshake when the hub has an identity, then reads the peer's
    /// first line. Both must finish within `HANDSHAKE_TIMEOUT` together, so a peer cannot
    /// hold a connection open by stalling either.
    fn greet(&self, conn: TcpStream) -> io::Result<(Wire, String)> {
        let mut conn = Wire::plain(conn);
        let line = conn.within(wire::HANDSHAKE_TIMEOUT, |conn| {
            if let Some(tls) = &self.tls {
                conn.accept_tls(tls)?;
            }
            wire::read_line(conn)
        })?;
        Ok((conn, line))
    }
}

/// State an accept loop shares with every connection it serves.
pub(crate) trait Listening: Send + Sync + 'static {
    /// How many connections the listener serves at once. Any more are closed unread. A
    /// served connection is an agent's session, a stream spliced to a center, or a
    /// handshake that the read deadline ends within seconds. Parked pool connections
    /// are not served, so one owner's shops and the streams they watch stay far under it.
    const MAX_SERVING: usize = 4096;

    /// True once the owner is dropped, which ends the accept loop and closes its listener.
    fn is_closed(&self) -> bool;
}

impl Listening for Shared {
    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }
}

/// Accepts on the non-blocking `listener` until `shared` is closed, and serves each
/// connection with `serve` on a thread of its own, at most `S::MAX_SERVING` at once.
pub(crate) fn serve_each<S: Listening>(
    listener: TcpListener,
    shared: &Arc<S>,
    serve: fn(&S, TcpStream, SocketAddr) -> io::Result<()>,
) -> JoinHandle<()> {
    let shared = Arc::clone(shared);
    thread::spawn(move || {
        let serving = Arc::new(AtomicUsize::new(0));
        while !shared.is_closed() {
            match listener.accept() {
                Ok((conn, peer)) => {
                    let Some(slot) = Slot::claim(&serving, S::MAX_SERVING) else {
                        continue;
                    };
                    if conn.set_nonblocking(false).is_ok() {
                        let shared = Arc::clone(&shared);
                        // A thread the OS cannot create drops the closure, which closes
                        // the connection and frees its slot. The loop accepts on.
                        let _ = thread::Builder::new().spawn(move || {
                            let _slot = slot;
                            serve(&shared, conn, peer)
                        });
                    }
                }
                Err(_) => thread::sleep(ACCEPT_POLL),
            }
        }
    })
}

/// One served connection's place under its listener's `MAX_SERVING`, given back when
/// dropped, even by a worker that panics.
struct Slot(Arc<AtomicUsize>);

impl Slot {
    /// A refused claim still counts until its slot drops at the end of this call.
    fn claim(serving: &Arc<AtomicUsize>, max: usize) -> Option<Self> {
        let taken = serving.fetch_add(1, Ordering::AcqRel);
        let slot = Self(Arc::clone(serving));
        (taken < max).then_some(slot)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn serve_agent(shared: &Shared, conn: TcpStream, peer: SocketAddr) -> io::Result<()> {
    let (mut conn, hello) = shared.greet(conn)?;
    match Hello::parse(&hello) {
        Some(Hello::Pair(code)) => {
            match shared.redeem(&code, peer.ip(), conn.try_clone_socket()?) {
                Ok((site, token)) => {
                    if wire::grant(&mut conn, token.as_str()).is_ok() {
                        let _ = io::copy(&mut conn, &mut io::sink());
                    }
                    shared.end(&site, &token);
                    Ok(())
                }
                Err(refusal) => wire::refuse(&mut conn, refusal),
            }
        }
        Some(Hello::Join(token)) => match shared.join(&token, conn) {
            Ok(()) => Ok(()),
            Err(mut conn) => wire::refuse(&mut conn, Refusal::Offline),
        },
        None => wire::refuse(&mut conn, Refusal::BadRequest),
    }
}

fn serve_center(shared: &Shared, center: TcpStream, _peer: SocketAddr) -> io::Result<()> {
    let (mut center, line) = shared.greet(center)?;
    match Request::parse(&line, &shared.owner) {
        Ok(Request::Site(site)) => open_site(shared, &site, center),
        Ok(Request::Mint { site, ttl }) => {
            wire::grant(&mut center, shared.pair(site, ttl).as_str())
        }
        Ok(Request::Status(site)) => {
            let state = shared.link_state(&site).unwrap_or(LinkState::Offline);
            wire::grant(&mut center, state.as_wire())
        }
        Err(refusal) => wire::refuse(&mut center, refusal),
    }
}

fn open_site(shared: &Shared, site: &SiteId, mut center: Wire) -> io::Result<()> {
    let deadline = Instant::now() + wire::POOL_WAIT;
    while let Some(mut agent) = shared.take(site, deadline) {
        if acknowledges_go(&mut agent, deadline) {
            wire::grant(&mut center, "")?;
            return splice(center, agent);
        }
        if Instant::now() >= deadline {
            break;
        }
    }
    wire::refuse(&mut center, Refusal::Offline)
}

/// Whether the agent behind a pooled connection answers `GO` with `ACK` before both
/// `ACK_TIMEOUT` and `deadline` pass. A write alone proves nothing: it lands in the
/// local send buffer even when the agent is gone. The line read leaves every byte
/// after `ACK` for the splice.
fn acknowledges_go(agent: &mut Wire, deadline: Instant) -> bool {
    let budget = deadline
        .saturating_duration_since(Instant::now())
        .min(wire::ACK_TIMEOUT);
    !budget.is_zero()
        && wire::write_line(agent, wire::GO).is_ok()
        && wire::read_line_within(agent, budget).is_ok_and(|line| line == wire::ACK)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    const PATIENCE: Duration = Duration::from_secs(5);

    struct Echoes {
        closed: AtomicBool,
    }

    impl Listening for Echoes {
        const MAX_SERVING: usize = 2;

        fn is_closed(&self) -> bool {
            self.closed.load(Ordering::Relaxed)
        }
    }

    fn echo(_: &Echoes, mut conn: TcpStream, _: SocketAddr) -> io::Result<()> {
        let mut reader = conn.try_clone()?;
        io::copy(&mut reader, &mut conn).map(drop)
    }

    fn dial(addr: SocketAddr) -> TcpStream {
        let conn = TcpStream::connect(addr).expect("dial");
        conn.set_read_timeout(Some(PATIENCE)).expect("read timeout");
        conn
    }

    fn is_served(conn: &mut TcpStream) -> bool {
        let mut byte = [0];
        conn.write_all(b"x").is_ok() && conn.read_exact(&mut byte).is_ok()
    }

    #[test]
    fn a_connection_past_the_cap_is_closed_while_served_ones_carry_on() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("address");
        listener.set_nonblocking(true).expect("non-blocking");
        let shared = Arc::new(Echoes {
            closed: AtomicBool::new(false),
        });
        let accepting = serve_each(listener, &shared, echo);
        let mut served: Vec<TcpStream> = (0..Echoes::MAX_SERVING).map(|_| dial(addr)).collect();
        assert!(served.iter_mut().all(is_served));

        assert!(!is_served(&mut dial(addr)));
        assert!(served.iter_mut().all(is_served));

        drop(served.pop());
        let deadline = Instant::now() + PATIENCE;
        while !is_served(&mut dial(addr)) {
            assert!(
                Instant::now() < deadline,
                "the freed place was never reused"
            );
        }
        shared.closed.store(true, Ordering::Relaxed);
        accepting.join().expect("accept loop");
    }

    #[test]
    fn re_pairing_over_tls_ends_the_previous_agents_session() {
        const TTL: Duration = Duration::from_secs(600);
        let identity = HubIdentity::from_pem(&crate::IdentityPem::generate().expect("generate"))
            .expect("identity");
        let owner = OwnerToken::parse("site-link-test-owner-token").expect("owner token");
        let hub = Hub::bind_tls("127.0.0.1:0", "127.0.0.1:0", owner, &identity).expect("bind");
        let site = SiteId::new();
        let pin = Some(identity.fingerprint());
        let mut first = Wire::connect(hub.agent_addr(), pin).expect("handshake");
        let code = hub.pair(site.clone(), TTL);
        wire::write_line(&mut first, &Hello::Pair(code).to_string()).expect("pair");
        wire::read_reply(&mut first).expect("token");

        let _second = crate::Agent::connect(hub.agent_addr(), pin, &hub.pair(site, TTL), |_| {})
            .expect("re-pair");

        first
            .set_read_timeout(Some(PATIENCE))
            .expect("read timeout");
        let read = first.read(&mut [0]).map_err(|error| error.kind());
        assert!(
            matches!(
                read,
                Ok(0)
                    | Err(io::ErrorKind::UnexpectedEof
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::ConnectionAborted)
            ),
            "{read:?}"
        );
    }
}
