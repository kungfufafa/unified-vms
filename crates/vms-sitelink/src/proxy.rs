use crate::tls::Wire;
use mio::net::TcpStream as Socket;
use mio::{Events, Interest, Poll, Registry, Token};
use rustls::Connection;
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::ops::Range;
use std::time::Duration;

/// How long `proxy_to` waits for the server at `local` to accept, so a gateway that
/// is unreachable on the LAN cannot hold a park worker forever.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// The most one direction of a splice holds between reading and writing: one TLS record.
const CHUNK: usize = 16 * 1024;

/// An agent backend that copies each tunnel connection, both ways, to a fresh
/// connection to the server at `local`, such as the shop's gateway. It never reads
/// the bytes, so HTTP keep-alive, chunked bodies and long video streams pass
/// unchanged. When nothing answers at `local` within `CONNECT_TIMEOUT`, the tunnel
/// connection is closed and the center sees its stream end.
pub fn proxy_to(local: SocketAddr) -> impl Fn(Wire) + Clone + Send + Sync + 'static {
    move |tunnel| {
        if let Ok(server) = TcpStream::connect_timeout(&local, CONNECT_TIMEOUT) {
            let _ = splice(tunnel, Wire::plain(server));
        }
    }
}

/// Copies bytes both ways between `a` and `b` until both directions have ended.
///
/// One thread owns both ends, because a TLS stream cannot be split between threads. It
/// waits on a `mio::Poll` until either socket is ready, then moves what it can each way
/// without blocking, so both directions run at once. Each direction holds at most one
/// chunk: a slow reader slows only the writer that feeds it, while the other direction
/// carries on. v1 cost: every splice keeps its own thread and its own `Poll`, one OS
/// handle per stream. One poller shared by every splice would serve many streams on
/// fewer threads, if the hub ever needs that.
///
/// A direction whose source ends shuts down the write side it fed, so its peer sees the
/// stream end. The hub ends TLS on each hop, so a source that stops without a TLS
/// close_notify still reaches the other hop as a clean end, as a TCP FIN did before TLS.
/// HTTP framing is what tells a cut-short response. A destination that cannot be
/// written ends both directions.
pub(crate) fn splice(a: Wire, b: Wire) -> io::Result<()> {
    let mut poll = Poll::new()?;
    let registry = poll.registry();
    let mut ends = [
        End::new(a, registry, Token(0))?,
        End::new(b, registry, Token(1))?,
    ];
    let [mut a_to_b, mut b_to_a] = [Flow::new(), Flow::new()];
    let mut events = Events::with_capacity(4);
    loop {
        let [a, b] = &mut ends;
        let moved_a = a_to_b.step(a, b)?;
        let moved_b = b_to_a.step(b, a)?;
        if a_to_b.finished && b_to_a.finished {
            return Ok(());
        }
        let registry = poll.registry();
        a.listen(registry, b_to_a.owes_output())?;
        b.listen(registry, a_to_b.owes_output())?;
        // mio reports readiness once per change, so it waits only after a round in which
        // every end that could move reported `WouldBlock`.
        if !moved_a && !moved_b {
            match poll.poll(&mut events, None) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                polled => polled?,
            }
        }
    }
}

/// One side of a splice, driven without blocking.
struct End {
    socket: Socket,
    tls: Option<Box<Connection>>,
    token: Token,
    /// What `socket` is registered for now.
    interest: Interest,
}

impl End {
    fn new(wire: Wire, registry: &Registry, token: Token) -> io::Result<Self> {
        let (tcp, tls) = wire.into_parts();
        tcp.set_nonblocking(true)?;
        let mut socket = Socket::from_std(tcp);
        registry.register(&mut socket, token, Interest::READABLE)?;
        Ok(Self {
            socket,
            tls,
            token,
            interest: Interest::READABLE,
        })
    }

    /// Waits for writability only while something waits for room in the socket: `owed`
    /// output from the other end, or TLS records already queued. A writable socket wakes
    /// `poll` at once, so asking for writes with nothing to write spins the splice.
    fn listen(&mut self, registry: &Registry, owed: bool) -> io::Result<()> {
        let queued = self.tls.as_ref().is_some_and(|tls| tls.wants_write());
        let interest = if owed || queued {
            Interest::READABLE | Interest::WRITABLE
        } else {
            Interest::READABLE
        };
        if interest != self.interest {
            registry.reregister(&mut self.socket, self.token, interest)?;
            self.interest = interest;
        }
        Ok(())
    }

    /// Plaintext from the peer: `Ok(0)` once it ended the stream cleanly, `WouldBlock`
    /// while nothing new has arrived. Plaintext rustls already holds, such as bytes that
    /// came in the record with the handshake line, comes first.
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let Some(tls) = &mut self.tls else {
            return self.socket.read(buf);
        };
        loop {
            tls.process_new_packets()
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            match tls.reader().read(buf) {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                read => return read,
            }
            tls.read_tls(&mut self.socket)?;
        }
    }

    /// Hands `data` to the peer and returns how much it took: none while the socket is
    /// full.
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        match &mut self.tls {
            Some(tls) => write_over_tls(tls, &mut self.socket, data),
            None => self.socket.write(data),
        }
    }

    /// Writes the TLS records already queued, as far as the socket takes them. True when
    /// none is left.
    fn send_queued(&mut self) -> io::Result<bool> {
        match &mut self.tls {
            Some(tls) => send_queued(tls, &mut self.socket),
            None => Ok(true),
        }
    }

    /// Tells the peer that nothing follows what was already written: a TLS close_notify,
    /// then a TCP FIN. False while queued records still wait for room in the socket.
    fn finish(&mut self) -> io::Result<bool> {
        if let Some(tls) = &mut self.tls {
            tls.send_close_notify();
        }
        if !self.send_queued()? {
            return Ok(false);
        }
        self.socket.shutdown(Shutdown::Write)?;
        Ok(true)
    }
}

/// Hands `data` to rustls and sends what the socket takes. Returns how much rustls took,
/// even when the socket took none of its records yet: they go out with the next send, so
/// the caller must not offer those bytes again.
fn write_over_tls(tls: &mut Connection, socket: &mut impl Write, data: &[u8]) -> io::Result<usize> {
    send_queued(tls, socket)?;
    let taken = tls.writer().write(data)?;
    send_queued(tls, socket)?;
    Ok(taken)
}

/// Writes the TLS records already queued, as far as the socket takes them. True when none
/// is left. A socket that is full, interrupted or takes nothing leaves the rest queued.
fn send_queued(tls: &mut Connection, socket: &mut impl Write) -> io::Result<bool> {
    while tls.wants_write() {
        match tls.write_tls(socket) {
            Ok(0) => return Ok(false),
            Ok(_) => {}
            Err(error) if is_retry(&error) => return Ok(false),
            Err(error) => return Err(error),
        }
    }
    Ok(true)
}

/// One direction of a splice.
struct Flow {
    buf: Box<[u8]>,
    /// What was read from the source and not yet taken by the destination.
    pending: Range<usize>,
    /// The source will send nothing more.
    drained: bool,
    /// The destination was told so.
    finished: bool,
}

impl Flow {
    fn new() -> Self {
        Self {
            buf: vec![0; CHUNK].into_boxed_slice(),
            pending: 0..0,
            drained: false,
            finished: false,
        }
    }

    /// The destination still has bytes or the end of the stream to receive.
    fn owes_output(&self) -> bool {
        !self.pending.is_empty() || (self.drained && !self.finished)
    }

    /// Moves what it can from `src` to `dst` without blocking. True if anything moved.
    fn step(&mut self, src: &mut End, dst: &mut End) -> io::Result<bool> {
        let mut moved = false;
        if self.pending.is_empty() && !self.drained {
            match src.read(&mut self.buf) {
                Ok(0) => self.drained = true,
                Ok(n) => self.pending = 0..n,
                Err(error) if is_retry(&error) => {}
                // A source that breaks has ended, as if it closed.
                Err(_) => self.drained = true,
            }
            moved = !self.pending.is_empty() || self.drained;
        }
        if self.pending.is_empty() {
            dst.send_queued()?;
        } else {
            match dst.write(&self.buf[self.pending.clone()]) {
                Ok(n) => {
                    self.pending.start += n;
                    moved |= n > 0;
                }
                Err(error) if is_retry(&error) => {}
                Err(error) => return Err(error),
            }
        }
        if self.drained && self.pending.is_empty() && !self.finished {
            // A destination that has gone away needs no telling.
            self.finished = dst.finish().unwrap_or(true);
            moved |= self.finished;
        }
        Ok(moved)
    }
}

fn is_retry(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tls::{self, HubIdentity, IdentityPem};
    use crate::wire;
    use rustls::ServerConnection;
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::thread;

    const PATIENCE: Duration = Duration::from_secs(5);

    /// A socket whose first write is interrupted before it takes anything. It keeps every
    /// byte it takes after that.
    #[derive(Default)]
    struct InterruptedOnce {
        interrupted: bool,
        sent: Vec<u8>,
    }

    impl Write for InterruptedOnce {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if !self.interrupted {
                self.interrupted = true;
                return Err(io::ErrorKind::Interrupted.into());
            }
            self.sent.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Hands every record `from` has queued to `to`.
    fn deliver(from: &mut Connection, to: &mut Connection) {
        let mut records = Vec::new();
        while from.wants_write() {
            from.write_tls(&mut records).expect("queue records");
        }
        let mut records = &records[..];
        while !records.is_empty() {
            to.read_tls(&mut records).expect("receive records");
            to.process_new_packets().expect("valid records");
        }
    }

    #[test]
    fn an_interrupted_send_never_repeats_bytes_rustls_already_took() {
        let identity =
            HubIdentity::from_pem(&IdentityPem::generate().expect("generate")).expect("identity");
        let mut sender: Connection = tls::client_connection(identity.fingerprint())
            .expect("client")
            .into();
        let mut receiver: Connection = ServerConnection::new(Arc::clone(identity.config()))
            .expect("server")
            .into();
        while sender.is_handshaking() || receiver.is_handshaking() {
            deliver(&mut sender, &mut receiver);
            deliver(&mut receiver, &mut sender);
        }
        let mut socket = InterruptedOnce::default();

        // As a splice direction does: offer what the destination has not taken, and
        // offer it again after a retryable error.
        let mut pending = &b"hello"[..];
        while !pending.is_empty() {
            match write_over_tls(&mut sender, &mut socket, pending) {
                Ok(taken) => pending = &pending[taken..],
                Err(error) if is_retry(&error) => {}
                Err(error) => panic!("send failed: {error}"),
            }
        }
        assert!(send_queued(&mut sender, &mut socket).expect("flush"));

        let mut records = &socket.sent[..];
        while !records.is_empty() {
            receiver.read_tls(&mut records).expect("receive records");
            receiver.process_new_packets().expect("valid records");
        }
        let mut received = Vec::new();
        let read = receiver.reader().read_to_end(&mut received);
        assert!(
            matches!(&read, Err(error) if error.kind() == io::ErrorKind::WouldBlock),
            "{read:?}"
        );
        assert!(socket.interrupted);
        assert_eq!(received, b"hello");
    }

    #[test]
    fn bytes_sent_with_the_first_line_are_spliced_first() {
        let identity =
            HubIdentity::from_pem(&IdentityPem::generate().expect("generate")).expect("identity");
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("address");
        let pin = identity.fingerprint().clone();
        let client = thread::spawn(move || {
            let mut client = Wire::connect(addr, Some(&pin)).expect("handshake");
            // One write, so the line and what follows it travel in one TLS record. The
            // client then waits, as an HTTP client waits for its response, so no new bytes
            // reach the socket to wake the splice.
            client
                .write_all(b"SITE x\nGET / HTTP/1.1\r\n\r\n")
                .expect("send");
            client
        });
        let (conn, _) = listener.accept().expect("accept");
        let mut hub_side = Wire::plain(conn);
        hub_side.accept_tls(identity.config()).expect("handshake");
        let line = wire::read_line(&mut hub_side).expect("first line");
        let sink = TcpListener::bind("127.0.0.1:0").expect("bind sink");
        let to_sink = TcpStream::connect(sink.local_addr().expect("address")).expect("dial sink");
        let (mut received, _) = sink.accept().expect("accept sink");
        received
            .set_read_timeout(Some(PATIENCE))
            .expect("read timeout");
        let _client = client.join().expect("client");

        thread::spawn(move || splice(hub_side, Wire::plain(to_sink)));
        let mut rest = [0; 18];
        received.read_exact(&mut rest).expect("spliced bytes");

        assert_eq!(line, "SITE x");
        assert_eq!(&rest, b"GET / HTTP/1.1\r\n\r\n");
    }
}
