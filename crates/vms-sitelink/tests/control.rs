//! The owner's control plane on the hub's center listener: minting a pairing code and
//! reading a site's status, authenticated by the owner token like a site's stream.

use std::fmt::Debug;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream};
use std::thread;
use std::time::{Duration, Instant};
use vms_domain::SiteId;
use vms_sitelink::{
    Agent, Code, Hub, LinkError, LinkState, OwnerToken, Refusal, dial_site, request_code,
    site_status,
};

const OWNER: &str = "site-link-test-owner-token";
const TTL: Duration = Duration::from_secs(600);
const PATIENCE: Duration = Duration::from_secs(5);
/// A refusal must arrive within this, far under the hub's wait for a site's pool.
const PROMPTLY: Duration = Duration::from_secs(2);

fn owner() -> OwnerToken {
    OwnerToken::parse(OWNER).expect("valid owner token")
}

/// Tokens that are not the owner's: another, a prefix of it, it with one more
/// character, and it with its last character changed.
fn wrong_tokens() -> Vec<OwnerToken> {
    [
        "someone-elses-owner-token".to_owned(),
        OWNER[..20].to_owned(),
        format!("{OWNER}x"),
        format!("{}m", &OWNER[..OWNER.len() - 1]),
    ]
    .iter()
    .map(|token| OwnerToken::parse(token).expect("valid token"))
    .collect()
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

fn mint(hub: &Hub, site: &SiteId, ttl: Duration) -> Code {
    request_code(hub.center_addr(), None, &owner(), site, ttl).expect("hub mints a code")
}

fn status(hub: &Hub, site: &SiteId) -> LinkState {
    site_status(hub.center_addr(), None, &owner(), site).expect("hub reads the status")
}

fn wait_for_status(hub: &Hub, site: &SiteId, state: LinkState) -> LinkState {
    let deadline = Instant::now() + PATIENCE;
    while status(hub, site) != state && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    status(hub, site)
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

fn assert_unauthorized_promptly<T: Debug>(ask: impl FnOnce() -> Result<T, LinkError>) {
    let started = Instant::now();
    let refused = ask();
    assert!(
        matches!(refused, Err(LinkError::Refused(Refusal::Unauthorized))),
        "{refused:?}"
    );
    assert!(started.elapsed() < PROMPTLY, "{:?}", started.elapsed());
}

/// Sends `line` to the center listener by hand and returns the hub's reply line.
fn ask_by_hand(hub: &Hub, line: &str) -> String {
    let mut stream = TcpStream::connect(hub.center_addr()).expect("dial hub");
    writeln!(stream, "{line}").expect("send request");
    stream
        .set_read_timeout(Some(PROMPTLY))
        .expect("read timeout");
    let mut reply = Vec::new();
    let mut byte = [0];
    while stream.read(&mut byte).expect("hub replies promptly") == 1 && byte != *b"\n" {
        reply.push(byte[0]);
    }
    String::from_utf8(reply).expect("utf-8 reply")
}

#[test]
fn a_minted_code_pairs_an_agent_and_status_follows_its_link() {
    let hub = hub();
    let site = SiteId::new();

    let code = mint(&hub, &site, TTL);
    assert_eq!(status(&hub, &site), LinkState::Pending);

    let agent = Agent::connect(hub.agent_addr(), None, &code, echo).expect("the minted code pairs");
    assert_eq!(status(&hub, &site), LinkState::Online);
    assert_eq!(round_trip(&hub, &site, b"through"), b"through");

    drop(agent);
    assert_eq!(
        wait_for_status(&hub, &site, LinkState::Offline),
        LinkState::Offline
    );
}

#[test]
fn a_minted_code_pairs_only_once() {
    let hub = hub();
    let site = SiteId::new();
    let code = mint(&hub, &site, TTL);
    let _agent = Agent::connect(hub.agent_addr(), None, &code, echo).expect("first use pairs");

    let reused = Agent::connect(hub.agent_addr(), None, &code, echo);

    assert!(
        matches!(reused, Err(LinkError::Refused(Refusal::UnknownCode))),
        "{reused:?}"
    );
    assert_eq!(status(&hub, &site), LinkState::Online);
}

#[test]
fn a_minted_code_expires_after_its_ttl() {
    let hub = hub();
    let site = SiteId::new();
    let code = mint(&hub, &site, Duration::ZERO);

    let refused = Agent::connect(hub.agent_addr(), None, &code, echo);

    assert!(
        matches!(refused, Err(LinkError::Refused(Refusal::Expired))),
        "{refused:?}"
    );
    assert_eq!(status(&hub, &site), LinkState::Pending);
}

#[test]
fn the_longest_owner_token_and_ttl_fit_a_request() {
    let longest = OwnerToken::parse(&"k".repeat(64)).expect("valid owner token");
    let hub = Hub::bind("127.0.0.1:0", "127.0.0.1:0", longest.clone()).expect("bind hub");
    let site = SiteId::new();

    let code =
        request_code(hub.center_addr(), None, &longest, &site, Duration::MAX).expect("mints");
    let _agent = Agent::connect(hub.agent_addr(), None, &code, echo).expect("the code pairs");

    assert_eq!(
        site_status(hub.center_addr(), None, &longest, &site).expect("reads status"),
        LinkState::Online
    );
}

#[test]
fn a_site_the_hub_never_issued_a_code_for_reads_offline() {
    let hub = hub();

    assert_eq!(status(&hub, &SiteId::new()), LinkState::Offline);
}

#[test]
fn a_wrong_owner_token_is_refused_promptly_on_every_request() {
    let hub = hub();
    let online = SiteId::new();
    let _agent =
        Agent::connect(hub.agent_addr(), None, &mint(&hub, &online, TTL), echo).expect("pairs");
    let unminted = SiteId::new();

    for wrong in wrong_tokens() {
        assert_unauthorized_promptly(|| dial_site(hub.center_addr(), None, &wrong, &online));
        assert_unauthorized_promptly(|| {
            request_code(hub.center_addr(), None, &wrong, &unminted, TTL)
        });
        assert_unauthorized_promptly(|| site_status(hub.center_addr(), None, &wrong, &online));
    }

    assert_eq!(hub.link_state(&unminted), None, "no code was issued");
    assert_eq!(round_trip(&hub, &online, b"still"), b"still");
}

#[test]
fn a_request_without_the_owner_token_is_refused() {
    let hub = hub();
    let site = SiteId::new();
    let _agent =
        Agent::connect(hub.agent_addr(), None, &mint(&hub, &site, TTL), echo).expect("pairs");

    for line in [
        format!("SITE {site}"),
        format!("STATUS {site}"),
        format!("MINT {site} 600"),
        "SITE".to_owned(),
        String::new(),
    ] {
        assert_eq!(ask_by_hand(&hub, &line), "ERR unauthorized", "{line:?}");
    }
}

#[test]
fn a_malformed_request_with_the_owner_token_is_refused_and_issues_no_code() {
    let hub = hub();
    let site = SiteId::new();

    for line in [
        format!("MINT {OWNER} {site} soon"),
        format!("MINT {OWNER} {site} 4294967296"),
        format!("MINT {OWNER} {site}"),
        format!("STATUS {OWNER} not-a-site"),
        format!("SITE {OWNER} {site} extra"),
        format!("PAIR {OWNER} {site}"),
    ] {
        assert_eq!(ask_by_hand(&hub, &line), "ERR bad-request", "{line:?}");
    }
    assert_eq!(hub.link_state(&site), None);
}
