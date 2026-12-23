use std::io;
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::thread;
use std::time::Duration;

/// How long `proxy_to` waits for the server at `local` to accept, so a gateway that
/// is unreachable on the LAN cannot hold a park worker forever.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// An agent backend that copies each tunnel connection, both ways, to a fresh
/// connection to the server at `local`, such as the shop's gateway. It never reads
/// the bytes, so HTTP keep-alive, chunked bodies and long video streams pass
/// unchanged. When nothing answers at `local` within `CONNECT_TIMEOUT`, the tunnel
/// connection is closed and the center sees its stream end.
pub fn proxy_to(local: SocketAddr) -> impl Fn(TcpStream) + Clone + Send + Sync + 'static {
    move |tunnel| {
        if let Ok(server) = TcpStream::connect_timeout(&local, CONNECT_TIMEOUT) {
            let _ = splice(tunnel, server);
        }
    }
}

/// Copies `a` to `b` on a new thread and `b` to `a` on this one, returning once `b`
/// has nothing more to send. Each direction that ends shuts down the write side it
/// fed, so its peer sees the end of the stream while the other direction runs on.
pub(crate) fn splice(a: TcpStream, b: TcpStream) -> io::Result<()> {
    let a_out = a.try_clone()?;
    let b_out = b.try_clone()?;
    thread::spawn(move || pipe(a, b_out));
    pipe(b, a_out);
    Ok(())
}

fn pipe(mut from: TcpStream, mut to: TcpStream) {
    let _ = io::copy(&mut from, &mut to);
    let _ = to.shutdown(Shutdown::Write);
}
