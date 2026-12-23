use parking_lot::Mutex;
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use vms_domain::SiteId;
use vms_sitelink::{Agent, Code, Hub, LinkError, LinkState, OwnerToken, Refusal, dial_site};

const TTL: Duration = Duration::from_secs(600);
const PATIENCE: Duration = Duration::from_secs(5);
/// Outlasts the hub's wait for a site's pool to refill, and stays under a center's
/// wait for the hub's reply.
const REFILL_PATIENCE: Duration = Duration::from_secs(10);

fn owner() -> OwnerToken {
    OwnerToken::parse("site-link-test-owner-token").expect("valid owner token")
}

fn hub() -> Hub {
    Hub::bind("127.0.0.1:0", "127.0.0.1:0", owner()).expect("bind hub on loopback")
}

/// Sends back every byte the center sends, until it ends its side.
fn echo(mut stream: impl Read + Write) {
    let mut buf = [0; 4096];
    while let Ok(n @ 1..) = stream.read(&mut buf) {
        if stream.write_all(&buf[..n]).is_err() {
            return;
        }
    }
}

fn round_trip(hub: &Hub, site: &SiteId, request: &[u8]) -> Vec<u8> {
    let mut stream = dial_site(hub.center_addr(), None, &owner(), site).expect("site is online");
    stream
        .set_read_timeout(Some(PATIENCE))
        .expect("read timeout");
    stream.write_all(request).expect("send request");
    stream.shutdown(Shutdown::Write).expect("finish request");
    let mut response = Vec::new();
    stream.read_to_end(&mut response).expect("read response");
    response
}

fn wait_for(hub: &Hub, site: &SiteId, state: LinkState) -> Option<LinkState> {
    let deadline = Instant::now() + PATIENCE;
    while hub.link_state(site) != Some(state) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    hub.link_state(site)
}

fn other_code(code: &Code) -> Code {
    let other = if code.as_str() == "22222222" {
        "33333333"
    } else {
        "22222222"
    };
    Code::parse(other).expect("valid code")
}

fn assert_offline_promptly(hub: &Hub, site: &SiteId) {
    let started = Instant::now();
    let refused = dial_site(hub.center_addr(), None, &owner(), site);
    assert!(
        matches!(refused, Err(LinkError::Refused(Refusal::Offline))),
        "{refused:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn a_paired_request_reaches_the_agent_and_its_response_returns() {
    let hub = hub();
    let site = SiteId::new();
    let code = hub.pair(site.clone(), TTL);
    let _agent = Agent::connect(hub.agent_addr(), None, &code, echo).expect("pairs");

    for n in 0..10 {
        let request = format!("GET /cameras/{n} HTTP/1.1\r\nHost: shop\r\n\r\n");
        assert_eq!(
            round_trip(&hub, &site, request.as_bytes()),
            request.as_bytes()
        );
    }
    assert_eq!(hub.link_state(&site), Some(LinkState::Online));
}

#[test]
fn a_wrong_code_is_refused_and_the_site_never_comes_online() {
    let hub = hub();
    let site = SiteId::new();
    let code = hub.pair(site.clone(), TTL);

    let refused = Agent::connect(hub.agent_addr(), None, &other_code(&code), echo);

    assert!(
        matches!(refused, Err(LinkError::Refused(Refusal::UnknownCode))),
        "{refused:?}"
    );
    assert_eq!(hub.link_state(&site), Some(LinkState::Pending));
    assert_offline_promptly(&hub, &site);
}

#[test]
fn an_expired_code_is_refused() {
    let hub = hub();
    let site = SiteId::new();
    let code = hub.pair(site.clone(), Duration::ZERO);

    let refused = Agent::connect(hub.agent_addr(), None, &code, echo);

    assert!(
        matches!(refused, Err(LinkError::Refused(Refusal::Expired))),
        "{refused:?}"
    );
    assert_eq!(hub.link_state(&site), Some(LinkState::Pending));
}

#[test]
fn a_code_pairs_only_once() {
    let hub = hub();
    let site = SiteId::new();
    let code = hub.pair(site.clone(), TTL);
    let _agent = Agent::connect(hub.agent_addr(), None, &code, echo).expect("first use pairs");

    let reused = Agent::connect(hub.agent_addr(), None, &code, echo);

    assert!(
        matches!(reused, Err(LinkError::Refused(Refusal::UnknownCode))),
        "{reused:?}"
    );
}

#[test]
fn a_code_whose_ttl_outlasts_the_clock_pairs() {
    let hub = hub();
    let site = SiteId::new();
    let code = hub.pair(site.clone(), Duration::MAX);

    let _agent = Agent::connect(hub.agent_addr(), None, &code, echo).expect("pairs");

    assert_eq!(hub.link_state(&site), Some(LinkState::Online));
}

/// Comfortably past the hub's limit on failed pairings from one address in a minute.
const MANY: usize = 30;

#[test]
fn an_address_that_keeps_failing_to_pair_is_refused_even_a_good_code() {
    let hub = hub();
    let site = SiteId::new();
    let code = hub.pair(site.clone(), TTL);
    for _ in 0..MANY {
        let refused = Agent::connect(hub.agent_addr(), None, &other_code(&code), echo);
        assert!(
            matches!(refused, Err(LinkError::Refused(Refusal::UnknownCode))),
            "{refused:?}"
        );
    }

    let refused = Agent::connect(hub.agent_addr(), None, &code, echo);

    assert!(
        matches!(refused, Err(LinkError::Refused(Refusal::UnknownCode))),
        "{refused:?}"
    );
    assert_eq!(hub.link_state(&site), Some(LinkState::Pending));
}

#[test]
fn pairing_many_shops_from_one_address_is_never_limited() {
    let hub = hub();
    for _ in 0..MANY {
        let site = SiteId::new();
        let code = hub.pair(site.clone(), TTL);
        drop(Agent::connect(hub.agent_addr(), None, &code, echo).expect("pairs"));
    }
}

#[test]
fn an_unknown_or_unpaired_site_is_offline_without_hanging() {
    let hub = hub();
    let unknown = SiteId::new();
    let unpaired = SiteId::new();
    hub.pair(unpaired.clone(), TTL);

    assert_eq!(hub.link_state(&unknown), None);
    assert_offline_promptly(&hub, &unknown);
    assert_eq!(hub.link_state(&unpaired), Some(LinkState::Pending));
    assert_offline_promptly(&hub, &unpaired);
}

#[test]
fn a_dropped_agent_goes_offline_and_a_fresh_pairing_restores_service() {
    let hub = hub();
    let site = SiteId::new();
    let agent =
        Agent::connect(hub.agent_addr(), None, &hub.pair(site.clone(), TTL), echo).expect("pairs");
    assert_eq!(round_trip(&hub, &site, b"before"), b"before");

    drop(agent);

    assert_eq!(
        wait_for(&hub, &site, LinkState::Offline),
        Some(LinkState::Offline)
    );
    assert_offline_promptly(&hub, &site);

    let _agent = Agent::connect(hub.agent_addr(), None, &hub.pair(site.clone(), TTL), echo)
        .expect("re-pairs");
    assert_eq!(hub.link_state(&site), Some(LinkState::Online));
    assert_eq!(round_trip(&hub, &site, b"after"), b"after");
}

/// Pairs by speaking the agent's side of the wire by hand, so a test can park
/// connections a real agent never would. Returns the session and its token.
fn pair_by_hand(hub: &Hub, code: &Code) -> (TcpStream, String) {
    let mut session = TcpStream::connect(hub.agent_addr()).expect("dial hub");
    writeln!(session, "PAIR {code}").expect("send code");
    let reply = read_line(&mut session);
    let token = reply.strip_prefix("OK ").expect("paired").to_owned();
    (session, token)
}

fn join(hub: &Hub, token: &str) -> TcpStream {
    let mut conn = TcpStream::connect(hub.agent_addr()).expect("dial hub");
    writeln!(conn, "JOIN {token}").expect("join pool");
    conn
}

/// A pooled connection whose agent died after parking it.
fn park_dead(hub: &Hub, token: &str) {
    drop(join(hub, token));
}

/// A pooled connection served the way a live agent serves one.
fn park_live(hub: &Hub, token: &str) {
    let mut conn = join(hub, token);
    thread::spawn(move || {
        assert_eq!(read_line(&mut conn), "GO");
        writeln!(conn, "ACK").expect("acknowledge");
        echo(conn);
    });
}

fn read_line(stream: &mut TcpStream) -> String {
    stream
        .set_read_timeout(Some(PATIENCE))
        .expect("read timeout");
    let mut line = Vec::new();
    let mut byte = [0];
    while stream.read(&mut byte).expect("read line") == 1 && byte != *b"\n" {
        line.push(byte[0]);
    }
    String::from_utf8(line).expect("utf-8 line")
}

fn assert_closed_by_peer(stream: &mut TcpStream) {
    stream
        .set_read_timeout(Some(PATIENCE))
        .expect("read timeout");
    let read = stream.read(&mut [0; 64]).map_err(|e| e.kind());
    assert!(
        matches!(
            read,
            Ok(0) | Err(io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted)
        ),
        "{read:?}"
    );
}

/// The network between an agent and the hub. The first connection through it, the
/// agent's session, always passes. `blip` cuts every later connection made so far
/// and turns away the next few dials.
struct Network {
    addr: SocketAddr,
    blip: Arc<Mutex<Blip>>,
}

#[derive(Default)]
struct Blip {
    cuttable: Vec<TcpStream>,
    refuse: usize,
}

impl Network {
    fn to(hub: SocketAddr) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind network");
        let network = Self {
            addr: listener.local_addr().expect("network address"),
            blip: Arc::default(),
        };
        let blip = Arc::clone(&network.blip);
        thread::spawn(move || {
            for (n, agent) in listener.incoming().flatten().enumerate() {
                let mut blip = blip.lock();
                if n > 0 && blip.refuse > 0 {
                    blip.refuse -= 1;
                    continue;
                }
                let hub = TcpStream::connect(hub).expect("dial hub");
                if n > 0 {
                    blip.cuttable.push(agent.try_clone().expect("clone"));
                    blip.cuttable.push(hub.try_clone().expect("clone"));
                }
                relay(agent, hub);
            }
        });
        network
    }

    fn blip(&self, refuse: usize) {
        let mut blip = self.blip.lock();
        blip.refuse = refuse;
        for conn in blip.cuttable.drain(..) {
            let _ = conn.shutdown(Shutdown::Both);
        }
    }

    fn refusals_left(&self) -> usize {
        self.blip.lock().refuse
    }
}

fn relay(a: TcpStream, b: TcpStream) {
    let a_out = a.try_clone().expect("clone");
    let b_out = b.try_clone().expect("clone");
    thread::spawn(move || pipe(a, b_out));
    thread::spawn(move || pipe(b, a_out));
}

fn pipe(mut from: TcpStream, mut to: TcpStream) {
    let _ = io::copy(&mut from, &mut to);
    let _ = to.shutdown(Shutdown::Write);
}

#[test]
fn a_dead_pooled_connection_is_skipped_for_a_live_one() {
    let hub = hub();
    let site = SiteId::new();
    let (_session, token) = pair_by_hand(&hub, &hub.pair(site.clone(), TTL));
    park_dead(&hub, &token);
    park_dead(&hub, &token);
    park_live(&hub, &token);
    park_dead(&hub, &token);
    park_dead(&hub, &token);

    assert_eq!(round_trip(&hub, &site, b"through"), b"through");
}

#[test]
fn a_site_whose_pooled_connections_are_all_dead_is_refused_without_hanging() {
    let hub = hub();
    let site = SiteId::new();
    let (_session, token) = pair_by_hand(&hub, &hub.pair(site.clone(), TTL));
    park_dead(&hub, &token);
    park_dead(&hub, &token);
    let _silent = join(&hub, &token);

    let started = Instant::now();
    let refused = dial_site(hub.center_addr(), None, &owner(), &site);

    assert!(
        matches!(refused, Err(LinkError::Refused(Refusal::Offline))),
        "{refused:?}"
    );
    assert!(
        started.elapsed() < REFILL_PATIENCE,
        "{:?}",
        started.elapsed()
    );
    assert_eq!(hub.link_state(&site), Some(LinkState::Online));
}

#[test]
fn a_pool_of_silent_connections_is_refused_within_the_pool_wait() {
    let hub = hub();
    let site = SiteId::new();
    let (_session, token) = pair_by_hand(&hub, &hub.pair(site.clone(), TTL));
    // Waiting out each one's ACK in turn would take longer than REFILL_PATIENCE.
    let _silent: Vec<TcpStream> = (0..6).map(|_| join(&hub, &token)).collect();

    let started = Instant::now();
    let refused = dial_site(hub.center_addr(), None, &owner(), &site);

    assert!(
        matches!(refused, Err(LinkError::Refused(Refusal::Offline))),
        "{refused:?}"
    );
    assert!(
        started.elapsed() < REFILL_PATIENCE,
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn re_pairing_a_site_ends_the_previous_agents_session() {
    let hub = hub();
    let site = SiteId::new();
    let (mut first, _) = pair_by_hand(&hub, &hub.pair(site.clone(), TTL));

    let (_second, _) = pair_by_hand(&hub, &hub.pair(site.clone(), TTL));

    assert_closed_by_peer(&mut first);
}

#[test]
fn the_pool_refills_after_a_network_blip() {
    let hub = hub();
    let site = SiteId::new();
    let network = Network::to(hub.agent_addr());
    let _agent =
        Agent::connect(network.addr, None, &hub.pair(site.clone(), TTL), echo).expect("pairs");
    assert_eq!(round_trip(&hub, &site, b"before"), b"before");

    network.blip(8);

    for n in 0..10 {
        let request = format!("after {n}");
        assert_eq!(
            round_trip(&hub, &site, request.as_bytes()),
            request.as_bytes()
        );
    }
    assert_eq!(network.refusals_left(), 0);
    assert_eq!(hub.link_state(&site), Some(LinkState::Online));
}

#[test]
fn dropping_the_hub_closes_its_listeners_and_agent_connections() {
    let hub = hub();
    let (mut session, token) = pair_by_hand(&hub, &hub.pair(SiteId::new(), TTL));
    let mut parked = join(&hub, &token);
    let agent_addr = hub.agent_addr();
    let center_addr = hub.center_addr();

    drop(hub);

    for addr in [agent_addr, center_addr] {
        let dialed = TcpStream::connect_timeout(&addr, PATIENCE);
        assert!(dialed.is_err(), "{addr} still accepts");
    }
    assert_closed_by_peer(&mut session);
    assert_closed_by_peer(&mut parked);
}
