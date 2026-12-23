use crate::Code;
use std::io;
use std::net::{SocketAddr, ToSocketAddrs};
use std::time::Duration;
use vms_domain::SiteId;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkState {
    Pending,
    Online,
    Offline,
}

pub struct Hub {
    agent_addr: SocketAddr,
    center_addr: SocketAddr,
}

impl Hub {
    pub fn bind(
        _agent_addr: impl ToSocketAddrs,
        _center_addr: impl ToSocketAddrs,
    ) -> io::Result<Self> {
        unimplemented!()
    }

    pub fn agent_addr(&self) -> SocketAddr {
        self.agent_addr
    }

    pub fn center_addr(&self) -> SocketAddr {
        self.center_addr
    }

    pub fn pair(&self, _site: SiteId, _ttl: Duration) -> Code {
        unimplemented!()
    }

    pub fn link_state(&self, _site: &SiteId) -> Option<LinkState> {
        unimplemented!()
    }
}
