//! A client that comes back right after it left gets a stream, as from a real camera.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::time::Duration;

use vms_simulator::{SimConfig, SimServer};

fn describe(server: &SimServer) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let url = server.url(1, false);
    write!(
        stream,
        "DESCRIBE {url} RTSP/1.0\r\nCSeq: 1\r\nAccept: application/sdp\r\n\r\n"
    )
    .unwrap();
    let mut status = String::new();
    BufReader::new(stream).read_line(&mut status).unwrap();
    status.trim().to_string()
}

#[test]
fn a_client_can_come_back_while_the_last_stream_is_torn_down() {
    let server = SimServer::start(&SimConfig {
        port: 0,
        cameras: 1,
        width: 320,
        height: 180,
        ..SimConfig::default()
    })
    .unwrap();
    // The pauses land in every part of the teardown.
    for round in 0..60 {
        assert_eq!(describe(&server), "RTSP/1.0 200 OK", "round {round}");
        std::thread::sleep(Duration::from_millis(round % 20));
    }
}
