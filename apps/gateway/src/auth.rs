use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::RwLock;
use rand::RngCore;
use tiny_http::Request;
use vms_application::AppService;

const COOKIE: &str = "uvms_session";
const TTL: Duration = Duration::from_secs(12 * 60 * 60);

#[derive(Default)]
pub(crate) struct Sessions(RwLock<HashMap<String, Arc<SessionInfo>>>);

pub(crate) struct SessionInfo {
    pub(crate) app: AppService,
    expires: Instant,
}

impl SessionInfo {
    pub(crate) fn fresh(&self) -> bool {
        Instant::now() < self.expires
    }
}

impl Sessions {
    pub(crate) fn issue(&self, app: AppService) -> String {
        let mut bytes = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut bytes);
        let token = hex::encode(bytes);
        self.0.write().insert(
            token.clone(),
            Arc::new(SessionInfo {
                app,
                expires: Instant::now() + TTL,
            }),
        );
        token
    }

    pub(crate) fn get(&self, request: &Request) -> Option<Arc<SessionInfo>> {
        let session = self.0.read().get(token(request)?)?.clone();
        (session.fresh() && session.app.current_user().is_some()).then_some(session)
    }

    pub(crate) fn revoke(&self, request: &Request) {
        if let Some(token) = token(request)
            && let Some(session) = self.0.write().remove(token)
        {
            session.app.logout();
        }
    }

    pub(crate) fn reap(&self) {
        self.0.write().retain(|_, session| session.fresh());
    }
}

fn token(request: &Request) -> Option<&str> {
    if let Some(value) = header(request, "Authorization") {
        let (scheme, token) = value.split_once(' ')?;
        return scheme.eq_ignore_ascii_case("Bearer").then_some(token);
    }
    header(request, "Cookie")?.split(';').find_map(|part| {
        let (name, value) = part.trim().split_once('=')?;
        (name == COOKIE).then_some(value)
    })
}

pub(crate) fn header<'a>(request: &'a Request, name: &'static str) -> Option<&'a str> {
    request
        .headers()
        .iter()
        .find(|h| h.field.equiv(name))
        .map(|h| h.value.as_str())
}

pub(crate) fn cookie(token: Option<&str>, secure: bool) -> String {
    let (value, age) = token.map_or(("", 0), |token| (token, TTL.as_secs()));
    let secure = if secure { "; Secure" } else { "" };
    format!("{COOKIE}={value}; HttpOnly; SameSite=Lax; Path=/; Max-Age={age}{secure}")
}
