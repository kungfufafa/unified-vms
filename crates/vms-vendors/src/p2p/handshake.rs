//! How the device is found and a path to it is opened: the service's lookups, the signed
//! channel request, the hole punch and the relay.
use super::ptcp::{Counters, SYN};
use super::{P2pRoute, P2pStage, Service, Tunnel, offline, protocol};
use crate::net::{public, read_datagram};
use crate::*;
use aes::Aes256;
use aes::cipher::{BlockEncrypt, KeyInit, generic_array::GenericArray};
use base64::{Engine, engine::general_purpose::STANDARD};
use hmac::{Hmac, Mac};
use md5::{Digest as _, Md5};
use sha1::Sha1;
use sha2::Sha256;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

pub(super) const INFO_IV: &[u8; 16] = b"MydvJw*Iw1w&i^kk";
/// IV of the encrypted `LocalAddr` of an authenticated channel request.
const ADDR_IV: &[u8; 16] = b"2z52*lk9o6HRyJrf";

/// How long the relay's announcement is waited for, and how often it is asked for.
const RELAY_ASK: Duration = Duration::from_millis(800);
const RELAY_ASKS: u32 = 8;
/// How often a wait looks whether it was cancelled.
const POLL: Duration = Duration::from_millis(50);

// --- Crypto -------------------------------------------------------------------------------

/// AES-256-OFB over `data` in place (encrypting and decrypting are the same operation).
pub(super) fn aes_ofb(key: &[u8; 32], iv: &[u8; 16], data: &mut [u8]) {
    let cipher = Aes256::new(GenericArray::from_slice(key));
    let mut block = GenericArray::clone_from_slice(iv);
    for chunk in data.chunks_mut(16) {
        cipher.encrypt_block(&mut block);
        for (byte, key) in chunk.iter_mut().zip(block.iter()) {
            *byte ^= key;
        }
    }
}

/// What `/info/device/{serial}` tells about the device. Old firmware reports nothing.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct DeviceInfo {
    /// Salt of the password hash; empty when the device reports none.
    pub(super) salt: String,
    pub(super) rtsp_port: Option<u16>,
    pub(super) http_port: Option<u16>,
}

pub(super) fn device_info(info: &str, key: &SecretString) -> DeviceInfo {
    let Ok(mut data) = STANDARD.decode(info.trim()) else {
        return DeviceInfo::default();
    };
    let Ok(key) = key.expose().as_bytes().try_into() else {
        return DeviceInfo::default();
    };
    aes_ofb(key, INFO_IV, &mut data);
    let Ok(json) = serde_json::from_slice::<serde_json::Value>(&data) else {
        return DeviceInfo::default();
    };
    let port = |key: &str| {
        json[key]
            .as_u64()
            .and_then(|p| u16::try_from(p).ok())
            .filter(|p| *p != 0)
    };
    DeviceInfo {
        salt: json["randsalt"]
            .as_str()
            .filter(|s| s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
            .unwrap_or_default()
            .to_string(),
        rtsp_port: port("rtspport"),
        http_port: port("httpport"),
    }
}

/// The device's password hash: `MD5("{user}:Login to {salt}:{password}")`, upper-case hex.
pub(super) fn password_key(username: &str, password: &str, salt: &str) -> String {
    hex::encode_upper(Md5::digest(format!(
        "{username}:Login to {salt}:{password}"
    )))
}

/// The key that encrypts addresses of one channel request.
fn address_key(key: &str, nonce: &str) -> [u8; 32] {
    let mut out = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<Sha256>(key.as_bytes(), nonce.as_bytes(), 20_000, &mut out);
    out
}

pub(super) fn encrypt_address(key: &str, nonce: &str, address: &str) -> String {
    let mut data = address.as_bytes().to_vec();
    aes_ofb(&address_key(key, nonce), ADDR_IV, &mut data);
    STANDARD.encode(data)
}

pub(super) fn decrypt_address(key: &str, nonce: &str, address: &str) -> Option<String> {
    let mut data = STANDARD.decode(address.trim()).ok()?;
    aes_ofb(&address_key(key, nonce), ADDR_IV, &mut data);
    String::from_utf8(data).ok()
}

/// The sign-in elements of a channel request: an HMAC over nonce, time and payload.
pub(super) fn device_auth(
    username: &str,
    key: &str,
    nonce: &str,
    salt: &str,
    payload: &str,
    now: i64,
) -> String {
    let mut mac =
        <Hmac<Sha256> as Mac>::new_from_slice(key.as_bytes()).expect("HMAC takes any key");
    mac.update(format!("{nonce}{now}{payload}").as_bytes());
    let auth = STANDARD.encode(mac.finalize().into_bytes());
    // A device without a salt expects no element at all, not an empty one.
    let salt = if salt.is_empty() {
        String::new()
    } else {
        format!("<RandSalt>{salt}</RandSalt>")
    };
    format!(
        "<CreateDate>{now}</CreateDate><DevAuth>{auth}</DevAuth><Nonce>{nonce}</Nonce>{salt}<UserName>{}</UserName>",
        xml_text(username)
    )
}

fn xml_text(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

// --- Service requests ---------------------------------------------------------------------

pub(super) struct Reply {
    pub(super) code: u16,
    /// The request this answers, when the service tells.
    pub(super) cseq: Option<u32>,
    pub(super) body: String,
}

impl Reply {
    /// The text of the first `<name>` element of the body.
    pub(super) fn tag(&self, name: &str) -> Option<&str> {
        let open = format!("<{name}>");
        let start = self.body.find(&open)? + open.len();
        let end = self.body[start..].find(&format!("</{name}>"))? + start;
        Some(self.body[start..end].trim())
    }

    /// Where the service sends the app next. Only a service on this computer (a test) may
    /// name an address that isn't public.
    pub(super) fn address(&self, name: &str, service: SocketAddr) -> VmsResult<SocketAddr> {
        self.tag(name)
            .and_then(resolve)
            .filter(|to| service.ip().is_loopback() || public(to.ip()))
            .ok_or_else(protocol)
    }
}

/// IPv4 only: the service's hole punch and relay carry IPv4 addresses.
pub(super) fn resolve(address: &str) -> Option<SocketAddr> {
    use std::net::ToSocketAddrs;
    address.to_socket_addrs().ok()?.find(SocketAddr::is_ipv4)
}

fn parse_reply(data: &[u8]) -> Option<Reply> {
    let text = String::from_utf8_lossy(data);
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let mut lines = head.lines();
    let mut status = lines.next()?.splitn(3, ' ');
    if !status.next()?.starts_with("HTTP/") {
        return None;
    }
    let code = status.next()?.parse().ok()?;
    let cseq = lines
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.trim().eq_ignore_ascii_case("CSeq"))
        .and_then(|(_, value)| value.trim().parse().ok());
    Some(Reply {
        code,
        cseq,
        body: body.to_string(),
    })
}

/// Ends a wait once the tunnel is released or the caller gave up.
#[derive(Clone, Copy)]
pub(super) struct Stop<'a> {
    pub(super) closed: &'a AtomicBool,
    pub(super) cancel: Option<&'a AtomicBool>,
}

impl Stop<'_> {
    pub(super) fn check(&self) -> VmsResult<()> {
        let set = |flag: &AtomicBool| flag.load(Ordering::Acquire);
        if set(self.closed) || self.cancel.is_some_and(set) {
            return Err(VmsError::Cancelled);
        }
        Ok(())
    }
}

/// One handshake with the service: its sockets and request counter.
struct Handshake<'a> {
    service: &'a Service,
    cseq: u32,
    /// Time limit of one answer from the service.
    step: Duration,
    stop: Stop<'a>,
}

impl Handshake<'_> {
    /// Sends one request and returns its sequence number.
    fn send(
        &mut self,
        socket: &UdpSocket,
        to: SocketAddr,
        path: &str,
        body: &str,
    ) -> VmsResult<u32> {
        self.cseq += 1;
        let nonce = rand::random::<u32>() >> 1;
        let created = Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
        let digest = STANDARD.encode(Sha1::digest(format!(
            "{nonce}{created}DHP2P:{}:{}",
            self.service.identity.username,
            self.service.identity.password.expose()
        )));
        let mut request = format!(
            "{} {path} HTTP/1.1\r\nCSeq: {}\r\nAuthorization: WSSE profile=\"UsernameToken\"\r\n\
             X-WSSE: UsernameToken Username=\"{}\", PasswordDigest=\"{digest}\", Nonce=\"{nonce}\", Created=\"{created}\"\r\n",
            if body.is_empty() { "DHGET" } else { "DHPOST" },
            self.cseq,
            self.service.identity.username,
        );
        if !body.is_empty() {
            request.push_str(&format!(
                "Content-Type: \r\nContent-Length: {}\r\n",
                body.len()
            ));
        }
        request.push_str("\r\n");
        request.push_str(body);
        tracing::debug!(sequence = self.cseq, "p2p request");
        #[cfg(test)]
        if std::env::var_os("VMS_P2P_TRACE").is_some() {
            eprintln!(
                ">>> {:.3} request {}",
                super::ptcp::trace_clock(),
                self.cseq
            );
        }
        socket
            .send_to(request.as_bytes(), to)
            .map(|_| self.cseq)
            .map_err(|_| offline("Could not send to the P2P service"))
    }

    /// The next answer on `socket` that isn't a provisional one (`100 Trying`) or the late
    /// answer to a request before `since`.
    fn read_within(&self, socket: &UdpSocket, wait: Duration, since: u32) -> VmsResult<Reply> {
        let deadline = Instant::now() + wait;
        let mut buf = [0u8; 4096];
        loop {
            let n = recv(socket, &mut buf, deadline, self.stop)?
                .ok_or_else(|| offline("The P2P service didn't answer in time"))?;
            if let Some(reply) = parse_reply(&buf[..n])
                && reply.code >= 200
                && reply.cseq.is_none_or(|cseq| cseq >= since)
            {
                #[cfg(test)]
                if std::env::var_os("VMS_P2P_TRACE").is_some() {
                    eprintln!(
                        "<<< {:.3} status {}",
                        super::ptcp::trace_clock(),
                        reply.code
                    );
                }
                return Ok(reply);
            }
        }
    }

    fn request(
        &mut self,
        socket: &UdpSocket,
        to: SocketAddr,
        path: &str,
        body: &str,
    ) -> VmsResult<Reply> {
        let asked = self.send(socket, to, path, body)?;
        self.answer(socket, to, path, body, asked)
    }

    /// The answer to the request sent as `asked`. A request or its answer that got lost is
    /// asked again rather than waited out, twice at most; an answer to any copy counts.
    fn answer(
        &mut self,
        socket: &UdpSocket,
        to: SocketAddr,
        path: &str,
        body: &str,
        asked: u32,
    ) -> VmsResult<Reply> {
        for _ in 0..2 {
            match self.read_within(socket, self.step / 3, asked) {
                Err(VmsError::Cancelled) => return Err(VmsError::Cancelled),
                Err(_) => self.send(socket, to, path, body).map(drop)?,
                reply => return reply,
            }
        }
        self.read_within(socket, self.step / 3, asked)
    }

    /// A request the service has to accept.
    fn ask(
        &mut self,
        socket: &UdpSocket,
        to: SocketAddr,
        path: &str,
        body: &str,
    ) -> VmsResult<Reply> {
        let reply = self.request(socket, to, path, body)?;
        if reply.code >= 400 {
            return Err(protocol());
        }
        Ok(reply)
    }
}

/// Receives one datagram before `deadline`; `None` when none came.
pub(super) fn recv(
    socket: &UdpSocket,
    buf: &mut [u8],
    deadline: Instant,
    stop: Stop,
) -> VmsResult<Option<usize>> {
    loop {
        stop.check()?;
        let Some(left) = deadline
            .checked_duration_since(Instant::now())
            .filter(|left| !left.is_zero())
        else {
            return Ok(None);
        };
        let _ = socket.set_read_timeout(Some(left.clamp(Duration::from_millis(1), POLL)));
        match read_datagram(socket, buf) {
            Ok((n, _)) => return Ok(Some(n)),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(_) => return Ok(None),
        }
    }
}

fn udp() -> VmsResult<UdpSocket> {
    UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .map_err(|e| VmsError::Network(format!("cannot open a UDP socket: {e}")))
}

/// `port` and `ip` as the hole punch carries them: every bit inverted.
pub(super) fn inverted_address(address: SocketAddrV4) -> Vec<u8> {
    let mut bytes = address.port().to_be_bytes().to_vec();
    bytes.extend_from_slice(&address.ip().octets());
    bytes.iter().map(|b| !b).collect()
}

// --- Setup link ---------------------------------------------------------------------------

/// A PTCP link while it is being set up: one socket, one peer, blocking.
pub(super) struct Link {
    pub(super) socket: UdpSocket,
    pub(super) peer: SocketAddr,
    pub(super) counters: Counters,
    /// The body the session sends first. It ends the link's setup without an answer, so the
    /// session has to send it again if it gets lost.
    pub(super) first: Option<&'static [u8]>,
}

impl Link {
    fn send(&mut self, body: &[u8]) -> VmsResult<()> {
        let packet = self.counters.packet(body);
        #[cfg(test)]
        super::ptcp::trace_packet("setup ->", &packet);
        self.socket
            .send_to(&packet, self.peer)
            .map(drop)
            .map_err(|_| offline("Could not send to the device"))
    }

    /// The next PTCP body before `deadline`; other datagrams are skipped.
    fn read(&mut self, deadline: Instant, stop: Stop) -> VmsResult<Vec<u8>> {
        let mut buf = [0u8; 4096];
        loop {
            let n = recv(&self.socket, &mut buf, deadline, stop)?
                .ok_or_else(|| offline("The device didn't answer over P2P in time"))?;
            if let Some(body) = self.counters.accept(&buf[..n]) {
                #[cfg(test)]
                super::ptcp::trace_packet("setup <-", &buf[..n]);
                return Ok(body.to_vec());
            }
        }
    }

    /// The next body that isn't a bare acknowledgement.
    fn read_body(&mut self, wait: Duration, stop: Stop) -> VmsResult<Vec<u8>> {
        let deadline = Instant::now() + wait;
        loop {
            let body = self.read(deadline, stop)?;
            if !body.is_empty() {
                return Ok(body);
            }
        }
    }

    /// Sends `body` and returns the peer's answer. The body goes out again while none comes,
    /// three times in all.
    fn exchange(&mut self, body: &[u8], wait: Duration, stop: Stop) -> VmsResult<Vec<u8>> {
        self.send(body)?;
        for _ in 0..2 {
            match self.read_body(wait / 3, stop) {
                Err(VmsError::Cancelled) => return Err(VmsError::Cancelled),
                Err(_) => {}
                answer => return answer,
            }
            let packet = self.counters.again(body);
            #[cfg(test)]
            super::ptcp::trace_packet("setup =>", &packet);
            let _ = self.socket.send_to(&packet, self.peer);
        }
        self.read_body(wait / 3, stop)
    }

    /// Opens the link: SYN, answered by the peer's SYN.
    fn sync(&mut self, stop: Stop) -> VmsResult<()> {
        let packet = self.counters.packet(SYN);
        let mut buf = [0u8; 4096];
        for _ in 0..4 {
            self.socket
                .send_to(&packet, self.peer)
                .map_err(|_| offline("Could not send to the device"))?;
            let deadline = Instant::now() + Duration::from_millis(1500);
            while let Some(n) = recv(&self.socket, &mut buf, deadline, stop)? {
                if self.counters.accept(&buf[..n]).is_some() {
                    return Ok(());
                }
            }
        }
        Err(offline("The device didn't answer over P2P in time"))
    }
}

// --- Handshake ----------------------------------------------------------------------------

pub(super) enum Failure {
    /// The device wants the username and password for the channel.
    AuthRequired,
    /// The service answered that the device isn't online: another route gets the same answer.
    Offline(VmsError),
    /// The hole punch got an answer but the direct link didn't come up.
    Direct(VmsError),
    Error(VmsError),
}

impl From<VmsError> for Failure {
    fn from(e: VmsError) -> Self {
        Self::Error(e)
    }
}

pub(super) struct Connected {
    pub(super) link: Link,
    pub(super) info: DeviceInfo,
    /// The route the link ended up on.
    pub(super) route: P2pRoute,
}

/// One attempt to reach the tunnel's device. `credential` signs the channel request when
/// given. Every wait ends early once `stop` is set.
pub(super) fn connect(
    tunnel: &Tunnel,
    credential: Option<&DeviceCredential>,
    route: P2pRoute,
    stop: Stop,
) -> Result<Connected, Failure> {
    let (service, serial, health) = (&tunnel.service, tunnel.serial.as_str(), &tunnel.health);
    let main = resolve(&service.server)
        .ok_or_else(|| offline("Could not find the Dahua P2P service. Check the internet"))?;
    let mut hs = Handshake {
        service,
        cseq: 0,
        step: tunnel.timing.step,
        stop,
    };
    let control = udp()?;
    hs.ask(&control, main, "/probe/p2psrv", "")
        .map_err(|e| match e {
            VmsError::Cancelled => e,
            _ => offline("Could not reach the Dahua P2P service. Check the internet"),
        })?;
    health.reached(P2pStage::Device);
    let found = hs.request(&control, main, &format!("/online/p2psrv/{serial}"), "")?;
    if found.code >= 400 {
        return Err(Failure::Offline(offline(
            "The device is not online on Dahua P2P. Check the serial number, that the device is powered and that P2P is on",
        )));
    }
    let p2psrv = found.address("US", main)?;

    let probe = udp()?;
    if hs
        .request(&probe, p2psrv, &format!("/probe/device/{serial}"), "")?
        .code
        >= 400
    {
        return Err(Failure::Offline(offline(
            "The device is not online on Dahua P2P. Check that it is powered and connected to the internet",
        )));
    }
    // Only the salt and the ports come from here: a service that has none doesn't end the
    // handshake. One that doesn't answer does when a password is sent: signed without the
    // device's salt it would count as a wrong one.
    let info = match hs.request(&probe, p2psrv, &format!("/info/device/{serial}"), "") {
        Ok(reply) if reply.code < 300 => reply
            .tag("Info")
            .map(|info| device_info(info, &service.info_key))
            .unwrap_or_default(),
        Ok(_) => DeviceInfo::default(),
        Err(VmsError::Cancelled) => return Err(VmsError::Cancelled.into()),
        Err(e) if credential.is_some() => return Err(e.into()),
        Err(_) => DeviceInfo::default(),
    };

    let relay = hs
        .ask(&control, main, "/online/relay", "")?
        .address("Address", main)?;

    // The channel request and everything sent to the device later leave from one port.
    let device = udp()?;
    let local = format!(
        "127.0.0.1:{}",
        device.local_addr().map(|a| a.port()).unwrap_or(0)
    );
    let identify: [u8; 8] = rand::random();
    let identify_text = identify
        .iter()
        .map(|b| format!("{b:x}"))
        .collect::<Vec<_>>()
        .join(" ");
    let signed = credential.map(|c| {
        let key = password_key(&c.username, c.password.expose(), &info.salt);
        let nonce = (rand::random::<u32>() >> 1).to_string();
        (c.username.as_str(), key, nonce)
    });
    let (auth, address) = match &signed {
        Some((username, key, nonce)) => {
            let local = encrypt_address(key, nonce, &local);
            (
                device_auth(
                    username,
                    key,
                    nonce,
                    &info.salt,
                    &local,
                    Utc::now().timestamp(),
                ),
                format!("<IpEncrptV2>true</IpEncrptV2><LocalAddr>{local}</LocalAddr>"),
            )
        }
        None => (
            String::new(),
            format!("<IpEncrpt>true</IpEncrpt><LocalAddr>{local}</LocalAddr>"),
        ),
    };
    health.reached(P2pStage::SignIn);
    let channel_path = format!("/device/{serial}/p2p-channel");
    let channel_body = format!(
        "<body>{auth}<Identify>{identify_text}</Identify>{address}<version>5.0.0</version></body>"
    );
    let channel_asked = hs.send(&device, main, &channel_path, &channel_body)?;

    let agent_reply = hs.ask(&control, relay, "/relay/agent", "")?;
    let token = agent_reply.tag("Token").ok_or_else(protocol)?.to_string();
    let agent_text = agent_reply.tag("Agent").ok_or_else(protocol)?.to_string();
    let agent = agent_reply.address("Agent", main)?;
    if !token
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(protocol().into());
    }
    hs.ask(
        &control,
        agent,
        &format!("/relay/start/{token}"),
        "<body><Client>:0</Client></body>",
    )?;

    // A signed request goes out once per attempt: the device may count every copy of a wrong
    // password.
    let channel = match &signed {
        Some(_) => hs.read_within(&device, hs.step, channel_asked)?,
        None => hs.answer(&device, main, &channel_path, &channel_body, channel_asked)?,
    };
    match channel.code {
        401 | 403 if signed.is_none() => return Err(Failure::AuthRequired),
        401 | 403 => {
            return Err(VmsError::device(
                DeviceProblem::CredentialsRejected { tries_left: None },
                "the device refused the username or password for P2P",
            )
            .into());
        }
        code if code >= 400 => {
            return Err(offline(
                "The device didn't accept the P2P connection. Check that it is online",
            )
            .into());
        }
        _ => {}
    }
    health.reached(P2pStage::Path);
    let public = channel.address("PubAddr", main)?;
    let device_local = match (&signed, channel.tag("LocalAddr")) {
        (Some((_, key, _)), Some(local)) => channel
            .tag("Nonce")
            .and_then(|nonce| decrypt_address(key, nonce, local)),
        (None, Some(local)) => Some(local.to_string()),
        (_, None) => None,
    };
    let relay_auth = match (&signed, channel.tag("Nonce")) {
        (Some((username, key, _)), Some(nonce)) => {
            device_auth(username, key, nonce, &info.salt, "", Utc::now().timestamp())
        }
        _ => String::new(),
    };

    let SocketAddr::V4(public_v4) = public else {
        return Err(protocol().into());
    };
    let relay_body = format!("<body>{relay_auth}<agentAddr>{agent_text}</agentAddr></body>");
    // The hole punch runs while the relay is set up, so a network that lets no direct path
    // through costs no extra wait: the relayed link is ready when the punch gives up.
    let (relayed, punched) = std::thread::scope(|scope| {
        let punching = (route == P2pRoute::Direct).then(|| {
            scope.spawn(|| {
                punch(
                    &device,
                    public,
                    public_v4,
                    device_local.as_deref(),
                    &identify,
                    signed.is_some(),
                    tunnel.timing.punch,
                    stop,
                )
            })
        });
        // The agent announces the relayed device once the device joined it, a second or
        // three later. Announcements sent before that go missing, so it is asked for again
        // soon rather than waited for.
        let relayed = (|| -> VmsResult<Link> {
            let mut announced = false;
            let first = hs.cseq + 1;
            for _ in 0..RELAY_ASKS {
                stop.check()?;
                hs.send(
                    &control,
                    main,
                    &format!("/device/{serial}/relay-channel"),
                    &relay_body,
                )?;
                if hs
                    .read_within(&control, RELAY_ASK, first)
                    .is_ok_and(|reply| reply.code < 400)
                {
                    announced = true;
                    break;
                }
            }
            if !announced {
                return Err(offline("The device didn't join the P2P relay in time"));
            }
            let mut relayed = Link {
                socket: control.try_clone().map_err(|_| protocol())?,
                peer: agent,
                counters: Counters::default(),
                first: None,
            };
            relayed.sync(stop)?;
            Ok(relayed)
        })();
        let punched = punching.is_some_and(|p| p.join().unwrap_or(false));
        (relayed, punched)
    });
    let mut relayed = match relayed {
        Ok(relayed) => relayed,
        Err(e) if !punched && e.device_problem() == DeviceProblem::Unreachable => {
            return Err(offline(
                "Neither a direct path nor the P2P relay reached the device. Check the internet at both ends",
            )
            .into());
        }
        Err(e) => return Err(e.into()),
    };
    if !punched {
        return Ok(Connected {
            link: relayed,
            info,
            route: P2pRoute::Relay,
        });
    }

    // The device signs the direct link through the relayed one, which carries no session
    // after that (seen on a real recorder).
    let step = tunnel.timing.step;
    let sign = relayed
        .exchange(
            b"\x17\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00",
            step,
            stop,
        )?
        .get(12..)
        .ok_or_else(protocol)?
        .to_vec();
    relayed.send(&[])?;

    let mut link = Link {
        socket: device,
        peer: public,
        counters: Counters::default(),
        first: Some(b"\x1b\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00"),
    };
    let direct = |e: VmsError| match e {
        VmsError::Cancelled => Failure::Error(e),
        e => Failure::Direct(e),
    };
    link.sync(stop).map_err(direct)?;
    let mut hello = b"\x19\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00".to_vec();
    hello.extend_from_slice(&sign);
    let answer = link.exchange(&hello, step, stop).map_err(direct)?;
    if answer.first() != Some(&0x1a) {
        return Err(protocol().into());
    }
    Ok(Connected {
        link,
        info,
        route: P2pRoute::Direct,
    })
}

/// Opens the path to the device's public address: a binding request and answer in the
/// service's own (bit-inverted STUN) form. `false` when nothing answered within `wait`.
#[allow(clippy::too_many_arguments)]
fn punch(
    socket: &UdpSocket,
    to: SocketAddr,
    public: SocketAddrV4,
    device_local: Option<&str>,
    identify: &[u8; 8],
    signed: bool,
    wait: Duration,
    stop: Stop,
) -> bool {
    let cookie: [u8; 4] = rand::random();
    let transaction: [u8; 12] = rand::random();
    let identify: Vec<u8> = identify.iter().map(|b| !b).collect();
    let message = |kind: &[u8], transaction: &[u8], role: &[u8], tail: &[u8]| {
        [
            kind,
            &cookie,
            transaction,
            role,
            &identify,
            b"\xff\xfb\xff\xf7\xff\xfe",
            tail,
        ]
        .concat()
    };
    let request = message(
        b"\xff\xfe\xff\xe7",
        &transaction,
        b"\x7f\xd5\xff\xf7",
        &inverted_address(public),
    );
    let mut buf = [0u8; 4096];
    let deadline = Instant::now() + wait;
    let mut answer = None;
    while answer.is_none() && Instant::now() < deadline {
        let _ = socket.send_to(&request, to);
        // Often: each side's request only gets through once the other's opened its NAT.
        let wait = (Instant::now() + Duration::from_millis(150)).min(deadline);
        match recv(socket, &mut buf, wait, stop) {
            // A STUN message type has its two top bits clear, so here they are set: a late
            // service answer on this socket isn't the device's.
            Ok(Some(n)) if n >= 20 && buf[0] & 0xc0 == 0xc0 => answer = Some(buf[8..20].to_vec()),
            Ok(_) => {}
            Err(_) => return false,
        }
    }
    let Some(theirs) = answer else {
        return false;
    };
    let local = device_local
        .and_then(|a| a.parse::<SocketAddrV4>().ok())
        .unwrap_or(public);
    let _ = socket.send_to(
        &message(
            b"\xfe\xfe\xff\xe7",
            &theirs,
            b"\x7f\xd6\xff\xf7",
            &inverted_address(local),
        ),
        to,
    );
    if signed {
        let _ = recv(
            socket,
            &mut buf,
            Instant::now() + Duration::from_secs(1),
            stop,
        );
        let confirm = message(
            b"\xfe\xfe\xff\xf3",
            &theirs,
            b"\x7f\xd6\xff\xf7",
            b"\xa8\x13\x3f\x57\xfe\x37",
        );
        for _ in 0..5 {
            let _ = socket.send_to(&confirm, to);
        }
    }
    // The rest of the exchange repeats itself; let it settle before PTCP starts.
    for _ in 0..5 {
        let settle = Instant::now() + Duration::from_millis(300);
        if !matches!(recv(socket, &mut buf, settle, stop), Ok(Some(_))) {
            break;
        }
    }
    true
}
