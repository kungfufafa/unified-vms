//! Synthetic EZVIZ and Hik-Connect account service on 127.0.0.1.
//!
//! Written from the request and answer shapes `pyEzvizApi` (Apache-2.0) documents and the
//! refusals the real service gave made-up accounts. It shares no code with the connector it
//! tests and proves nothing about a real account. `X-Vendor-Host` names the host a request
//! was meant for.
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use md5::{Digest, Md5};
use serde_json::{Value, json};

/// The one-time code the service "sends".
pub const CODE: &str = "482913";
/// The characters in the image check.
pub const IMAGE_TEXT: &str = "7KQ2";
const MAX_BODY: usize = 64 * 1024;

/// A one pixel GIF: what matters is that a person gets an image, not what it shows.
pub const IMAGE: &[u8] = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff!\xf9\x04\x01\x00\x00\x00\x00,\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02D\x01\x00;";

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum Verification {
    #[default]
    None,
    Email,
    Phone,
    /// The vendor names no contact it could send a code to.
    InApp,
}

#[derive(Clone)]
pub struct Channel {
    pub number: u32,
    pub name: String,
}

#[derive(Clone)]
pub struct Device {
    pub serial: String,
    pub name: String,
    pub online: bool,
    pub local_ip: Option<String>,
    /// None for a device without video, such as a smart plug.
    pub channels: Vec<Channel>,
}

#[derive(Clone)]
pub struct Account {
    pub username: String,
    pub password: String,
    pub user_id: String,
    /// The only host that signs this account in. Others send it there.
    pub host: String,
    pub verification: Verification,
    /// An image check comes before the password is looked at.
    pub image_check: bool,
    pub devices: Vec<Device>,
}

/// Faults a test switches on and off.
#[derive(Clone, Default)]
pub struct Faults {
    /// Every answer is HTTP 503.
    pub down: bool,
    pub refuse_refresh: bool,
    pub max_terminals: Option<usize>,
    /// The second page of every list fails.
    pub second_page_fails: bool,
    /// The stream token service refuses.
    pub no_stream_tokens: bool,
    /// The stream token service answers only after this is turned off again.
    pub slow_stream_tokens: bool,
    /// Sends the account to a host outside the vendor's domains.
    pub foreign_redirect: bool,
}

#[derive(Default)]
struct State {
    accounts: Vec<Account>,
    faults: Faults,
    /// Session id to (user id, renewal token, terminal).
    sessions: HashMap<String, (String, String, String)>,
    terminals: HashMap<String, Vec<String>>,
    codes_sent: Vec<(String, String)>,
    stream_tokens: Vec<String>,
    requests: Vec<(String, String)>,
    /// Bodies and queries of every request, to prove what never travels.
    wire: String,
    wrong_codes: usize,
    /// Stream token requests held by `slow_stream_tokens` so far.
    waiting: usize,
    next: u64,
}

pub struct AccountService {
    pub port: u16,
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

impl AccountService {
    /// `relay` is the port of a synthetic relay server on 127.0.0.1.
    pub fn start(accounts: Vec<Account>, relay: u16) -> Result<Self, String> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|e| e.to_string())?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let state = Arc::new(Mutex::new(State {
            accounts,
            ..State::default()
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let (shared, flag) = (state.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            while !flag.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let state = shared.clone();
                        std::thread::spawn(move || {
                            let _ = serve(stream, &state, relay);
                        });
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(5)),
                }
            }
        });
        Ok(Self {
            port,
            state,
            stop,
            thread: Some(thread),
        })
    }

    pub fn set_faults(&self, faults: Faults) {
        lock(&self.state).faults = faults;
    }

    pub fn set_devices(&self, username: &str, devices: Vec<Device>) {
        for account in &mut lock(&self.state).accounts {
            if account.username == username {
                account.devices = devices.clone();
            }
        }
    }

    /// Ends every session id. Renewal tokens still work.
    pub fn expire_sessions(&self) {
        let mut state = lock(&self.state);
        let old: Vec<_> = state.sessions.drain().collect();
        for (id, holder) in old {
            state.sessions.insert(format!("expired {id}"), holder);
        }
    }

    /// How often `path` was asked for.
    pub fn calls(&self, path: &str) -> usize {
        let state = lock(&self.state);
        state.requests.iter().filter(|(p, _)| p == path).count()
    }

    pub fn requests(&self) -> usize {
        lock(&self.state).requests.len()
    }

    /// Hosts asked, in order.
    pub fn hosts(&self) -> Vec<String> {
        let state = lock(&self.state);
        state.requests.iter().map(|(_, h)| h.clone()).collect()
    }

    pub fn held_stream_tokens(&self) -> usize {
        lock(&self.state).waiting
    }

    pub fn open_sessions(&self) -> usize {
        lock(&self.state).sessions.len()
    }

    pub fn terminals(&self, user_id: &str) -> usize {
        let state = lock(&self.state);
        state.terminals.get(user_id).map_or(0, Vec::len)
    }

    /// Where codes went: contact and message type.
    pub fn codes_sent(&self) -> Vec<(String, String)> {
        lock(&self.state).codes_sent.clone()
    }

    pub fn issued_stream_token(&self, token: &str) -> bool {
        lock(&self.state).stream_tokens.iter().any(|t| t == token)
    }

    pub fn saw(&self, text: &str) -> bool {
        lock(&self.state).wire.contains(text)
    }
}

impl Drop for AccountService {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Request {
    method: String,
    path: String,
    fields: HashMap<String, String>,
    headers: HashMap<String, String>,
}

enum Answer {
    Json(Value),
    Image,
    Status(u16),
}

fn serve(stream: TcpStream, state: &Mutex<State>, relay: u16) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut first = line.split_whitespace();
    let (method, target) = (
        first.next().unwrap_or_default().to_string(),
        first.next().unwrap_or_default().to_string(),
    );
    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 || line.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    let length = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0usize)
        .min(MAX_BODY);
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    let body = String::from_utf8_lossy(&body).into_owned();
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let mut fields = form(query);
    fields.extend(form(&body));
    let request = Request {
        method,
        path: path.into(),
        fields,
        headers,
    };
    let slow = |state: &State| state.faults.slow_stream_tokens;
    if request.path == "/vtdutoken2" && slow(&lock(state)) {
        lock(state).waiting += 1;
        while slow(&lock(state)) {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    let answer = {
        let mut state = lock(state);
        let host = request.header("x-vendor-host").to_string();
        state.requests.push((request.path.clone(), host));
        let wire = format!("{query} {body}\n");
        state.wire.push_str(&wire);
        state.answer(&request, relay)
    };
    let (status, kind, bytes) = match answer {
        Answer::Json(value) => (200, "application/json", value.to_string().into_bytes()),
        Answer::Image => (200, "image/gif", IMAGE.to_vec()),
        Answer::Status(status) => (status, "text/plain", Vec::new()),
    };
    let mut stream = reader.into_inner();
    write!(
        stream,
        "HTTP/1.1 {status} X\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        bytes.len()
    )?;
    stream.write_all(&bytes)
}

fn form(text: &str) -> HashMap<String, String> {
    text.split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(k, v)| (unescape(k), unescape(v)))
        .collect()
}

fn unescape(text: &str) -> String {
    let mut out = Vec::new();
    let mut bytes = text.bytes();
    while let Some(b) = bytes.next() {
        match b {
            b'+' => out.push(b' '),
            b'%' => {
                let hex: Vec<u8> = bytes.by_ref().take(2).collect();
                let hex = String::from_utf8_lossy(&hex).into_owned();
                out.push(u8::from_str_radix(&hex, 16).unwrap_or(b'?'));
            }
            b => out.push(b),
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl Request {
    fn header(&self, name: &str) -> &str {
        self.headers.get(name).map_or("", String::as_str)
    }

    fn field(&self, name: &str) -> &str {
        self.fields.get(name).map_or("", String::as_str)
    }
}

fn meta(code: i64) -> Value {
    // Vendor words a client must never show or log.
    json!({ "meta": { "code": code, "message": "vendor-internal-text", "moreInfo": null } })
}

fn refuse(code: i64) -> Answer {
    Answer::Json(meta(code))
}

fn accept(mut fields: Value) -> Answer {
    fields["meta"] = json!({ "code": 200, "message": "操作成功", "moreInfo": null });
    Answer::Json(fields)
}

impl State {
    fn answer(&mut self, request: &Request, relay: u16) -> Answer {
        if self.faults.down {
            return Answer::Status(503);
        }
        if request.header("clienttype").is_empty() {
            return refuse(400);
        }
        match (request.method.as_str(), request.path.as_str()) {
            ("POST", "/v3/users/login/v5") => self.log_in(request),
            ("POST", "/v3/users/checkcode/mt/unlogin/v5") => self.send_code(request),
            ("GET", "/v3/captcha") => Answer::Image,
            ("PUT", "/v3/apigateway/login") => self.renew(request),
            _ => match self.holder(request) {
                Some(user) => self.signed_in(request, &user, relay),
                None => Answer::Status(401),
            },
        }
    }

    fn holder(&self, request: &Request) -> Option<String> {
        let (user, _, terminal) = self.sessions.get(request.header("sessionid"))?;
        (terminal == request.header("featurecode")).then(|| user.clone())
    }

    fn log_in(&mut self, request: &Request) -> Answer {
        let terminal = request.field("featureCode").to_string();
        if terminal.len() != 32 || request.header("featurecode") != terminal {
            return refuse(400);
        }
        let Some(account) = self
            .accounts
            .iter()
            .find(|a| a.username == request.field("account"))
            .cloned()
        else {
            return refuse(1226);
        };
        if self.faults.foreign_redirect {
            let mut body = meta(1100);
            body["loginArea"] = json!({ "apiDomain": "login.example.net" });
            return Answer::Json(body);
        }
        if request.header("x-vendor-host") != account.host {
            let mut body = meta(1100);
            body["loginArea"] = json!({ "apiDomain": account.host });
            return Answer::Json(body);
        }
        let known = self
            .terminals
            .get(&account.user_id)
            .is_some_and(|t| t.contains(&terminal));
        let answers_code = request.field("bizType") == "TERMINAL_BIND";
        if account.image_check && !known && !answers_code {
            match request.field("imageCode") {
                "" => return refuse(1015),
                IMAGE_TEXT => {}
                _ => return refuse(1101),
            }
        }
        if request.field("password") != hex::encode(Md5::digest(account.password.as_bytes())) {
            return refuse(1014);
        }
        if account.verification != Verification::None && !known {
            if !answers_code {
                let mut body = meta(6002);
                body["contactExt"] = match account.verification {
                    Verification::Email => json!({ "email": "owner@example.com", "phone": "" }),
                    Verification::Phone => json!({ "email": null, "phone": "+628120000777" }),
                    _ => json!({ "email": "o***@example.com", "isSecurityBind": true }),
                };
                return Answer::Json(body);
            }
            if request.field("smsCode") != CODE {
                self.wrong_codes += 1;
                return refuse(if self.wrong_codes >= 5 { 1043 } else { 1011 });
            }
        }
        let terminals = self.terminals.entry(account.user_id.clone()).or_default();
        if !terminals.contains(&terminal) {
            if self
                .faults
                .max_terminals
                .is_some_and(|max| terminals.len() >= max)
            {
                return refuse(1069);
            }
            terminals.push(terminal.clone());
        }
        let (id, renew) = self.issue(&account.user_id, &terminal);
        accept(json!({
            "loginSession": { "sessionId": id, "rfSessionId": renew },
            "loginUser": { "userId": account.user_id, "username": "owner" },
            "loginArea": { "apiDomain": account.host, "areaId": 1 },
            "loginTerminalStatus": { "terminalBinded": "0" },
        }))
    }

    fn issue(&mut self, user: &str, terminal: &str) -> (String, String) {
        self.next += 1;
        let part = |v: Value| URL_SAFE_NO_PAD.encode(v.to_string());
        let id = format!(
            "{}.{}.{}",
            part(json!({ "alg": "ES256" })),
            part(json!({ "aud": "sim", "s": format!("sign-{}", self.next) })),
            "c2lnbmF0dXJl"
        );
        let renew = format!("renew-{}", self.next);
        self.sessions.insert(
            id.clone(),
            (user.to_string(), renew.clone(), terminal.to_string()),
        );
        (id, renew)
    }

    fn send_code(&mut self, request: &Request) -> Answer {
        if request.field("bizType") != "TERMINAL_BIND" {
            return refuse(400);
        }
        self.codes_sent.push((
            request.field("from").to_string(),
            request.field("msgType").to_string(),
        ));
        accept(json!({}))
    }

    fn renew(&mut self, request: &Request) -> Answer {
        let asked = request.field("refreshSessionId");
        let found = self
            .sessions
            .iter()
            .find(|(_, (_, renew, terminal))| {
                renew == asked && terminal == request.field("featureCode")
            })
            .map(|(id, holder)| (id.clone(), holder.clone()));
        let Some((id, (user, _, terminal))) = found.filter(|_| !self.faults.refuse_refresh) else {
            return refuse(401);
        };
        self.sessions.remove(&id);
        let (id, renew) = self.issue(&user, &terminal);
        accept(json!({ "sessionInfo": { "sessionId": id, "refreshSessionId": renew } }))
    }

    fn signed_in(&mut self, request: &Request, user: &str, relay: u16) -> Answer {
        let Some(account) = self.accounts.iter().find(|a| a.user_id == user).cloned() else {
            return Answer::Status(401);
        };
        match (request.method.as_str(), request.path.as_str()) {
            ("GET", "/v3/userdevices/v1/resources/pagelist") => {
                self.resources(request, &account, relay)
            }
            ("GET", "/v3/userdevices/v1/devices/pagelist") => {
                let (devices, page) = self.page(request, &account.devices);
                match page {
                    Some(page) => accept(json!({
                        "deviceInfos": devices.iter().map(device_info).collect::<Vec<_>>(),
                        "statusInfos": by_serial(&devices, |d| {
                            json!({ "globalStatus": if d.online { 1 } else { 2 } })
                        }),
                        "connectionInfos": by_serial(&devices, |d| json!({ "localIp": d.local_ip })),
                        "page": page,
                    })),
                    None => refuse(5000),
                }
            }
            ("GET", "/v3/configurations/system/info") => accept(json!({
                "systemConfigInfo": { "authAddr": "https://simauth.ezvizlife.com" }
            })),
            ("GET", "/vtdutoken2") => {
                let id = request.header("sessionid");
                let claims = id.split('.').nth(1).unwrap_or_default();
                let claims = URL_SAFE_NO_PAD.decode(claims).unwrap_or_default();
                let claims: Value = serde_json::from_slice(&claims).unwrap_or_default();
                if self.faults.no_stream_tokens
                    || request.header("x-vendor-host") != "simauth.ezvizlife.com"
                    || request.field("ssid") != id
                    || claims["s"].as_str() != Some(request.field("sign"))
                {
                    return Answer::Json(json!({ "retcode": 10002, "tokens": [] }));
                }
                self.next += 1;
                let token = format!("stream-token-{}", self.next);
                self.stream_tokens.push(token.clone());
                Answer::Json(json!({ "retcode": 0, "tokens": [token] }))
            }
            ("DELETE", "/v3/users/logout/v2") => {
                self.sessions.remove(request.header("sessionid"));
                accept(json!({}))
            }
            _ => Answer::Status(404),
        }
    }

    fn resources(&self, request: &Request, account: &Account, relay: u16) -> Answer {
        let all: Vec<(Device, u32, String)> = account
            .devices
            .iter()
            .flat_map(|d| {
                let recorder = (d.channels.len() > 1).then(|| (d.clone(), 0, d.name.clone()));
                let channels = d
                    .channels
                    .iter()
                    .map(|c| (d.clone(), c.number, c.name.clone()));
                recorder.into_iter().chain(channels).collect::<Vec<_>>()
            })
            .collect();
        let (rows, page) = self.page(request, &all);
        let Some(page) = page else {
            return refuse(5000);
        };
        let id = |d: &Device, n: u32| format!("res-{}-{n}", d.serial);
        let mut body = json!({
            "resourceInfos": rows.iter().map(|(d, n, name)| json!({
                "resourceId": id(d, *n), "deviceSerial": d.serial, "localIndex": n.to_string(),
                "resourceName": name, "streamBizUrl": "biz=1&sim=yes",
            })).collect::<Vec<_>>(),
            "VTM": rows.iter().map(|(d, n, _)| {
                (id(d, *n), json!({ "externalIp": "127.0.0.1", "port": relay }))
            }).collect::<serde_json::Map<_, _>>(),
            "page": page,
        });
        // The EZVIZ shape: devices and their state travel with the resources.
        if account.host.ends_with("ezvizlife.com") {
            let mut devices: Vec<Device> = Vec::new();
            for (d, _, _) in rows {
                if !devices.iter().any(|known| known.serial == d.serial) {
                    devices.push(d);
                }
            }
            body["deviceInfos"] = devices.iter().map(device_info).collect();
            body["STATUS"] = by_serial(
                &devices,
                |d| json!({ "globalStatus": if d.online { 1 } else { 2 } }),
            );
            body["WIFI"] = by_serial(&devices, |d| json!({ "address": d.local_ip }));
        }
        accept(body)
    }

    fn page<T: Clone>(&self, request: &Request, all: &[T]) -> (Vec<T>, Option<Value>) {
        let offset: usize = request.field("offset").parse().unwrap_or(0);
        let limit: usize = request.field("limit").parse().unwrap_or(50);
        if offset > 0 && self.faults.second_page_fails {
            return (Vec::new(), None);
        }
        let rows: Vec<T> = all.iter().skip(offset).take(limit).cloned().collect();
        let more = offset + rows.len() < all.len();
        (
            rows,
            Some(json!({ "offset": offset, "limit": limit, "hasNext": more })),
        )
    }
}

fn device_info(d: &Device) -> Value {
    json!({
        "deviceSerial": d.serial, "name": d.name, "deviceType": "SIM",
        "deviceCategory": if d.channels.is_empty() { "Socket" } else { "IPC" },
    })
}

fn by_serial(devices: &[Device], about: impl Fn(&Device) -> Value) -> Value {
    Value::Object(
        devices
            .iter()
            .map(|d| (d.serial.clone(), about(d)))
            .collect(),
    )
}

/// The owner's account the tests and the browser lab sign in to: a four-camera recorder on
/// the local network and a camera at another place.
pub fn sample_account(username: &str, password: &str, host: &str) -> Account {
    Account {
        username: username.into(),
        password: password.into(),
        user_id: format!(
            "uid-{}",
            hex::encode(&Md5::digest(username.as_bytes())[..4])
        ),
        host: host.into(),
        verification: Verification::None,
        image_check: false,
        devices: vec![
            Device {
                serial: "SIMQ10000001".into(),
                name: "Gudang NVR".into(),
                online: true,
                local_ip: Some("192.168.1.64".into()),
                channels: (1..=4)
                    .map(|number| Channel {
                        number,
                        name: format!("Gudang {number}"),
                    })
                    .collect(),
            },
            Device {
                serial: "SIMQ20000002".into(),
                name: "Teras".into(),
                online: false,
                local_ip: Some("0.0.0.0".into()),
                channels: vec![Channel {
                    number: 1,
                    name: "Teras".into(),
                }],
            },
            Device {
                serial: "SIMQ30000003".into(),
                name: "Lampu".into(),
                online: true,
                local_ip: None,
                channels: Vec::new(),
            },
        ],
    }
}
