//! A hub bound with an identity: every connection to it is TLS, and agents and the center
//! trust only the certificate whose fingerprint they pin. A pin that does not match ends
//! the connection before the agent's code or the center's owner token is sent.

use std::fmt::Debug;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::thread;
use std::time::{Duration, Instant};
use vms_domain::SiteId;
use vms_sitelink::{
    Agent, CertPin, Code, Hub, HubIdentity, IdentityPem, LinkError, LinkState, OwnerToken, Refusal,
    Wire, dial_site, request_code, site_status,
};

const TTL: Duration = Duration::from_secs(600);
/// Comfortably past the hub's limit on failed pairings from one address in a minute.
const MANY: usize = 30;
/// The hub's deadline for a connection's TLS handshake and first line together.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

fn owner() -> OwnerToken {
    OwnerToken::parse("site-link-test-owner-token").expect("valid owner token")
}

fn identity() -> HubIdentity {
    HubIdentity::from_pem(&IdentityPem::generate().expect("generate")).expect("identity")
}

fn tls_hub(identity: &HubIdentity) -> Hub {
    Hub::bind_tls("127.0.0.1:0", "127.0.0.1:0", owner(), identity).expect("bind hub on loopback")
}

/// The fingerprint of some other hub.
fn wrong_pin() -> CertPin {
    identity().fingerprint().clone()
}

fn ignore(_: Wire) {}

fn assert_wrong_certificate<T: Debug>(result: Result<T, LinkError>, identity: &HubIdentity) {
    assert!(
        matches!(&result, Err(LinkError::WrongCertificate { presented }) if presented == identity.fingerprint()),
        "{result:?}"
    );
}

#[test]
fn an_agent_pinning_another_certificate_never_presents_its_code() {
    let identity = identity();
    let hub = tls_hub(&identity);
    let site = SiteId::new();
    let code = hub.pair(site.clone(), TTL);

    let refused = Agent::connect(hub.agent_addr(), Some(&wrong_pin()), &code, ignore);

    assert_wrong_certificate(refused, &identity);
    assert_eq!(hub.link_state(&site), Some(LinkState::Pending));
    // The hub never saw the code, so it is still unspent.
    let _agent = Agent::connect(
        hub.agent_addr(),
        Some(identity.fingerprint()),
        &code,
        ignore,
    )
    .expect("the unspent code pairs");
    assert_eq!(hub.link_state(&site), Some(LinkState::Online));
}

#[test]
fn a_center_pinning_another_certificate_never_sends_its_request() {
    let identity = identity();
    let hub = tls_hub(&identity);
    let site = SiteId::new();
    let wrong = wrong_pin();
    let center = hub.center_addr();

    assert_wrong_certificate(
        request_code(center, Some(&wrong), &owner(), &site, TTL),
        &identity,
    );
    assert_wrong_certificate(
        site_status(center, Some(&wrong), &owner(), &site),
        &identity,
    );
    assert_wrong_certificate(dial_site(center, Some(&wrong), &owner(), &site), &identity);

    assert_eq!(hub.link_state(&site), None, "no code was issued");
}

#[test]
fn a_tls_hub_refuses_plaintext_peers() {
    let identity = identity();
    let hub = tls_hub(&identity);
    let site = SiteId::new();
    let code = hub.pair(site.clone(), TTL);
    let unminted = SiteId::new();

    let agent = Agent::connect(hub.agent_addr(), None, &code, ignore);
    let mint = request_code(hub.center_addr(), None, &owner(), &unminted, TTL);

    assert!(agent.is_err(), "{agent:?}");
    assert!(mint.is_err(), "{mint:?}");
    assert_eq!(hub.link_state(&site), Some(LinkState::Pending));
    assert_eq!(hub.link_state(&unminted), None, "no code was issued");
}

#[test]
fn a_pinned_center_mints_a_code_and_follows_the_site_online() {
    let identity = identity();
    let hub = tls_hub(&identity);
    let site = SiteId::new();
    let pin = Some(identity.fingerprint());

    let code = request_code(hub.center_addr(), pin, &owner(), &site, TTL).expect("mints");
    assert_eq!(
        site_status(hub.center_addr(), pin, &owner(), &site).expect("status"),
        LinkState::Pending
    );
    let _agent = Agent::connect(hub.agent_addr(), pin, &code, ignore).expect("pairs");

    assert_eq!(
        site_status(hub.center_addr(), pin, &owner(), &site).expect("status"),
        LinkState::Online
    );
}

#[test]
fn a_wrong_owner_token_is_refused_over_tls() {
    let identity = identity();
    let hub = tls_hub(&identity);
    let site = SiteId::new();
    let wrong = OwnerToken::parse("someone-elses-owner-token").expect("valid token");

    let refused = request_code(
        hub.center_addr(),
        Some(identity.fingerprint()),
        &wrong,
        &site,
        TTL,
    );

    assert!(
        matches!(refused, Err(LinkError::Refused(Refusal::Unauthorized))),
        "{refused:?}"
    );
    assert_eq!(hub.link_state(&site), None);
}

#[test]
fn an_address_that_keeps_failing_to_pair_over_tls_is_refused_even_a_good_code() {
    let identity = identity();
    let hub = tls_hub(&identity);
    let site = SiteId::new();
    let code = hub.pair(site.clone(), TTL);
    let other = if code.as_str() == "22222222" {
        "33333333"
    } else {
        "22222222"
    };
    let other = Code::parse(other).expect("valid code");
    let pin = Some(identity.fingerprint());
    for _ in 0..MANY {
        let refused = Agent::connect(hub.agent_addr(), pin, &other, ignore);
        assert!(
            matches!(refused, Err(LinkError::Refused(Refusal::UnknownCode))),
            "{refused:?}"
        );
    }

    let refused = Agent::connect(hub.agent_addr(), pin, &code, ignore);

    assert!(
        matches!(refused, Err(LinkError::Refused(Refusal::UnknownCode))),
        "{refused:?}"
    );
    assert_eq!(hub.link_state(&site), Some(LinkState::Pending));
}

#[test]
fn a_peer_that_drips_its_tls_handshake_is_closed_at_the_handshake_deadline() {
    let identity = identity();
    let hub = tls_hub(&identity);
    let mut peer = TcpStream::connect(hub.agent_addr()).expect("dial hub");
    peer.set_nodelay(true).expect("no delay");
    let mut dripper = peer.try_clone().expect("clone");
    // A TLS record header that promises a long handshake record, then one byte at a time,
    // each well inside any single read timeout.
    thread::spawn(move || {
        let _ = dripper.write_all(&[0x16, 0x03, 0x01, 0x40, 0x00]);
        while dripper.write_all(&[0]).is_ok() {
            thread::sleep(Duration::from_millis(250));
        }
    });
    peer.set_read_timeout(Some(HANDSHAKE_TIMEOUT * 2))
        .expect("read timeout");

    let started = Instant::now();
    let read = peer.read(&mut [0; 64]);

    assert!(
        !matches!(&read, Err(error) if matches!(error.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut)),
        "the hub still holds the connection: {read:?}"
    );
    assert!(
        started.elapsed() < HANDSHAKE_TIMEOUT + Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
}
