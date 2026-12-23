use crate::LinkError;
use crate::code::{Code, Token};
use crate::wire::{self, Hello};
use std::io;
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

const POOL: usize = 4;
/// A park worker's pause after its first failure. It doubles with each failure in a
/// row, up to `RETRY_MAX`.
const RETRY_FIRST: Duration = Duration::from_millis(50);
const RETRY_MAX: Duration = Duration::from_secs(1);

type Backend = Arc<dyn Fn(TcpStream) + Send + Sync>;

/// A site's end of the tunnel. It keeps a pool of idle connections at the hub and
/// hands each one the hub splices to a center to `backend`. Dropping it ends the
/// session, and the hub then reports the site Offline.
#[derive(Debug)]
pub struct Agent {
    _session: TcpStream,
    dropped: Arc<AtomicBool>,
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
        let dropped = Arc::new(AtomicBool::new(false));
        for _ in 0..POOL {
            park(
                hub,
                token.clone(),
                Arc::clone(&backend),
                Arc::clone(&dropped),
            );
        }
        Ok(Self {
            _session: session,
            dropped,
        })
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::Relaxed);
    }
}

/// Keeps one idle connection parked at the hub. When the hub sends `GO`, parks a
/// replacement and serves the spliced center with `backend`. A connection lost
/// before `GO` is dialled again after a pause, so a drained pool refills while the
/// session lives. The worker stops once the agent is dropped or the hub refuses
/// the token.
fn park(hub: SocketAddr, token: Token, backend: Backend, dropped: Arc<AtomicBool>) {
    thread::spawn(move || {
        let mut pause = RETRY_FIRST;
        while !dropped.load(Ordering::Relaxed) {
            match wait_for_go(hub, &token) {
                Ok(Some(conn)) => {
                    park(hub, token, Arc::clone(&backend), dropped);
                    backend(conn);
                    return;
                }
                Ok(None) => return,
                Err(_) => {
                    thread::sleep(pause);
                    pause = (pause * 2).min(RETRY_MAX);
                }
            }
        }
    });
}

/// Parks a connection, waits for `GO`, and answers `ACK` so the hub knows this end
/// is alive before it hands the connection to a center. `None` when the hub refuses
/// the token: the session is over, and no retry can bring it back.
fn wait_for_go(hub: SocketAddr, token: &Token) -> io::Result<Option<TcpStream>> {
    let mut conn = TcpStream::connect(hub)?;
    wire::write_line(&mut conn, &Hello::Join(token.clone()).to_string())?;
    if wire::read_line(&mut conn)? != wire::GO {
        return Ok(None);
    }
    wire::write_line(&mut conn, wire::ACK)?;
    Ok(Some(conn))
}
