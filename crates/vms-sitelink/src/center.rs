use crate::LinkError;
use std::net::{SocketAddr, TcpStream};
use vms_domain::SiteId;

pub fn dial_site(_center_addr: SocketAddr, _site: &SiteId) -> Result<TcpStream, LinkError> {
    unimplemented!()
}
