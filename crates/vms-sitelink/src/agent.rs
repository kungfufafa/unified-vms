use crate::{Code, LinkError};
use std::net::{SocketAddr, TcpStream};

#[derive(Debug)]
pub struct Agent;

impl Agent {
    pub fn connect(
        _hub: SocketAddr,
        _code: &Code,
        _backend: impl Fn(TcpStream) + Send + Sync + 'static,
    ) -> Result<Self, LinkError> {
        unimplemented!()
    }
}
