//! Dahua's JSON remote calls ("DHIP") over a plain TCP connection to the device's web
//! port, for cameras that have no web API (CGI) there, as most Imou cameras don't. Used to
//! move a pan and tilt camera.
//!
//! Dahua does not publish this protocol. A message is a 32-byte header (`0x20 0 0 0`,
//! `DHIP`, session, id and the body length twice, little-endian) and a JSON body. Signing
//! in is a challenge: the first `global.login` is answered with a realm and a random text,
//! the second carries `MD5(user:random:MD5(user:realm:password))` in upper-case hex.

use crate::dahua::ptz_code;
use crate::*;
use md5::{Digest as _, Md5};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};

const MAGIC: [u8; 8] = [0x20, 0, 0, 0, b'D', b'H', b'I', b'P'];
const HEADER: usize = 32;
const MAX_BODY: usize = 256 * 1024;
/// How long one answer may take; a P2P relay adds to every one.
const WAIT: Duration = Duration::from_secs(10);
const CLIENT: &str = "NetKeyboard";
/// Answers that aren't the one waited for (events the device sends on its own) skipped at
/// most before giving up.
const STRAY_MAX: usize = 8;

fn no_answer(what: &str) -> VmsError {
    VmsError::device(
        DeviceProblem::ApiUnavailable,
        format!("the device didn't answer the remote call ({what})"),
    )
}

fn frame(session: u32, id: u32, body: &[u8]) -> Vec<u8> {
    let length = (body.len() as u64).to_le_bytes();
    let mut out = Vec::with_capacity(HEADER + body.len());
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(&session.to_le_bytes());
    out.extend_from_slice(&id.to_le_bytes());
    out.extend_from_slice(&length);
    out.extend_from_slice(&length);
    out.extend_from_slice(body);
    out
}

/// The password of the second `global.login`.
fn login_hash(user: &str, password: &str, realm: &str, random: &str) -> String {
    let upper = |text: String| hex::encode_upper(Md5::digest(text));
    let inner = upper(format!("{user}:{realm}:{password}"));
    upper(format!("{user}:{random}:{inner}"))
}

/// A signed-in connection.
pub(crate) struct Dhip {
    stream: TcpStream,
    session: u32,
    id: u32,
}

impl Dhip {
    /// Connects to the device's web port and signs in.
    pub(crate) fn open(ctx: &DeviceContext) -> VmsResult<Self> {
        let credential = ctx.credential.ok_or_else(|| {
            VmsError::device(
                DeviceProblem::PasswordMissing,
                "Enter the device's password",
            )
        })?;
        let address = (ctx.device.host.as_str(), ctx.device.http_port)
            .to_socket_addrs()
            .ok()
            .and_then(|mut found| found.next())
            .ok_or_else(|| VmsError::device(DeviceProblem::NameNotFound, "no such address"))?;
        let stream = TcpStream::connect_timeout(&address, WAIT)
            .map_err(|e| VmsError::Network(format!("cannot reach the device: {e}")))?;
        Self::sign_in(stream, credential)
    }

    fn sign_in(stream: TcpStream, credential: &DeviceCredential) -> VmsResult<Self> {
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(WAIT));
        let _ = stream.set_write_timeout(Some(WAIT));
        let mut dhip = Self {
            stream,
            session: 0,
            id: 0,
        };
        let user = credential.username.as_str();
        let first = dhip.send(
            "global.login",
            json!({
                "userName": user,
                "password": "",
                "clientType": CLIENT,
                "loginType": "Direct",
            }),
            None,
        )?;
        dhip.session = first["session"]
            .as_u64()
            .and_then(|s| u32::try_from(s).ok())
            .unwrap_or(0);
        if first["result"].as_bool() == Some(true) {
            return Ok(dhip);
        }
        let params = &first["params"];
        let (Some(realm), Some(random)) = (params["realm"].as_str(), params["random"].as_str())
        else {
            return Err(no_answer("no sign-in challenge"));
        };
        if !matches!(params["encryption"].as_str(), None | Some("Default")) {
            return Err(VmsError::device(
                DeviceProblem::UnsupportedAuth,
                "the device asks for a sign-in method this app can't answer",
            ));
        }
        let hash = login_hash(user, credential.password.expose(), realm, random);
        let second = dhip.send(
            "global.login",
            json!({
                "userName": user,
                "password": hash,
                "clientType": CLIENT,
                "loginType": "Direct",
                "authorityType": "Default",
                "passwordType": "Default",
            }),
            None,
        )?;
        if second["result"].as_bool() != Some(true) {
            tracing::debug!(
                code = second["error"]["code"].as_i64().unwrap_or(0),
                "dhip sign-in refused"
            );
            return Err(VmsError::AuthenticationFailed);
        }
        if let Some(session) = second["session"]
            .as_u64()
            .and_then(|s| u32::try_from(s).ok())
        {
            dhip.session = session;
        }
        Ok(dhip)
    }

    /// One call and its whole answer.
    fn send(&mut self, method: &str, params: Value, object: Option<u64>) -> VmsResult<Value> {
        self.id = self.id.wrapping_add(1);
        let mut body = json!({
            "method": method,
            "params": params,
            "id": self.id,
            "session": self.session,
        });
        if let Some(object) = object {
            body["object"] = json!(object);
        }
        let body = body.to_string();
        self.stream
            .write_all(&frame(self.session, self.id, body.as_bytes()))
            .map_err(|_| no_answer(method))?;
        for _ in 0..STRAY_MAX {
            let answer = self.read().map_err(|_| no_answer(method))?;
            if answer["id"].as_u64() == Some(u64::from(self.id)) {
                return Ok(answer);
            }
        }
        Err(no_answer(method))
    }

    fn read(&mut self) -> std::io::Result<Value> {
        let invalid = || std::io::Error::from(std::io::ErrorKind::InvalidData);
        let mut header = [0u8; HEADER];
        self.stream.read_exact(&mut header)?;
        if header[..8] != MAGIC {
            return Err(invalid());
        }
        let mut length = [0u8; 8];
        length.copy_from_slice(&header[16..24]);
        let length = usize::try_from(u64::from_le_bytes(length))
            .ok()
            .filter(|l| *l <= MAX_BODY)
            .ok_or_else(invalid)?;
        let mut body = vec![0u8; length];
        self.stream.read_exact(&mut body)?;
        let end = body
            .iter()
            .rposition(|b| !matches!(b, 0 | b'\n' | b'\r' | b' '))
            .map_or(0, |at| at + 1);
        serde_json::from_slice(&body[..end]).map_err(|_| invalid())
    }

    /// The PTZ object of `channel` (counted from 1); `None` when the device has none.
    fn ptz_object(&mut self, channel: u32) -> VmsResult<Option<u64>> {
        let made = self.send(
            "ptz.factory.instance",
            json!({ "channel": channel.saturating_sub(1) }),
            None,
        )?;
        Ok(made["result"].as_u64().filter(|object| *object != 0))
    }

    /// Signs out. The device also ends the session when the connection closes.
    fn close(mut self) {
        let _ = self.send("global.logout", Value::Null, None);
    }
}

fn no_ptz() -> VmsError {
    VmsError::unsupported(CapabilityKind::Ptz, "the camera doesn't pan or tilt")
}

/// Starts (`start`) or stops the move `mv` of `channel`.
pub(crate) fn ptz(
    ctx: &DeviceContext,
    channel: &Channel,
    mv: vms_domain::PtzMove,
    start: bool,
) -> VmsResult<()> {
    let (code, vertical, horizontal) =
        ptz_code(mv).ok_or_else(|| VmsError::Validation("a PTZ move needs a direction".into()))?;
    let mut dhip = Dhip::open(ctx)?;
    let moved = (|| {
        let object = dhip.ptz_object(channel.index)?.ok_or_else(no_ptz)?;
        let answer = dhip.send(
            if start { "ptz.start" } else { "ptz.stop" },
            json!({ "code": code, "arg1": vertical, "arg2": horizontal, "arg3": 0 }),
            Some(object),
        )?;
        if answer["result"].as_bool() == Some(true) {
            Ok(())
        } else {
            tracing::debug!(
                code = answer["error"]["code"].as_i64().unwrap_or(0),
                "dhip ptz refused"
            );
            Err(VmsError::Protocol(
                "the device didn't accept the PTZ move".into(),
            ))
        }
    })();
    dhip.close();
    moved
}

/// Whether the camera pans or tilts: `Some(true)` or `Some(false)` when it says so, `None`
/// when it has a PTZ object but doesn't tell what it moves.
pub(crate) fn pans_or_tilts(ctx: &DeviceContext, channel: u32) -> VmsResult<Option<bool>> {
    let mut dhip = Dhip::open(ctx)?;
    let found = (|| {
        let Some(object) = dhip.ptz_object(channel)? else {
            return Ok(Some(false));
        };
        let answer = dhip.send("ptz.getCurrentProtocolCaps", Value::Null, Some(object))?;
        let caps = &answer["params"]["caps"];
        // "Tile" is the device's own spelling.
        let axis = |name: &str| caps[name].as_bool();
        Ok(match (axis("Pan"), axis("Tile")) {
            (None, None) => None,
            (pan, tilt) => Some(pan == Some(true) || tilt == Some(true)),
        })
    })();
    dhip.close();
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn frames_and_the_sign_in_hash_follow_the_protocol() {
        let body = br#"{"id":1}"#;
        let framed = frame(0xa71f41cc, 1, body);
        assert_eq!(
            hex::encode(&framed[..HEADER]),
            "2000000044484950cc411fa70100000008000000000000000800000000000000"
        );
        assert_eq!(&framed[HEADER..], body);
        // MD5("admin:Login to 879411D3D8CDCFCE:Kantor-2026") in upper case, then
        // MD5("admin:1364508472:<that>"), computed with Python's hashlib.
        assert_eq!(
            login_hash(
                "admin",
                "Kantor-2026",
                "Login to 879411D3D8CDCFCE",
                "1364508472"
            ),
            "C68328A19FAC065D2627AAABD6CF99F9"
        );
    }

    /// A camera that takes the password "Kantor-2026" and one PTZ object.
    fn camera(pans: bool) -> (u16, std::thread::JoinHandle<Vec<Value>>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let served = std::thread::spawn(move || {
            let mut calls = Vec::new();
            let (stream, _) = listener.accept().unwrap();
            let mut device = Dhip {
                stream,
                session: 77,
                id: 0,
            };
            while let Ok(call) = device.read() {
                let id = call["id"].as_u64().unwrap();
                let answer = match (call["method"].as_str().unwrap(), &call["params"]) {
                    ("global.login", p) if p["password"] == "" => json!({
                        "result": false,
                        "params": {"realm": "Login to X", "random": "42", "encryption": "Default"},
                        "error": {"code": 268632079u32},
                    }),
                    ("global.login", p) => json!({
                        "result": p["password"] == login_hash("admin", "Kantor-2026", "Login to X", "42"),
                    }),
                    ("ptz.factory.instance", _) => json!({ "result": if pans { 9 } else { 0 } }),
                    ("ptz.getCurrentProtocolCaps", _) => {
                        json!({ "result": true, "params": {"caps": {"Pan": true, "Tile": false}} })
                    }
                    (_, _) => json!({ "result": call["object"] == 9 }),
                };
                let mut answer = answer;
                answer["id"] = json!(id);
                answer["session"] = json!(77);
                // An event of the device's own before the answer.
                let stray = br#"{"method":"client.notify","id":0}"#;
                let _ = device.stream.write_all(&frame(77, 0, stray));
                let body = format!("{answer}\n\0");
                let _ = device
                    .stream
                    .write_all(&frame(77, id as u32, body.as_bytes()));
                calls.push(call);
            }
            calls
        });
        (port, served)
    }

    fn context<T>(port: u16, password: &str, f: impl FnOnce(&DeviceContext) -> T) -> T {
        let mut device = Device::new(SiteId::new(), "Imou", Vendor::Dahua, "127.0.0.1");
        device.http_port = port;
        let credential = DeviceCredential::new("admin", password);
        let http = HttpClient::new(Duration::from_secs(5));
        f(&DeviceContext::new(&device, Some(&credential), &http))
    }

    #[test]
    fn a_move_signs_in_starts_on_the_ptz_object_and_signs_out() {
        let (port, served) = camera(true);
        let channel = Channel::new(DeviceId::new(), 1, "Camera 1").unwrap();
        context(port, "Kantor-2026", |ctx| {
            ptz(ctx, &channel, vms_domain::PtzMove::LEFT, true).unwrap()
        });
        let calls = served.join().unwrap();
        let methods: Vec<_> = calls
            .iter()
            .map(|c| c["method"].as_str().unwrap())
            .collect();
        assert_eq!(
            methods,
            [
                "global.login",
                "global.login",
                "ptz.factory.instance",
                "ptz.start",
                "global.logout"
            ]
        );
        assert_eq!(calls[2]["params"]["channel"], 0);
        assert_eq!(calls[3]["params"]["code"], "Left");
        assert_eq!(calls[3]["object"], 9);
        assert_eq!(calls[3]["session"], 77);
    }

    #[test]
    fn a_wrong_password_and_a_fixed_camera_are_told_apart() {
        let (port, served) = camera(true);
        let channel = Channel::new(DeviceId::new(), 1, "Camera 1").unwrap();
        let refused = context(port, "wrong", |ctx| {
            ptz(ctx, &channel, vms_domain::PtzMove::UP, true).unwrap_err()
        });
        assert!(matches!(refused, VmsError::AuthenticationFailed));
        assert_eq!(served.join().unwrap().len(), 2);

        let (port, served) = camera(false);
        let fixed = context(port, "Kantor-2026", |ctx| {
            ptz(ctx, &channel, vms_domain::PtzMove::UP, false).unwrap_err()
        });
        assert!(matches!(fixed, VmsError::UnsupportedCapability { .. }));
        served.join().unwrap();

        let (port, served) = camera(false);
        assert_eq!(
            context(port, "Kantor-2026", |ctx| pans_or_tilts(ctx, 1)).unwrap(),
            Some(false)
        );
        served.join().unwrap();
        let (port, served) = camera(true);
        assert_eq!(
            context(port, "Kantor-2026", |ctx| pans_or_tilts(ctx, 1)).unwrap(),
            Some(true)
        );
        served.join().unwrap();
    }
}
