use std::fmt;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme, StreamOwned};
use sha2::{Digest, Sha256};
use ureq::unversioned::resolver::DefaultResolver;
use ureq::unversioned::transport::{
    Buffers, ConnectionDetails, Connector, Either, LazyBuffers, NextTimeout, TcpConnector,
    Transport, TransportAdapter,
};
use vms_domain::{VmsError, VmsResult};

pub(crate) type PinLookup = Arc<dyn Fn(&str, u16) -> VmsResult<Option<String>> + Send + Sync>;

pub fn pin_endpoint(host: &str, port: u16) -> (String, u16) {
    (host.trim_matches(['[', ']']).to_ascii_lowercase(), port)
}

pub(crate) fn agent(config: ureq::config::Config, lookup: PinLookup) -> ureq::Agent {
    ureq::Agent::with_parts(
        config,
        ().chain(TcpConnector::default())
            .chain(PinConnector(lookup)),
        DefaultResolver::default(),
    )
}

struct PinConnector(PinLookup);

impl fmt::Debug for PinConnector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PinConnector")
    }
}

impl<T: Transport> Connector<T> for PinConnector {
    type Out = Either<T, TlsTransport>;

    fn connect(
        &self,
        details: &ConnectionDetails,
        chained: Option<T>,
    ) -> Result<Option<Self::Out>, ureq::Error> {
        let Some(transport) = chained else {
            return Err(ureq::Error::ConnectionFailed);
        };
        if !details.needs_tls() {
            return Ok(Some(Either::A(transport)));
        }
        let authority = details
            .uri
            .authority()
            .ok_or(ureq::Error::Tls("missing device authority"))?;
        let (host, port) = pin_endpoint(authority.host(), authority.port_u16().unwrap_or(443));
        let expected = (self.0)(&host, port).map_err(|e| ureq::Error::Other(Box::new(e)))?;
        let server =
            ServerName::try_from(host).map_err(|_| ureq::Error::Tls("invalid TLS server name"))?;
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let verifier = Arc::new(PinVerifier {
            expected,
            provider: provider.clone(),
            failure: Mutex::new(None),
        });
        let config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .dangerous()
            .with_custom_certificate_verifier(verifier.clone())
            .with_no_client_auth();
        let mut conn = ClientConnection::new(Arc::new(config), server)?;
        let mut socket = TransportAdapter::new(transport.boxed(), details.current_time.clone());
        socket.set_timeout(details.timeout);
        if let Err(err) = conn.complete_io(&mut socket) {
            if let Ok(mut failure) = verifier.failure.lock()
                && let Some(pin_error) = failure.take()
            {
                return Err(ureq::Error::Other(Box::new(pin_error)));
            }
            return Err(err.into());
        }
        Ok(Some(Either::B(TlsTransport {
            buffers: LazyBuffers::new(
                details.config.input_buffer_size(),
                details.config.output_buffer_size(),
            ),
            stream: StreamOwned::new(conn, socket),
        })))
    }
}

fn verify_leaf(expected: Option<&str>, der: &[u8]) -> VmsResult<()> {
    let presented = hex::encode(Sha256::digest(der));
    match expected {
        Some(expected) if expected == presented => Ok(()),
        Some(expected) => Err(VmsError::CertificateMismatch {
            expected: expected.to_owned(),
            presented,
        }),
        None => Err(VmsError::CertificateUntrusted {
            fingerprint: presented,
        }),
    }
}

#[derive(Debug)]
struct PinVerifier {
    expected: Option<String>,
    provider: Arc<CryptoProvider>,
    failure: Mutex<Option<VmsError>>,
}

impl ServerCertVerifier for PinVerifier {
    fn verify_server_cert(
        &self,
        leaf: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        match verify_leaf(self.expected.as_deref(), leaf.as_ref()) {
            Ok(()) => Ok(ServerCertVerified::assertion()),
            Err(error) => {
                if let Ok(mut failure) = self.failure.lock() {
                    *failure = Some(error);
                }
                Err(rustls::Error::InvalidCertificate(
                    rustls::CertificateError::ApplicationVerificationFailure,
                ))
            }
        }
    }

    fn verify_tls12_signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            msg,
            cert,
            signature,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            msg,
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

struct TlsTransport {
    buffers: LazyBuffers,
    stream: StreamOwned<ClientConnection, TransportAdapter>,
}

impl fmt::Debug for TlsTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TlsTransport")
    }
}

impl Transport for TlsTransport {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        self.stream.get_mut().set_timeout(timeout);
        self.stream.write_all(&self.buffers.output()[..amount])?;
        Ok(())
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        self.stream.get_mut().set_timeout(timeout);
        let amount = self.stream.read(self.buffers.input_append_buf())?;
        self.buffers.input_appended(amount);
        Ok(amount > 0)
    }

    fn is_open(&mut self) -> bool {
        self.stream.get_mut().get_mut().is_open()
    }

    fn is_tls(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_exact_sha256_leaf_pin() {
        let cert = b"abc";
        let pin = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(
            verify_leaf(None, cert),
            Err(VmsError::CertificateUntrusted {
                fingerprint: pin.into()
            })
        );
        assert!(verify_leaf(Some(pin), cert).is_ok());
        assert!(
            matches!(verify_leaf(Some(pin), b"different"), Err(VmsError::CertificateMismatch { expected, .. }) if expected == pin)
        );
    }

    #[test]
    fn self_signed_https_does_not_receive_http_until_pinned() {
        use rustls::pki_types::PrivatePkcs8KeyDer;
        use std::net::TcpListener;
        use std::time::Duration;
        let rcgen::CertifiedKey { cert, signing_key } =
            rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let fingerprint = hex::encode(Sha256::digest(cert.der()));
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            PrivatePkcs8KeyDer::from(signing_key.serialize_der()).into(),
        )
        .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("https://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let config = Arc::new(config);
            let mut count = 0;
            for _ in 0..3 {
                let (socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let conn = rustls::ServerConnection::new(config.clone()).unwrap();
                let mut tls = StreamOwned::new(conn, socket);
                let mut buf = [0; 1024];
                if tls.read(&mut buf).is_ok_and(|n| n != 0) {
                    count += 1;
                    tls.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .unwrap();
                }
            }
            count
        });
        let pin = Arc::new(Mutex::new(None));
        let lookup = pin.clone();
        let http = crate::HttpClient::new(Duration::from_secs(3))
            .with_certificate_pins(move |_, _| Ok(lookup.lock().unwrap().clone()));
        assert_eq!(
            http.get(&url, None).unwrap_err(),
            VmsError::CertificateUntrusted {
                fingerprint: fingerprint.clone()
            }
        );
        *pin.lock().unwrap() = Some(fingerprint);
        assert_eq!(http.get(&url, None).unwrap().body, "ok");
        *pin.lock().unwrap() = Some("0".repeat(64));
        assert!(matches!(
            http.get(&url, None),
            Err(VmsError::CertificateMismatch { .. })
        ));
        assert_eq!(server.join().unwrap(), 1);
    }
}
