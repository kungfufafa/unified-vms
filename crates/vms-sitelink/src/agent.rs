use crate::LinkError;
use crate::code::{Code, Token};
use crate::wire::{self, Hello};
use std::io;
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::thread;

const POOL: usize = 4;

type Backend = Arc<dyn Fn(TcpStream) + Send + Sync>;

/// A site's end of the tunnel. It keeps a pool of idle connections at the hub and
/// hands each one the hub splices to a center to `backend`. Dropping it ends the
/// session, and the hub then reports the site Offline.
#[derive(Debug)]
pub struct Agent {
    _session: TcpStream,
}

impl Agent {
    pub fn connect(
        hub: SocketAddr,
        code: &Code,
        backend: impl Fn(TcpStream) + Send + Sync + 'static,
    ) -> Result<Self, LinkError> {
        let mut session = TcpStream::connect(hub)?;
        wire::write_line(&mut session, &Hello::Pair(code.clone()).to_string())?;
        let token = Token::from_wire(&wire::read_reply(&mut session)?);
        let backend: Backend = Arc::new(backend);
        for _ in 0..POOL {
            park(hub, token.clone(), Arc::clone(&backend));
        }
        Ok(Self { _session: session })
    }
}

/// Parks one idle connection at the hub. When the hub sends `GO`, parks a
/// replacement and serves the spliced center with `backend`.
fn park(hub: SocketAddr, token: Token, backend: Backend) {
    thread::spawn(move || -> io::Result<()> {
        let mut conn = TcpStream::connect(hub)?;
        wire::write_line(&mut conn, &Hello::Join(token.clone()).to_string())?;
        if wire::read_line(&mut conn)? == wire::GO {
            park(hub, token, Arc::clone(&backend));
            backend(conn);
        }
        Ok(())
    });
}
