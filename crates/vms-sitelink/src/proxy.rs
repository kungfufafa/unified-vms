use crate::tls::Wire;
use mio::net::TcpStream as Socket;
use mio::{Events, Interest, Poll, Token};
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
    let mut ends = [End::new(a)?, End::new(b)?];
    let mut poll = Poll::new()?;
    for (n, end) in ends.iter_mut().enumerate() {
        poll.registry().register(
            &mut end.socket,
            Token(n),
            Interest::READABLE | Interest::WRITABLE,
        )?;
    }
    let [mut a_to_b, mut b_to_a] = [Flow::new(), Flow::new()];
    let mut events = Events::with_capacity(4);
    loop {
        let [a, b] = &mut ends;
        let moved_a = a_to_b.step(a, b)?;
        let moved_b = b_to_a.step(b, a)?;
        if a_to_b.finished && b_to_a.finished {
            return Ok(());
        }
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
}

impl End {
    fn new(wire: Wire) -> io::Result<Self> {
        let (tcp, tls) = wire.into_parts();
        tcp.set_nonblocking(true)?;
        Ok(Self {
            socket: Socket::from_std(tcp),
            tls,
        })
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
        let Some(tls) = &mut self.tls else {
            return self.socket.write(data);
        };
        send_queued(tls, &mut self.socket)?;
        let taken = tls.writer().write(data)?;
        send_queued(tls, &mut self.socket)?;
        Ok(taken)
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

fn send_queued(tls: &mut Connection, socket: &mut Socket) -> io::Result<bool> {
    while tls.wants_write() {
        match tls.write_tls(socket) {
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(false),
            written => written?,
        };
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
    use crate::tls::{HubIdentity, IdentityPem};
    use crate::wire;
    use std::net::TcpListener;
    use std::thread;

    const PATIENCE: Duration = Duration::from_secs(5);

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
