use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::thread;
use std::time::{Duration, Instant};
use vms_domain::SiteId;
use vms_sitelink::{Agent, Code, Hub, LinkError, LinkState, Refusal, dial_site};

const TTL: Duration = Duration::from_secs(600);
const PATIENCE: Duration = Duration::from_secs(5);

fn hub() -> Hub {
    Hub::bind("127.0.0.1:0", "127.0.0.1:0").expect("bind hub on loopback")
}

fn echo(mut stream: TcpStream) {
    let mut reader = stream.try_clone().expect("clone agent stream");
    let _ = io::copy(&mut reader, &mut stream);
}

fn round_trip(hub: &Hub, site: &SiteId, request: &[u8]) -> Vec<u8> {
    let mut stream = dial_site(hub.center_addr(), site).expect("site is online");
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
    let refused = dial_site(hub.center_addr(), site);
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
    let _agent = Agent::connect(hub.agent_addr(), &code, echo).expect("pairs");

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

    let refused = Agent::connect(hub.agent_addr(), &other_code(&code), echo);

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

    let refused = Agent::connect(hub.agent_addr(), &code, echo);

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
    let _agent = Agent::connect(hub.agent_addr(), &code, echo).expect("first use pairs");

    let reused = Agent::connect(hub.agent_addr(), &code, echo);

    assert!(
        matches!(reused, Err(LinkError::Refused(Refusal::UnknownCode))),
        "{reused:?}"
    );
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
        Agent::connect(hub.agent_addr(), &hub.pair(site.clone(), TTL), echo).expect("pairs");
    assert_eq!(round_trip(&hub, &site, b"before"), b"before");

    drop(agent);

    assert_eq!(
        wait_for(&hub, &site, LinkState::Offline),
        Some(LinkState::Offline)
    );
    assert_offline_promptly(&hub, &site);

    let _agent =
        Agent::connect(hub.agent_addr(), &hub.pair(site.clone(), TTL), echo).expect("re-pairs");
    assert_eq!(hub.link_state(&site), Some(LinkState::Online));
    assert_eq!(round_trip(&hub, &site, b"after"), b"after");
}
