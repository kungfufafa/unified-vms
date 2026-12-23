use crate::LinkState;
use crate::code::{Code, OwnerToken, Token};
use std::fmt;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};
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
    #[error("the owner token was missing or wrong")]
    Unauthorized,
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
            Self::Unauthorized => "unauthorized",
        }
    }

    fn from_wire(s: &str) -> Option<Self> {
        match s {
            "unknown-code" => Some(Self::UnknownCode),
            "expired" => Some(Self::Expired),
            "offline" => Some(Self::Offline),
            "bad-request" => Some(Self::BadRequest),
            "unauthorized" => Some(Self::Unauthorized),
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

/// The first line on a connection the center dials to the hub.
pub(crate) enum Request {
    /// A raw byte stream to the site's agent.
    Site(SiteId),
    /// A one-time code that pairs the next agent presenting it with the site.
    Mint { site: SiteId, ttl: Duration },
    /// The site's link state.
    Status(SiteId),
}

impl Request {
    /// `<VERB> <owner-token> <args>`. A TTL goes in whole seconds, at most `u32::MAX`,
    /// so the hub can add any TTL it reads to the clock.
    pub(crate) fn line(&self, owner: &OwnerToken) -> String {
        let owner = owner.as_str();
        match self {
            Self::Site(site) => format!("SITE {owner} {site}"),
            Self::Mint { site, ttl } => {
                let secs = u32::try_from(ttl.as_secs()).unwrap_or(u32::MAX);
                format!("MINT {owner} {site} {secs}")
            }
            Self::Status(site) => format!("STATUS {owner} {site}"),
        }
    }

    /// Checks the owner token before it reads anything else, so a peer without the
    /// token learns only that it is unauthorized.
    pub(crate) fn parse(line: &str, owner: &OwnerToken) -> Result<Self, Refusal> {
        let words: Vec<&str> = line.split(' ').collect();
        match words.as_slice() {
            [verb, token, args @ ..] if owner.matches(token) => {
                Self::parse_signed(verb, args).ok_or(Refusal::BadRequest)
            }
            _ => Err(Refusal::Unauthorized),
        }
    }

    fn parse_signed(verb: &str, args: &[&str]) -> Option<Self> {
        let site = |s: &str| SiteId::parse(s).ok();
        match (verb, args) {
            ("SITE", [s]) => site(s).map(Self::Site),
            ("STATUS", [s]) => site(s).map(Self::Status),
            ("MINT", [s, secs]) => Some(Self::Mint {
                site: site(s)?,
                ttl: Duration::from_secs(secs.parse::<u32>().ok()?.into()),
            }),
            _ => None,
        }
    }
}

impl LinkState {
    pub(crate) fn as_wire(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Online => "online",
            Self::Offline => "offline",
        }
    }

    pub(crate) fn from_wire(s: &str) -> Option<Self> {
        match s {
            "pending" => Some(Self::Pending),
            "online" => Some(Self::Online),
            "offline" => Some(Self::Offline),
            _ => None,
        }
    }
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

/// Reads one line that must arrive whole within `timeout`, however the peer paces it.
/// The stream's read timeout is cleared afterwards, even when the read fails.
pub(crate) fn read_line_within(stream: &mut TcpStream, timeout: Duration) -> io::Result<String> {
    let deadline = Instant::now() + timeout;
    let read = read_line(&mut Until { stream, deadline });
    let restored = stream.set_read_timeout(None);
    let line = read?;
    restored?;
    Ok(line)
}

/// A stream whose every read waits only for what is left until `deadline`, so a peer
/// that drips one byte at a time cannot stretch a line past it.
struct Until<'a> {
    stream: &'a mut TcpStream,
    deadline: Instant,
}

impl Read for Until<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.stream.set_read_timeout(Some(left))?;
        self.stream.read(buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn a_line_dripped_inside_each_read_timeout_still_ends_at_the_deadline() {
        const TIMEOUT: Duration = Duration::from_millis(200);
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let mut peer = TcpStream::connect(listener.local_addr().expect("address")).expect("dial");
        peer.set_nodelay(true).expect("no delay");
        let (mut conn, _) = listener.accept().expect("accept");
        thread::spawn(move || {
            while peer.write_all(b"P").is_ok() {
                thread::sleep(TIMEOUT / 4);
            }
        });

        let started = Instant::now();
        let read = read_line_within(&mut conn, TIMEOUT);

        assert!(read.is_err(), "{read:?}");
        assert!(started.elapsed() < TIMEOUT * 2, "{:?}", started.elapsed());
    }

    #[test]
    fn every_refusal_reads_back_from_the_wire() {
        for refusal in [
            Refusal::UnknownCode,
            Refusal::Expired,
            Refusal::Offline,
            Refusal::BadRequest,
            Refusal::Unauthorized,
        ] {
            assert_eq!(Refusal::from_wire(refusal.as_wire()), Some(refusal));
        }
    }
}
