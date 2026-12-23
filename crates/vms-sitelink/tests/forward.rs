//! The whole loop: the center's HTTP/1.1 client on a `SiteForward`'s loopback port,
//! then the hub, the agent, `proxy_to`, and the shop's stand-in gateway.

mod support;

use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};
use support::{
    Center, Gateway, PATIENCE, camera_list, frames, identity, link, owner, pair_agent, send_json,
    tls_link, video_gateway,
};
use vms_domain::SiteId;
use vms_sitelink::{Hub, SiteForward, forward_site};

/// Large enough to cross every hop as hundreds of TLS records and to fill every socket
/// buffer on the way.
const LARGE: usize = 8 * 1024 * 1024;

fn open(forward: &SiteForward) -> Center<TcpStream> {
    let stream = TcpStream::connect(forward.local_addr()).expect("forward accepts");
    stream
        .set_read_timeout(Some(PATIENCE))
        .expect("read timeout");
    Center::over(stream)
}

#[test]
fn a_request_through_the_forward_returns_the_gateways_response_intact() {
    let gateway = Gateway::serve(|path, out| send_json(out, &camera_list(path)));
    let (hub, _agent, site) = link(gateway.addr);
    let forward = forward_site(hub.center_addr(), None, owner(), site).expect("open forward");
    let mut center = open(&forward);

    let head = center.get("/api/cameras");
    let body = center.body(&head);

    assert_eq!(head.status, 200);
    assert_eq!(head.header("content-type"), Some("application/json"));
    assert_eq!(
        String::from_utf8(body).expect("utf-8 body"),
        camera_list("/api/cameras")
    );
}

#[test]
fn a_chunked_stream_through_the_forward_arrives_complete_and_in_order() {
    let (gateway, center_has_frame) = video_gateway();
    let (hub, _agent, site) = link(gateway.addr);
    let forward = forward_site(hub.center_addr(), None, owner(), site).expect("open forward");
    let mut center = open(&forward);

    let head = center.get("/api/cameras/1/live");
    let received = center.stream(&center_has_frame);

    assert_eq!(head.status, 200);
    assert_eq!(head.header("transfer-encoding"), Some("chunked"));
    assert_eq!(received, frames());
}

#[test]
fn sequential_requests_on_one_forward_connection_are_both_served() {
    let gateway = Gateway::serve(|path, out| send_json(out, &camera_list(path)));
    let (hub, _agent, site) = link(gateway.addr);
    let forward = forward_site(hub.center_addr(), None, owner(), site).expect("open forward");
    let mut center = open(&forward);

    for path in ["/api/sites", "/api/cameras"] {
        let head = center.get(path);
        let body = center.body(&head);

        assert_eq!(head.status, 200, "{path}");
        assert_eq!(
            String::from_utf8(body).expect("utf-8 body"),
            camera_list(path)
        );
    }
    assert_eq!(gateway.connections_accepted(), 1);
}

#[test]
fn dropping_the_forward_closes_its_port() {
    let gateway = Gateway::serve(|path, out| send_json(out, &camera_list(path)));
    let (hub, _agent, site) = link(gateway.addr);
    let forward = forward_site(hub.center_addr(), None, owner(), site).expect("open forward");
    let addr = forward.local_addr();
    assert_eq!(open(&forward).get("/api/sites").status, 200);

    drop(forward);

    let dialed = TcpStream::connect_timeout(&addr, PATIENCE);
    assert!(dialed.is_err(), "{addr} still accepts");
}

#[test]
fn a_forward_ends_streams_while_its_site_is_offline_and_serves_once_it_pairs() {
    let gateway = Gateway::serve(|path, out| send_json(out, &camera_list(path)));
    let hub = Hub::bind("127.0.0.1:0", "127.0.0.1:0", owner()).expect("bind hub on loopback");
    let site = SiteId::new();
    let forward =
        forward_site(hub.center_addr(), None, owner(), site.clone()).expect("open forward");

    let mut refused = TcpStream::connect(forward.local_addr()).expect("forward accepts");
    refused
        .set_read_timeout(Some(PATIENCE))
        .expect("read timeout");
    refused
        .write_all(b"GET /api/sites HTTP/1.1\r\nHost: shop\r\n\r\n")
        .expect("send request");
    let read = refused.read(&mut [0; 64]).map_err(|e| e.kind());
    assert!(
        matches!(
            read,
            Ok(0) | Err(io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted)
        ),
        "{read:?}"
    );

    let _agent = pair_agent(&hub, &site, gateway.addr);
    let mut center = open(&forward);
    let head = center.get("/api/cameras");

    assert_eq!(head.status, 200);
    assert_eq!(
        String::from_utf8(center.body(&head)).expect("utf-8 body"),
        camera_list("/api/cameras")
    );
}

/// Bytes whose value depends on their position, so a dropped, doubled or moved byte
/// shows.
fn pattern(len: usize, seed: usize) -> Vec<u8> {
    (0..len).map(|i| ((i + seed) % 251) as u8).collect()
}

/// A stand-in gateway that sends back every byte on each connection, then ends its side.
fn echo_gateway() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind gateway");
    let addr = listener.local_addr().expect("gateway address");
    thread::spawn(move || {
        for mut conn in listener.incoming().flatten() {
            thread::spawn(move || {
                let mut out = conn.try_clone().expect("clone");
                let _ = io::copy(&mut conn, &mut out);
                let _ = out.shutdown(Shutdown::Write);
            });
        }
    });
    addr
}

/// Over TLS, the forward splices its plaintext port to TLS, the hub TLS to TLS, and the
/// agent TLS to the plaintext gateway.
fn open_tls(gateway: SocketAddr) -> (Hub, vms_sitelink::Agent, SiteForward) {
    let identity = identity();
    let (hub, agent, site) = tls_link(&identity, gateway);
    let pin = Some(identity.fingerprint().clone());
    let forward = forward_site(hub.center_addr(), pin, owner(), site).expect("open forward");
    (hub, agent, forward)
}

#[test]
fn a_large_response_crosses_every_tls_hop_byte_for_byte() {
    let body = pattern(LARGE, 0);
    let served = body.clone();
    let gateway = Gateway::serve(move |_, out| {
        write!(
            out,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
            served.len()
        )?;
        out.write_all(&served)
    });
    let (_hub, _agent, forward) = open_tls(gateway.addr);
    let mut center = open(&forward);

    let head = center.get("/api/cameras/1/live");
    let received = center.body(&head);

    assert_eq!(head.status, 200);
    assert_eq!(received.len(), body.len());
    assert!(received == body, "the body arrived changed");
}

#[test]
fn a_slow_reader_gets_the_whole_response_while_the_gateway_keeps_the_connection_open() {
    let body = pattern(2 * 1024 * 1024, 3);
    let response = [
        format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len()).as_bytes(),
        &body,
    ]
    .concat();
    let served = response.clone();
    let gateway = Gateway::serve(move |_, out| out.write_all(&served));
    let (_hub, _agent, forward) = open_tls(gateway.addr);
    let mut center = TcpStream::connect(forward.local_addr()).expect("forward accepts");
    center
        .set_read_timeout(Some(PATIENCE))
        .expect("read timeout");
    center
        .write_all(b"GET /api/cameras/1/live HTTP/1.1\r\nHost: shop\r\n\r\n")
        .expect("send request");

    // The center falls behind, so each hop writes the last of the response into a full
    // socket. The gateway then waits on the open connection for another request, so only
    // the hop itself can send those last bytes on once the socket drains.
    thread::sleep(Duration::from_millis(200));
    let mut received = vec![0; response.len()];
    for piece in received.chunks_mut(8 * 1024) {
        center.read_exact(piece).expect("read the response");
        thread::sleep(Duration::from_millis(1));
    }

    assert!(received == response, "the response arrived changed");
}

#[test]
fn both_directions_stream_at_once_through_every_tls_hop() {
    let (_hub, _agent, forward) = open_tls(echo_gateway());
    let mut center = TcpStream::connect(forward.local_addr()).expect("forward accepts");
    center
        .set_read_timeout(Some(PATIENCE))
        .expect("read timeout");
    let sent = pattern(LARGE, 7);

    // The upload is far larger than all the buffers on the way, so it finishes only if
    // the echo flows back while the upload is still being sent.
    let mut upload = center.try_clone().expect("clone");
    let uploading = thread::spawn({
        let sent = sent.clone();
        move || {
            upload.write_all(&sent).expect("upload");
            upload.shutdown(Shutdown::Write).expect("finish upload");
        }
    });
    let mut echoed = Vec::with_capacity(LARGE);
    center.read_to_end(&mut echoed).expect("read the echo");
    uploading.join().expect("upload thread");

    assert_eq!(echoed.len(), sent.len());
    assert!(echoed == sent, "the echo arrived changed");
}

#[test]
fn bytes_still_reach_the_gateway_while_its_stream_to_the_center_is_stuck() {
    // A gateway that sends without end and reports what it receives.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind gateway");
    let gateway = listener.local_addr().expect("gateway address");
    let sent = Arc::new(AtomicUsize::new(0));
    let (heard, gateway_heard) = mpsc::channel();
    thread::spawn({
        let sent = Arc::clone(&sent);
        move || {
            let (mut conn, _) = listener.accept().expect("accept");
            let mut flood = conn.try_clone().expect("clone");
            thread::spawn(move || {
                while flood.write_all(&[0; 64 * 1024]).is_ok() {
                    sent.fetch_add(1, Ordering::SeqCst);
                }
            });
            let mut buf = [0; 64];
            if let Ok(n) = conn.read(&mut buf) {
                let _ = heard.send(buf[..n].to_vec());
            }
        }
    });
    let (_hub, _agent, forward) = open_tls(gateway);
    let mut center = TcpStream::connect(forward.local_addr()).expect("forward accepts");

    // The center reads nothing, so the flood fills every socket and buffer on the way
    // back and then stops.
    let deadline = Instant::now() + PATIENCE;
    let mut last = 0;
    loop {
        thread::sleep(Duration::from_millis(200));
        let now = sent.load(Ordering::SeqCst);
        if now > 0 && now == last {
            break;
        }
        assert!(Instant::now() < deadline, "the flood never stopped");
        last = now;
    }
    center.write_all(b"ping").expect("send");

    let received = gateway_heard.recv_timeout(PATIENCE);
    assert_eq!(received.as_deref(), Ok(&b"ping"[..]));
}

#[test]
fn a_chunked_stream_crosses_every_tls_hop_complete_and_in_order() {
    let (gateway, center_has_frame) = video_gateway();
    let (_hub, _agent, forward) = open_tls(gateway.addr);
    let mut center = open(&forward);

    let head = center.get("/api/cameras/1/live");
    let received = center.stream(&center_has_frame);

    assert_eq!(head.status, 200);
    assert_eq!(received, frames());
}
