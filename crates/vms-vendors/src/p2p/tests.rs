use super::fake::{DEVICE_LOCAL, FAST, Fake, PASSWORD, SALT, SERIAL, Setup, TEST_KEY};
use super::handshake::{
    INFO_IV, Reply, aes_ofb, decrypt_address, device_auth, device_info, encrypt_address,
    inverted_address, password_key,
};
use super::ptcp::{Counters, SYN, WINDOW, be32};
use super::*;
use crate::net::read_datagram;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::io::{Read, Write};
use std::net::UdpSocket;

fn admin(password: &str) -> DeviceCredential {
    DeviceCredential::new("admin", password)
}

/// Sends text through the tunnel's video port and returns what comes back.
fn echo(tunnel: &Tunnel, text: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", tunnel.rtsp_port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream.write_all(text.as_bytes()).unwrap();
    let mut buf = vec![0u8; text.len()];
    stream.read_exact(&mut buf).unwrap();
    String::from_utf8(buf).unwrap()
}

/// `size` bytes of lower-case text that differ from one connection to the next.
fn text(size: usize, seed: u8) -> String {
    (0..size)
        .map(|i| char::from(b'a' + ((i * 7 + usize::from(seed)) % 26) as u8))
        .collect()
}

/// Waits up to five seconds for `done`.
fn eventually(done: impl Fn() -> bool) -> bool {
    let until = Instant::now() + Duration::from_secs(5);
    while !done() {
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    true
}

fn closed(port: u16) -> bool {
    TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err()
}

/// Whether the other end of `stream` closed: end of stream or a reset, not a timeout.
fn ended(stream: &mut TcpStream) -> bool {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut buf = [0u8; 64];
    match stream.read(&mut buf) {
        Ok(n) => n == 0,
        Err(e) => !matches!(
            e.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
        ),
    }
}

fn register(tunnel: &Arc<Tunnel>) -> Device {
    let device = Device::new(SiteId::new(), "Test", Vendor::Imou, SERIAL);
    tunnels().lock().insert(tunnel_key(&device), tunnel.clone());
    device
}

#[test]
fn missing_or_incomplete_profile_cannot_start_a_vendor_session() {
    use vms_security::{MemorySecretStore, SecretStore};
    let store = MemorySecretStore::default();
    assert!(Service::from_store(&store).is_err());
    store
        .put(
            &CredentialRef::from_raw("unified-vms/auth/easy4ip-service"),
            &DeviceCredential::new("synthetic", "fixture"),
        )
        .unwrap();
    assert!(Service::from_store(&store).is_err());
    store
        .put(
            &CredentialRef::from_raw("unified-vms/auth/easy4ip-info"),
            &DeviceCredential::new("info", std::str::from_utf8(TEST_KEY).unwrap()),
        )
        .unwrap();
    assert!(Service::from_store(&store).is_ok());
}

#[test]
fn a_saved_profile_can_start_p2p_and_an_unusable_one_is_not_kept() {
    use vms_security::{MemorySecretStore, SecretStore};
    let store = MemorySecretStore::default();
    let identity = DeviceCredential::new("synthetic", "fixture");
    let kept = || {
        [SERVICE_REF, INFO_REF]
            .map(|name| store.get(&CredentialRef::from_raw(name)).unwrap().is_some())
    };
    let key = |text: &str| SecretString::new(text);
    let good = std::str::from_utf8(TEST_KEY).unwrap();
    assert!(save_p2p_profile(&store, &identity, &key("too short")).is_err());
    assert!(save_p2p_profile(&store, &DeviceCredential::new("", "x"), &key(good)).is_err());
    assert_eq!(kept(), [false, false]);
    save_p2p_profile(&store, &identity, &key(good)).unwrap();
    assert!(Service::from_store(&store).is_ok());
    remove_p2p_profile(&store).unwrap();
    assert_eq!(kept(), [false, false]);
}

#[test]
fn an_unprovisioned_host_opens_no_tunnel() {
    if p2p_available() {
        return;
    }
    let device = Device::new(SiteId::new(), "Test", Vendor::Imou, "TESTNOPROFILE1");
    let e = tunnel(&device).err().unwrap();
    assert!(matches!(e, VmsError::UnsupportedCapability { .. }), "{e:?}");
    assert_eq!(local_rtsp_port(&device), None);
    assert_eq!(p2p_report(&device), None);
}

#[test]
fn discarding_an_unsaved_tunnel_releases_the_listeners() {
    let server = Fake::new(Setup::default());
    let device = Device::new(SiteId::new(), "Test", Vendor::Imou, "TESTDRAFT1");
    let tunnel = Tunnel::open(&device.host, server.service.clone(), FAST).unwrap();
    let ports = [tunnel.http_port, tunnel.rtsp_port];
    let observer = Arc::downgrade(&tunnel);
    tunnels().lock().insert(tunnel_key(&device), tunnel);
    let other = Device::new(SiteId::new(), "Another draft", Vendor::Imou, &device.host);
    discard_p2p_draft(&other);
    assert_eq!(local_rtsp_port(&device), Some(ports[1]));
    assert_eq!(local_rtsp_port(&other), None);
    discard_p2p_draft(&device);
    assert!(observer.upgrade().is_none());
    assert_eq!(local_rtsp_port(&device), None);
    for port in ports {
        assert!(eventually(|| closed(port)));
    }
}

#[test]
fn discarding_a_draft_ends_its_connections_and_session() {
    let fake = Fake::new(Setup::default());
    let tunnel = fake.tunnel(FAST);
    tunnel.connect(&admin("anything"), None).unwrap();
    let device = register(&tunnel);
    let mut stream = TcpStream::connect(("127.0.0.1", tunnel.rtsp_port)).unwrap();
    stream.write_all(b"play").unwrap();
    let mut buf = [0u8; 4];
    stream.read_exact(&mut buf).unwrap();
    let session = Arc::downgrade(tunnel.state.lock().session.as_ref().unwrap());
    let ports = [tunnel.rtsp_port, tunnel.http_port];
    let observer = Arc::downgrade(&tunnel);
    drop(tunnel);

    discard_p2p_draft(&device);
    assert!(ended(&mut stream));
    // The session's reader and the connection's thread let go of it.
    assert!(eventually(|| session.upgrade().is_none()));
    assert!(observer.upgrade().is_none());
    for port in ports {
        assert!(eventually(|| closed(port)));
    }
}

// Expected values come from the reference implementation's formulas, computed with
// Python's hashlib and `openssl enc -aes-256-ofb`.
#[test]
fn password_hash_address_encryption_and_sign_in_match_the_reference() {
    let key = password_key("admin", PASSWORD, SALT);
    assert_eq!(key, "973C87D5F92A541CF69F390299A1F992");
    assert_eq!(
        password_key("admin", PASSWORD, ""),
        "9ACE3E2444501E248F856609D162F090"
    );
    let local = encrypt_address(&key, "123456789", "127.0.0.1:50123");
    assert_eq!(local, "gNiLFI+J4mBA6fPH9ITA");
    assert_eq!(
        decrypt_address(&key, "123456789", &local).as_deref(),
        Some("127.0.0.1:50123")
    );
    let auth = device_auth("admin", &key, "123456789", SALT, &local, 1_700_000_000);
    assert_eq!(
        auth,
        format!(
            "<CreateDate>1700000000</CreateDate>\
             <DevAuth>w0/Jiu6cQsgZzUiXNTyy27wDYhOvp8BnoU2+WOMWFjQ=</DevAuth>\
             <Nonce>123456789</Nonce><RandSalt>{SALT}</RandSalt><UserName>admin</UserName>"
        )
    );
    assert!(!device_auth("admin", &key, "1", "", "", 1).contains("RandSalt"));
}

#[test]
fn device_info_is_decrypted_and_garbage_means_no_info() {
    let key = SecretString::new(std::str::from_utf8(TEST_KEY).unwrap());
    let mut data = format!(r#"{{"httpport":80,"rtspport":554,"randsalt":"{SALT}"}}"#).into_bytes();
    aes_ofb(TEST_KEY, INFO_IV, &mut data);
    let info = device_info(&STANDARD.encode(data), &key);
    assert_eq!(
        info,
        DeviceInfo {
            salt: SALT.into(),
            rtsp_port: Some(554),
            http_port: Some(80)
        }
    );
    for invalid in ["", "not base64!", "AAAAAAAA"] {
        assert_eq!(device_info(invalid, &key), DeviceInfo::default());
    }
}

#[test]
fn ptcp_counts_bytes_and_packets_like_the_reference() {
    let mut c = Counters::default();
    let syn = c.packet(SYN);
    assert_eq!(&syn[..4], b"PTCP");
    assert_eq!(be32(&syn, 12), Some(0x0002_FFFF));
    let ack = c.packet(&[]);
    assert_eq!((be32(&ack, 4), be32(&ack, 16)), (Some(4), Some(1)));
    assert_eq!(be32(&ack, 12), Some(0x0000_FFFF));
    let beat = c.packet(&[0x13, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(be32(&beat, 12), Some(0x0000_FFFF));
    let next = c.packet(&[]);
    assert_eq!(
        (be32(&next, 4), be32(&next, 12)),
        (Some(16), Some(0x0000_FFFE))
    );
    assert_eq!(c.accept(b"not ptcp at all, just noise.."), None);
    // A notice with a flagged packet id takes no room in the byte stream.
    let mut notice = Counters::default().packet(b"\x0a\x00\x08\xec\0\0\0\0\0\x0f\0");
    notice[12] = 0x01;
    assert_eq!(c.accept(&notice), Some(&[][..]));
    assert_eq!(c.recv, 0);
    let mut peer = Counters {
        id: 7,
        ..Counters::default()
    };
    let beat = peer.packet(b"\x13\0\0\0");
    let body = c.accept(&beat).map(<[u8]>::to_vec);
    assert_eq!(body.as_deref(), Some(&b"\x13\0\0\0"[..]));
    assert_eq!((c.recv, c.rmid), (4, 7));
    // The same body sent again adds nothing to the stream.
    assert_eq!(c.accept(&beat), Some(&[][..]));
    assert_eq!(c.recv, 4);
}

#[test]
fn hole_punch_addresses_are_bit_inverted() {
    assert_eq!(
        inverted_address("1.2.3.4:554".parse().unwrap()),
        [!0x02, !0x2a, !1, !2, !3, !4]
    );
}

#[test]
fn a_read_that_times_out_as_a_datagram_arrives_loses_nothing() {
    // Short waits and busy cores make the timeout and the arrival meet often.
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    socket
        .set_read_timeout(Some(Duration::from_millis(1)))
        .unwrap();
    let to = socket.local_addr().unwrap();
    let sent = 1500;
    let busy = AtomicBool::new(true);
    let received = std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                let mut x = 0u64;
                while busy.load(Ordering::Relaxed) {
                    x = std::hint::black_box(x.wrapping_add(1));
                }
            });
        }
        scope.spawn(|| {
            let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
            for i in 0..sent {
                sender.send_to(&[1; 600], to).unwrap();
                std::thread::sleep(Duration::from_micros(200 + (i * 7919 % 1700)));
            }
        });
        let (mut received, mut buf) = (0, [0u8; 2048]);
        let deadline = Instant::now() + Duration::from_secs(15);
        while received < sent && Instant::now() < deadline {
            if read_datagram(&socket, &mut buf).is_ok() {
                received += 1;
            }
        }
        busy.store(false, Ordering::Relaxed);
        received
    });
    assert_eq!(received, sent);
}

/// Windows reports an earlier datagram's "port unreachable" answer as an error of the next
/// read. It must not stand in the way of the datagrams that follow.
#[test]
fn an_unreachable_port_does_not_block_later_datagrams() {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let gone = UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let _ = socket.set_read_timeout(Some(Duration::from_millis(200)));
    for _ in 0..3 {
        socket.send_to(b"to a closed port", gone).unwrap();
    }
    std::thread::sleep(Duration::from_millis(100));
    let peer = UdpSocket::bind("127.0.0.1:0").unwrap();
    peer.send_to(b"hello", socket.local_addr().unwrap())
        .unwrap();
    let closed = AtomicBool::new(false);
    let stop = Stop {
        closed: &closed,
        cancel: None,
    };
    let mut buf = [0u8; 64];
    let deadline = Instant::now() + Duration::from_secs(2);
    let n = handshake::recv(&socket, &mut buf, deadline, stop).unwrap();
    assert_eq!(n.map(|n| &buf[..n]), Some(&b"hello"[..]));
}

#[test]
fn a_device_that_asks_for_the_password_is_reached_directly() {
    let fake = Fake::new(Setup {
        password: Some(PASSWORD),
        ..Setup::default()
    });
    let tunnel = fake.tunnel(FAST);
    tunnel.connect(&admin(PASSWORD), None).unwrap();
    let channel = format!("/device/{SERIAL}/p2p-channel");
    // Once without the password (refused), once with it.
    assert_eq!(fake.requests(&channel), 2);
    assert!(!tunnel.has_web_port());
    assert_eq!(echo(&tunnel, "describe rtsp"), "DESCRIBE RTSP");
    // A second connection shares the session.
    assert_eq!(echo(&tunnel, "options"), "OPTIONS");
    assert_eq!(fake.requests(&channel), 2);
    let report = tunnel.health.report();
    assert_eq!(
        (report.stage, report.route, report.attempts),
        (P2pStage::Connected, Some(P2pRoute::Direct), 2)
    );
}

#[test]
fn a_device_without_channel_sign_in_needs_no_password_for_the_tunnel() {
    let fake = Fake::new(Setup::default());
    let tunnel = fake.tunnel(FAST);
    tunnel.connect(&admin("anything"), None).unwrap();
    assert_eq!(fake.requests(&format!("/device/{SERIAL}/p2p-channel")), 1);
    assert_eq!(echo(&tunnel, "play"), "PLAY");
}

#[test]
fn a_device_with_an_empty_salt_is_signed_in_without_one() {
    let fake = Fake::new(Setup {
        password: Some(PASSWORD),
        salt: "",
        ..Setup::default()
    });
    let tunnel = fake.tunnel(FAST);
    tunnel.connect(&admin(PASSWORD), None).unwrap();
    assert_eq!(echo(&tunnel, "teardown"), "TEARDOWN");
}

#[test]
fn an_answer_to_an_earlier_request_is_not_taken_for_the_next() {
    let fake = Fake::new(Setup {
        twice: true,
        password: Some(PASSWORD),
        ..Setup::default()
    });
    let tunnel = fake.tunnel(FAST);
    tunnel.connect(&admin(PASSWORD), None).unwrap();
    assert_eq!(echo(&tunnel, "twice"), "TWICE");
    assert_eq!(tunnel.health.report().attempts, 2);
    // The repeated channel answer reaches the punch socket first and isn't taken for the
    // device's.
    assert!(fake.requests("punch answer") > 0);
    assert_eq!(fake.requests("punch answer to something else"), 0);
}

#[test]
fn lost_service_answers_are_asked_again_without_leaving_the_direct_path() {
    let fake = Fake::new(Setup {
        lost_answers: Some(("/online/p2psrv/SN123", 3)),
        ..Setup::default()
    });
    let tunnel = fake.tunnel(FAST);
    tunnel.connect(&admin("anything"), None).unwrap();
    // Three tries in the first attempt, then one more in the second.
    assert_eq!(fake.requests(&format!("/online/p2psrv/{SERIAL}")), 4);
    let report = tunnel.health.report();
    assert_eq!((report.route, report.attempts), (Some(P2pRoute::Direct), 2));
}

#[test]
fn a_lost_channel_answer_is_asked_again_in_the_same_attempt() {
    let fake = Fake::new(Setup {
        lost_answers: Some(("/device/SN123/p2p-channel", 1)),
        ..Setup::default()
    });
    let tunnel = fake.tunnel(FAST);
    tunnel.connect(&admin("anything"), None).unwrap();
    assert_eq!(fake.requests(&format!("/device/{SERIAL}/p2p-channel")), 2);
    assert_eq!(tunnel.health.report().attempts, 1);
    assert_eq!(echo(&tunnel, "again"), "AGAIN");
}

#[test]
fn a_password_goes_out_once_per_attempt_when_its_answer_is_lost() {
    let fake = Fake::new(Setup {
        password: Some(PASSWORD),
        lost_answers: Some(("/device/SN123/p2p-channel", usize::MAX)),
        ..Setup::default()
    });
    let tunnel = fake.tunnel(FAST);
    tunnel.state.lock().signs = true;
    let failed = tunnel.connect(&admin("wrong"), None).unwrap_err();
    assert_eq!(failed.device_problem(), DeviceProblem::Unreachable);
    assert_eq!(tunnel.health.report().attempts, 2);
    assert_eq!(fake.requests(&format!("/device/{SERIAL}/p2p-channel")), 2);
}

#[test]
fn a_password_is_not_sent_while_the_salt_is_unknown() {
    // All answers of the unsigned attempt and of the first signed one are lost.
    let fake = Fake::new(Setup {
        password: Some(PASSWORD),
        lost_answers: Some(("/info/device/SN123", 6)),
        ..Setup::default()
    });
    let tunnel = fake.tunnel(FAST);
    tunnel.connect(&admin(PASSWORD), None).unwrap();
    assert_eq!(tunnel.health.report().attempts, 3);
    assert_eq!(fake.requests(&format!("/device/{SERIAL}/p2p-channel")), 2);
    assert_eq!(echo(&tunnel, "salted"), "SALTED");
}

#[test]
fn a_punched_path_that_carries_nothing_moves_the_tunnel_to_the_relay() {
    let fake = Fake::new(Setup {
        direct: false,
        ..Setup::default()
    });
    let tunnel = fake.tunnel(FAST);
    tunnel.connect(&admin("anything"), None).unwrap();
    assert_eq!(echo(&tunnel, "relayed"), "RELAYED");
    let report = tunnel.health.report();
    assert_eq!((report.route, report.attempts), (Some(P2pRoute::Relay), 2));
}

#[test]
fn the_relay_carries_the_session_when_the_hole_punch_gets_no_answer() {
    let fake = Fake::new(Setup {
        punch: false,
        ..Setup::default()
    });
    let tunnel = fake.tunnel(FAST);
    tunnel.connect(&admin("anything"), None).unwrap();
    assert_eq!(echo(&tunnel, "setup"), "SETUP");
    assert_eq!(tunnel.health.report().route, Some(P2pRoute::Relay));
}

#[test]
fn a_service_cannot_send_the_app_to_an_address_that_is_not_public() {
    let reply = |address: &str| Reply {
        code: 200,
        cseq: None,
        body: format!("<body><Agent>{address}</Agent></body>"),
    };
    let service: SocketAddr = "8.8.8.8:8800".parse().unwrap();
    for bad in ["127.0.0.1:554", "192.168.1.108:554", "169.254.169.254:80"] {
        assert!(reply(bad).address("Agent", service).is_err(), "{bad}");
    }
    let public = "8.8.4.4:8800";
    let to = reply(public).address("Agent", service).unwrap();
    assert_eq!(to, public.parse().unwrap());
}

#[test]
fn a_lost_setup_body_is_sent_again_on_the_direct_path() {
    // The device's signature is asked for and given, shown to the device and accepted, and the
    // link is confirmed.
    for kind in [0x17, 0x18, 0x19, 0x1a, 0x1b] {
        let fake = Fake::new(Setup {
            lost_setup: Some((kind, 1)),
            ..Setup::default()
        });
        let tunnel = fake.tunnel(FAST);
        tunnel.connect(&admin("anything"), None).unwrap();
        assert_eq!(echo(&tunnel, "play"), "PLAY", "{kind:#x} lost");
        let report = tunnel.health.report();
        assert_eq!(
            (report.route, report.attempts),
            (Some(P2pRoute::Direct), 1),
            "{kind:#x} lost"
        );
    }
}

#[test]
fn a_refused_password_is_sent_once_until_it_changes() {
    let fake = Fake::new(Setup {
        password: Some(PASSWORD),
        ..Setup::default()
    });
    let timing = Timing {
        backoff: Duration::from_millis(50),
        backoff_max: Duration::from_millis(50),
        ..FAST
    };
    let tunnel = fake.tunnel(timing);
    let wrong = admin("Wrong-Password-1");
    let channel = format!("/device/{SERIAL}/p2p-channel");
    for _ in 0..3 {
        assert_eq!(
            tunnel.connect(&wrong, None).unwrap_err().device_problem(),
            DeviceProblem::CredentialsRejected { tries_left: None }
        );
        // Long past the wait after a failure: a refusal stands until the password changes.
        std::thread::sleep(Duration::from_millis(100));
    }
    // One request without the password, one with the wrong one, then nothing more.
    assert_eq!(fake.requests(&channel), 2);
    let report = tunnel.health.report();
    assert_eq!(
        (report.stage, report.last_problem),
        (P2pStage::SignIn, Some("credentials_rejected"))
    );
    // A check a person asks for sends it once more.
    assert!(tunnel.check(&wrong, None).is_err());
    assert_eq!(fake.requests(&channel), 3);
    tunnel.connect(&admin(PASSWORD), None).unwrap();
    assert_eq!(echo(&tunnel, "ok"), "OK");
}

#[test]
fn an_unknown_serial_is_reported_as_offline() {
    let fake = Fake::new(Setup::default());
    let tunnel = Tunnel::open("OTHER", fake.service.clone(), FAST).unwrap();
    let e = tunnel.connect(&admin("x"), None).unwrap_err();
    assert_eq!(e.device_problem(), DeviceProblem::Unreachable);
    assert!(e.to_string().contains("not online"));
    // The service's answer stands: the relay isn't tried.
    assert_eq!(fake.requests("/online/p2psrv/OTHER"), 1);
    assert_eq!(tunnel.health.report().stage, P2pStage::Device);
}

#[test]
fn a_silent_service_is_reported_at_the_first_stage() {
    let fake = Fake::new(Setup {
        answers: false,
        ..Setup::default()
    });
    let tunnel = fake.tunnel(Timing {
        step: Duration::from_millis(300),
        ..FAST
    });
    let began = Instant::now();
    let e = tunnel.connect(&admin("x"), None).unwrap_err();
    assert_eq!(e.device_problem(), DeviceProblem::Unreachable);
    assert!(
        e.to_string()
            .contains("Could not reach the Dahua P2P service")
    );
    assert!(began.elapsed() < Duration::from_secs(3));
    let report = tunnel.health.report();
    assert_eq!(
        (report.stage, report.last_problem, report.attempts),
        (P2pStage::Service, Some("unreachable"), 2)
    );
    // Nothing reached the device, so nothing about it was asked.
    assert_eq!(fake.requests(&format!("/online/p2psrv/{SERIAL}")), 0);
}

#[test]
fn lost_repeated_and_reordered_packets_arrive_intact() {
    let fake = Fake::new(Setup {
        lose: 7,
        repeat: 5,
        reorder: 4,
        ..Setup::default()
    });
    let tunnel = fake.tunnel(FAST);
    tunnel.connect(&admin("anything"), None).unwrap();
    let sent = text(150_000, 1);
    assert_eq!(echo(&tunnel, &sent), sent.to_ascii_uppercase());
    let packets = tunnel.health.report().packets;
    assert!(packets.resent > 0, "{packets:?}");
    assert!(packets.duplicates > 0, "{packets:?}");
    assert!(packets.out_of_order > 0, "{packets:?}");
}

#[test]
fn a_link_where_every_datagram_arrives_twice_carries_the_stream() {
    let fake = Fake::new(Setup {
        repeat: 1,
        ..Setup::default()
    });
    let tunnel = fake.tunnel(FAST);
    tunnel.connect(&admin("anything"), None).unwrap();
    let sent = text(20_000, 2);
    assert_eq!(echo(&tunnel, &sent), sent.to_ascii_uppercase());
    assert_eq!(tunnel.health.report().route, Some(P2pRoute::Direct));
}

#[test]
fn several_connections_share_the_session_at_once() {
    let fake = Fake::new(Setup {
        lose: 11,
        repeat: 9,
        reorder: 6,
        ..Setup::default()
    });
    let tunnel = fake.tunnel(FAST);
    tunnel.connect(&admin("anything"), None).unwrap();
    let port = tunnel.rtsp_port;
    let streams: Vec<_> = (0..4u8)
        .map(|seed| {
            std::thread::spawn(move || {
                let sent = text(40_000, seed);
                let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(10)))
                    .unwrap();
                stream.write_all(sent.as_bytes()).unwrap();
                let mut back = vec![0u8; sent.len()];
                stream.read_exact(&mut back).unwrap();
                back == sent.to_ascii_uppercase().into_bytes()
            })
        })
        .collect();
    for stream in streams {
        assert!(stream.join().unwrap());
    }
    assert_eq!(fake.requests(&format!("/device/{SERIAL}/p2p-channel")), 1);
}

#[test]
fn a_device_that_goes_away_mid_stream_comes_back_for_the_next_connection() {
    let fake = Fake::new(Setup::default());
    let tunnel = fake.tunnel(FAST);
    tunnel.connect(&admin("anything"), None).unwrap();
    let mut stream = TcpStream::connect(("127.0.0.1", tunnel.rtsp_port)).unwrap();
    stream.write_all(b"play").unwrap();
    let mut buf = [0u8; 4];
    stream.read_exact(&mut buf).unwrap();

    fake.gone.store(true, Ordering::SeqCst);
    assert!(ended(&mut stream));
    let report = tunnel.health.report();
    assert_eq!(
        (report.stage, report.route, report.last_problem),
        (P2pStage::Lost, None, Some("unreachable"))
    );
    // Away: the next connection finds the device offline.
    let e = tunnel.connect(&admin("anything"), None).unwrap_err();
    assert!(e.to_string().contains("not online"), "{e}");
    assert_eq!(tunnel.health.report().stage, P2pStage::Device);

    fake.gone.store(false, Ordering::SeqCst);
    std::thread::sleep(FAST.backoff);
    assert_eq!(echo(&tunnel, "back"), "BACK");
    let report = tunnel.health.report();
    assert_eq!((report.stage, report.reconnects), (P2pStage::Connected, 1));
}

#[test]
fn failed_handshakes_wait_longer_each_time_and_a_success_resets_the_wait() {
    let fake = Fake::new(Setup::default());
    // Waits long enough that a busy machine doesn't blur one into the next.
    let timing = Timing {
        backoff: Duration::from_secs(1),
        backoff_max: Duration::from_secs(4),
        ..FAST
    };
    let tunnel = fake.tunnel(timing);
    let offline = format!("/probe/device/{SERIAL}");
    let attempt = || tunnel.connect(&admin("anything"), None);
    fake.gone.store(true, Ordering::SeqCst);

    assert!(attempt().is_err());
    assert_eq!(fake.requests(&offline), 1);
    // Within the first wait: the failure is answered without asking again.
    assert!(attempt().is_err());
    assert_eq!(fake.requests(&offline), 1);
    std::thread::sleep(timing.backoff);
    assert!(attempt().is_err());
    assert_eq!(fake.requests(&offline), 2);
    // The second failure in a row waits twice as long.
    std::thread::sleep(timing.backoff);
    assert!(attempt().is_err());
    assert_eq!(fake.requests(&offline), 2);
    std::thread::sleep(timing.backoff);
    fake.gone.store(false, Ordering::SeqCst);
    attempt().unwrap();
    assert_eq!(fake.requests(&offline), 3);

    // After a success the first failure waits the shortest time again.
    fake.gone.store(true, Ordering::SeqCst);
    assert!(eventually(|| tunnel.health.report().stage == P2pStage::Lost));
    assert!(attempt().is_err());
    assert_eq!(fake.requests(&offline), 4);
    std::thread::sleep(timing.backoff);
    assert!(attempt().is_err());
    assert_eq!(fake.requests(&offline), 5);
}

#[test]
fn a_cancel_stops_the_handshake_and_its_requests() {
    let fake = Fake::new(Setup {
        answers: false,
        ..Setup::default()
    });
    // Live waits: the handshake would take seconds without the cancel.
    let tunnel = fake.tunnel(Timing::LIVE);
    let cancel = Arc::new(AtomicBool::new(false));
    let handshake = {
        let (tunnel, cancel) = (tunnel.clone(), cancel.clone());
        std::thread::spawn(move || tunnel.connect(&admin("x"), Some(&cancel)))
    };
    assert!(eventually(|| fake.all_requests() > 0));
    let cancelled = Instant::now();
    cancel.store(true, Ordering::SeqCst);
    assert_eq!(handshake.join().unwrap(), Err(VmsError::Cancelled));
    assert!(cancelled.elapsed() < Duration::from_secs(1));
    let asked = fake.all_requests();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(fake.all_requests(), asked);
    // A cancel says nothing about the device.
    assert_eq!(tunnel.health.report().last_problem, None);
}

#[test]
fn discarding_a_draft_stops_its_handshake() {
    let fake = Fake::new(Setup {
        answers: false,
        ..Setup::default()
    });
    let tunnel = fake.tunnel(Timing::LIVE);
    let device = register(&tunnel);
    let ports = [tunnel.rtsp_port, tunnel.http_port];
    let observer = Arc::downgrade(&tunnel);
    let handshake = std::thread::spawn(move || tunnel.connect(&admin("x"), None));
    assert!(eventually(|| fake.all_requests() > 0));
    let discarded = Instant::now();
    discard_p2p_draft(&device);
    assert_eq!(handshake.join().unwrap(), Err(VmsError::Cancelled));
    assert!(discarded.elapsed() < Duration::from_secs(1));
    assert!(observer.upgrade().is_none());
    for port in ports {
        assert!(eventually(|| closed(port)));
    }
}

#[test]
fn a_device_that_stops_acknowledging_holds_up_the_sender() {
    let fake = Fake::new(Setup::default());
    let tunnel = fake.tunnel(FAST);
    tunnel.connect(&admin("anything"), None).unwrap();
    let mut stream = TcpStream::connect(("127.0.0.1", tunnel.rtsp_port)).unwrap();
    stream.write_all(b"open").unwrap();
    let mut buf = [0u8; 4];
    stream.read_exact(&mut buf).unwrap();
    let before = tunnel.health.report().packets.sent;

    fake.gone.store(true, Ordering::SeqCst);
    let writer = {
        let mut stream = stream.try_clone().unwrap();
        std::thread::spawn(move || {
            let chunk = vec![b'x'; 64 << 10];
            for _ in 0..256 {
                if stream.write_all(&chunk).is_err() {
                    break;
                }
            }
        })
    };
    std::thread::sleep(Duration::from_millis(300));
    // 16 MiB would take over 13,000 bodies; the window lets a few hundred out.
    let sent = tunnel.health.report().packets.sent - before;
    assert!(sent as usize <= WINDOW / 500, "{sent} bodies sent");
    assert!(ended(&mut stream));
    writer.join().unwrap();
}

#[test]
fn a_reader_that_stopped_reading_is_closed_and_the_others_go_on() {
    let fake = Fake::new(Setup::default());
    let tunnel = fake.tunnel(FAST);
    tunnel.connect(&admin("anything"), None).unwrap();
    let mut stuck = TcpStream::connect(("127.0.0.1", tunnel.rtsp_port)).unwrap();
    // Every byte comes back, and nobody reads it.
    let chunk = vec![b'x'; 64 << 10];
    let mut sent = 0;
    let began = Instant::now();
    while sent < 64 << 20 && stuck.write_all(&chunk).is_ok() {
        sent += chunk.len();
    }
    assert!(sent < 64 << 20, "nothing stopped the connection");
    // Sooner than the 15 seconds a blocked write takes to give up.
    assert!(
        began.elapsed() < Duration::from_secs(12),
        "{:?}",
        began.elapsed()
    );
    assert_eq!(echo(&tunnel, "still here"), "STILL HERE");
}

#[test]
fn the_report_holds_no_serial_address_username_or_key() {
    let fake = Fake::new(Setup {
        password: Some(PASSWORD),
        ..Setup::default()
    });
    let tunnel = fake.tunnel(FAST);
    tunnel.connect(&admin(PASSWORD), None).unwrap();
    assert_eq!(echo(&tunnel, "report"), "REPORT");
    let device = register(&tunnel);
    let report = p2p_report(&device).unwrap();
    assert_eq!(
        (report.stage, report.route, report.reconnects),
        (P2pStage::Connected, Some(P2pRoute::Direct), 0)
    );
    assert!(report.seconds_since_success.is_some_and(|s| s < 60));
    assert!(report.packets.sent > 0 && report.packets.received > 0);

    let json = serde_json::to_string(&report).unwrap();
    let [service, device_at] = fake.addresses;
    let mut secrets = vec![
        SERIAL.to_string(),
        "admin".into(),
        PASSWORD.into(),
        "client".into(),
        std::str::from_utf8(TEST_KEY).unwrap().into(),
        password_key("admin", PASSWORD, SALT),
        "127.0.0.1".into(),
        DEVICE_LOCAL.into(),
    ];
    for port in [
        service.port(),
        device_at.port(),
        tunnel.rtsp_port,
        tunnel.http_port,
    ] {
        secrets.push(port.to_string());
    }
    for secret in secrets {
        assert!(!json.contains(&secret), "{secret} in {json}");
    }
    assert!(json.contains(r#""stage":"connected""#), "{json}");
    assert!(json.contains(r#""route":"direct""#), "{json}");
    release_p2p(&device);
}

/// Reaches a real device: `VMS_P2P_SERIAL=… VMS_P2P_TRACE=1 cargo test -p vms-vendors
/// live_device -- --ignored --nocapture`. Without `VMS_P2P_PASSWORD` it stops where the
/// device asks for the password.
#[test]
#[ignore = "needs the internet and a device"]
fn live_device_is_reached() {
    require_live_profile();
    let serial = std::env::var("VMS_P2P_SERIAL").unwrap();
    let user = std::env::var("VMS_P2P_USER").unwrap_or_else(|_| "admin".into());
    let credential = std::env::var("VMS_P2P_PASSWORD")
        .ok()
        .map(|p| DeviceCredential::new(user, p));
    let credential = credential.unwrap_or_else(|| DeviceCredential::new("admin", ""));
    let tunnel = Tunnel::open(&serial, Service::easy4ip().unwrap(), Timing::LIVE).unwrap();
    let started = Instant::now();
    tunnel.connect(&credential, None).unwrap();
    eprintln!(
        "route {:?} after {} ms",
        tunnel.state.lock().route,
        started.elapsed().as_millis()
    );
    let started = Instant::now();
    let ask = |port: u16, request: &str| {
        let at = Instant::now();
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(12)))
            .unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut buf = [0u8; 2048];
        let answer = match stream.read(&mut buf) {
            Ok(0) => "closed".to_string(),
            Ok(n) => String::from_utf8_lossy(&buf[..n])
                .lines()
                .next()
                .unwrap_or_default()
                .to_string(),
            Err(e) => format!("no answer: {e}"),
        };
        eprintln!(
            "t+{:>5.1}s {:>6}ms {answer}",
            started.elapsed().as_secs_f32(),
            at.elapsed().as_millis()
        );
    };
    // `VMS_P2P_STRESS=<rounds>`: eight video connections at a time, opened, asked once
    // and closed, to see whether the device keeps answering new ones.
    if let Some(rounds) = std::env::var("VMS_P2P_STRESS")
        .ok()
        .and_then(|r| r.parse::<u32>().ok())
    {
        let port = tunnel.rtsp_port;
        for round in 0..rounds {
            let at = Instant::now();
            let answers: Vec<_> = (0..8)
                .map(|_| {
                    std::thread::spawn(move || {
                        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
                        stream
                            .set_read_timeout(Some(Duration::from_secs(10)))
                            .unwrap();
                        stream
                            .write_all(b"OPTIONS rtsp://127.0.0.1/ RTSP/1.0\r\nCSeq: 1\r\n\r\n")
                            .unwrap();
                        let mut buf = [0u8; 512];
                        matches!(stream.read(&mut buf), Ok(n) if n > 0)
                    })
                })
                .map(|t| t.join().unwrap())
                .collect();
            eprintln!(
                "round {round:>3} {:>5}ms answered {}/8",
                at.elapsed().as_millis(),
                answers.iter().filter(|a| **a).count()
            );
        }
        return;
    }
    let http = "GET /cgi-bin/magicBox.cgi?action=getDeviceType HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n";
    let rtsp = "OPTIONS rtsp://127.0.0.1/ RTSP/1.0\r\nCSeq: 1\r\n\r\n";
    let rounds = if std::env::var_os("VMS_P2P_TRACE").is_some() {
        1
    } else {
        4
    };
    for round in 0..rounds {
        for _ in 0..3 {
            ask(tunnel.http_port, http);
        }
        ask(tunnel.rtsp_port, rtsp);
        if round + 1 < rounds {
            std::thread::sleep(Duration::from_secs(12));
        }
    }
}

/// Asks ports of a real device what they speak: `VMS_P2P_SERIAL=.. [VMS_P2P_PASSWORD=..]
/// VMS_P2P_PORTS=37777,80 cargo test -p vms-vendors live_ports -- --ignored --nocapture`.
#[test]
#[ignore = "needs the internet and a device"]
fn live_ports_are_probed() {
    require_live_profile();
    let serial = std::env::var("VMS_P2P_SERIAL").unwrap();
    let user = std::env::var("VMS_P2P_USER").unwrap_or_else(|_| "admin".into());
    let credential =
        DeviceCredential::new(user, std::env::var("VMS_P2P_PASSWORD").unwrap_or_default());
    let tunnel = Tunnel::open(&serial, Service::easy4ip().unwrap(), Timing::LIVE).unwrap();
    tunnel.connect(&credential, None).unwrap();
    let login = br#"{"method":"global.login","params":{"userName":"admin","password":"","clientType":"NetKeyboard","loginType":"Direct"},"id":1,"session":0}"#;
    let mut dhip = vec![0x20, 0, 0, 0, b'D', b'H', b'I', b'P'];
    dhip.extend_from_slice(&[0; 4]);
    dhip.extend_from_slice(&1u32.to_le_bytes());
    dhip.extend_from_slice(&(login.len() as u64).to_le_bytes());
    dhip.extend_from_slice(&(login.len() as u64).to_le_bytes());
    dhip.extend_from_slice(login);
    let mut dvrip = vec![0xa0, 0x01, 0, 0x60, 0, 0, 0, 0];
    dvrip.extend_from_slice(&[0; 16]);
    dvrip.extend_from_slice(&[0x05, 0x02, 0x01, 0x01, 0, 0, 0xa1, 0xaa]);
    let http = b"GET /onvif/device_service HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n".to_vec();
    let ports = std::env::var("VMS_P2P_PORTS").unwrap_or_else(|_| "37777,80,5000".into());
    for port in ports
        .split(',')
        .filter_map(|p| p.trim().parse::<u16>().ok())
    {
        for (name, request) in [("dhip", &dhip), ("dvrip", &dvrip), ("http", &http)] {
            let mut stream = match tunnel.dial(port) {
                Ok(stream) => stream,
                Err(e) => {
                    eprintln!("{port} {name}: {e}");
                    continue;
                }
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(8)))
                .unwrap();
            stream.write_all(request).unwrap();
            let mut buf = [0u8; 2048];
            match stream.read(&mut buf) {
                Ok(0) => eprintln!("{port} {name}: closed"),
                Ok(n) => eprintln!("{port} {name}: received {n} bytes"),
                Err(e) => eprintln!("{port} {name}: no answer: {e}"),
            }
        }
    }
}

/// Asks a real device, signed in, which channels have a main and a sub stream:
/// `VMS_P2P_SERIAL=.. VMS_P2P_USER=.. VMS_P2P_PASSWORD=.. cargo test -p vms-vendors
/// live_streams -- --ignored --nocapture`. Stops at the first refused sign-in.
#[test]
#[ignore = "needs the internet, a device and its password"]
fn live_streams_are_described() {
    require_live_profile();
    let serial = std::env::var("VMS_P2P_SERIAL").unwrap();
    let credential = DeviceCredential::new(
        std::env::var("VMS_P2P_USER").unwrap(),
        std::env::var("VMS_P2P_PASSWORD").unwrap(),
    );
    let tunnel = Tunnel::open(&serial, Service::easy4ip().unwrap(), Timing::LIVE).unwrap();
    tunnel.connect(&credential, None).unwrap();
    eprintln!("route {:?}", tunnel.state.lock().route);
    let channels: u32 = std::env::var("VMS_P2P_CHANNELS")
        .ok()
        .and_then(|c| c.parse().ok())
        .unwrap_or(4);
    // The connection check's way: both streams of a channel over one connection.
    if std::env::var_os("VMS_P2P_SHARED").is_some() {
        let mut session = crate::rtsp::RtspSession::new(
            "127.0.0.1",
            tunnel.rtsp_port,
            Some(&credential),
            Duration::from_secs(10),
        );
        for subtype in [0, 1, 0, 1] {
            let path = format!("/cam/realmonitor?channel=1&subtype={subtype}");
            eprintln!(
                "channel  1 subtype {subtype} shared {}",
                match session.describe(&path) {
                    Ok(_) => "ok".to_string(),
                    Err(e) => format!("{:?}: {e}", e.device_problem()),
                }
            );
        }
        return;
    }
    'channels: for channel in 1..=channels {
        for subtype in [0, 1] {
            let path = format!("/cam/realmonitor?channel={channel}&subtype={subtype}");
            let mut session = crate::rtsp::RtspSession::new(
                "127.0.0.1",
                tunnel.rtsp_port,
                Some(&credential),
                Duration::from_secs(10),
            );
            let at = Instant::now();
            let answer = session.describe(&path);
            let refused = matches!(answer, Err(VmsError::AuthenticationFailed));
            eprintln!(
                "channel {channel:>2} subtype {subtype} {:>5}ms {}",
                at.elapsed().as_millis(),
                match answer {
                    Ok(_) => "ok".to_string(),
                    Err(e) => format!("{:?}: {e}", e.device_problem()),
                }
            );
            if refused {
                break 'channels;
            }
        }
    }
}

/// The app's own calls against a real recorder, signed in: the connection check, a
/// recording search and the playback stream of what it found. Same variables as
/// `live_streams_are_described`, `VMS_P2P_CHANNEL` picks the camera (default 1).
#[test]
#[ignore = "needs the internet, a device and its password"]
fn live_recorder_is_checked_searched_and_played() {
    use vms_domain::{Channel, SiteId, TimeRange};
    require_live_profile();
    let serial = std::env::var("VMS_P2P_SERIAL").unwrap();
    let credential = DeviceCredential::new(
        std::env::var("VMS_P2P_USER").unwrap(),
        std::env::var("VMS_P2P_PASSWORD").unwrap(),
    );
    let index: u32 = std::env::var("VMS_P2P_CHANNEL")
        .ok()
        .and_then(|c| c.parse().ok())
        .unwrap_or(1);
    let mut device = Device::new(SiteId::new(), "QA", Vendor::DahuaEasy4ip, serial);
    device.timezone = Some("Asia/Jakarta".into());
    let client = HttpClient::new(Duration::from_secs(15));
    let ctx = DeviceContext::new(&device, Some(&credential), &client);
    let adapter = crate::adapter_for(Vendor::DahuaEasy4ip);

    let at = Instant::now();
    let probe = adapter.probe(&ctx).unwrap();
    eprintln!(
        "check {}ms model {:?} channels {} warnings {:?}",
        at.elapsed().as_millis(),
        probe.model,
        probe.channels.len(),
        probe.warnings
    );
    for kind in [
        CapabilityKind::LiveView,
        CapabilityKind::SubStream,
        CapabilityKind::RecordingSearch,
        CapabilityKind::Replay,
    ] {
        let record = probe.capabilities.record(kind, None);
        eprintln!(
            "check {kind:?}: {:?}",
            record.map(|r| (r.status, r.evidence.clone()))
        );
    }
    eprintln!(
        "check sub paths standing in: {}",
        probe
            .channels
            .iter()
            .filter(|c| c.sub_path.is_some())
            .count()
    );

    let channel = Channel::new(device.id.clone(), index, "QA").unwrap();
    let now = Utc::now();
    let range = TimeRange::new(now - chrono::Duration::hours(3), now).unwrap();
    let at = Instant::now();
    let spans = adapter.search_recordings(&ctx, &channel, range);
    let spans = match spans {
        Ok(spans) => spans,
        Err(e) => {
            eprintln!("search failed after {}ms: {e}", at.elapsed().as_millis());
            return;
        }
    };
    eprintln!(
        "search {}ms found {} spans, last {:?}",
        at.elapsed().as_millis(),
        spans.len(),
        spans.last().map(|s| (s.range.start, s.range.end))
    );
    let Some(last) = spans.last() else {
        return;
    };
    let from = (last.range.end - chrono::Duration::minutes(2)).max(last.range.start);
    let play = TimeRange::new(from, last.range.end).unwrap();
    let stream = adapter.playback_stream(&ctx, &channel, play).unwrap();
    let path = stream
        .uri
        .splitn(4, '/')
        .nth(3)
        .map(|p| format!("/{p}"))
        .unwrap();
    let tunnel = super::tunnel(&device).unwrap();
    let mut session = crate::rtsp::RtspSession::new(
        "127.0.0.1",
        tunnel.rtsp_port,
        Some(&credential),
        Duration::from_secs(10),
    );
    let at = Instant::now();
    eprintln!(
        "play {}ms: {}",
        at.elapsed().as_millis(),
        match session.describe(&path) {
            Ok(check) => format!("ok {:?}", check.codecs),
            Err(e) => format!("{:?}: {e}", e.device_problem()),
        }
    );
}

/// Talks to the real Easy4IP service: `cargo test -p vms-vendors live_service -- --ignored`.
/// A serial no device has shows that the service takes this client's requests.
#[test]
#[ignore = "needs the internet"]
fn live_service_answers_for_a_serial_no_device_has() {
    require_live_profile();
    let tunnel = Tunnel::open(
        "ZZ00000000000VMS",
        Service::easy4ip().unwrap(),
        Timing::LIVE,
    )
    .unwrap();
    let e = tunnel.connect(&admin("x"), None).unwrap_err();
    assert_eq!(e.device_problem(), DeviceProblem::Unreachable);
    assert!(e.to_string().contains("not online"), "{e}");
}
