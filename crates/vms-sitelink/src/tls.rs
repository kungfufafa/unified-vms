//! TLS on the hub's two listeners. The hub presents a self-signed certificate, and agents
//! and the center pin it by fingerprint: the SHA-256 of the certificate's DER, in lowercase
//! hex. The hub ends TLS on each listener and copies plaintext between the two sides in
//! memory. TLS guards the internet hops. The hub is the owner's own server, so it may see
//! the bytes.

use crate::LinkError;
use crate::wire::HANDSHAKE_TIMEOUT;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{
    CertificateError, ClientConfig, ClientConnection, Connection, DigitallySignedStruct,
    OtherError, ServerConfig, ServerConnection, SignatureScheme,
};
use sha2::{Digest, Sha256};
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

/// The name agents and the center ask the hub for. The hub's certificate is pinned and
/// never checked against a name, so any fixed name works.
const HUB_NAME: &str = "sitelink-hub";

/// The fingerprint of the certificate a hub presents: the SHA-256 of its DER, in lowercase
/// hex. An agent or center that holds one trusts only that certificate.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct CertPin(String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a hub fingerprint is the 64 hexadecimal characters of its certificate's SHA-256")]
pub struct InvalidCertPin;

impl CertPin {
    /// Parsing ignores case, surrounding whitespace and colons between bytes, so a
    /// fingerprint copied from `openssl x509 -fingerprint -sha256` also parses.
    pub fn parse(s: &str) -> Result<Self, InvalidCertPin> {
        let hex: String = s
            .trim()
            .chars()
            .filter(|c| *c != ':')
            .map(|c| c.to_ascii_lowercase())
            .collect();
        if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            Ok(Self(hex))
        } else {
            Err(InvalidCertPin)
        }
    }

    fn of(certificate: &[u8]) -> Self {
        Self(hex::encode(Sha256::digest(certificate)))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for CertPin {
    type Err = InvalidCertPin;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl fmt::Display for CertPin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for CertPin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CertPin({})", self.0)
    }
}

/// A hub's certificate and private key as PEM text, the form they are saved in. Its
/// `Debug` leaves the key out.
pub struct IdentityPem {
    pub cert: String,
    pub key: Zeroizing<String>,
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct InvalidIdentity(String);

impl IdentityPem {
    /// A new self-signed certificate and its private key.
    pub fn generate() -> Result<Self, InvalidIdentity> {
        let rcgen::CertifiedKey { cert, signing_key } =
            rcgen::generate_simple_self_signed(vec![HUB_NAME.to_owned()]).map_err(|error| {
                InvalidIdentity(format!("could not generate a certificate: {error}"))
            })?;
        Ok(Self {
            cert: cert.pem(),
            key: Zeroizing::new(signing_key.serialize_pem()),
        })
    }
}

impl fmt::Debug for IdentityPem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IdentityPem")
            .field("cert", &self.cert)
            .finish_non_exhaustive()
    }
}

/// The certificate and private key a hub presents on both listeners. Its `Debug` shows
/// only the fingerprint.
#[derive(Clone)]
pub struct HubIdentity {
    config: Arc<ServerConfig>,
    fingerprint: CertPin,
}

impl HubIdentity {
    /// The first certificate in `pem.cert` is the one agents and the center pin.
    pub fn from_pem(pem: &IdentityPem) -> Result<Self, InvalidIdentity> {
        let chain = CertificateDer::pem_slice_iter(pem.cert.as_bytes())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| {
                InvalidIdentity(format!("the certificate PEM is unreadable: {error}"))
            })?;
        let leaf = chain
            .first()
            .ok_or_else(|| InvalidIdentity("the certificate PEM holds no certificate".into()))?;
        let fingerprint = CertPin::of(leaf);
        // The parse error can quote a line of the key file, so it stays out of the message.
        let key = PrivateKeyDer::from_pem_slice(pem.key.as_bytes()).map_err(|_| {
            InvalidIdentity("the private key PEM holds no unencrypted private key".into())
        })?;
        let config = ServerConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .and_then(|builder| builder.with_no_client_auth().with_single_cert(chain, key))
            .map_err(|error| {
                InvalidIdentity(format!(
                    "the certificate and private key do not pair: {error}"
                ))
            })?;
        Ok(Self {
            config: Arc::new(config),
            fingerprint,
        })
    }

    /// What agents and the center pin to trust this hub.
    pub fn fingerprint(&self) -> &CertPin {
        &self.fingerprint
    }

    pub(crate) fn config(&self) -> &Arc<ServerConfig> {
        &self.config
    }
}

impl fmt::Debug for HubIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HubIdentity")
            .field("fingerprint", &self.fingerprint)
            .finish_non_exhaustive()
    }
}

fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

/// Trusts exactly the hub certificate whose fingerprint is `pin`, whatever names or issuer
/// it carries. The handshake signature is still checked, so only the holder of the pinned
/// certificate's private key gets through.
#[derive(Debug)]
struct PinVerifier {
    pin: CertPin,
    provider: Arc<CryptoProvider>,
}

/// The certificate a hub presented in place of the pinned one, carried out of the
/// handshake inside rustls's error.
#[derive(Debug, thiserror::Error)]
#[error("the hub presented certificate {0}")]
struct Unpinned(CertPin);

impl ServerCertVerifier for PinVerifier {
    fn verify_server_cert(
        &self,
        leaf: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let presented = CertPin::of(leaf);
        if presented == self.pin {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::InvalidCertificate(CertificateError::Other(
                OtherError(Arc::new(Unpinned(presented))),
            )))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            signature,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            signature,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

pub(crate) fn client_connection(pin: &CertPin) -> io::Result<ClientConnection> {
    let provider = provider();
    let verifier = Arc::new(PinVerifier {
        pin: pin.clone(),
        provider: Arc::clone(&provider),
    });
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    let name = ServerName::try_from(HUB_NAME).map_err(io::Error::other)?;
    ClientConnection::new(Arc::new(config), name).map_err(io::Error::other)
}

/// A failed client handshake as callers branch on it.
fn handshake_error(error: io::Error) -> LinkError {
    let presented = error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<rustls::Error>())
        .and_then(|tls| match tls {
            rustls::Error::InvalidCertificate(CertificateError::Other(other)) => {
                other.0.downcast_ref::<Unpinned>()
            }
            _ => None,
        })
        .map(|Unpinned(presented)| presented.clone());
    match presented {
        Some(presented) => LinkError::WrongCertificate { presented },
        None => LinkError::Io(error),
    }
}

/// One connection to or through the hub: a TCP stream, carried in TLS on a hop to a hub
/// that has an identity.
pub struct Wire {
    socket: Socket,
    tls: Option<Box<Connection>>,
}

/// A TCP stream whose reads and writes, while `deadline` is set, wait only for what is left
/// of it. A peer that drips one byte at a time, or stops reading what a TLS handshake
/// sends it, cannot stretch a line or a handshake past it.
struct Socket {
    tcp: TcpStream,
    deadline: Option<Instant>,
}

impl Socket {
    /// What is left before the deadline, or `TimedOut` once it has passed. `None` when no
    /// deadline is set.
    fn time_left(&self) -> io::Result<Option<Duration>> {
        let Some(deadline) = self.deadline else {
            return Ok(None);
        };
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(Some(left))
    }
}

impl Read for Socket {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(left) = self.time_left()? {
            self.tcp.set_read_timeout(Some(left))?;
        }
        self.tcp.read(buf)
    }
}

impl Write for Socket {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Some(left) = self.time_left()? {
            self.tcp.set_write_timeout(Some(left))?;
        }
        self.tcp.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.tcp.flush()
    }
}

impl Wire {
    pub(crate) fn plain(tcp: TcpStream) -> Self {
        Self {
            socket: Socket {
                tcp,
                deadline: None,
            },
            tls: None,
        }
    }

    /// Dials `addr`. With a pin, completes a TLS handshake that trusts only the hub
    /// certificate it names, within `HANDSHAKE_TIMEOUT`, before any other byte is sent.
    pub(crate) fn connect(addr: SocketAddr, pin: Option<&CertPin>) -> Result<Self, LinkError> {
        let mut wire = Self::plain(TcpStream::connect(addr)?);
        if let Some(pin) = pin {
            let conn = client_connection(pin)?;
            wire.within(HANDSHAKE_TIMEOUT, |wire| wire.handshake(conn.into()))
                .map_err(handshake_error)?;
        }
        Ok(wire)
    }

    /// Completes the server side of a TLS handshake that presents `config`'s certificate.
    pub(crate) fn accept_tls(&mut self, config: &Arc<ServerConfig>) -> io::Result<()> {
        let conn = ServerConnection::new(Arc::clone(config)).map_err(io::Error::other)?;
        self.handshake(conn.into())
    }

    fn handshake(&mut self, mut conn: Connection) -> io::Result<()> {
        while conn.is_handshaking() {
            conn.complete_io(&mut self.socket)?;
        }
        self.tls = Some(Box::new(conn));
        Ok(())
    }

    /// Runs `f` with every socket read and write bounded so that together they end within
    /// `timeout`, however `f` paces them and however slowly the peer drains what it is
    /// sent. Both timeouts are cleared afterwards, even when `f` fails.
    pub(crate) fn within<T>(
        &mut self,
        timeout: Duration,
        f: impl FnOnce(&mut Self) -> io::Result<T>,
    ) -> io::Result<T> {
        self.socket.deadline = Some(Instant::now() + timeout);
        let result = f(self);
        self.socket.deadline = None;
        let restored = self
            .socket
            .tcp
            .set_read_timeout(None)
            .and(self.socket.tcp.set_write_timeout(None));
        let value = result?;
        restored?;
        Ok(value)
    }

    /// A second handle to the TCP stream underneath, so another thread can shut it down.
    pub(crate) fn try_clone_socket(&self) -> io::Result<TcpStream> {
        self.socket.tcp.try_clone()
    }

    /// The TCP stream and its TLS state, for the splice to drive without blocking.
    pub(crate) fn into_parts(self) -> (TcpStream, Option<Box<Connection>>) {
        (self.socket.tcp, self.tls)
    }

    /// As [`TcpStream::set_read_timeout`].
    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.socket.tcp.set_read_timeout(timeout)
    }

    /// As [`TcpStream::shutdown`]. Over TLS, shutting the write side first tells the peer
    /// that the stream ended where it did and was not cut short.
    pub fn shutdown(&mut self, how: Shutdown) -> io::Result<()> {
        if let Some(tls) = &mut self.tls
            && how != Shutdown::Read
        {
            tls.send_close_notify();
            send_queued(tls, &mut self.socket)?;
        }
        self.socket.tcp.shutdown(how)
    }
}

/// Writes every TLS record `tls` has queued.
fn send_queued(tls: &mut Connection, socket: &mut Socket) -> io::Result<()> {
    while tls.wants_write() {
        tls.write_tls(socket)?;
    }
    Ok(())
}

impl Read for Wire {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let Some(tls) = &mut self.tls else {
            return self.socket.read(buf);
        };
        loop {
            match tls.reader().read(buf) {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                read => return read,
            }
            // Sends any record rustls queued, such as a key update, then reads more.
            tls.complete_io(&mut self.socket)?;
        }
    }
}

impl Write for Wire {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let Some(tls) = &mut self.tls else {
            return self.socket.write(buf);
        };
        let written = tls.writer().write(buf)?;
        send_queued(tls, &mut self.socket)?;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        match &mut self.tls {
            Some(tls) => send_queued(tls, &mut self.socket),
            None => self.socket.flush(),
        }
    }
}

impl fmt::Debug for Wire {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Wire")
            .field("peer", &self.socket.tcp.peer_addr().ok())
            .field("tls", &self.tls.is_some())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::thread;

    fn identity() -> HubIdentity {
        HubIdentity::from_pem(&IdentityPem::generate().expect("generate")).expect("identity")
    }

    fn verify(verifier: &PinVerifier, leaf: &CertificateDer<'_>) -> Result<(), rustls::Error> {
        let name = ServerName::try_from(HUB_NAME).expect("name");
        verifier
            .verify_server_cert(leaf, &[], &name, &[], UnixTime::now())
            .map(drop)
    }

    #[test]
    fn a_fingerprint_is_the_lowercase_hex_sha256_of_the_certificate() {
        let pin = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

        assert_eq!(CertPin::of(b"abc").as_str(), pin);
        assert_eq!(
            CertPin::parse(&pin.to_ascii_uppercase()),
            Ok(CertPin::of(b"abc"))
        );
        let colons: Vec<String> = pin
            .as_bytes()
            .chunks(2)
            .map(|byte| String::from_utf8_lossy(byte).into_owned())
            .collect();
        assert_eq!(CertPin::parse(&colons.join(":")), Ok(CertPin::of(b"abc")));
        for bad in [&pin[1..], &format!("{pin}0"), &pin.replace('b', "g"), ""] {
            assert_eq!(CertPin::parse(bad), Err(InvalidCertPin), "{bad:?}");
        }
    }

    #[test]
    fn the_verifier_accepts_only_the_pinned_certificate() {
        let pem = IdentityPem::generate().expect("generate");
        let leaf = CertificateDer::from_pem_slice(pem.cert.as_bytes()).expect("leaf");
        let pinned = PinVerifier {
            pin: CertPin::of(&leaf),
            provider: provider(),
        };
        let other = PinVerifier {
            pin: CertPin::of(b"another certificate"),
            provider: provider(),
        };

        assert!(verify(&pinned, &leaf).is_ok());
        let refused = verify(&other, &leaf);
        assert!(
            matches!(
                &refused,
                Err(rustls::Error::InvalidCertificate(CertificateError::Other(error)))
                    if error.0.downcast_ref::<Unpinned>().is_some_and(|Unpinned(presented)| *presented == CertPin::of(&leaf))
            ),
            "{refused:?}"
        );
    }

    #[test]
    fn an_identity_fingerprints_its_certificate_and_never_prints_its_key() {
        let pem = IdentityPem::generate().expect("generate");
        let identity = HubIdentity::from_pem(&pem).expect("identity");
        let leaf = CertificateDer::from_pem_slice(pem.cert.as_bytes()).expect("leaf");

        assert_eq!(identity.fingerprint(), &CertPin::of(&leaf));
        let key_body = pem.key.lines().nth(1).expect("a line of key");
        assert!(!format!("{pem:?}").contains(key_body));
        assert!(!format!("{identity:?}").contains(key_body));
    }

    #[test]
    fn a_key_from_another_identity_is_refused() {
        let ours = IdentityPem::generate().expect("generate");
        let theirs = IdentityPem::generate().expect("generate");

        let mixed = IdentityPem {
            cert: ours.cert,
            key: theirs.key,
        };

        assert!(HubIdentity::from_pem(&mixed).is_err());
    }

    #[test]
    fn a_tls_handshake_dripped_inside_each_read_timeout_still_ends_at_the_deadline() {
        const TIMEOUT: Duration = Duration::from_millis(300);
        let identity = identity();
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let mut peer = TcpStream::connect(listener.local_addr().expect("address")).expect("dial");
        peer.set_nodelay(true).expect("no delay");
        let (conn, _) = listener.accept().expect("accept");
        // A TLS record header that promises a long handshake record, then one byte at a
        // time. The dripping stops on its own so a failing run still ends.
        thread::spawn(move || {
            let started = Instant::now();
            let _ = peer.write_all(&[0x16, 0x03, 0x01, 0x40, 0x00]);
            while started.elapsed() < TIMEOUT * 10 && peer.write_all(&[0]).is_ok() {
                thread::sleep(TIMEOUT / 4);
            }
        });

        let started = Instant::now();
        let mut wire = Wire::plain(conn);
        let accepted = wire.within(TIMEOUT, |wire| wire.accept_tls(identity.config()));

        assert!(accepted.is_err(), "{accepted:?}");
        assert!(started.elapsed() < TIMEOUT * 2, "{:?}", started.elapsed());
    }

    #[test]
    fn writes_to_a_peer_that_stops_reading_end_at_the_deadline() {
        const TIMEOUT: Duration = Duration::from_millis(300);
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let _stalled = TcpStream::connect(listener.local_addr().expect("address")).expect("dial");
        let (conn, _) = listener.accept().expect("accept");
        let (done, outcome) = mpsc::channel();
        // A blocked write would hold this thread forever, so the test waits on a channel.
        thread::spawn(move || {
            let started = Instant::now();
            let mut wire = Wire::plain(conn);
            let sent = wire.within(TIMEOUT, |wire| -> io::Result<()> {
                loop {
                    wire.write_all(&[0; 64 * 1024])?;
                }
            });
            let _ = done.send((sent, started.elapsed()));
        });

        let (sent, elapsed) = outcome
            .recv_timeout(TIMEOUT * 10)
            .expect("a write still blocks past the deadline");

        assert!(sent.is_err(), "{sent:?}");
        assert!(elapsed < TIMEOUT * 2, "{elapsed:?}");
    }
}
