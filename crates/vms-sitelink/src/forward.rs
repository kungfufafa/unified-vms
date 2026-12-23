use crate::center::dial_site;
use crate::code::OwnerToken;
use crate::hub::{Listening, serve_each};
use crate::proxy::splice;
use crate::tls::{CertPin, Wire};
use std::io;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use vms_domain::SiteId;

/// A loopback port at the center that leads to one site. Each connection it accepts is
/// spliced to a fresh stream through the hub to the site's agent, so an HTTP client can
/// use `http://<local_addr>` as the site's gateway origin. When the hub refuses, the
/// connection is closed and the client sees its stream end. Dropping it closes the
/// port, and connections already forwarded run on until one end closes.
#[derive(Debug)]
pub struct SiteForward {
    local_addr: SocketAddr,
    route: Arc<Route>,
    accepting: Option<JoinHandle<()>>,
}

#[derive(Debug)]
struct Route {
    center_addr: SocketAddr,
    pin: Option<CertPin>,
    owner: OwnerToken,
    site: SiteId,
    closed: AtomicBool,
}

/// Opens a [`SiteForward`] to `site` through the hub's center listener at
/// `center_addr`, presenting `owner` on every connection it forwards. With `pin`, each
/// connection to the hub is TLS that trusts only the certificate the pin names.
pub fn forward_site(
    center_addr: SocketAddr,
    pin: Option<CertPin>,
    owner: OwnerToken,
    site: SiteId,
) -> io::Result<SiteForward> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let local_addr = listener.local_addr()?;
    listener.set_nonblocking(true)?;
    let route = Arc::new(Route {
        center_addr,
        pin,
        owner,
        site,
        closed: AtomicBool::new(false),
    });
    let accepting = Some(serve_each(listener, &route, forward));
    Ok(SiteForward {
        local_addr,
        route,
        accepting,
    })
}

impl SiteForward {
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }
}

impl Drop for SiteForward {
    fn drop(&mut self) {
        self.route.closed.store(true, Ordering::Relaxed);
        if let Some(accepting) = self.accepting.take() {
            let _ = accepting.join();
        }
    }
}

impl Listening for Route {
    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }
}

fn forward(route: &Route, local: TcpStream, _peer: SocketAddr) -> io::Result<()> {
    match dial_site(
        route.center_addr,
        route.pin.as_ref(),
        &route.owner,
        &route.site,
    ) {
        Ok(tunnel) => splice(Wire::plain(local), tunnel),
        Err(_) => Ok(()),
    }
}
