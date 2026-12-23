//! Runs the real `sitelink-hub` and `sitelink-agent` binaries on loopback and sends an HTTP
//! request from the center, through the hub and the agent, to a stand-in shop gateway.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};
use vms_domain::SiteId;
use vms_sitelink::{
    CertPin, Code, Hub, Invite, LinkError, LinkState, OwnerToken, Refusal, dial_site, request_code,
    site_status,
};

const OWNER: &str = "loopback-demo-owner-token";
const REQUEST: &[u8] = b"GET /x HTTP/1.1\r\nHost: s\r\nConnection: close\r\n\r\n";
const RESPONSE: &str = "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello";
/// Generous, so a slow CI machine does not fail the test. A hang still ends in a failure.
const DEADLINE: Duration = Duration::from_secs(30);
const TTL: Duration = Duration::from_secs(60);

/// A child process that is killed when dropped, so a failed assertion never leaves it
/// running.
struct Running(Child);

impl Running {
    fn spawn(command: &mut Command) -> Self {
        Self(command.spawn().unwrap())
    }

    /// How the process exited, once it does within `DEADLINE`.
    fn exit_status(&mut self) -> ExitStatus {
        let deadline = Instant::now() + DEADLINE;
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "still running after {DEADLINE:?}"
            );
            thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A running `sitelink-hub` and what it printed once it listened.
struct HubProcess {
    process: Running,
    agent_addr: SocketAddr,
    center_addr: SocketAddr,
    fingerprint: CertPin,
    /// Every line the hub writes, on stdout or stderr.
    output: mpsc::Receiver<String>,
}

impl HubProcess {
    fn start(data_dir: &Path, args: &[&str]) -> Self {
        let mut process = Running::spawn(
            Command::new(env!("CARGO_BIN_EXE_sitelink-hub"))
                .args(["--agent-listen", "127.0.0.1:0"])
                .args(["--center-listen", "127.0.0.1:0"])
                .arg("--data-dir")
                .arg(data_dir)
                .args(args)
                .env("SITELINK_OWNER_TOKEN", OWNER)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped()),
        );
        let (lines, output) = mpsc::channel();
        let (printed, stdout) = mpsc::channel();
        let stderr = process.0.stderr.take().unwrap();
        let errors = lines.clone();
        thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                let _ = errors.send(line);
            }
        });
        let out = process.0.stdout.take().unwrap();
        thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                let _ = printed.send(line.clone());
                let _ = lines.send(line);
            }
        });
        let deadline = Instant::now() + DEADLINE;
        let (mut agent_addr, mut center_addr, mut fingerprint) = (None, None, None);
        while agent_addr.is_none() || center_addr.is_none() || fingerprint.is_none() {
            let line = stdout
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("the hub exits or stalls before printing its addresses and fingerprint");
            if let Some(addr) = line.strip_prefix("agent_addr=") {
                agent_addr = Some(addr.parse().unwrap());
            } else if let Some(addr) = line.strip_prefix("center_addr=") {
                center_addr = Some(addr.parse().unwrap());
            } else if let Some(hex) = line.strip_prefix("fingerprint=") {
                fingerprint = Some(CertPin::parse(hex).unwrap());
            }
        }
        Self {
            process,
            agent_addr: agent_addr.unwrap(),
            center_addr: center_addr.unwrap(),
            fingerprint: fingerprint.unwrap(),
            output,
        }
    }

    /// Stops the hub and returns every line it wrote.
    fn stop(mut self) -> Vec<String> {
        let _ = self.process.0.kill();
        let _ = self.process.0.wait();
        self.output.iter().collect()
    }
}

fn owner() -> OwnerToken {
    OwnerToken::parse(OWNER).unwrap()
}

/// The agent binary, with none of the settings it reads from the environment.
fn agent_command() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_sitelink-agent"));
    for setting in [
        "SITELINK_INVITE",
        "SITELINK_HUB",
        "SITELINK_HUB_FINGERPRINT",
        "SITELINK_CODE",
        "SITELINK_GATEWAY",
    ] {
        command.env_remove(setting);
    }
    command
}

fn agent(hub: SocketAddr, code: &Code, gateway: SocketAddr, args: &[&str]) -> Running {
    Running::spawn(
        agent_command()
            .args(["--hub", &hub.to_string()])
            .args(["--code", code.as_str()])
            .args(["--gateway", &gateway.to_string()])
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null()),
    )
}

/// Waits until `status` reads Online, failing if `agent` exits first.
fn wait_online(agent: &mut Running, status: impl Fn() -> LinkState) {
    let deadline = Instant::now() + DEADLINE;
    loop {
        match status() {
            LinkState::Online => return,
            state => {
                if let Some(exit) = agent.0.try_wait().unwrap() {
                    panic!("the agent exited with {exit} while the site was {state:?}");
                }
                assert!(
                    Instant::now() < deadline,
                    "the site was still {state:?} {DEADLINE:?} after the agent started"
                );
                thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

/// Sends `REQUEST` on `stream` and returns everything it answers.
fn round_trip(mut stream: impl Read + Write) -> String {
    stream.write_all(REQUEST).unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    response
}

#[test]
fn a_center_request_reaches_the_shop_gateway_over_tls_through_the_hub_and_agent_binaries() {
    let data = tempfile::tempdir().unwrap();
    let hub = HubProcess::start(data.path(), &[]);
    let pin = Some(&hub.fingerprint);
    let site = SiteId::new();
    let code = request_code(hub.center_addr, pin, &owner(), &site, TTL).unwrap();

    let fingerprint = hub.fingerprint.to_string();
    let mut agent = agent(
        hub.agent_addr,
        &code,
        gateway_stub(),
        &["--hub-fingerprint", &fingerprint],
    );
    wait_online(&mut agent, || {
        site_status(hub.center_addr, pin, &owner(), &site).unwrap()
    });

    let stream = dial_site(hub.center_addr, pin, &owner(), &site).unwrap();
    stream.set_read_timeout(Some(DEADLINE)).unwrap();
    assert_eq!(round_trip(stream), RESPONSE);
}

#[test]
fn an_agent_given_only_an_invite_pairs_over_tls_and_serves_the_shop_gateway() {
    let data = tempfile::tempdir().unwrap();
    let hub = HubProcess::start(data.path(), &[]);
    let pin = Some(&hub.fingerprint);
    let site = SiteId::new();
    let code = request_code(hub.center_addr, pin, &owner(), &site, TTL).unwrap();
    let invite = Invite {
        hub_agent: hub.agent_addr,
        pin: hub.fingerprint.clone(),
        code,
    };

    let mut agent = Running::spawn(
        agent_command()
            .args(["--gateway", &gateway_stub().to_string()])
            .env("SITELINK_INVITE", invite.encode())
            .stdout(Stdio::null())
            .stderr(Stdio::null()),
    );
    wait_online(&mut agent, || {
        site_status(hub.center_addr, pin, &owner(), &site).unwrap()
    });

    let stream = dial_site(hub.center_addr, pin, &owner(), &site).unwrap();
    stream.set_read_timeout(Some(DEADLINE)).unwrap();
    assert_eq!(round_trip(stream), RESPONSE);
}

#[test]
fn the_agent_refuses_an_invite_with_separate_hub_settings_or_plaintext_or_a_bad_invite() {
    // TEST-NET-1 is never routed, so an agent that dialled it would not pair either: only
    // what it prints tells a refusal from a failed dial.
    let fingerprint = "0".repeat(64);
    let invite = Invite {
        hub_agent: "192.0.2.1:9".parse().unwrap(),
        pin: CertPin::parse(&fingerprint).unwrap(),
        code: Code::parse("22222222").unwrap(),
    }
    .encode();
    let combined = "cannot be combined with";
    for (args, refusal) in [
        (vec!["--insecure-plaintext"], "--insecure-plaintext"),
        (vec!["--hub", "127.0.0.1:7700"], "--hub/SITELINK_HUB"),
        (
            vec!["--hub-fingerprint", &fingerprint],
            "--hub-fingerprint/SITELINK_HUB_FINGERPRINT",
        ),
        (
            vec!["--code", "33333333"],
            "--code/--code-file/SITELINK_CODE",
        ),
    ] {
        let printed = refused(agent_command().args(["--invite", &invite]).args(&args));
        assert!(
            printed.contains(&format!("{combined} {refusal}")),
            "{args:?}: {printed}"
        );
    }

    let printed = refused(
        agent_command()
            .env("SITELINK_INVITE", &invite)
            .env("SITELINK_CODE", "33333333"),
    );
    assert!(
        printed.contains(&format!("{combined} --code/--code-file/SITELINK_CODE")),
        "{printed}"
    );

    let v2 = invite.replace("sitelink://v1/", "sitelink://v2/");
    let printed = refused(agent_command().args(["--invite", &v2]));
    assert!(printed.contains("an invite is sitelink://v1/"), "{printed}");
}

/// What the agent run by `command` prints on stderr, once it exits with a failure.
fn refused(command: &mut Command) -> String {
    let mut agent = Running::spawn(command.stdout(Stdio::null()).stderr(Stdio::piped()));
    assert!(!agent.exit_status().success());
    let mut printed = String::new();
    agent
        .0
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut printed)
        .unwrap();
    printed
}

#[test]
fn an_agent_given_the_wrong_fingerprint_refuses_the_hub_and_the_site_never_serves() {
    let data = tempfile::tempdir().unwrap();
    let hub = HubProcess::start(data.path(), &[]);
    let pin = Some(&hub.fingerprint);
    let site = SiteId::new();
    let code = request_code(hub.center_addr, pin, &owner(), &site, TTL).unwrap();
    let gateway = gateway_stub();

    let wrong = "0".repeat(64);
    let mut refused = agent(
        hub.agent_addr,
        &code,
        gateway,
        &["--hub-fingerprint", &wrong],
    );

    assert!(!refused.exit_status().success());
    assert_eq!(
        site_status(hub.center_addr, pin, &owner(), &site).unwrap(),
        LinkState::Pending
    );
    let offline = dial_site(hub.center_addr, pin, &owner(), &site);
    assert!(
        matches!(offline, Err(LinkError::Refused(Refusal::Offline))),
        "{offline:?}"
    );
    // The refused agent never presented the code, so an agent that pins the hub still
    // pairs with it.
    let fingerprint = hub.fingerprint.to_string();
    let mut paired = agent(
        hub.agent_addr,
        &code,
        gateway,
        &["--hub-fingerprint", &fingerprint],
    );
    wait_online(&mut paired, || {
        site_status(hub.center_addr, pin, &owner(), &site).unwrap()
    });
}

#[test]
fn the_agent_will_not_talk_plaintext_unless_told_to() {
    let hub = Hub::bind("127.0.0.1:0", "127.0.0.1:0", owner()).unwrap();
    let site = SiteId::new();
    let code = request_code(hub.center_addr(), None, &owner(), &site, TTL).unwrap();

    let mut refused = agent(hub.agent_addr(), &code, gateway_stub(), &[]);

    assert!(!refused.exit_status().success());
    assert_eq!(hub.link_state(&site), Some(LinkState::Pending));
}

#[test]
fn the_agent_binary_serves_a_plaintext_hub_with_insecure_plaintext() {
    let hub = Hub::bind("127.0.0.1:0", "127.0.0.1:0", owner()).unwrap();
    let site = SiteId::new();
    let code = request_code(hub.center_addr(), None, &owner(), &site, TTL).unwrap();

    let mut agent = agent(
        hub.agent_addr(),
        &code,
        gateway_stub(),
        &["--insecure-plaintext"],
    );
    wait_online(&mut agent, || {
        site_status(hub.center_addr(), None, &owner(), &site).unwrap()
    });

    let stream = dial_site(hub.center_addr(), None, &owner(), &site).unwrap();
    stream.set_read_timeout(Some(DEADLINE)).unwrap();
    assert_eq!(round_trip(stream), RESPONSE);
}

#[test]
fn the_agent_refuses_plaintext_to_a_hub_off_loopback() {
    // TEST-NET-1 is never routed, so an agent that dialled it would not pair either: only
    // what it prints tells a refusal from a failed dial.
    let printed = refused(
        agent_command()
            .args(["--hub", "192.0.2.1:9"])
            .args(["--code", "22222222"])
            .arg("--insecure-plaintext"),
    );

    assert!(
        printed.contains("--insecure-plaintext talks only to a hub on this machine"),
        "{printed}"
    );
}

#[test]
fn the_hub_keeps_its_certificate_across_restarts_and_never_prints_its_key() {
    let data = tempfile::tempdir().unwrap();
    let first = HubProcess::start(data.path(), &[]);
    let fingerprint = first.fingerprint.clone();
    let mut output = first.stop();

    let again = HubProcess::start(data.path(), &[]);
    assert_eq!(
        again.fingerprint, fingerprint,
        "a restart changed the certificate"
    );
    output.extend(again.stop());

    let cert = data.path().join("hub-cert.pem");
    let key = data.path().join("hub-key.pem");
    let other_dir = tempfile::tempdir().unwrap();
    let given = HubProcess::start(
        other_dir.path(),
        &[
            "--tls-cert",
            cert.to_str().unwrap(),
            "--tls-key",
            key.to_str().unwrap(),
        ],
    );
    assert_eq!(
        given.fingerprint, fingerprint,
        "--tls-cert was not presented"
    );
    output.extend(given.stop());

    let key = std::fs::read_to_string(key).unwrap();
    for secret in key.lines().filter(|line| !line.starts_with("-----")) {
        assert!(
            output.iter().all(|line| !line.contains(secret)),
            "the hub printed its private key"
        );
    }
    assert!(output.iter().all(|line| !line.contains(OWNER)));
}

/// A stand-in for the shop gateway: it answers every connection's request with
/// `RESPONSE` and then closes it.
fn gateway_stub() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || {
        for conn in listener.incoming().map_while(Result::ok) {
            thread::spawn(move || answer(conn));
        }
    });
    addr
}

fn answer(mut conn: TcpStream) {
    let _ = conn.set_read_timeout(Some(DEADLINE));
    let mut request = Vec::new();
    let mut byte = [0];
    while !request.ends_with(b"\r\n\r\n") {
        match conn.read(&mut byte) {
            Ok(1) => request.push(byte[0]),
            _ => return,
        }
    }
    let _ = conn.write_all(RESPONSE.as_bytes());
}
