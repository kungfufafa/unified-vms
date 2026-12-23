use crate::{LinkError, wire};
use std::net::{SocketAddr, TcpStream};
use vms_domain::SiteId;

/// Opens a raw byte stream to `site`'s agent through the hub's center listener.
pub fn dial_site(center_addr: SocketAddr, site: &SiteId) -> Result<TcpStream, LinkError> {
    let mut stream = TcpStream::connect(center_addr)?;
    wire::write_line(&mut stream, &wire::site_request(site))?;
    wire::read_reply(&mut stream)?;
    Ok(stream)
}
