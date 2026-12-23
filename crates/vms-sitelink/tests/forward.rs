//! The whole loop: the center's HTTP/1.1 client on a `SiteForward`'s loopback port,
//! then the hub, the agent, `proxy_to`, and the shop's stand-in gateway.

mod support;

use std::io::{self, Read, Write};
use std::net::TcpStream;
use support::{
    Center, Gateway, PATIENCE, camera_list, frames, link, owner, pair_agent, send_json,
    video_gateway,
};
use vms_domain::SiteId;
use vms_sitelink::{Hub, SiteForward, forward_site};

fn open(forward: &SiteForward) -> Center {
    Center::over(TcpStream::connect(forward.local_addr()).expect("forward accepts"))
}

#[test]
fn a_request_through_the_forward_returns_the_gateways_response_intact() {
    let gateway = Gateway::serve(|path, out| send_json(out, &camera_list(path)));
    let (hub, _agent, site) = link(gateway.addr);
    let forward = forward_site(hub.center_addr(), owner(), site).expect("open forward");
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
    let forward = forward_site(hub.center_addr(), owner(), site).expect("open forward");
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
    let forward = forward_site(hub.center_addr(), owner(), site).expect("open forward");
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
    let forward = forward_site(hub.center_addr(), owner(), site).expect("open forward");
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
    let forward = forward_site(hub.center_addr(), owner(), site.clone()).expect("open forward");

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
