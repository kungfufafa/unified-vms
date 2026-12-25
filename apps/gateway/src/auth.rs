use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use parking_lot::{Mutex, RwLock};
use rand::RngCore;
use tiny_http::Request;
use vms_application::AppService;
use vms_domain::UserId;

const COOKIE: &str = "uvms_session";
const TTL: Duration = Duration::from_secs(12 * 60 * 60);
const LOGIN_WINDOW: Duration = Duration::from_secs(60);
const LOGIN_LIMIT: u8 = 10;

#[derive(Default)]
pub(crate) struct LoginLimit(Mutex<HashMap<IpAddr, (Instant, u8)>>);

impl LoginLimit {
    pub(crate) fn reserve(&self, ip: IpAddr, now: Instant) -> Option<Instant> {
        let mut entries = self.0.lock();
        let (start, attempts) = entries.entry(ip).or_insert((now, 0));
        if now.duration_since(*start) >= LOGIN_WINDOW {
            (*start, *attempts) = (now, 0);
        }
        if *attempts >= LOGIN_LIMIT {
            return None;
        }
        *attempts += 1;
        Some(*start)
    }

    pub(crate) fn succeeded(&self, ip: IpAddr) {
        self.0.lock().remove(&ip);
    }

    pub(crate) fn cancel(&self, ip: IpAddr, reservation: Instant) {
        if let Some((start, attempts)) = self.0.lock().get_mut(&ip)
            && *start == reservation
        {
            *attempts = attempts.saturating_sub(1);
        }
    }

    pub(crate) fn reap(&self) {
        let now = Instant::now();
        self.0
            .lock()
            .retain(|_, (start, _)| now.duration_since(*start) < LOGIN_WINDOW);
    }
}

#[derive(Default)]
pub(crate) struct Sessions(RwLock<HashMap<String, Arc<SessionInfo>>>);

pub(crate) struct SessionInfo {
    pub(crate) connections: crate::api::connections::Drafts,
    pub(crate) app: Arc<AppService>,
    pub(crate) alarms: crate::alarms::Hub,
    pub(crate) setup: Mutex<Option<crate::parity::SetupTicket>>,
    user_id: UserId,
    /// `None` for the read-only owner's session, which never expires.
    expires: Option<Instant>,
    revoked: AtomicBool,
}

impl SessionInfo {
    fn new(app: AppService, user_id: UserId, expires: Option<Instant>) -> Self {
        Self {
            connections: Default::default(),
            app: Arc::new(app),
            alarms: crate::alarms::Hub::default(),
            setup: Mutex::default(),
            user_id,
            expires,
            revoked: AtomicBool::new(false),
        }
    }

    /// The one session that every Site Link request without a sign-in shares. It is never in
    /// [`Sessions`], so no token reaches it, and it never expires, so a viewer at the center
    /// can watch for days.
    pub(crate) fn read_only_owner(app: &AppService) -> Self {
        Self::new(
            app.read_only_owner_session(),
            UserId::from_raw(vms_application::READ_ONLY_OWNER),
            None,
        )
    }

    pub(crate) fn fresh(&self) -> bool {
        self.fresh_at(Instant::now())
    }

    pub(crate) fn fresh_at(&self, now: Instant) -> bool {
        !self.revoked.load(Ordering::Acquire) && self.expires.is_none_or(|expires| now < expires)
    }

    fn revoke(&self) {
        self.revoked.store(true, Ordering::Release);
        self.connections.clear();
        self.alarms.stop();
        self.app.logout();
        if let Some(mut setup) = self.setup.try_lock() {
            setup.take();
        }
    }
}

impl Sessions {
    pub(crate) fn issue(&self, app: AppService, user_id: UserId) -> String {
        let mut bytes = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut bytes);
        let token = hex::encode(bytes);
        self.0.write().insert(
            token.clone(),
            Arc::new(SessionInfo::new(app, user_id, Some(Instant::now() + TTL))),
        );
        token
    }

    pub(crate) fn get(&self, request: &Request) -> Option<Arc<SessionInfo>> {
        let session = self.0.read().get(token(request)?)?.clone();
        (session.fresh() && session.app.current_user().is_some()).then_some(session)
    }

    pub(crate) fn revoke(&self, request: &Request) {
        let removed = token(request).and_then(|token| self.0.write().remove(token));
        if let Some(session) = removed {
            session.revoke();
        }
    }

    pub(crate) fn revoke_user(&self, user_id: &UserId, except_token: Option<&str>) {
        let removed: Vec<_> = self
            .0
            .write()
            .extract_if(|token, session| {
                &session.user_id == user_id && Some(token.as_str()) != except_token
            })
            .map(|(_, session)| session)
            .collect();
        for session in removed {
            session.revoke();
        }
    }

    pub(crate) fn reap(&self) {
        self.0.write().retain(|_, session| {
            session.connections.reap();
            if let Some(mut setup) = session.setup.try_lock()
                && setup
                    .as_ref()
                    .is_some_and(crate::parity::SetupTicket::expired)
            {
                setup.take();
            }
            let fresh = session.fresh();
            if !fresh {
                session.revoke();
            }
            fresh
        });
    }

    pub(crate) fn publish_health(&self, push: &crate::push::Push, event: &crate::alarms::Event) {
        let sessions: Vec<_> = self.0.read().values().cloned().collect();
        for session in sessions {
            if session.fresh() {
                session.alarms.publish_health(&session.app, push, event);
            }
        }
    }
}

pub(crate) fn token(request: &Request) -> Option<&str> {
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
