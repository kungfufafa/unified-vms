//! VTM relay wire format: the 8-byte frame header, the two protobuf messages the client
//! exchanges and the `ysproto://` stream URL.

use super::Failure;
use crate::net::public;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use vms_domain::StreamQuality;

const MAGIC: u8 = 0x24;
pub(super) const HEADER: usize = 8;
/// Longest frame, header included.
const FRAME_LIMIT: usize = HEADER + u16::MAX as usize;
/// Bytes a [`Reader`] holds: one incomplete frame and one socket read of at most a frame.
const READ_LIMIT: usize = 2 * FRAME_LIMIT;

pub(super) const KEEPALIVE_REQ: u16 = 0x132;
pub(super) const KEEPALIVE_RSP: u16 = 0x133;
pub(super) const STREAM_INFO_REQ: u16 = 0x13B;
pub(super) const STREAM_INFO_RSP: u16 = 0x13C;

/// Free text, so the client names itself instead of borrowing a vendor app's version.
const CLIENT: &str = concat!("UnifiedVMS/", env!("CARGO_PKG_VERSION"));
/// `cln` must be a number. 9 is the generic client type every open-source client sends.
const CLIENT_TYPE: &str = "9";
/// Longest string field accepted in a relay answer.
const FIELD_LIMIT: usize = 4096;
/// Most fields accepted in one relay answer.
const FIELDS_LIMIT: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Channel {
    Message,
    Stream,
    EncryptedMessage,
    EncryptedStream,
}

impl Channel {
    fn from_byte(b: u8) -> Option<Self> {
        Some(match b {
            0x00 => Self::Message,
            0x01 => Self::Stream,
            0x0A => Self::EncryptedMessage,
            0x0B => Self::EncryptedStream,
            _ => return None,
        })
    }

    fn byte(self) -> u8 {
        match self {
            Self::Message => 0x00,
            Self::Stream => 0x01,
            Self::EncryptedMessage => 0x0A,
            Self::EncryptedStream => 0x0B,
        }
    }

    pub(super) fn media(self) -> bool {
        matches!(self, Self::Stream | Self::EncryptedStream)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Frame {
    pub channel: Channel,
    pub code: u16,
    pub body: Vec<u8>,
}

pub(super) fn encode(channel: Channel, seq: u16, code: u16, body: &[u8]) -> Vec<u8> {
    let len = u16::try_from(body.len()).unwrap_or(u16::MAX);
    let mut out = Vec::with_capacity(HEADER + usize::from(len));
    out.extend_from_slice(&[MAGIC, channel.byte()]);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&seq.to_be_bytes());
    out.extend_from_slice(&code.to_be_bytes());
    out.extend_from_slice(&body[..usize::from(len)]);
    out
}

/// Cuts frames out of the bytes a socket delivers, whatever the read boundaries.
#[derive(Default)]
pub(super) struct Reader {
    buf: Vec<u8>,
}

impl Reader {
    pub(super) fn push(&mut self, data: &[u8]) -> Result<(), Failure> {
        if self.buf.len() + data.len() > READ_LIMIT {
            return Err(Failure::Malformed);
        }
        self.buf.extend_from_slice(data);
        Ok(())
    }

    pub(super) fn next(&mut self) -> Result<Option<Frame>, Failure> {
        if self.buf.len() < HEADER {
            return Ok(None);
        }
        let channel = match (self.buf[0], Channel::from_byte(self.buf[1])) {
            (MAGIC, Some(channel)) => channel,
            _ => return Err(Failure::Malformed),
        };
        let len = usize::from(u16::from_be_bytes([self.buf[2], self.buf[3]]));
        if self.buf.len() < HEADER + len {
            return Ok(None);
        }
        let code = u16::from_be_bytes([self.buf[6], self.buf[7]]);
        let body = self.buf[HEADER..HEADER + len].to_vec();
        self.buf.drain(..HEADER + len);
        Ok(Some(Frame {
            channel,
            code,
            body,
        }))
    }
}

fn varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn bytes_field(out: &mut Vec<u8>, field: u64, value: &[u8]) {
    varint(out, field << 3 | 2);
    varint(out, value.len() as u64);
    out.extend_from_slice(value);
}

/// `StreamInfoReq`: the URL, the relay's stream key after a redirect and the client name.
pub(super) fn stream_info_request(url: &str, stream_key: Option<&str>) -> Vec<u8> {
    let mut out = Vec::new();
    bytes_field(&mut out, 1, url.as_bytes());
    if let Some(key) = stream_key {
        bytes_field(&mut out, 2, key.as_bytes());
    }
    bytes_field(&mut out, 3, CLIENT.as_bytes());
    varint(&mut out, 4 << 3);
    varint(&mut out, 0);
    bytes_field(&mut out, 6, CLIENT.as_bytes());
    out
}

pub(super) fn keepalive(session: &str) -> Vec<u8> {
    let mut out = Vec::new();
    bytes_field(&mut out, 1, session.as_bytes());
    out
}

/// The parts of `StreamInfoRsp` the client acts on.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct StreamInfo {
    pub result: u64,
    pub session: Option<String>,
    pub stream_key: Option<String>,
    pub redirect: Option<String>,
}

impl StreamInfo {
    /// Another relay to ask, with the key to present there.
    pub(super) fn redirect(&self) -> Option<(&str, &str)> {
        (self.result != 0)
            .then_some(())
            .and(self.redirect.as_deref().zip(self.stream_key.as_deref()))
            .filter(|(url, key)| !url.is_empty() && !key.is_empty())
    }
}

struct Fields<'a> {
    data: &'a [u8],
    at: usize,
}

enum Value<'a> {
    Int(u64),
    Bytes(&'a [u8]),
    Other,
}

impl<'a> Fields<'a> {
    fn varint(&mut self) -> Result<u64, Failure> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let b = *self.data.get(self.at).ok_or(Failure::Malformed)?;
            self.at += 1;
            v |= u64::from(b & 0x7F) << shift;
            if b & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err(Failure::Malformed)
    }

    fn skip(&mut self, n: usize) -> Result<&'a [u8], Failure> {
        let end = self.at.checked_add(n).ok_or(Failure::Malformed)?;
        let value = self.data.get(self.at..end).ok_or(Failure::Malformed)?;
        self.at = end;
        Ok(value)
    }

    fn next(&mut self) -> Result<Option<(u64, Value<'a>)>, Failure> {
        if self.at >= self.data.len() {
            return Ok(None);
        }
        let key = self.varint()?;
        let value = match key & 7 {
            0 => Value::Int(self.varint()?),
            1 => {
                self.skip(8)?;
                Value::Other
            }
            2 => {
                let len = usize::try_from(self.varint()?).map_err(|_| Failure::Malformed)?;
                Value::Bytes(self.skip(len)?)
            }
            5 => {
                self.skip(4)?;
                Value::Other
            }
            _ => return Err(Failure::Malformed),
        };
        Ok(Some((key >> 3, value)))
    }
}

pub(super) fn stream_info(body: &[u8]) -> Result<StreamInfo, Failure> {
    let mut fields = Fields { data: body, at: 0 };
    let mut info = StreamInfo::default();
    let text = |b: &[u8]| -> Result<String, Failure> {
        if b.len() > FIELD_LIMIT {
            return Err(Failure::Malformed);
        }
        String::from_utf8(b.to_vec()).map_err(|_| Failure::Malformed)
    };
    for _ in 0..FIELDS_LIMIT {
        match fields.next()? {
            None => return Ok(info),
            Some((1, Value::Int(v))) => info.result = v,
            Some((4, Value::Bytes(b))) => info.session = Some(text(b)?),
            Some((5, Value::Bytes(b))) => info.stream_key = Some(text(b)?),
            Some((7, Value::Bytes(b))) => info.redirect = Some(text(b)?),
            Some(_) => {}
        }
    }
    Err(Failure::Malformed)
}

/// Parameters the relay fixes itself; the vendor's `streamBizUrl` may not override them.
const OWN_PARAMS: [&str; 9] = [
    "dev",
    "chn",
    "stream",
    "cln",
    "isp",
    "auth",
    "ssn",
    "vip",
    "timestamp",
];

pub(super) struct LiveUrl<'a> {
    pub host: &'a str,
    pub port: u16,
    pub biz_url: &'a str,
    pub serial: &'a str,
    pub channel: u32,
    pub quality: StreamQuality,
    pub token: &'a str,
    pub now_ms: u128,
}

impl LiveUrl<'_> {
    pub(super) fn build(&self) -> String {
        let biz = self
            .biz_url
            .split_once('?')
            .map_or(self.biz_url, |(_, q)| q);
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        for (k, v) in url::form_urlencoded::parse(biz.trim_start_matches('?').as_bytes()) {
            if !OWN_PARAMS.contains(&k.as_ref()) {
                query.append_pair(&k, &v);
            }
        }
        let stream = match self.quality {
            StreamQuality::Main => "1",
            StreamQuality::Sub => "2",
        };
        let query = query
            .append_pair("dev", self.serial)
            .append_pair("chn", &self.channel.to_string())
            .append_pair("stream", stream)
            .append_pair("cln", CLIENT_TYPE)
            .append_pair("isp", "0")
            .append_pair("auth", "1")
            .append_pair("ssn", self.token)
            .append_pair("vip", "0")
            .append_pair("timestamp", &self.now_ms.to_string())
            .finish();
        format!(
            "ysproto://{}:{}/live?{query}",
            crate::host_for_url(self.host),
            self.port
        )
    }
}

/// Host and port of a `ysproto://` URL, as a redirect names them.
pub(super) fn endpoint(url: &str) -> Option<(String, u16)> {
    let rest = url.strip_prefix("ysproto://")?;
    let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    let (host, port) = authority.rsplit_once(':')?;
    let host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    if host.is_empty() || host.contains('@') {
        return None;
    }
    Some((host.to_string(), port.parse().ok().filter(|p| *p != 0)?))
}

/// The one address to connect to: names are resolved once and the result is checked.
/// Synthetic `loopback` tickets may only reach loopback; real ones only public addresses.
pub(super) fn resolve(host: &str, port: u16, loopback: bool) -> Result<SocketAddr, Failure> {
    let addrs: Vec<SocketAddr> = match host.parse::<IpAddr>() {
        Ok(ip) => vec![SocketAddr::new(ip, port)],
        Err(_) => (host, port)
            .to_socket_addrs()
            .map_err(|_| Failure::NameNotFound)?
            .collect(),
    };
    addrs
        .into_iter()
        .find(|a| {
            if loopback {
                a.ip().is_loopback()
            } else {
                public(a.ip())
            }
        })
        .ok_or(Failure::PrivateAddress)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(channel: u8, code: u16, body: &[u8]) -> Vec<u8> {
        let mut out = vec![0x24, channel];
        out.extend_from_slice(&(body.len() as u16).to_be_bytes());
        out.extend_from_slice(&7u16.to_be_bytes());
        out.extend_from_slice(&code.to_be_bytes());
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn frames_split_across_reads_come_out_whole() {
        let mut wire = frame(0x00, STREAM_INFO_RSP, b"hello");
        wire.extend(frame(0x01, 0, &[9; 300]));
        wire.extend(frame(0x0B, 0, &[]));
        for cut in 1..wire.len() {
            let mut reader = Reader::default();
            let mut frames = Vec::new();
            for part in [&wire[..cut], &wire[cut..]] {
                reader.push(part).unwrap();
                while let Some(f) = reader.next().unwrap() {
                    frames.push(f);
                }
            }
            assert_eq!(frames.len(), 3, "cut at {cut}");
            assert_eq!(frames[0].body, b"hello");
            assert_eq!(frames[0].channel, Channel::Message);
            assert_eq!(frames[1].body.len(), 300);
            assert!(frames[1].channel.media() && frames[2].channel.media());
        }
    }

    #[test]
    fn encoded_frames_read_back() {
        let wire = encode(Channel::Message, 3, KEEPALIVE_REQ, &keepalive("s1"));
        let mut reader = Reader::default();
        reader.push(&wire).unwrap();
        let f = reader.next().unwrap().unwrap();
        assert_eq!((f.channel, f.code), (Channel::Message, KEEPALIVE_REQ));
        assert_eq!(f.body, [0x0A, 2, b's', b'1']);
    }

    #[test]
    fn a_bad_magic_or_channel_is_malformed() {
        for bad in [frame(0x02, 0, b"x"), {
            let mut f = frame(0, 0, b"x");
            f[0] = 0x25;
            f
        }] {
            let mut reader = Reader::default();
            reader.push(&bad).unwrap();
            assert_eq!(reader.next(), Err(Failure::Malformed));
        }
    }

    fn proto(fields: &[(u64, &[u8])], ints: &[(u64, u64)]) -> Vec<u8> {
        let mut out = Vec::new();
        for (field, v) in ints {
            varint(&mut out, field << 3);
            varint(&mut out, *v);
        }
        for (field, b) in fields {
            bytes_field(&mut out, *field, b);
        }
        out
    }

    #[test]
    fn stream_info_answers_parse_and_redirects_need_url_and_key() {
        let ok = proto(
            &[(4, b"ssn-1"), (3, b"head"), (9, b"md5")],
            &[(1, 0), (2, 7)],
        );
        let info = stream_info(&ok).unwrap();
        assert_eq!(info.result, 0);
        assert_eq!(info.session.as_deref(), Some("ssn-1"));
        assert_eq!(info.redirect(), None);

        let moved = proto(&[(7, b"ysproto://relay2:8554/live"), (5, b"k")], &[(1, 5)]);
        let info = stream_info(&moved).unwrap();
        assert_eq!(info.redirect(), Some(("ysproto://relay2:8554/live", "k")));

        let refused = proto(&[(7, b"ysproto://relay2:8554/live")], &[(1, 5)]);
        assert_eq!(stream_info(&refused).unwrap().redirect(), None);
    }

    #[test]
    fn protobuf_limits_hold() {
        let long = vec![b'a'; FIELD_LIMIT + 1];
        assert_eq!(
            stream_info(&proto(&[(4, &long)], &[])),
            Err(Failure::Malformed)
        );
        let many: Vec<(u64, u64)> = (0..FIELDS_LIMIT as u64 + 1).map(|i| (20 + i, 1)).collect();
        assert_eq!(stream_info(&proto(&[], &many)), Err(Failure::Malformed));
        let endless = [
            0x08, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x01,
        ];
        assert_eq!(stream_info(&endless), Err(Failure::Malformed));
        assert_eq!(stream_info(&[0x22, 0x05, b'a']), Err(Failure::Malformed));
        assert_eq!(stream_info(&[0x0B]), Err(Failure::Malformed));
        assert_eq!(stream_info(&[0x22, 0x01, 0xFF]), Err(Failure::Malformed));
        let skipped = [0x29, 1, 2, 3, 4, 5, 6, 7, 8, 0x2D, 1, 2, 3, 4, 0x08, 0x03];
        assert_eq!(stream_info(&skipped).unwrap().result, 3);
    }

    #[test]
    fn the_request_carries_the_url_key_and_an_honest_client_name() {
        let req = stream_info_request("ysproto://h:1/live?x=1", Some("key"));
        let mut fields = Fields { data: &req, at: 0 };
        let mut seen = Vec::new();
        while let Some((n, v)) = fields.next().unwrap() {
            seen.push(match v {
                Value::Int(i) => (n, i.to_string()),
                Value::Bytes(b) => (n, String::from_utf8(b.to_vec()).unwrap()),
                Value::Other => (n, String::new()),
            });
        }
        let client = format!("UnifiedVMS/{}", env!("CARGO_PKG_VERSION"));
        assert_eq!(
            seen,
            [
                (1, "ysproto://h:1/live?x=1".into()),
                (2, "key".into()),
                (3, client.clone()),
                (4, "0".into()),
                (6, client),
            ]
        );
    }

    #[test]
    fn the_live_url_echoes_vendor_parameters_but_keeps_its_own() {
        let url = LiveUrl {
            host: "2001:db8::1",
            port: 8554,
            biz_url: "https://x/y?biz=4&ssn=evil&dev=other",
            serial: "Q123",
            channel: 3,
            quality: StreamQuality::Sub,
            token: "t+/=",
            now_ms: 42,
        }
        .build();
        assert_eq!(
            url,
            "ysproto://[2001:db8::1]:8554/live?biz=4&dev=Q123&chn=3&stream=2&cln=9&isp=0\
             &auth=1&ssn=t%2B%2F%3D&vip=0&timestamp=42"
        );
        assert_eq!(endpoint(&url), Some(("2001:db8::1".into(), 8554)));
        assert_eq!(
            endpoint("ysproto://relay.example:9000?x"),
            Some(("relay.example".into(), 9000))
        );
        for bad in [
            "rtsp://h:1/",
            "ysproto://h/",
            "ysproto://:1/",
            "ysproto://u@h:1/",
        ] {
            assert_eq!(endpoint(bad), None, "{bad}");
        }
    }

    #[test]
    fn only_public_relays_are_reached_and_loopback_tickets_stay_on_loopback() {
        for private in [
            "10.0.0.1",
            "172.16.0.1",
            "192.168.1.1",
            "127.0.0.1",
            "169.254.1.1",
            "224.0.0.1",
            "0.0.0.0",
            "100.64.0.1",
            "255.255.255.255",
            "::1",
            "::",
            "fe80::1",
            "fd00::1",
            "ff02::1",
            "::ffff:192.168.1.1",
            "192.0.0.1",
            "198.18.0.1",
            "240.0.0.1",
            // An IPv4 address inside an IPv6 one: compatible, NAT64, 6to4, Teredo.
            "::10.0.0.1",
            "64:ff9b::a00:1",
            "64:ff9b:1::808:808",
            "2002:a00:1::1",
            "2001:0:808:808::1",
        ] {
            assert_eq!(
                resolve(private, 1, false),
                Err(Failure::PrivateAddress),
                "{private}"
            );
        }
        assert!(resolve("8.8.8.8", 1, false).is_ok());
        assert!(resolve("2001:4860::8888", 1, false).is_ok());
        assert!(resolve("64:ff9b::808:808", 1, false).is_ok());
        assert_eq!(resolve("8.8.8.8", 1, true), Err(Failure::PrivateAddress));
        assert_eq!(
            resolve("127.0.0.1", 9, true),
            Ok(SocketAddr::from(([127, 0, 0, 1], 9)))
        );
        assert_eq!(resolve("localhost", 9, false), Err(Failure::PrivateAddress));
    }
}
