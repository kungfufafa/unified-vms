//! Loopback recorder for ISAPI playback and single-camera CGI onboarding tests.
//!
//! Loopback only, Digest (MD5, qop=auth) authentication, a handful of read-only
//! endpoints. It is a test fixture, not a protocol-complete ISAPI implementation.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use chrono::{DateTime, Utc};
use md5::{Digest, Md5};

const REALM: &str = "vms-sim";
const MAX_BODY: usize = 1 << 20;
const MAX_LINE: u64 = 8 * 1024;
const MAX_HEADERS: usize = 64;
const MAX_CONNECTIONS: usize = 32;

pub struct IsapiConfig {
    /// Loopback port; 0 picks a free one.
    pub port: u16,
    pub cameras: u32,
    pub username: String,
    pub password: String,
}

pub struct IsapiServer {
    pub port: u16,
    credentialed: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl IsapiServer {
    pub fn start(cfg: IsapiConfig) -> Result<Self, String> {
        let listener = TcpListener::bind(("127.0.0.1", cfg.port)).map_err(|e| e.to_string())?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let cfg = Arc::new(cfg);
        let active = Arc::new(AtomicUsize::new(0));
        let credentialed = Arc::new(AtomicUsize::new(0));
        let counter = credentialed.clone();
        let thread = std::thread::Builder::new()
            .name("vms-sim-isapi".into())
            .spawn(move || {
                while !flag.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            if active.load(Ordering::Relaxed) >= MAX_CONNECTIONS {
                                continue;
                            }
                            active.fetch_add(1, Ordering::Relaxed);
                            let (cfg, active, counter) =
                                (cfg.clone(), active.clone(), counter.clone());
                            std::thread::spawn(move || {
                                let _ = serve(stream, &cfg, &counter);
                                active.fetch_sub(1, Ordering::Relaxed);
                            });
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        Err(_) => break,
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            port,
            credentialed,
            stop,
            thread: Some(thread),
        })
    }

    /// Requests received so far that carried an `Authorization` header, that is sign-in
    /// attempts, whether the credentials were right or not.
    pub fn credentialed_requests(&self) -> usize {
        self.credentialed.load(Ordering::SeqCst)
    }
}

impl Drop for IsapiServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Request {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

/// Reads one line of at most `MAX_LINE` bytes; longer lines end the connection.
fn read_line(r: &mut BufReader<TcpStream>, buf: &mut String) -> std::io::Result<usize> {
    let n = r.by_ref().take(MAX_LINE).read_line(buf)?;
    if n as u64 == MAX_LINE && !buf.ends_with('\n') {
        return Ok(0);
    }
    Ok(n)
}

fn read_request(r: &mut BufReader<TcpStream>) -> std::io::Result<Option<Request>> {
    let mut line = String::new();
    if read_line(r, &mut line)? == 0 {
        return Ok(None);
    }
    let mut parts = line.split_whitespace();
    let (Some(method), Some(target)) = (parts.next(), parts.next()) else {
        return Ok(None);
    };
    let (method, target) = (method.to_string(), target.to_string());
    let mut headers = Vec::new();
    loop {
        let mut h = String::new();
        if read_line(r, &mut h)? == 0 || headers.len() >= MAX_HEADERS {
            return Ok(None);
        }
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    let len = headers
        .iter()
        .find(|(k, _)| k == "content-length")
        .and_then(|(_, v)| v.parse::<usize>().ok())
        .unwrap_or(0)
        .min(MAX_BODY);
    let mut body = vec![0; len];
    r.read_exact(&mut body)?;
    Ok(Some(Request {
        method,
        target,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    }))
}

fn serve(stream: TcpStream, cfg: &IsapiConfig, credentialed: &AtomicUsize) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut w = stream.try_clone()?;
    let mut r = BufReader::new(stream);
    while let Some(req) = read_request(&mut r)? {
        if req.header("authorization").is_some() {
            credentialed.fetch_add(1, Ordering::SeqCst);
        }
        let (status, body) = if authorized(&req, cfg) {
            route(&req, cfg)
        } else {
            (401, String::new())
        };
        let reason = match status {
            200 => "OK",
            401 => "Unauthorized",
            _ => "Not Found",
        };
        let mut head = format!(
            "HTTP/1.1 {status} {reason}\r\nContent-Type: application/xml\r\nContent-Length: {}\r\n",
            body.len()
        );
        if status == 401 {
            let nonce = format!("{:032x}", rand_u128());
            head.push_str(&format!(
                "WWW-Authenticate: Digest realm=\"{REALM}\", qop=\"auth\", nonce=\"{nonce}\", algorithm=MD5\r\n"
            ));
        }
        head.push_str("\r\n");
        w.write_all(head.as_bytes())?;
        w.write_all(body.as_bytes())?;
        w.flush()?;
    }
    Ok(())
}

fn rand_u128() -> u128 {
    use std::hash::{BuildHasher, RandomState};
    let s = RandomState::new();
    (u128::from(s.hash_one(1u8)) << 64) | u128::from(s.hash_one(2u8))
}

fn md5_hex(s: &str) -> String {
    hex::encode(Md5::digest(s.as_bytes()))
}

/// Splits `k=v, k="quoted, value"` pairs of a Digest header.
fn digest_fields(h: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = h.trim();
    while let Some((k, v)) = rest.split_once('=') {
        let key = k.trim().to_string();
        let v = v.trim_start();
        let (val, tail) = match v.strip_prefix('"') {
            Some(q) => q.split_once('"').unwrap_or((q, "")),
            None => v.split_once(',').unwrap_or((v, "")),
        };
        out.push((key, val.trim().to_string()));
        rest = tail.trim_start().trim_start_matches(',').trim_start();
    }
    out
}

fn authorized(req: &Request, cfg: &IsapiConfig) -> bool {
    let Some(h) = req
        .header("authorization")
        .and_then(|h| h.strip_prefix("Digest "))
    else {
        return false;
    };
    let f = digest_fields(h);
    let get = |k: &str| f.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
    let (Some(user), Some(uri), Some(resp), Some(nonce)) =
        (get("username"), get("uri"), get("response"), get("nonce"))
    else {
        return false;
    };
    if user != cfg.username || uri != req.target {
        return false;
    }
    let ha1 = md5_hex(&format!("{user}:{REALM}:{}", cfg.password));
    let ha2 = md5_hex(&format!("{}:{uri}", req.method));
    let expected = match (get("qop"), get("nc"), get("cnonce")) {
        (Some("auth"), Some(nc), Some(cnonce)) => {
            md5_hex(&format!("{ha1}:{nonce}:{nc}:{cnonce}:auth:{ha2}"))
        }
        _ => md5_hex(&format!("{ha1}:{nonce}:{ha2}")),
    };
    expected == resp
}

const DEVICE_INFO: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<DeviceInfo version="2.0" xmlns="http://www.hikvision.com/ver20/XMLSchema"><deviceName>VMS Simulator NVR</deviceName><model>SIM-NVR</model><firmwareVersion>V0.0.0</firmwareVersion><firmwareReleasedDate>build 000000</firmwareReleasedDate><deviceType>NVR</deviceType></DeviceInfo>"#;

fn route(req: &Request, cfg: &IsapiConfig) -> (u16, String) {
    if req.method == "GET" && req.target.starts_with("/cgi-bin/") {
        let reply = match req.target.as_str() {
            "/cgi-bin/magicBox.cgi?action=getDeviceType" => "type=SIM-IPC",
            "/cgi-bin/magicBox.cgi?action=getDeviceClass" => "class=IPC",
            "/cgi-bin/magicBox.cgi?action=getSoftwareVersion" => "version=1.0",
            "/cgi-bin/magicBox.cgi?action=getMachineName" => "name=Sim camera",
            "/cgi-bin/configManager.cgi?action=getConfig&name=ChannelTitle" => {
                "table.ChannelTitle[0].Name=Entry"
            }
            _ => return (404, String::new()),
        };
        return (200, format!("{reply}\r\n"));
    }
    let path = req.target.split('?').next().unwrap_or_default();
    match (req.method.as_str(), path) {
        ("GET", "/ISAPI/System/deviceInfo") => (200, DEVICE_INFO.to_string()),
        ("GET", "/ISAPI/ContentMgmt/InputProxy/channels") => {
            let items: String = (1..=cfg.cameras.max(1))
                .map(|i| {
                    format!(
                        "<InputProxyChannel><id>{i}</id><name>Sim Camera {i:02}</name></InputProxyChannel>"
                    )
                })
                .collect();
            (
                200,
                format!("<InputProxyChannelList>{items}</InputProxyChannelList>"),
            )
        }
        ("GET", "/ISAPI/System/time") => (
            200,
            format!(
                "<Time><timeMode>NTP</timeMode><localTime>{}</localTime></Time>",
                Utc::now().format("%Y-%m-%dT%H:%M:%SZ")
            ),
        ),
        ("GET", "/ISAPI/ContentMgmt/record/tracks") => (
            200,
            "<TrackList><Track><id>101</id></Track></TrackList>".to_string(),
        ),
        ("POST", "/ISAPI/ContentMgmt/search") => {
            let track = tag(&req.body, "trackIDList").and_then(|list| tag(list, "trackID"));
            if track.is_none() {
                return (
                    400,
                    "<ResponseStatus><subStatusCode>badXmlContent</subStatusCode></ResponseStatus>"
                        .into(),
                );
            }
            (200, search(&req.body))
        }
        _ => (404, String::new()),
    }
}

fn tag<'a>(doc: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}>");
    let start = doc.find(&open)? + open.len();
    let end = doc[start..].find(&format!("</{name}>"))? + start;
    Some(&doc[start..end])
}

/// Two recordings per requested range: the first 40 % and the last 40 %, with a gap.
fn search(body: &str) -> String {
    let parse = |n| {
        tag(body, n)
            .and_then(|t| DateTime::parse_from_rfc3339(t.trim()).ok())
            .map(|t| t.with_timezone(&Utc))
    };
    let position = tag(body, "searchResultPostion")
        .and_then(|p| p.trim().parse::<u32>().ok())
        .unwrap_or(0);
    let (Some(start), Some(end)) = (parse("startTime"), parse("endTime")) else {
        return "<CMSearchResult><responseStatusStrg>NO MATCHES</responseStatusStrg></CMSearchResult>".into();
    };
    if end <= start || position > 0 {
        return "<CMSearchResult><responseStatusStrg>NO MATCHES</responseStatusStrg></CMSearchResult>".into();
    }
    let len = end - start;
    let spans = [(start, start + len * 2 / 5), (start + len * 3 / 5, end)];
    let fmt = |t: DateTime<Utc>| t.format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let items: String = spans
        .iter()
        .map(|(s, e)| {
            format!(
                "<searchMatchItem><trackID>101</trackID><timeSpan><startTime>{}</startTime><endTime>{}</endTime></timeSpan></searchMatchItem>",
                fmt(*s),
                fmt(*e)
            )
        })
        .collect();
    format!(
        "<CMSearchResult><responseStatus>true</responseStatus><responseStatusStrg>OK</responseStatusStrg><numOfMatches>{}</numOfMatches><matchList>{items}</matchList></CMSearchResult>",
        spans.len()
    )
}
