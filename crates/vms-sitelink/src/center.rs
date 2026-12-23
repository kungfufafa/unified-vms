//! Every function here dials the hub's center listener at `center_addr`. With `pin`, the
//! connection is TLS that trusts only the certificate the pin names, and a hub presenting
//! another fails with `LinkError::WrongCertificate` before the owner token is sent. With
//! `None`, it is plaintext, for a hub bound without an identity.

use crate::code::{Code, OwnerToken};
use crate::tls::Wire;
use crate::wire::{self, Request};
use crate::{CertPin, LinkError, LinkState};
use std::net::SocketAddr;
use std::time::Duration;
use vms_domain::SiteId;

/// Opens a byte stream to `site`'s agent through the hub.
pub fn dial_site(
    center_addr: SocketAddr,
    pin: Option<&CertPin>,
    owner: &OwnerToken,
    site: &SiteId,
) -> Result<Wire, LinkError> {
    ask(center_addr, pin, owner, &Request::Site(site.clone())).map(|(stream, _)| stream)
}

/// Asks the hub for a one-time code that pairs the next agent presenting it with
/// `site` within `ttl`, counted in whole seconds.
pub fn request_code(
    center_addr: SocketAddr,
    pin: Option<&CertPin>,
    owner: &OwnerToken,
    site: &SiteId,
    ttl: Duration,
) -> Result<Code, LinkError> {
    let request = Request::Mint {
        site: site.clone(),
        ttl,
    };
    let (_, code) = ask(center_addr, pin, owner, &request)?;
    Code::parse(&code).map_err(|_| LinkError::Protocol)
}

/// Reads `site`'s link state from the hub. A site the hub never issued a code for
/// reads Offline. Like a site whose agent went away, only a fresh code brings it
/// online.
pub fn site_status(
    center_addr: SocketAddr,
    pin: Option<&CertPin>,
    owner: &OwnerToken,
    site: &SiteId,
) -> Result<LinkState, LinkError> {
    let (_, state) = ask(center_addr, pin, owner, &Request::Status(site.clone()))?;
    LinkState::from_wire(&state).ok_or(LinkError::Protocol)
}

/// Sends `request` signed with `owner`, and returns the stream with the detail of the
/// hub's `OK`.
fn ask(
    center_addr: SocketAddr,
    pin: Option<&CertPin>,
    owner: &OwnerToken,
    request: &Request,
) -> Result<(Wire, String), LinkError> {
    let mut stream = Wire::connect(center_addr, pin)?;
    wire::write_line(&mut stream, &request.line(owner))?;
    let detail = wire::read_reply(&mut stream)?;
    Ok((stream, detail))
}
