//! An agent serving the shop's gateway over the tunnel with `proxy_to`. The gateway is
//! a stand-in HTTP/1.1 server on loopback, and the test plays the center.

mod support;

use std::io::Read;
use std::net::TcpListener;
use support::{
    Center, Gateway, PATIENCE, camera_list, frames, identity, link, owner, send_json, tls_link,
    video_gateway,
};
use vms_domain::SiteId;
use vms_sitelink::{Hub, Wire, dial_site};

fn dial(hub: &Hub, site: &SiteId) -> Center<Wire> {
    let stream = dial_site(hub.center_addr(), None, &owner(), site).expect("site is online");
    stream
        .set_read_timeout(Some(PATIENCE))
        .expect("read timeout");
    Center::over(stream)
}

#[test]
fn a_request_reaches_the_gateway_and_its_response_returns_intact() {
    let gateway = Gateway::serve(|path, out| send_json(out, &camera_list(path)));
    let (hub, _agent, site) = link(gateway.addr);
    let mut center = dial(&hub, &site);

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
fn a_chunked_stream_arrives_chunk_by_chunk_complete_and_in_order() {
    let (gateway, center_has_frame) = video_gateway();
    let (hub, _agent, site) = link(gateway.addr);
    let mut center = dial(&hub, &site);

    let head = center.get("/api/cameras/1/live");
    let received = center.stream(&center_has_frame);

    assert_eq!(head.status, 200);
    assert_eq!(head.header("transfer-encoding"), Some("chunked"));
    assert_eq!(received, frames());
}

#[test]
fn sequential_requests_on_one_tunnel_connection_share_one_gateway_connection() {
    let gateway = Gateway::serve(|path, out| send_json(out, &camera_list(path)));
    let (hub, _agent, site) = link(gateway.addr);
    let mut center = dial(&hub, &site);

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
fn a_gateway_that_is_down_closes_the_center_stream() {
    let down = TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .expect("a free port");
    let (hub, _agent, site) = link(down);
    let mut center = dial_site(hub.center_addr(), None, &owner(), &site).expect("site is online");
    center
        .set_read_timeout(Some(PATIENCE))
        .expect("read timeout");

    let read = center.read(&mut [0; 64]).map_err(|e| e.kind());

    assert_eq!(read, Ok(0));
}

#[test]
fn a_request_through_a_tls_hub_returns_the_gateways_response_intact() {
    let gateway = Gateway::serve(|path, out| send_json(out, &camera_list(path)));
    let identity = identity();
    let (hub, _agent, site) = tls_link(&identity, gateway.addr);
    let pin = Some(identity.fingerprint());
    let stream = dial_site(hub.center_addr(), pin, &owner(), &site).expect("site is online");
    stream
        .set_read_timeout(Some(PATIENCE))
        .expect("read timeout");
    let mut center = Center::over(stream);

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
