use crate::code::{Code, Token};
use std::fmt;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::time::Duration;
use vms_domain::SiteId;

const MAX_LINE: usize = 128;
pub(crate) const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the hub holds a center request while the site's pool refills.
pub(crate) const POOL_WAIT: Duration = Duration::from_secs(5);
/// How long the hub waits for an agent to answer `GO` with `ACK` before it drops that
/// pooled connection and tries the next. A live agent answers within a round trip.
pub(crate) const ACK_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a client waits for the hub's reply. Outlasts `POOL_WAIT` plus an
/// `ACK_TIMEOUT`.
const REPLY_TIMEOUT: Duration = Duration::from_secs(15);
pub(crate) const GO: &str = "GO";
pub(crate) const ACK: &str = "ACK";

/// Why the hub turned a peer away, as both ends read it on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("the pairing code is not known or was already used")]
    UnknownCode,
    #[error("the pairing code has expired")]
    Expired,
    #[error("the site is offline")]
    Offline,
    #[error("the hub could not read the request")]
    BadRequest,
}

#[derive(Debug, thiserror::Error)]
pub enum LinkError {
    #[error("hub refused: {0}")]
    Refused(Refusal),
    #[error("hub sent an unexpected reply")]
    Protocol,
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl Refusal {
    fn as_wire(self) -> &'static str {
        match self {
            Self::UnknownCode => "unknown-code",
            Self::Expired => "expired",
            Self::Offline => "offline",
            Self::BadRequest => "bad-request",
        }
    }

    fn from_wire(s: &str) -> Option<Self> {
        match s {
            "unknown-code" => Some(Self::UnknownCode),
            "expired" => Some(Self::Expired),
            "offline" => Some(Self::Offline),
            "bad-request" => Some(Self::BadRequest),
            _ => None,
        }
    }
}

/// The first line on a connection an agent dials to the hub.
pub(crate) enum Hello {
    Pair(Code),
    Join(Token),
}

impl Hello {
    pub(crate) fn parse(line: &str) -> Option<Self> {
        match line.split_once(' ')? {
            ("PAIR", code) => Code::parse(code).ok().map(Self::Pair),
            ("JOIN", token) => Some(Self::Join(Token::from_wire(token))),
            _ => None,
        }
    }
}

impl fmt::Display for Hello {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pair(code) => write!(f, "PAIR {code}"),
            Self::Join(token) => write!(f, "JOIN {}", token.as_str()),
        }
    }
}

pub(crate) fn site_request(site: &SiteId) -> String {
    format!("SITE {site}")
}

pub(crate) fn parse_site_request(line: &str) -> Option<SiteId> {
    SiteId::parse(line.strip_prefix("SITE ")?).ok()
}

pub(crate) fn grant(stream: &mut impl Write, detail: &str) -> io::Result<()> {
    write_line(stream, format!("OK {detail}").trim_end())
}

pub(crate) fn refuse(stream: &mut impl Write, refusal: Refusal) -> io::Result<()> {
    write_line(stream, &format!("ERR {}", refusal.as_wire()))
}

/// Reads the hub's answer: the detail after `OK`, or the refusal after `ERR`.
pub(crate) fn read_reply(stream: &mut TcpStream) -> Result<String, LinkError> {
    let line = read_line_within(stream, REPLY_TIMEOUT)?;
    let (verb, detail) = line.split_once(' ').unwrap_or((line.as_str(), ""));
    match verb {
        "OK" => Ok(detail.to_owned()),
        "ERR" => Err(Refusal::from_wire(detail).map_or(LinkError::Protocol, LinkError::Refused)),
        _ => Err(LinkError::Protocol),
    }
}

pub(crate) fn write_line(stream: &mut impl Write, line: &str) -> io::Result<()> {
    stream.write_all(format!("{line}\n").as_bytes())
}

/// Reads one byte at a time so no byte after the newline leaves the stream: what
/// follows belongs to the spliced conversation.
pub(crate) fn read_line(stream: &mut impl Read) -> io::Result<String> {
    let mut line = Vec::new();
    let mut byte = [0];
    while line.len() < MAX_LINE {
        stream.read_exact(&mut byte)?;
        if byte == *b"\n" {
            return String::from_utf8(line).map_err(|_| io::ErrorKind::InvalidData.into());
        }
        line.push(byte[0]);
    }
    Err(io::ErrorKind::InvalidData.into())
}

pub(crate) fn read_line_within(stream: &mut TcpStream, timeout: Duration) -> io::Result<String> {
    stream.set_read_timeout(Some(timeout))?;
    let line = read_line(stream)?;
    stream.set_read_timeout(None)?;
    Ok(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_refusal_reads_back_from_the_wire() {
        for refusal in [
            Refusal::UnknownCode,
            Refusal::Expired,
            Refusal::Offline,
            Refusal::BadRequest,
        ] {
            assert_eq!(Refusal::from_wire(refusal.as_wire()), Some(refusal));
        }
    }
}
