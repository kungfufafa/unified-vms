//! Runs the real `sitelink-hub` and `sitelink-agent` binaries on loopback and sends an HTTP
//! request from the center, through the hub and the agent, to a stand-in shop gateway.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};
use vms_domain::SiteId;
use vms_sitelink::{LinkState, OwnerToken, dial_site, request_code, site_status};

const OWNER: &str = "loopback-demo-owner-token";
const REQUEST: &[u8] = b"GET /x HTTP/1.1\r\nHost: s\r\nConnection: close\r\n\r\n";
const RESPONSE: &str = "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello";
/// Generous, so a slow CI machine does not fail the test. A hang still ends in a failure.
const DEADLINE: Duration = Duration::from_secs(30);

/// A child process that is killed when dropped, so a failed assertion never leaves it
/// running.
struct Running(Child);

impl Running {
    fn spawn(command: &mut Command) -> Self {
        Self(command.spawn().unwrap())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn a_center_request_reaches_the_shop_gateway_through_the_hub_and_agent_binaries() {
    let mut hub = Running::spawn(
        Command::new(env!("CARGO_BIN_EXE_sitelink-hub"))
            .args(["--agent-listen", "127.0.0.1:0"])
            .args(["--center-listen", "127.0.0.1:0"])
            .env("SITELINK_OWNER_TOKEN", OWNER)
            .stdout(Stdio::piped()),
    );
    let (agent_addr, center_addr) = printed_addrs(hub.0.stdout.take().unwrap());
    let owner = OwnerToken::parse(OWNER).unwrap();
    let site = SiteId::new();
    let code = request_code(center_addr, &owner, &site, Duration::from_secs(60)).unwrap();
    let gateway = gateway_stub();

    let mut agent = Running::spawn(
        Command::new(env!("CARGO_BIN_EXE_sitelink-agent"))
            .args(["--hub", &agent_addr.to_string()])
            .args(["--code", code.as_str()])
            .args(["--gateway", &gateway.to_string()])
            .stdout(Stdio::null()),
    );
    let deadline = Instant::now() + DEADLINE;
    loop {
        match site_status(center_addr, &owner, &site).unwrap() {
            LinkState::Online => break,
            state => {
                if let Some(status) = agent.0.try_wait().unwrap() {
                    panic!("the agent exited with {status} while the site was {state:?}");
                }
                assert!(
                    Instant::now() < deadline,
                    "the site was still {state:?} {DEADLINE:?} after the agent started"
                );
                thread::sleep(Duration::from_millis(50));
            }
        }
    }

    let mut stream = dial_site(center_addr, &owner, &site).unwrap();
    stream.set_read_timeout(Some(DEADLINE)).unwrap();
    stream.write_all(REQUEST).unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    assert_eq!(response, RESPONSE);
}

/// The `agent_addr=` and `center_addr=` lines the hub prints once it listens.
fn printed_addrs(stdout: ChildStdout) -> (SocketAddr, SocketAddr) {
    let (lines, printed) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if lines.send(line).is_err() {
                break;
            }
        }
    });
    let deadline = Instant::now() + DEADLINE;
    let (mut agent, mut center) = (None, None);
    while agent.is_none() || center.is_none() {
        let line = printed
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("the hub exits or stalls before printing both addresses");
        if let Some(addr) = line.strip_prefix("agent_addr=") {
            agent = Some(addr.parse().unwrap());
        } else if let Some(addr) = line.strip_prefix("center_addr=") {
            center = Some(addr.parse().unwrap());
        }
    }
    (agent.unwrap(), center.unwrap())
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
