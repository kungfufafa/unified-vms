//! Talking to a camera over its video port: the ONVIF audio backchannel. The stream is
//! asked for with `Require: www.onvif.org/ver20/backchannel`, the description then lists
//! one more sound track marked `a=sendonly`, and the sound goes to the camera as RTP on
//! the same connection. For cameras without a web API, as most Imou cameras are.

use crate::auth::{self, Challenge};
use crate::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream, ToSocketAddrs};
use std::time::Instant;

const REQUIRE: &str = "www.onvif.org/ver20/backchannel";
const USER_AGENT: &str = concat!("Unified VMS/", env!("CARGO_PKG_VERSION"));
/// How long one answer may take; a P2P relay adds to every one.
const WAIT: Duration = Duration::from_secs(10);
const MAX_HEAD: usize = 16 * 1024;
const MAX_BODY: usize = 64 * 1024;
/// Sound of one RTP packet: 40 ms of G.711.
const PACKET: usize = 320;
/// The camera ends a session it hears nothing about for a minute.
const KEEP_ALIVE: Duration = Duration::from_secs(20);

fn refused(detail: impl Into<String>) -> VmsError {
    VmsError::device(DeviceProblem::Other, detail)
}

fn no_answer() -> VmsError {
    VmsError::device(
        DeviceProblem::RtspTimeout,
        "the camera didn't answer on its video port in time",
    )
}

fn closed() -> VmsError {
    refused("the camera closed the connection on its video port")
}

fn connect(address: SocketAddr) -> VmsResult<BufReader<TcpStream>> {
    let stream = TcpStream::connect_timeout(&address, WAIT).map_err(|_| {
        VmsError::device(
            DeviceProblem::RtspUnavailable,
            "couldn't connect to the camera's video port",
        )
    })?;
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(WAIT));
    let _ = stream.set_write_timeout(Some(WAIT));
    Ok(BufReader::new(stream))
}

struct Reply {
    status: u16,
    /// Header names in lowercase.
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Reply {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

/// The track of a stream description that takes sound.
#[derive(Debug, PartialEq, Eq)]
struct Track {
    control: String,
    payload: u8,
    codec: TalkCodec,
}

/// The `a=sendonly` sound track of a description, when it takes G.711. `Err` names what
/// the camera offers instead; `Ok(None)` when it has no such track.
fn backchannel_track(sdp: &str) -> Result<Option<Track>, String> {
    let mut offered = Vec::new();
    let mut found = false;
    for media in sdp.split("\nm=").skip(1) {
        let mut lines = media.lines().map(str::trim);
        let head = lines.next().unwrap_or_default();
        let lines: Vec<&str> = lines.collect();
        if !head.starts_with("audio ") || !lines.contains(&"a=sendonly") {
            continue;
        }
        found = true;
        let control = lines
            .iter()
            .find_map(|l| l.strip_prefix("a=control:"))
            .unwrap_or_default();
        for payload in head.split_whitespace().skip(3) {
            let Ok(number) = payload.parse::<u8>() else {
                continue;
            };
            let map = lines.iter().find_map(|l| {
                let (pt, map) = l.strip_prefix("a=rtpmap:")?.split_once(' ')?;
                (pt == payload).then(|| map.trim().to_ascii_uppercase())
            });
            let codec = match (map.as_deref(), number) {
                (Some("PCMA/8000" | "PCMA/8000/1"), _) | (None, 8) => Some(TalkCodec::G711A),
                (Some("PCMU/8000" | "PCMU/8000/1"), _) | (None, 0) => Some(TalkCodec::G711U),
                _ => None,
            };
            if let Some(codec) = codec
                && !control.is_empty()
            {
                return Ok(Some(Track {
                    control: control.to_string(),
                    payload: number,
                    codec,
                }));
            }
            offered.push(map.unwrap_or_else(|| format!("payload {number}")));
        }
    }
    if found {
        Err(offered.join(", "))
    } else {
        Ok(None)
    }
}

struct Conn {
    reader: BufReader<TcpStream>,
    cseq: u32,
    challenges: Vec<Challenge>,
}

impl Conn {
    fn request_text(
        &mut self,
        method: &str,
        uri: &str,
        headers: &[(&str, &str)],
        credential: &DeviceCredential,
    ) -> VmsResult<String> {
        self.cseq += 1;
        let mut text = format!(
            "{method} {uri} RTSP/1.0\r\nCSeq: {}\r\nUser-Agent: {USER_AGENT}\r\nRequire: {REQUIRE}\r\n",
            self.cseq
        );
        for (name, value) in headers {
            text.push_str(&format!("{name}: {value}\r\n"));
        }
        if !self.challenges.is_empty() {
            let authorization = auth::rtsp_digest(&self.challenges, method, uri, credential)?;
            text.push_str(&format!("Authorization: {authorization}\r\n"));
        }
        text.push_str("\r\n");
        Ok(text)
    }

    /// One request and its answer, signing in once when the camera asks.
    fn ask(
        &mut self,
        method: &str,
        uri: &str,
        headers: &[(&str, &str)],
        credential: &DeviceCredential,
    ) -> VmsResult<Reply> {
        for _ in 0..2 {
            let text = self.request_text(method, uri, headers, credential)?;
            tracing::debug!(method, cseq = self.cseq, "backchannel request");
            let sent = self.reader.get_mut().write_all(text.as_bytes());
            let reply = sent.map_err(|_| closed()).and_then(|()| self.read())?;
            tracing::debug!(method, status = reply.status, "backchannel answer");
            if reply.status != 401 {
                return Ok(reply);
            }
            if !self.challenges.is_empty() {
                break;
            }
            self.challenges = auth::parse_challenges(
                reply
                    .headers
                    .iter()
                    .filter(|(k, _)| k == "www-authenticate")
                    .map(|(_, v)| v.as_str()),
            );
        }
        Err(VmsError::AuthenticationFailed)
    }

    fn read(&mut self) -> VmsResult<Reply> {
        let cut = |e: std::io::Error| match e.kind() {
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => no_answer(),
            _ => closed(),
        };
        // Data the camera sends on its own ("$", a channel, a length) comes before answers.
        loop {
            let first = self.reader.fill_buf().map_err(cut)?.first().copied();
            match first {
                Some(b'$') => {
                    let mut head = [0u8; 4];
                    self.reader.read_exact(&mut head).map_err(cut)?;
                    let length = u64::from(u16::from_be_bytes([head[2], head[3]]));
                    std::io::copy(&mut (&mut self.reader).take(length), &mut std::io::sink())
                        .map_err(cut)?;
                }
                Some(_) => break,
                None => return Err(closed()),
            }
        }
        let mut head = String::new();
        loop {
            let before = head.len();
            self.reader.read_line(&mut head).map_err(cut)?;
            let line = &head[before..];
            if line.is_empty() {
                return Err(closed());
            }
            if head.len() > MAX_HEAD {
                return Err(refused(
                    "the video port sent an answer with oversized headers",
                ));
            }
            if line == "\r\n" || line == "\n" {
                break;
            }
        }
        let mut lines = head.lines();
        let status = lines
            .next()
            .and_then(|l| l.strip_prefix("RTSP/1.0 "))
            .and_then(|rest| rest.get(..3))
            .and_then(|code| code.parse::<u16>().ok())
            .ok_or_else(|| {
                VmsError::device(
                    DeviceProblem::ApiUnavailable,
                    "the video port doesn't answer like an RTSP server",
                )
            })?;
        let headers: Vec<(String, String)> = lines
            .filter_map(|l| l.split_once(':'))
            .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
            .collect();
        let mut reply = Reply {
            status,
            headers,
            body: Vec::new(),
        };
        let length = reply
            .header("content-length")
            .and_then(|l| l.parse::<usize>().ok())
            .unwrap_or(0);
        if length > MAX_BODY {
            return Err(refused("the stream description is larger than 64 KiB"));
        }
        reply.body = vec![0; length];
        self.reader.read_exact(&mut reply.body).map_err(cut)?;
        Ok(reply)
    }
}

/// An open sound line to a camera's speaker. Holds no credential: the two requests still
/// to come are signed when the line opens.
pub(crate) struct Line {
    stream: TcpStream,
    payload: u8,
    sequence: u16,
    timestamp: u32,
    source: u32,
    started: bool,
    keep_alive: String,
    teardown: String,
    kept_alive: Instant,
}

impl Line {
    /// Opens the speaker of `channel`: describes its stream with the backchannel, sets up
    /// the track that takes sound and starts it.
    pub(crate) fn open(ctx: &DeviceContext, channel: &Channel) -> VmsResult<(Self, TalkCodec)> {
        let credential = ctx.credential.ok_or_else(|| {
            VmsError::device(
                DeviceProblem::PasswordMissing,
                "Enter the device's password",
            )
        })?;
        let address = (ctx.device.host.as_str(), ctx.device.rtsp_port)
            .to_socket_addrs()
            .ok()
            .and_then(|mut found| found.next())
            .ok_or_else(|| VmsError::device(DeviceProblem::NameNotFound, "no such address"))?;
        let mut conn = Conn {
            reader: connect(address)?,
            cseq: 0,
            challenges: Vec::new(),
        };
        // "proto=Onvif" is what makes these cameras list the backchannel.
        let uri = format!(
            "{}/cam/realmonitor?channel={}&subtype=0&unicast=true&proto=Onvif",
            ctx.rtsp_base(),
            channel.index
        );
        let described = conn.ask(
            "DESCRIBE",
            &uri,
            &[("Accept", "application/sdp")],
            credential,
        )?;
        if described.status != 200 {
            return Err(refused(format!(
                "the camera didn't describe a talk channel (RTSP {})",
                described.status
            )));
        }
        let sdp = String::from_utf8_lossy(&described.body);
        let track = match backchannel_track(&sdp) {
            Ok(Some(track)) => track,
            Ok(None) => {
                return Err(VmsError::device(
                    DeviceProblem::ApiUnavailable,
                    "the camera offers no talk channel on its video port",
                ));
            }
            Err(offered) => {
                tracing::info!(offered, "talk channel in a format this app can't send");
                return Err(VmsError::device(
                    DeviceProblem::ApiUnavailable,
                    "the camera takes talk sound in a format this app can't send (only G.711)",
                ));
            }
        };
        let base = described
            .header("content-base")
            .filter(|b| b.starts_with("rtsp://"))
            .unwrap_or(&uri)
            .to_string();
        let track_uri = if track.control.starts_with("rtsp://") {
            track.control.clone()
        } else {
            format!("{}/{}", base.trim_end_matches('/'), track.control)
        };
        let set_up = conn.ask(
            "SETUP",
            &track_uri,
            &[("Transport", "RTP/AVP/TCP;unicast;interleaved=0-1")],
            credential,
        )?;
        let session = set_up
            .header("session")
            .and_then(|s| s.split(';').next())
            .map(|s| s.trim().to_string())
            .filter(|s| set_up.status == 200 && !s.is_empty())
            .ok_or_else(|| {
                refused(format!(
                    "the camera didn't open its talk channel (RTSP {})",
                    set_up.status
                ))
            })?;
        let session_header = [("Session", session.as_str())];
        let played = conn.ask(
            "PLAY",
            &base,
            &[("Session", session.as_str()), ("Range", "npt=0.000-")],
            credential,
        )?;
        if played.status != 200 {
            return Err(refused(format!(
                "the camera didn't start its talk channel (RTSP {})",
                played.status
            )));
        }
        let keep_alive = conn.request_text("OPTIONS", &base, &session_header, credential)?;
        let teardown = conn.request_text("TEARDOWN", &base, &session_header, credential)?;
        Ok((
            Self {
                stream: conn.reader.into_inner(),
                payload: track.payload,
                sequence: rand::random(),
                timestamp: rand::random(),
                source: rand::random(),
                started: false,
                keep_alive,
                teardown,
                kept_alive: Instant::now(),
            },
            track.codec,
        ))
    }

    /// Sends G.711 sound, 8000 bytes a second.
    pub(crate) fn send(&mut self, sound: &[u8]) -> std::io::Result<()> {
        for part in sound.chunks(PACKET) {
            let length = (12 + part.len()) as u16;
            let mut packet = Vec::with_capacity(4 + usize::from(length));
            packet.extend_from_slice(&[b'$', 0]);
            packet.extend_from_slice(&length.to_be_bytes());
            // The first packet of a talk carries the marker.
            packet.push(0x80);
            packet.push(self.payload | if self.started { 0 } else { 0x80 });
            packet.extend_from_slice(&self.sequence.to_be_bytes());
            packet.extend_from_slice(&self.timestamp.to_be_bytes());
            packet.extend_from_slice(&self.source.to_be_bytes());
            packet.extend_from_slice(part);
            self.stream.write_all(&packet)?;
            self.started = true;
            self.sequence = self.sequence.wrapping_add(1);
            self.timestamp = self.timestamp.wrapping_add(part.len() as u32);
        }
        if self.kept_alive.elapsed() >= KEEP_ALIVE {
            self.kept_alive = Instant::now();
            self.stream.write_all(self.keep_alive.as_bytes())?;
        }
        Ok(())
    }

    /// Ends the talk: sends `TEARDOWN`, half-closes the write side, and drains queued camera
    /// replies so Windows does not reset the connection before the camera reads `TEARDOWN`.
    pub(crate) fn close(mut self) {
        let _ = self.stream.write_all(self.teardown.as_bytes());
        let _ = self.stream.flush();
        let _ = self.stream.shutdown(Shutdown::Write);
        let _ = self
            .stream
            .set_read_timeout(Some(Duration::from_millis(500)));
        let mut scratch = [0u8; 1024];
        let mut drained = 0usize;
        while drained < MAX_BODY {
            match self.stream.read(&mut scratch) {
                Ok(0) | Err(_) => break,
                Ok(n) => drained += n,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    const SDP: &str = "v=0\r\no=- 1 1 IN IP4 0.0.0.0\r\ns=Media Server\r\na=control:*\r\n\
        m=video 0 RTP/AVP 98\r\na=control:trackID=0\r\na=rtpmap:98 H265/90000\r\na=recvonly\r\n\
        m=audio 0 RTP/AVP 97\r\na=control:trackID=1\r\na=rtpmap:97 MPEG4-GENERIC/16000\r\n\
        a=recvonly\r\n\
        m=audio 0 RTP/AVP 8\r\na=control:trackID=5\r\na=rtpmap:8 PCMA/8000\r\na=sendonly\r\n";

    #[test]
    fn the_track_that_takes_sound_is_found() {
        assert_eq!(
            backchannel_track(SDP),
            Ok(Some(Track {
                control: "trackID=5".into(),
                payload: 8,
                codec: TalkCodec::G711A,
            }))
        );
        // A static payload needs no map; the first one this app can send is taken.
        assert_eq!(
            backchannel_track(
                "v=0\nm=audio 0 RTP/AVP 104 0\na=rtpmap:104 mpeg4-generic/16000\n\
                 a=control:rtsp://cam/back\na=sendonly\n"
            ),
            Ok(Some(Track {
                control: "rtsp://cam/back".into(),
                payload: 0,
                codec: TalkCodec::G711U,
            }))
        );
        assert_eq!(
            backchannel_track(
                "v=0\nm=audio 0 RTP/AVP 97\na=rtpmap:97 G726-16/8000\na=control:t\na=sendonly\n"
            ),
            Err("G726-16/8000".to_string())
        );
        assert_eq!(
            backchannel_track(&SDP.replace("sendonly", "recvonly")),
            Ok(None)
        );
    }

    /// The requests a [`camera`] got and the RTP packets sent to it.
    type Served = std::thread::JoinHandle<(Vec<String>, Vec<u8>)>;

    /// A camera that asks for the sign-in once and takes sound on track 5.
    fn camera() -> (u16, Served) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let served = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let mut requests = Vec::new();
            let mut sound = Vec::new();
            while let Ok(buffered) = reader.fill_buf() {
                match buffered.first() {
                    None => break,
                    Some(b'$') => {
                        let mut head = [0u8; 4];
                        reader.read_exact(&mut head).unwrap();
                        let mut packet =
                            vec![0; usize::from(u16::from_be_bytes([head[2], head[3]]))];
                        reader.read_exact(&mut packet).unwrap();
                        sound.extend_from_slice(&packet);
                        continue;
                    }
                    Some(_) => {}
                }
                let mut request = String::new();
                while !request.ends_with("\r\n\r\n") {
                    if reader.read_line(&mut request).unwrap_or(0) == 0 {
                        break;
                    }
                }
                let cseq = request
                    .lines()
                    .find_map(|l| l.strip_prefix("CSeq: "))
                    .unwrap_or("0")
                    .to_string();
                let method = request.split(' ').next().unwrap_or_default().to_string();
                let signed = request.contains("Authorization: Digest username=\"admin\"");
                let answer = if !request.contains("Require: www.onvif.org/ver20/backchannel") {
                    format!("RTSP/1.0 551 Option not supported\r\nCSeq: {cseq}\r\n\r\n")
                } else if !signed {
                    format!(
                        "RTSP/1.0 401 Unauthorized\r\nCSeq: {cseq}\r\n\
                         WWW-Authenticate: Digest realm=\"Login to X\", nonce=\"abc\"\r\n\r\n"
                    )
                } else if method == "DESCRIBE" {
                    format!(
                        "RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nContent-Base: rtsp://127.0.0.1/base/\r\n\
                         Content-Length: {}\r\n\r\n{SDP}",
                        SDP.len()
                    )
                } else {
                    format!("RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nSession: 9911;timeout=60\r\n\r\n")
                };
                requests.push(request);
                if method != "TEARDOWN" {
                    // Data of the camera's own before the answer.
                    let _ = reader.get_mut().write_all(b"$\x01\x00\x02ab");
                }
                let _ = reader.get_mut().write_all(answer.as_bytes());
            }
            (requests, sound)
        });
        (port, served)
    }

    #[test]
    fn a_talk_signs_in_sets_up_the_sound_track_and_sends_rtp() {
        let (port, served) = camera();
        let mut device = Device::new(SiteId::new(), "Imou", Vendor::Dahua, "127.0.0.1");
        device.rtsp_port = port;
        let credential = DeviceCredential::new("admin", "Kantor-2026");
        let http = HttpClient::new(Duration::from_secs(5));
        let ctx = DeviceContext::new(&device, Some(&credential), &http);
        let channel = Channel::new(DeviceId::new(), 1, "Camera 1").unwrap();
        let (mut line, codec) = Line::open(&ctx, &channel).unwrap();
        assert_eq!(codec, TalkCodec::G711A);
        line.send(&[0xd5; 400]).unwrap();
        line.kept_alive = Instant::now() - KEEP_ALIVE;
        line.send(&[0xd5; 10]).unwrap();
        line.close();

        let (requests, sound) = served.join().unwrap();
        let firsts: Vec<_> = requests
            .iter()
            .map(|r| r.lines().next().unwrap().to_string())
            .collect();
        let stream = format!(
            "rtsp://127.0.0.1:{port}/cam/realmonitor?channel=1&subtype=0&unicast=true&proto=Onvif"
        );
        assert_eq!(
            firsts,
            [
                format!("DESCRIBE {stream} RTSP/1.0"),
                format!("DESCRIBE {stream} RTSP/1.0"),
                "SETUP rtsp://127.0.0.1/base/trackID=5 RTSP/1.0".to_string(),
                "PLAY rtsp://127.0.0.1/base/ RTSP/1.0".to_string(),
                "OPTIONS rtsp://127.0.0.1/base/ RTSP/1.0".to_string(),
                "TEARDOWN rtsp://127.0.0.1/base/ RTSP/1.0".to_string(),
            ]
        );
        assert!(requests[2].contains("Transport: RTP/AVP/TCP;unicast;interleaved=0-1"));
        assert!(
            requests[3..]
                .iter()
                .all(|r| r.contains("Session: 9911\r\n"))
        );
        // Three packets: 320, 80 and 10 bytes of sound behind 12 bytes of header each.
        assert_eq!(sound.len(), 3 * 12 + 410);
        assert_eq!(sound[..2], [0x80, 0x88]);
        assert_eq!(sound[332..334], [0x80, 0x08]);
        let sequence = |at: usize| u16::from_be_bytes([sound[at + 2], sound[at + 3]]);
        let timestamp = |at: usize| {
            u32::from_be_bytes([sound[at + 4], sound[at + 5], sound[at + 6], sound[at + 7]])
        };
        assert_eq!(sequence(332), sequence(0).wrapping_add(1));
        assert_eq!(timestamp(332), timestamp(0).wrapping_add(320));
        assert_eq!(timestamp(424), timestamp(0).wrapping_add(400));
    }
}
