use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, RwLock};
use std::time::Duration;

use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, Utc};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use ureq::http::{Method, Response, Uri};
use ureq::tls::{RootCerts, TlsConfig};
use vms_application::{
    DeviceCredential, ImportOptions, ImportReport, ProbeResult, SecretString, Session,
    SetupPreview, SetupSummary,
};
use vms_domain::*;
use vms_media::MediaSource;
use vms_storage::AuditEvent;
use vms_vendors::discovery::Discovered;
use vms_vendors::{ProbedChannel, RtspStatus};

#[derive(Clone, Deserialize, PartialEq)]
pub struct Catalog {
    #[serde(default)]
    pub easy_connect: bool,
    #[serde(default)]
    pub p2p_available: bool,
    pub user: User,
    pub sites: Vec<Site>,
    pub devices: Vec<CatalogDevice>,
    pub actions: Vec<Action>,
}

#[derive(Clone, Deserialize, PartialEq)]
pub struct CatalogDevice {
    pub device: Device,
    pub channels: Vec<CatalogChannel>,
    pub capabilities: Vec<CapabilityRecord>,
}

#[derive(Clone, Deserialize, PartialEq)]
pub struct CatalogChannel {
    pub channel: Channel,
    pub actions: Vec<Action>,
}

#[derive(Deserialize)]
pub struct AlarmStatus {
    pub watching: bool,
    pub events: Vec<Alarm>,
    pub supported_devices: Vec<AlarmDevice>,
}

#[derive(Deserialize)]
pub struct AlarmDevice {
    pub id: DeviceId,
    pub connected: bool,
}

#[derive(Clone, Deserialize, PartialEq, Eq, Hash)]
pub struct Alarm {
    pub device_id: DeviceId,
    pub channel_id: Option<ChannelId>,
    pub kind: String,
    pub received_at: DateTime<Utc>,
    #[serde(default = "default_alarm_notify")]
    pub notify: bool,
}

fn default_alarm_notify() -> bool {
    true
}

pub struct Gateway {
    drafts: Mutex<std::collections::HashMap<DeviceId, Draft>>,
    origin: String,
    http: ureq::Agent,
    session: RwLock<Option<(Auth, Catalog)>>,
    pub alarm_watch: Mutex<()>,
}

/// What a request presents to the gateway.
#[derive(Clone, PartialEq)]
enum Auth {
    /// A sign-in's `uvms_session` cookie.
    Cookie(SecretString),
    /// Nothing: a Site Link listener serves a request without a sign-in as its read-only owner.
    ReadOnly,
}

impl Auth {
    /// The `Cookie` header this sends, empty for the read-only owner.
    fn cookie(&self) -> &str {
        match self {
            Self::Cookie(cookie) => cookie.expose(),
            Self::ReadOnly => "",
        }
    }
}

enum Draft {
    /// A test whose answer is outstanding, named by the attempt id it sent.
    Testing(String),
    Ready {
        ticket: SecretString,
        probed_at: DateTime<Utc>,
    },
}

impl Draft {
    fn is_testing(&self, attempt: &str) -> bool {
        matches!(self, Self::Testing(active) if active == attempt)
    }
}

#[derive(Deserialize)]
pub struct SetupTicket {
    pub ticket: String,
    pub summary: SetupSummary,
    pub preview: SetupPreview,
}

#[derive(Deserialize)]
struct Probe {
    ticket: Option<String>,
    kind: DeviceKind,
    name: Option<String>,
    model: Option<String>,
    firmware: Option<String>,
    serial: Option<String>,
    device_time: Option<DateTime<Utc>>,
    probed_at: DateTime<Utc>,
    channels: Vec<ProbeChannel>,
    capabilities: Vec<CapabilityRecord>,
    warnings: Vec<String>,
    rtsp: String,
    #[serde(default)]
    management_refused: bool,
}

#[derive(Deserialize)]
struct ProbeChannel {
    index: u32,
    name: String,
}

impl From<Probe> for ProbeResult {
    fn from(value: Probe) -> Self {
        let mut result = Self::new(value.kind, value.probed_at);
        result.name = value.name;
        result.model = value.model;
        result.firmware = value.firmware;
        result.serial = value.serial;
        result.device_time = value.device_time;
        result.channels = value
            .channels
            .into_iter()
            .map(|ch| ProbedChannel::new(ch.index, ch.name))
            .collect();
        result.capabilities = CapabilitySet::new(value.capabilities);
        result.warnings = value.warnings;
        result.management_refused = value.management_refused;
        result.rtsp = match value.rtsp.as_str() {
            "Verified" => RtspStatus::Verified,
            "CredentialsRejected" => RtspStatus::CredentialsRejected,
            "UnsupportedAuth" => RtspStatus::UnsupportedAuth,
            "Unreachable" => RtspStatus::Unreachable,
            _ => RtspStatus::NotChecked,
        };
        result
    }
}

impl Gateway {
    pub fn new(address: &str) -> VmsResult<Self> {
        if address.contains('#') {
            return Err(invalid_address());
        }
        let uri = address
            .trim()
            .parse::<Uri>()
            .map_err(|_| invalid_address())?;
        let (Some(scheme), Some(authority)) = (uri.scheme_str(), uri.authority()) else {
            return Err(invalid_address());
        };
        let host = authority.host().trim_matches(['[', ']']);
        let loopback = host.eq_ignore_ascii_case("localhost")
            || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback());
        if authority.as_str().contains('@')
            || uri.path() != "/"
            || uri.query().is_some()
            || !(scheme == "https" || (scheme == "http" && loopback))
        {
            return Err(invalid_address());
        }
        let mut config = ureq::Agent::config_builder()
            .tls_config(
                TlsConfig::builder()
                    .root_certs(RootCerts::PlatformVerifier)
                    .build(),
            )
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(25)));
        if loopback {
            config = config.proxy(None);
        }
        Ok(Self {
            drafts: Mutex::default(),
            origin: format!("{scheme}://{authority}"),
            http: config.build().into(),
            session: RwLock::new(None),
            alarm_watch: Mutex::new(()),
        })
    }

    /// Views the gateway behind the Site Link listener at `address` as its read-only owner,
    /// with no sign-in. A listener that needs a sign-in refuses it as `Unauthenticated`.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the Fleet of Site Link views calls it next")
    )]
    pub fn connect_read_only(address: &str) -> VmsResult<Self> {
        let mut gateway = Self::new(address)?;
        let catalog = decode(gateway.request("/api/catalog", Some(&Auth::ReadOnly), None, None))?;
        gateway.session = RwLock::new(Some((Auth::ReadOnly, catalog)));
        Ok(gateway)
    }

    pub fn origin(&self) -> &str {
        &self.origin
    }

    fn auth(&self) -> VmsResult<Auth> {
        self.session
            .read()
            .ok()
            .and_then(|state| state.as_ref().map(|(auth, _)| auth.clone()))
            .ok_or(VmsError::Unauthenticated)
    }

    pub fn catalog(&self) -> VmsResult<Catalog> {
        self.session
            .read()
            .ok()
            .and_then(|state| state.as_ref().map(|(_, catalog)| catalog.clone()))
            .ok_or(VmsError::Unauthenticated)
    }

    pub fn p2p_available(&self) -> bool {
        self.session
            .read()
            .is_ok_and(|s| s.as_ref().is_some_and(|(_, c)| c.p2p_available))
    }

    pub fn current_user(&self) -> Option<User> {
        self.session
            .read()
            .ok()?
            .as_ref()
            .map(|(_, catalog)| catalog.user.clone())
    }

    pub fn can_on_channel(&self, id: &ChannelId, action: Action) -> bool {
        self.session.read().ok().is_some_and(|state| {
            state.as_ref().is_some_and(|(_, catalog)| {
                catalog
                    .devices
                    .iter()
                    .flat_map(|device| &device.channels)
                    .any(|entry| &entry.channel.id == id && entry.actions.contains(&action))
            })
        })
    }

    pub fn can(&self, action: Action) -> bool {
        self.session.read().ok().is_some_and(|state| {
            state
                .as_ref()
                .is_some_and(|(_, catalog)| catalog.actions.contains(&action))
        })
    }

    pub fn audit_events(&self, limit: usize) -> VmsResult<Vec<AuditEvent>> {
        let mut events: Vec<AuditEvent> =
            self.parity(&Method::GET, "/api/audit", None, Action::ViewAudit)?;
        events.truncate(limit);
        Ok(events)
    }

    pub fn export_diagnostics(&self) -> VmsResult<Vec<u8>> {
        self.request_method(
            &Method::POST,
            "/api/diagnostics/export",
            Some(&self.auth()?),
            None,
            Some(Action::ManageDevice),
        )?
        .body_mut()
        .with_config()
        .limit(vms_diagnostics::MAX_BUNDLE_BYTES as u64)
        .read_to_vec()
        .map_err(|_| VmsError::Network("Could not download the diagnostics bundle.".into()))
    }

    pub fn verify_audit_chain(&self) -> VmsResult<usize> {
        #[derive(Deserialize)]
        struct Verification {
            verified: usize,
        }
        let result: Verification =
            self.parity(&Method::POST, "/api/audit/verify", None, Action::ViewAudit)?;
        Ok(result.verified)
    }

    pub fn layouts(&self) -> VmsResult<Vec<SavedLayout>> {
        self.parity(&Method::GET, "/api/layouts", None, Action::ManageDevice)
    }

    pub fn save_layout(&self, layout: &SavedLayout, create: bool) -> VmsResult<()> {
        let (method, path) = if create {
            (Method::POST, "/api/layouts".into())
        } else {
            (Method::PUT, format!("/api/layouts/{}", layout.id))
        };
        let _: SavedLayout =
            self.parity(&method, &path, Some(json!(layout)), Action::ManageDevice)?;
        Ok(())
    }

    pub fn delete_layout(&self, id: &LayoutId) -> VmsResult<()> {
        self.parity_request(
            &Method::DELETE,
            &format!("/api/layouts/{id}"),
            None,
            Action::ManageDevice,
        )?;
        Ok(())
    }

    pub fn open_setup(&self, file: &[u8], passphrase: &str) -> VmsResult<SetupTicket> {
        self.parity(
            &Method::POST,
            "/api/setup/open",
            Some(json!({
                "file": STANDARD.encode(file), "passphrase": passphrase,
            })),
            Action::ManageDevice,
        )
    }

    pub fn import_setup(
        &self,
        opened: &SetupTicket,
        opts: &ImportOptions,
    ) -> VmsResult<ImportReport> {
        let report = self.parity(
            &Method::POST,
            "/api/setup/import",
            Some(json!({
                "ticket": opened.ticket, "import_users": opts.import_users,
                "merge_sites_by_name": opts.merge_sites_by_name,
                "replace_saved_passwords": opts.replace_saved_passwords,
            })),
            Action::ManageDevice,
        )?;
        let _ = self.refresh();
        Ok(report)
    }

    pub fn secrets_ok(&self) -> VmsResult<()> {
        self.parity_request(
            &Method::POST,
            "/api/setup/status",
            None,
            Action::ManageDevice,
        )?;
        Ok(())
    }

    pub fn discover_devices(&self) -> VmsResult<Vec<Discovered>> {
        self.parity(
            &Method::POST,
            "/api/devices/discover",
            None,
            Action::ManageDevice,
        )
    }

    pub fn probe_device(&self, id: &DeviceId) -> VmsResult<ProbeResult> {
        let probe: Probe = self.parity(
            &Method::POST,
            &format!("/api/devices/{id}/probe"),
            None,
            Action::ManageDevice,
        )?;
        Ok(probe.into())
    }

    pub fn test_device(
        &self,
        device: &Device,
        credential: Option<&DeviceCredential>,
        stop: &AtomicBool,
    ) -> VmsResult<ProbeResult> {
        self.test_draft(device, credential, None, stop)
    }

    fn supports_drafts(&self, vendor: Vendor) -> bool {
        !vendor.uses_access_token()
            && !vendor.uses_account()
            && self
                .session
                .read()
                .is_ok_and(|s| s.as_ref().is_some_and(|(_, c)| c.easy_connect))
    }

    pub fn create_site(&self, site: &Site) -> VmsResult<Site> {
        let created = self.parity(
            &Method::POST,
            "/api/sites",
            Some(json!({
                "name": site.name,
                "timezone": site.timezone,
                "latitude": site.latitude,
                "longitude": site.longitude
            })),
            Action::ManageDevice,
        )?;
        let _ = self.refresh();
        Ok(created)
    }

    pub fn account_panel(
        &self,
        action: vms_application::account_panel::AccountAction,
    ) -> VmsResult<vms_application::account_panel::AccountPanel> {
        let refresh = matches!(
            action,
            vms_application::account_panel::AccountAction::Import { .. }
        );
        let panel = self.parity(
            &Method::POST,
            "/api/connections/accounts",
            Some(json!(action)),
            Action::ManageDevice,
        )?;
        if refresh {
            let _ = self.refresh();
        }
        Ok(panel)
    }

    fn test_draft(
        &self,
        device: &Device,
        credential: Option<&DeviceCredential>,
        path: Option<&str>,
        stop: &AtomicBool,
    ) -> VmsResult<ProbeResult> {
        let auth = self.auth()?;
        let mut input = device_input(device, credential, None, path);
        let action = Some(Action::ManageDevice);
        if !self.supports_drafts(device.vendor) {
            let probe: Probe =
                decode(self.request("/api/devices/test", Some(&auth), Some(input), action))?;
            return Ok(probe.into());
        }
        // Names the test until its ticket is read, so whoever gives it up can release it even
        // if the gateway's answer never arrives. Any random v4 UUID will do.
        let attempt = DeviceId::new().to_string();
        input["attempt_id"] = json!(attempt);
        let previous = {
            let mut drafts = self.drafts.lock().map_err(|_| VmsError::Cancelled)?;
            if stop.load(Ordering::Acquire) {
                return Err(VmsError::Cancelled);
            }
            drafts.insert(device.id.clone(), Draft::Testing(attempt.clone()))
        };
        if let Some(previous) = previous {
            self.release(previous);
        }
        let sent = self.send(
            &Method::POST,
            "/api/connections/test",
            Some(&auth),
            Some(input),
        );
        // A refusal is final. Only an answer lost or unreadable can leave a draft behind.
        let refused = sent
            .as_ref()
            .is_ok_and(|response| !response.status().is_success());
        let response = decode::<Probe>(
            sent.map_err(|_| unreachable_gateway())
                .and_then(|response| self.status(response, Some(&auth), action)),
        )
        .and_then(|mut probe| match probe.ticket.take() {
            Some(ticket) => Ok((SecretString::new(ticket), probe)),
            None => Err(VmsError::Protocol("Missing connection ticket.".into())),
        });
        let same_session = self.auth().is_ok_and(|current| auth == current);
        let mut drafts = self.drafts.lock().map_err(|_| VmsError::Cancelled)?;
        if !drafts
            .get(&device.id)
            .is_some_and(|d| d.is_testing(&attempt))
        {
            // Whoever replaced or discarded this test released it.
            return Err(VmsError::Cancelled);
        }
        drafts.remove(&device.id);
        if !same_session {
            return Err(VmsError::Cancelled);
        }
        let (ticket, probe) = match response {
            Ok(answer) => answer,
            Err(error) => {
                drop(drafts);
                if !refused {
                    self.release(Draft::Testing(attempt));
                }
                return Err(error);
            }
        };
        drafts.insert(
            device.id.clone(),
            Draft::Ready {
                ticket,
                probed_at: probe.probed_at,
            },
        );
        Ok(probe.into())
    }

    fn ticket(&self, device: &Device, probe: &ProbeResult) -> VmsResult<SecretString> {
        match self
            .drafts
            .lock()
            .map_err(|_| VmsError::Cancelled)?
            .get(&device.id)
        {
            Some(Draft::Ready { ticket, probed_at }) if *probed_at == probe.probed_at => {
                Ok(ticket.clone())
            }
            _ => Err(VmsError::Validation(
                "Test the device again on an Easy Connect gateway.".into(),
            )),
        }
    }

    pub fn discard_test(&self, id: &DeviceId) {
        let draft = self.drafts.lock().ok().and_then(|mut map| map.remove(id));
        if let Some(draft) = draft {
            self.release(draft);
        }
    }

    /// Releases a test this client gave up: by its attempt while the answer is outstanding,
    /// otherwise by its ticket.
    fn release(&self, draft: Draft) {
        let Ok(auth) = self.auth() else { return };
        let test = match draft {
            Draft::Testing(attempt) => json!({"attempt_id":attempt}),
            Draft::Ready { ticket, .. } => json!({"ticket":ticket.expose()}),
        };
        let http = self.http.clone();
        let url = format!("{}/api/connections/cancel", self.origin);
        let _ = std::thread::Builder::new().spawn(move || {
            let _ = http
                .post(url)
                .header("Cookie", auth.cookie())
                .header("Content-Type", "application/json")
                .send(test.to_string());
        });
    }

    pub fn preview_device(
        &self,
        device: &Device,
        probe: &ProbeResult,
        index: u32,
        cancelled: &std::sync::atomic::AtomicBool,
    ) -> VmsResult<vms_media::Frame> {
        use std::sync::atomic::Ordering;
        if cancelled.load(Ordering::Acquire) {
            return Err(VmsError::Cancelled);
        }
        let ticket = self.ticket(device, probe)?;
        let mut response = self.parity_request(
            &Method::POST,
            "/api/connections/preview",
            Some(json!({"ticket":ticket.expose(),"index":index})),
            Action::ManageDevice,
        )?;
        if cancelled.load(Ordering::Acquire) {
            return Err(VmsError::Cancelled);
        }
        let invalid = || VmsError::Media("Invalid gateway preview.".into());
        let bytes = response
            .body_mut()
            .with_config()
            .limit(2 * 1024 * 1024)
            .read_to_vec()
            .map_err(|_| invalid())?;
        let mut reader =
            image::ImageReader::with_format(std::io::Cursor::new(bytes), image::ImageFormat::Jpeg);
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(640);
        limits.max_image_height = Some(360);
        reader.limits(limits);
        let mut rgba = reader.decode().map_err(|_| invalid())?.into_rgba8();
        for pixel in rgba.pixels_mut() {
            pixel.0.swap(0, 2);
        }
        Ok(vms_media::Frame {
            width: rgba.width(),
            height: rgba.height(),
            data: rgba.into_raw().into(),
            received_at: std::time::Instant::now(),
        })
    }

    pub fn test_rtsp_device(
        &self,
        device: &Device,
        path: &str,
        credential: Option<&DeviceCredential>,
        stop: &AtomicBool,
    ) -> VmsResult<ProbeResult> {
        let mut probe = self.test_draft(device, credential, Some(path), stop)?;
        probe.channels =
            vec![vms_vendors::ProbedChannel::new(1, &device.name).with_live_path(path)];
        Ok(probe)
    }

    pub fn inspect_device_certificate(
        &self,
        draft: &Device,
        existing: Option<&DeviceId>,
    ) -> VmsResult<Option<String>> {
        #[derive(Deserialize)]
        struct Certificate {
            fingerprint: Option<String>,
            trusted: bool,
            reason: Option<String>,
        }
        let response: Certificate = self.parity(
            &Method::POST,
            "/api/devices/certificate",
            Some(json!({ "operation": "inspect", "device": draft, "existing": existing })),
            Action::ManageDevice,
        )?;
        if response.trusted {
            Ok(response.fingerprint)
        } else {
            let fingerprint = response.fingerprint.ok_or_else(|| {
                VmsError::Protocol("Gateway did not return the HTTPS fingerprint".into())
            })?;
            Err(match response.reason {
                Some(reason) => VmsError::CertificateTrustRequired {
                    fingerprint,
                    reason,
                },
                None => VmsError::CertificateUntrusted { fingerprint },
            })
        }
    }

    pub fn change_device_certificate(
        &self,
        draft: &Device,
        existing: Option<&DeviceId>,
        fingerprint: Option<&str>,
    ) -> VmsResult<()> {
        let _: Value = self.parity(
            &Method::POST,
            "/api/devices/certificate",
            Some(
                json!({ "operation": if fingerprint.is_some() { "trust" } else { "reset" },
                "device": draft, "existing": existing, "fingerprint": fingerprint }),
            ),
            Action::ManageDevice,
        )?;
        Ok(())
    }

    pub fn add_device(
        &self,
        site: Option<&Site>,
        device: &mut Device,
        credential: Option<&DeviceCredential>,
        probe: &ProbeResult,
        inventory_only: bool,
    ) -> VmsResult<Vec<Channel>> {
        #[derive(Deserialize)]
        struct Added {
            record: Device,
            channels: Vec<Channel>,
        }
        let result: Added = if self.supports_drafts(device.vendor) {
            let ticket = self.ticket(device, probe)?;
            let added = self.parity(&Method::POST, "/api/connections/save", Some(json!({
                "ticket":ticket.expose(), "site_id":device.site_id, "name":device.name, "new_site":site,
                "inventory_only":inventory_only
            })), Action::ManageDevice)?;
            if let Ok(mut drafts) = self.drafts.lock()
                && matches!(drafts.get(&device.id), Some(Draft::Ready {ticket: saved, ..}) if *saved == ticket)
            {
                drafts.remove(&device.id);
            }
            added
        } else {
            let path = probe
                .channels
                .first()
                .and_then(|ch| ch.live_path.as_deref());
            self.parity(
                &Method::POST,
                "/api/devices",
                Some(device_input(device, credential, site, path)),
                Action::ManageDevice,
            )?
        };
        *device = result.record;
        let _ = self.refresh();
        Ok(result.channels)
    }

    fn parity<T: DeserializeOwned>(
        &self,
        method: &Method,
        path: &str,
        data: Option<Value>,
        action: Action,
    ) -> VmsResult<T> {
        decode(self.parity_request(method, path, data, action))
    }

    fn parity_request(
        &self,
        method: &Method,
        path: &str,
        data: Option<Value>,
        action: Action,
    ) -> VmsResult<Response<ureq::Body>> {
        self.request_method(method, path, Some(&self.auth()?), data, Some(action))
    }

    pub fn login(&self, username: &str, password: &str) -> VmsResult<Session> {
        let response = self.request(
            "/api/auth/login",
            None,
            Some(json!({ "username": username, "password": password })),
            None,
        )?;
        let cookie = response
            .headers()
            .get("Set-Cookie")
            .and_then(|h| h.to_str().ok())
            .and_then(|h| h.split(';').next())
            .and_then(|h| h.strip_prefix("uvms_session="))
            .filter(|value| value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .ok_or_else(|| VmsError::Protocol("Gateway did not issue a valid session.".into()))?;
        let auth = Auth::Cookie(SecretString::new(format!("uvms_session={cookie}")));
        let catalog: Catalog = match decode(self.request("/api/catalog", Some(&auth), None, None)) {
            Ok(catalog) => catalog,
            Err(error) => {
                let _ = self.request("/api/auth/logout", Some(&auth), Some(Value::Null), None);
                return Err(error);
            }
        };
        let user = catalog.user.clone();
        *self
            .session
            .write()
            .map_err(|_| VmsError::Unauthenticated)? = Some((auth, catalog));
        Ok(Session {
            user,
            grants: Vec::new(),
        })
    }

    pub fn logout(&self) {
        let _ = self.start_logout();
    }

    pub fn logout_before_close(&self) {
        if let Some(done) = self.start_logout() {
            let _ = done.recv_timeout(Duration::from_secs(2));
        }
    }

    fn start_logout(&self) -> Option<std::sync::mpsc::Receiver<()>> {
        let (auth, _) = self.session.write().ok()?.take()?;
        if let Ok(mut drafts) = self.drafts.lock() {
            drafts.clear();
        }
        // A read-only view has no sign-in to end.
        let Auth::Cookie(cookie) = auth else {
            return None;
        };
        let http = self.http.clone();
        let url = format!("{}/api/auth/logout", self.origin);
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .spawn(move || {
                let _ = http
                    .post(url)
                    .header("Cookie", cookie.expose())
                    .send_empty();
                let _ = done.send(());
            })
            .ok()?;
        Some(finished)
    }

    pub fn refresh(&self) -> VmsResult<bool> {
        let auth = self.auth()?;
        let new = decode(self.request("/api/catalog", Some(&auth), None, None))?;
        let mut state = self
            .session
            .write()
            .map_err(|_| VmsError::Unauthenticated)?;
        let Some((_, catalog)) = state.as_mut().filter(|(current, _)| current == &auth) else {
            return Ok(false);
        };
        let changed = *catalog != new;
        *catalog = new;
        Ok(changed)
    }

    fn request(
        &self,
        path: &str,
        auth: Option<&Auth>,
        data: Option<Value>,
        action: Option<Action>,
    ) -> VmsResult<Response<ureq::Body>> {
        let method = if data.is_some() {
            Method::POST
        } else {
            Method::GET
        };
        self.request_method(&method, path, auth, data, action)
    }

    fn request_method(
        &self,
        method: &Method,
        path: &str,
        auth: Option<&Auth>,
        data: Option<Value>,
        action: Option<Action>,
    ) -> VmsResult<Response<ureq::Body>> {
        let response = self
            .send(method, path, auth, data)
            .map_err(|_| unreachable_gateway())?;
        self.status(response, auth, action)
    }

    fn send(
        &self,
        method: &Method,
        path: &str,
        auth: Option<&Auth>,
        data: Option<Value>,
    ) -> Result<Response<ureq::Body>, ureq::Error> {
        let url = format!("{}{path}", self.origin);
        let cookie = auth.map_or("", Auth::cookie);
        match data {
            Some(data) if *method == Method::PUT => self
                .http
                .put(url)
                .header("Cookie", cookie)
                .header("Content-Type", "application/json")
                .send(data.to_string()),
            Some(data) => self
                .http
                .post(url)
                .header("Cookie", cookie)
                .header("Content-Type", "application/json")
                .send(data.to_string()),
            None if *method == Method::POST => {
                self.http.post(url).header("Cookie", cookie).send_empty()
            }
            None if *method == Method::DELETE => {
                self.http.delete(url).header("Cookie", cookie).call()
            }
            None => self.http.get(url).header("Cookie", cookie).call(),
        }
    }

    /// The gateway's answer, or the error its status and body describe.
    fn status(
        &self,
        mut response: Response<ureq::Body>,
        auth: Option<&Auth>,
        action: Option<Action>,
    ) -> VmsResult<Response<ureq::Body>> {
        let status = response.status().as_u16();
        if (200..300).contains(&status) {
            return Ok(response);
        }
        if status == 401 {
            if let Ok(mut state) = self.session.write()
                && state
                    .as_ref()
                    .is_some_and(|(active, _)| Some(active) == auth)
            {
                *state = None;
            }
            return Err(VmsError::Unauthenticated);
        }
        if status == 403
            && let Some(action) = action
        {
            return Err(VmsError::PermissionDenied {
                action,
                target: "gateway".into(),
            });
        }
        #[derive(Deserialize)]
        struct ErrorBody {
            error: String,
            certificate: Option<CertificateError>,
            device_problem: Option<Value>,
        }
        #[derive(Deserialize)]
        struct CertificateError {
            expected: Option<String>,
            presented: String,
        }
        let body = serde_json::from_reader::<_, ErrorBody>(
            response.body_mut().with_config().limit(4096).reader(),
        );
        let detail = match body {
            Ok(ErrorBody {
                certificate: Some(pin),
                ..
            }) => {
                return Err(match pin.expected {
                    Some(expected) => VmsError::CertificateMismatch {
                        expected,
                        presented: pin.presented,
                    },
                    None => VmsError::CertificateUntrusted {
                        fingerprint: pin.presented,
                    },
                });
            }
            Ok(body) => {
                let detail = vms_security::redact_text(&body.error);
                if let Some(problem) = body
                    .device_problem
                    .and_then(|value| serde_json::from_value(value).ok())
                {
                    return Err(VmsError::device(problem, detail));
                }
                detail
            }
            Err(_) => format!("Gateway returned HTTP {status}."),
        };
        Err(VmsError::Network(detail))
    }

    pub fn source(&self, path: &str) -> VmsResult<MediaSource> {
        let uri = format!("{}{path}", self.origin);
        let request_uri = uri.clone();
        let auth = self.auth()?;
        let http = self.http.clone();
        Ok(MediaSource::GatewayMjpeg {
            uri,
            open: std::sync::Arc::new(move || {
                let timeout = Some(Duration::from_secs(10));
                let response = http
                    .get(&request_uri)
                    .header("Cookie", auth.cookie())
                    .config()
                    .timeout_global(None)
                    .timeout_connect(timeout)
                    .timeout_recv_response(timeout)
                    .timeout_per_read(timeout)
                    .timeout_per_write(timeout)
                    .build()
                    .call()
                    .map_err(|_| "Could not reach gateway video.".to_string())?;
                if !response.status().is_success() {
                    return Err(format!(
                        "Gateway video request failed ({}).",
                        response.status().as_u16()
                    ));
                }
                Ok(Box::new(response.into_body().into_reader()))
            }),
        })
    }

    pub fn search(&self, id: &ChannelId, range: TimeRange) -> VmsResult<Vec<RecordingSpan>> {
        decode(self.request(
            &range_path(id, "recordings", range),
            Some(&self.auth()?),
            None,
            Some(Action::ViewRecording),
        ))
    }

    pub fn ptz(&self, id: &ChannelId, mv: PtzMove) -> VmsResult<()> {
        let direction = match mv {
            PtzMove::UP => "up",
            PtzMove::DOWN => "down",
            PtzMove::LEFT => "left",
            PtzMove::RIGHT => "right",
            PtzMove::ZOOM_IN => "zoom_in",
            PtzMove::ZOOM_OUT => "zoom_out",
            _ => {
                return Err(VmsError::Validation(
                    "Gateway PTZ requires one direction.".into(),
                ));
            }
        };
        self.request(
            &format!("/api/channels/{id}/ptz"),
            Some(&self.auth()?),
            Some(json!({ "direction": direction, "action": "nudge" })),
            Some(Action::Ptz),
        )
        .map(drop)
    }

    pub fn request_snapshot(&self, id: &ChannelId, file: &str) -> VmsResult<()> {
        self.request(
            &format!("/api/channels/{id}/snapshot"),
            Some(&self.auth()?),
            Some(json!({ "file": file })),
            Some(Action::Snapshot),
        )
        .map(drop)
    }

    pub fn alarms(&self, watch: Option<bool>) -> VmsResult<AlarmStatus> {
        let path = if watch.is_some() {
            "/api/alarms/watch"
        } else {
            "/api/alarms"
        };
        decode(self.request(
            path,
            Some(&self.auth()?),
            watch.map(|enabled| json!({ "enabled": enabled })),
            Some(Action::ViewLive),
        ))
    }

    pub fn alarm_history(
        &self,
        filter: &AlarmFilter,
        cursor: Option<&AlarmCursor>,
        limit: usize,
    ) -> VmsResult<AlarmPage> {
        decode(self.request(
            "/api/alarms/history",
            Some(&self.auth()?),
            Some(json!({ "filter": filter, "cursor": cursor, "limit": limit })),
            Some(Action::ViewLive),
        ))
    }

    pub fn acknowledge_alarm(&self, id: &AlarmId) -> VmsResult<StoredAlarm> {
        decode(self.request(
            "/api/alarms/acknowledge",
            Some(&self.auth()?),
            Some(json!({ "id": id })),
            Some(Action::ViewLive),
        ))
    }

    pub fn notification_rules(&self, target: &NotificationTarget) -> VmsResult<NotificationRules> {
        decode(self.request(
            "/api/alarms/notification-rules",
            Some(&self.auth()?),
            Some(json!({ "target": target })),
            Some(Action::ManageDevice),
        ))
    }

    pub fn device_health_settings(&self) -> VmsResult<DeviceHealthSettings> {
        decode(self.request(
            "/api/alarms/device-health",
            Some(&self.auth()?),
            None,
            Some(Action::ManageDevice),
        ))
    }

    pub fn set_notification_rules(
        &self,
        target: &NotificationTarget,
        rules: &NotificationRules,
    ) -> VmsResult<()> {
        self.request_method(
            &Method::PUT,
            "/api/alarms/notification-rules",
            Some(&self.auth()?),
            Some(json!({ "target": target, "rules": rules })),
            Some(Action::ManageDevice),
        )
        .map(drop)
    }

    pub fn save_device_health_settings(&self, settings: DeviceHealthSettings) -> VmsResult<()> {
        self.request_method(
            &Method::PUT,
            "/api/alarms/device-health",
            Some(&self.auth()?),
            Some(json!(settings)),
            Some(Action::ManageDevice),
        )
        .map(drop)
    }
}

pub fn range_path(id: &ChannelId, operation: &str, range: TimeRange) -> String {
    format!(
        "/api/channels/{id}/{operation}?start={}&end={}",
        range
            .start
            .to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true),
        range
            .end
            .to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true),
    )
}

fn device_input(
    device: &Device,
    credential: Option<&DeviceCredential>,
    site: Option<&Site>,
    live_path: Option<&str>,
) -> Value {
    json!({
        "site_id": device.site_id, "new_site": site, "name": device.name,
        "brand": device.vendor, "mode": if device.vendor.uses_serial() { "serial" } else { "local" },
        "host": device.host, "http_port": device.http_port, "rtsp_port": device.rtsp_port, "https": device.https,
        "username": credential.map(|c| c.username.as_str()), "password": credential.map(|c| c.password.expose()),
        "live_path": live_path,
        "verify_rtsp": device.vendor == Vendor::GenericRtsp && live_path.is_some(),
    })
}

fn decode<T: DeserializeOwned>(response: VmsResult<Response<ureq::Body>>) -> VmsResult<T> {
    serde_json::from_reader(
        response?
            .body_mut()
            .with_config()
            .limit(16 * 1024 * 1024)
            .reader(),
    )
    .map_err(|_| VmsError::Protocol("Gateway returned an invalid response.".into()))
}

fn unreachable_gateway() -> VmsError {
    VmsError::Network("Could not reach the gateway.".into())
}

fn invalid_address() -> VmsError {
    VmsError::Validation("Use an HTTPS gateway origin (HTTP is allowed only on localhost).".into())
}

#[cfg(test)]
#[path = "../../../crates/vms-application/src/vendor_accounts/sim.rs"]
pub(crate) mod simulated_accounts;

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;
    use std::time::Instant;

    use tiny_http::Server;
    use vms_application::{AppService, DeviceCredential};
    use vms_media::{LiveConfig, LiveSession};
    use vms_security::MemorySecretStore;
    use vms_simulator::isapi::{IsapiConfig, IsapiServer};
    use vms_storage::Database;

    use super::*;
    use crate::backend::Backend;
    use crate::tile::Want;

    /// Serves the embedded web app and synthetic vendor accounts exclusively in this
    /// test binary. Run with --ignored --exact and --nocapture for interactive PWA QA.
    /// Prints one JSON line with the loopback addresses and synthetic logins. Its control
    /// address answers `POST /gateways` with another gateway on an empty catalog and its own
    /// recorder, `DELETE /gateways/<id>`, `GET /gateways/<id>/recorder`,
    /// `POST /gateways/<id>/recorder/stop` and `/start`, and `POST /stop`.
    /// `POST /gateways/trial` opens one with the shipped EZVIZ and Hik-Connect sign-ins, which
    /// reach a synthetic vendor service and video relay. `GET /gateways/<id>/vendor` counts what
    /// that vendor saw, and `POST /gateways/<id>/vendor/end-sessions` makes it end every session.
    /// The lab ends after 15 idle minutes or when the stop file appears.
    #[test]
    #[ignore = "interactive Easy Connect browser lab on loopback"]
    fn easy_connect_browser_lab() {
        use simulated_accounts as sim;
        use std::collections::HashMap;
        use tiny_http::{Method as Verb, Response as Reply};
        use vms_application::{AccountConnector, EzvizFamilyConnector};
        use vms_simulator::account_service as vendor;
        use vms_simulator::vtm::{VtmConfig, VtmServer};

        const LABEL_CODE: &str = "QWERTZ";
        let trial_accounts = || {
            [
                ("ezviz", "owner@ezviz.example", "apiisgp.ezvizlife.com"),
                ("hik_connect", "owner@hik.example", "apiius.hik-connect.com"),
            ]
            .map(|(provider, username, host)| {
                let mut account = vendor::sample_account(username, "Trial+pw 7", host);
                account.image_check = true;
                account.verification = vendor::Verification::Email;
                (provider, account)
            })
        };
        struct Vendor {
            service: vendor::AccountService,
            relay: VtmServer,
        }
        struct Lab {
            vendor: Option<Vendor>,
            url: String,
            stop: Arc<AtomicBool>,
            worker: thread::JoinHandle<()>,
            recorder: Option<IsapiServer>,
            recorder_port: u16,
        }
        let recorder = |port| {
            IsapiServer::start(IsapiConfig {
                port,
                cameras: 2,
                username: "lab".into(),
                password: "lab-device".into(),
            })
        };
        let vendors = || [sim::hik_connect(), sim::dmss(), sim::ezviz(), sim::imou()];
        vms_media::init().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let open = |id: usize, trial: bool| {
            let data = dir.path().join(format!("gateway-{id}"));
            std::fs::create_dir(&data).unwrap();
            let app = AppService::new(
                Database::open(data.join("lab.sqlite3")).unwrap(),
                Arc::new(MemorySecretStore::default()),
            );
            let synthetic = trial.then(|| {
                let relay = VtmServer::start(VtmConfig {
                    code: Some(LABEL_CODE.into()),
                    ..VtmConfig::default()
                })
                .unwrap();
                let accounts = trial_accounts().map(|(_, account)| account).into();
                let service = vendor::AccountService::start(accounts, relay.port).unwrap();
                Vendor { service, relay }
            });
            let app = match &synthetic {
                Some(vendor) => [AccountProvider::Ezviz, AccountProvider::HikConnect]
                    .into_iter()
                    .fold(app, |app, provider| {
                        app.with_account_connector(Arc::new(EzvizFamilyConnector::on_loopback(
                            provider,
                            vendor.service.port,
                        )))
                    }),
                None => vendors().into_iter().fold(app, |app, vendor| {
                    app.with_account_connector(Arc::new(vendor))
                }),
            };
            let server = Server::http("127.0.0.1:0").unwrap();
            let url = format!("http://{}", server.server_addr());
            let gateway =
                unified_vms_gateway::Gateway::new(app, false, &data, &MemorySecretStore::default());
            let stop = Arc::new(AtomicBool::new(false));
            let flag = stop.clone();
            let worker = thread::spawn(move || gateway.serve_until(server, None, &flag).unwrap());
            let recorder = recorder(0).unwrap();
            Lab {
                vendor: synthetic,
                url,
                stop,
                worker,
                recorder_port: recorder.port,
                recorder: Some(recorder),
            }
        };
        let close = |lab: Lab| {
            thread::spawn(move || {
                lab.stop.store(true, Ordering::Release);
                lab.worker.join().unwrap();
            })
        };
        let rtsp = vms_simulator::SimServer::start(&vms_simulator::SimConfig {
            address: "127.0.0.1".into(),
            port: 0,
            cameras: 2,
            width: 480,
            height: 320,
            ..Default::default()
        })
        .unwrap();
        let accounts: Vec<Value> = vendors()
            .iter()
            .flat_map(|vendor| {
                let regions: Vec<String> = match vendor.regions() {
                    RegionRule::Choose(list) => list.iter().map(|r| r.as_str().into()).collect(),
                    RegionRule::Detected => Vec::new(),
                };
                let fixtures = vendor.state.lock();
                fixtures
                    .accounts
                    .iter()
                    .map(|a| {
                        json!({
                            "provider": vendor.provider().as_str(),
                            "username": a.username,
                            "password": a.password,
                            "region": a.region,
                            "regions": regions,
                            "cameras": a.devices.iter().map(|d| d.channels.len()).sum::<usize>(),
                            "serials": a.devices.iter().filter_map(|d| d.serial.as_deref()).collect::<Vec<_>>(),
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
        let first = open(0, false);
        let control = Server::http("127.0.0.1:0").unwrap();
        let done = dir.path().join("stop");
        println!(
            "{}",
            json!({
                "lab": "easy-connect",
                "simulation_only": true,
                "gateway": first.url,
                "control": format!("http://{}", control.server_addr()),
                "recorder": {
                    "host": "127.0.0.1",
                    "http_port": first.recorder_port,
                    "rtsp_port": rtsp.port,
                    "channels": 2,
                    "username": "lab",
                    "password": "lab-device",
                },
                "accounts": accounts,
                "code": sim::CODE,
                "trial": {
                    "accounts": trial_accounts().map(|(provider, account)| json!({
                        "provider": provider,
                        "username": account.username,
                        "password": account.password,
                    })),
                    "serials": trial_accounts()[0].1.devices.iter().map(|d| &d.serial).collect::<Vec<_>>(),
                    "image_text": vendor::IMAGE_TEXT,
                    "code": vendor::CODE,
                    "label_code": LABEL_CODE,
                },
                "stop_file": done,
            })
        );
        let mut labs = HashMap::from([("0".to_string(), first)]);
        let mut opened = 0;
        let mut closing = Vec::new();
        let mut last = Instant::now();
        while last.elapsed() < Duration::from_secs(900) && !done.exists() {
            let Some(request) = control.recv_timeout(Duration::from_millis(200)).unwrap() else {
                continue;
            };
            last = Instant::now();
            let verb = request.method().clone();
            let path = request.url().trim_matches('/').to_string();
            let route: Vec<&str> = path.split('/').collect();
            let (status, body) = match (&verb, route.as_slice()) {
                (Verb::Post, ["stop"]) => {
                    request.respond(Reply::empty(204)).unwrap();
                    break;
                }
                (Verb::Post, ["gateways"] | ["gateways", "trial"]) => {
                    opened += 1;
                    let lab = open(opened, route.len() == 2);
                    let body = json!({"id": opened.to_string(), "url": lab.url, "recorder_port": lab.recorder_port});
                    labs.insert(opened.to_string(), lab);
                    (201, body)
                }
                (Verb::Delete, ["gateways", id]) => match labs.remove(*id) {
                    Some(lab) => {
                        closing.push(close(lab));
                        (200, json!({}))
                    }
                    None => (404, json!({})),
                },
                (verb, ["gateways", id, "vendor", action @ ..]) => {
                    let vendor = labs.get(*id).and_then(|lab| lab.vendor.as_ref());
                    match (verb, action, vendor) {
                        (Verb::Get, [], Some(vendor)) => (
                            200,
                            json!({
                                "requests": vendor.service.requests(),
                                "sessions": vendor.service.open_sessions(),
                                "streams": vendor.relay.requests().len(),
                                "saw_label_code": vendor.service.saw(LABEL_CODE)
                                    || vendor.relay.requests().iter().any(|url| url.contains(LABEL_CODE)),
                            }),
                        ),
                        (Verb::Post, ["end-sessions"], Some(vendor)) => {
                            vendor.service.set_faults(vendor::Faults {
                                refuse_refresh: true,
                                ..Default::default()
                            });
                            vendor.service.expire_sessions();
                            vendor.relay.disconnect();
                            (200, json!({}))
                        }
                        _ => (404, json!({})),
                    }
                }
                (verb, ["gateways", id, "recorder", action @ ..]) => match labs.get_mut(*id) {
                    None => (404, json!({})),
                    Some(lab) => match (verb, action) {
                        (Verb::Get, []) => (
                            200,
                            json!({
                                "running": lab.recorder.is_some(),
                                "credentialed": lab.recorder.as_ref().map_or(0, |r| r.credentialed_requests()),
                            }),
                        ),
                        (Verb::Post, ["stop"]) => {
                            lab.recorder = None;
                            (200, json!({"running": false}))
                        }
                        (Verb::Post, ["start"]) => {
                            let deadline = Instant::now() + Duration::from_secs(10);
                            while lab.recorder.is_none() && Instant::now() < deadline {
                                match recorder(lab.recorder_port) {
                                    Ok(server) => lab.recorder = Some(server),
                                    Err(_) => thread::sleep(Duration::from_millis(100)),
                                }
                            }
                            let running = lab.recorder.is_some();
                            (if running { 200 } else { 503 }, json!({"running": running}))
                        }
                        _ => (404, json!({})),
                    },
                },
                _ => (404, json!({})),
            };
            let reply = Reply::from_string(body.to_string())
                .with_status_code(status)
                .with_header(
                    "Content-Type: application/json"
                        .parse::<tiny_http::Header>()
                        .unwrap(),
                );
            request.respond(reply).unwrap();
        }
        closing.extend(labs.into_values().map(close));
        for worker in closing {
            worker.join().unwrap();
        }
    }

    #[test]
    fn easy_connect_account_challenges_stay_with_the_originating_client() {
        use simulated_accounts as sim;
        use vms_application::account_panel::AccountAction::*;
        use vms_application::{AccountConnector, AccountImportOutcome};

        const ADMIN: &str = "Lab-password-1";
        let dir = tempfile::tempdir().unwrap();
        let vendor = Arc::new(sim::hik_connect());
        let imou = sim::imou();
        let evidence = imou.evidence();
        let dmss = Arc::new(sim::dmss());
        let ezviz = Arc::new(sim::ezviz());
        let imou = Arc::new(imou.with_evidence(evidence));
        let app = AppService::new(
            Database::open(dir.path().join("accounts.sqlite3")).unwrap(),
            Arc::new(MemorySecretStore::default()),
        )
        .with_account_connector(vendor.clone())
        .with_account_connector(dmss.clone())
        .with_account_connector(ezviz.clone())
        .with_account_connector(imou.clone());
        app.bootstrap_admin("admin", "Admin", ADMIN).unwrap();
        app.login("admin", ADMIN).unwrap();
        let gateway = unified_vms_gateway::Gateway::new(
            app.isolated_session(),
            false,
            dir.path(),
            &MemorySecretStore::default(),
        );
        let local = Backend::Local(Arc::new(app));
        let server = Server::http("127.0.0.1:0").unwrap();
        let client = Arc::new(Gateway::new(&format!("http://{}", server.server_addr())).unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let worker = thread::spawn(move || {
            while !stopping.load(Ordering::Acquire) {
                if let Some(request) = server.recv_timeout(Duration::from_millis(50)).unwrap() {
                    gateway.handle(request);
                }
            }
        });
        client.login("admin", ADMIN).unwrap();
        let remote = Backend::Remote(client.clone());
        let site = remote
            .create_site(Site::new("Account lab", "UTC").unwrap())
            .unwrap();
        assert!(
            client
                .catalog()
                .unwrap()
                .sites
                .iter()
                .any(|s| s.id == site.id)
        );
        let capabilities = remote.account_panel(List).unwrap().capabilities;
        assert_eq!(capabilities.len(), 4);
        assert!(capabilities.iter().all(|c| c.availability.offers_sign_in()));
        let begin = || Begin {
            provider: AccountProvider::HikConnect,
            site: site.id.clone(),
            region: Some(AccountRegion::new("ID").unwrap()),
            username: "andi.wijaya@example.com".into(),
            password: "hik-Owner-pw1".into(),
        };
        let challenge = local.account_panel(begin()).unwrap().challenge.unwrap();
        assert_eq!(vendor.open_sign_ins(), 1);
        let verify = |link| Verify {
            link,
            code: sim::CODE.into(),
        };
        assert!(
            remote
                .account_panel(verify(challenge.link.clone()))
                .is_err()
        );
        local
            .account_panel(Cancel {
                link: challenge.link,
            })
            .unwrap();
        assert_eq!(vendor.cancels(), 1);
        assert_eq!(vendor.open_sign_ins(), 0);
        let challenge = remote.account_panel(begin()).unwrap().challenge.unwrap();
        let panel = remote
            .account_panel(verify(challenge.link.clone()))
            .unwrap();
        assert!(remote.account_panel(verify(challenge.link)).is_err());
        assert_eq!(vendor.sign_ins(), 2);
        assert_eq!(vendor.open_sign_ins(), 0);
        assert_eq!(vendor.open_sessions(), 1);
        assert_eq!(panel.cameras.len(), 5);
        let groups: std::collections::HashSet<_> =
            panel.cameras.iter().map(|c| &c.recorder_id).collect();
        assert_eq!(groups.len(), 2);
        assert!(groups.iter().all(|id| id.len() == 64));
        assert!(
            panel
                .cameras
                .iter()
                .any(|c| c.ownership == Ownership::Shared && c.direct.is_none())
        );
        let wire = serde_json::to_string(&panel).unwrap();
        for secret in [
            "Q12345678",
            "andi.wijaya@",
            "hik-Owner-pw1",
            "sim-hik_connect-session",
            sim::CODE,
        ] {
            assert!(!wire.contains(secret));
        }
        let account = panel.selected.unwrap();
        let cameras: Vec<_> = panel
            .cameras
            .iter()
            .filter(|c| c.importable)
            .map(|c| c.id.clone())
            .collect();
        assert_eq!(cameras.len(), 3);
        let import = |consent| Import {
            account: account.clone(),
            site: site.id.clone(),
            cameras: cameras.clone(),
            save_without_video_check: consent,
        };
        assert!(remote.account_panel(import(false)).is_err());
        vendor.expire_sessions();
        let saved = remote.account_panel(import(true)).unwrap();
        assert_eq!(saved.results.len(), cameras.len());
        assert!(
            saved
                .results
                .iter()
                .all(|r| matches!(r.outcome, AccountImportOutcome::Saved { .. }))
        );
        let again = local.account_panel(import(true)).unwrap();
        assert!(
            again
                .results
                .iter()
                .all(|r| matches!(r.outcome, AccountImportOutcome::AlreadyAdded { .. }))
        );
        assert_eq!(client.catalog().unwrap().devices.len(), 1);
        let unlinked = remote
            .account_panel(Unlink {
                account: account.clone(),
            })
            .unwrap();
        assert!(unlinked.accounts.is_empty());
        assert_eq!(vendor.open_sessions(), 0);
        let before = vendor.calls();
        assert!(local.account_panel(Sync { account }).is_err());
        assert_eq!(vendor.calls(), before);
        for (provider, code, count) in [(dmss, false, 2), (ezviz, true, 2), (imou, false, 1)] {
            let begin = {
                let fixtures = provider.state.lock();
                let fixture = &fixtures.accounts[0];
                Begin {
                    provider: provider.provider(),
                    site: site.id.clone(),
                    region: (provider.provider() == AccountProvider::Dmss)
                        .then(|| AccountRegion::new(fixture.region).unwrap()),
                    username: fixture.username.into(),
                    password: fixture.password.into(),
                }
            };
            let mut panel = remote.account_panel(begin).unwrap();
            assert_eq!(panel.challenge.is_some(), code);
            if let Some(challenge) = panel.challenge {
                panel = remote.account_panel(verify(challenge.link)).unwrap();
            }
            assert_eq!(panel.cameras.len(), count);
            let account = panel.selected.unwrap();
            let opened = local
                .account_panel(Open {
                    account: account.clone(),
                })
                .unwrap();
            assert_eq!(opened.cameras.len(), count);
            assert!(
                opened
                    .cameras
                    .iter()
                    .zip(&panel.cameras)
                    .all(|(a, b)| a.id == b.id)
            );
            assert_eq!(provider.sign_ins(), 1);
            remote.account_panel(Unlink { account }).unwrap();
            assert_eq!(provider.open_sessions(), 0);
        }
        client.logout_before_close();
        stop.store(true, Ordering::Release);
        worker.join().unwrap();
    }

    #[test]
    fn gateway_address_requires_tls_except_on_loopback() {
        for origin in [
            "http://127.0.0.1:8080",
            "http://[::1]:8080",
            "https://vms.example/",
        ] {
            assert!(Gateway::new(origin).is_ok(), "{origin}");
        }
        for origin in [
            "http://vms.example",
            "https://u:p@vms.example",
            "https://vms.example/api",
            "https://vms.example/?query",
        ] {
            assert!(Gateway::new(origin).is_err(), "{origin}");
        }
    }

    #[test]
    fn remote_desktop_uses_gateway_catalog_permissions_and_video() {
        const ADMIN: &str = "Admin-password1!";
        const VIEWER: &str = "Viewer-password2!";
        const CAMERA: &str = "Camera-password3!";
        vms_media::init().unwrap();
        let rtsp = vms_simulator::SimServer::start(&vms_simulator::SimConfig {
            port: 0,
            cameras: 1,
            width: 320,
            height: 240,
            credentials: Some(("camera".into(), CAMERA.into())),
            replay_secs: Some(3),
            ..Default::default()
        })
        .unwrap();
        let isapi = IsapiServer::start(IsapiConfig {
            port: 0,
            cameras: 1,
            username: "camera".into(),
            password: CAMERA.into(),
        })
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path().join("gateway.sqlite3")).unwrap();
        let app = AppService::new(db, Arc::new(MemorySecretStore::default()));
        app.bootstrap_admin("admin", "Admin", ADMIN).unwrap();
        app.login("admin", ADMIN).unwrap();
        let site = Site::new("Gateway lab", "UTC").unwrap();
        app.save_site(&site).unwrap();
        let mut device = Device::new(
            site.id.clone(),
            "Gateway recorder",
            Vendor::Hikvision,
            "127.0.0.1",
        );
        device.http_port = isapi.port;
        device.rtsp_port = rtsp.port;
        let credential = DeviceCredential::new("camera", CAMERA);
        let probe = app.test_device(&device, Some(&credential), None).unwrap();
        let cancelled = AtomicBool::new(true);
        assert!(matches!(
            app.preview_device(&device, Some(&credential), &probe, 1, &cancelled),
            Err(VmsError::Cancelled)
        ));
        let active = AtomicBool::new(false);
        let local = app
            .preview_device(&device, Some(&credential), &probe, 1, &active)
            .unwrap();
        assert_eq!(local.data.len(), (local.width * local.height * 4) as usize);
        assert!(app.devices(None).unwrap().is_empty());
        let channel = app
            .add_device(None, &mut device, Some(&credential), &probe)
            .unwrap()
            .remove(0);
        let hidden_site = Site::new("Restricted", "UTC").unwrap();
        app.save_site(&hidden_site).unwrap();
        let viewer = User::new("viewer", "Viewer", Role::Operator).unwrap();
        app.create_user(
            &viewer,
            VIEWER,
            &[Grant {
                user_id: viewer.id.clone(),
                scope: Scope::Channel(channel.id.clone()),
                action: Action::ViewLive,
            }],
        )
        .unwrap();

        let server = Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.server_addr());
        let gateway = Arc::new(unified_vms_gateway::Gateway::new(
            app.isolated_session(),
            false,
            dir.path(),
            &vms_security::MemorySecretStore::default(),
        ));
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let (held, pending) = std::sync::mpsc::channel();
        let pause_test = Arc::new(AtomicBool::new(false));
        let pause = pause_test.clone();
        let server_worker = thread::spawn(move || {
            while !worker_stop.load(Ordering::Relaxed) {
                if let Some(request) = server.recv_timeout(Duration::from_millis(40)).unwrap() {
                    let gateway = gateway.clone();
                    if request.url() == "/api/connections/test"
                        && pause.swap(false, Ordering::AcqRel)
                    {
                        held.send((gateway, request)).unwrap();
                        continue;
                    }
                    thread::spawn(move || gateway.handle(request));
                }
            }
        });

        let client = Arc::new(Gateway::new(&url).unwrap());
        assert_eq!(
            client.login("viewer", ADMIN).unwrap_err(),
            VmsError::Unauthenticated
        );
        client.login("viewer", VIEWER).unwrap();
        let catalog = client.catalog().unwrap();
        assert_eq!(catalog.sites.as_slice(), std::slice::from_ref(&site));
        assert_eq!(catalog.devices[0].device.id, device.id);
        assert!(catalog.devices[0].device.credential_ref.is_none());
        assert_eq!(catalog.devices[0].channels[0].actions, [Action::ViewLive]);
        let desktop = Backend::Remote(client.clone());
        assert!(!desktop.can_connect_devices());
        assert!(matches!(
            desktop.export_diagnostics(),
            Err(VmsError::PermissionDenied {
                action: Action::ManageDevice,
                ..
            })
        ));
        let range = TimeRange::new(
            Utc::now() - chrono::Duration::seconds(20),
            Utc::now() - chrono::Duration::seconds(17),
        )
        .unwrap();
        assert!(matches!(
            client.search(&channel.id, range),
            Err(VmsError::PermissionDenied { .. })
        ));
        assert!(matches!(
            client.ptz(&channel.id, PtzMove::UP),
            Err(VmsError::PermissionDenied { .. })
        ));
        assert!(matches!(
            client.request_snapshot(&channel.id, "test.jpg"),
            Err(VmsError::PermissionDenied { .. })
        ));
        let denied = client.request(
            &range_path(&channel.id, "playback.mjpeg", range),
            Some(&client.auth().unwrap()),
            None,
            Some(Action::ViewRecording),
        );
        assert!(matches!(denied, Err(VmsError::PermissionDenied { .. })));
        assert_stream_failure(
            client
                .source(&range_path(&channel.id, "playback.mjpeg", range))
                .unwrap(),
            FailureKind::AccessDenied,
        );
        assert_stream_failure(
            client.source("/api/missing").unwrap(),
            FailureKind::NotFound,
        );
        let live = desktop
            .stream(&channel.id, Want::Live(StreamQuality::Sub))
            .unwrap();
        assert!(live.user.is_none());
        assert_frame(live.source);
        assert!(client.alarms(None).unwrap().events.is_empty());
        desktop.logout();
        assert!(desktop.current_user().is_none());

        desktop.login("admin", ADMIN).unwrap();
        assert!(desktop.can_connect_devices());
        assert!(!desktop.can(Action::ManageDevice));
        assert!(desktop.can(Action::ViewAudit));
        let bundle: Value = serde_json::from_slice(&desktop.export_diagnostics().unwrap()).unwrap();
        assert_eq!(bundle["system"]["service"], "gateway");
        assert_eq!(bundle["devices"][0]["vendor"], "hikvision");
        let mut draft = Device::new(
            site.id.clone(),
            "Temporary",
            Vendor::GenericRtsp,
            "127.0.0.1",
        );
        draft.rtsp_port = rtsp.port;
        draft.http_port = rtsp.port;
        let test_video = |login: &DeviceCredential| {
            desktop.test_device(&draft, Some(login), None, Some("/ch1/main"), Arc::default())
        };
        let rejected = test_video(&DeviceCredential::new("camera", "incorrect")).unwrap_err();
        assert!(
            matches!(
                rejected.device_problem(),
                DeviceProblem::CredentialsRejected { .. }
            ),
            "{rejected:?}"
        );
        assert!(desktop.current_user().is_some());
        let check = test_video(&credential).unwrap();
        let frame = desktop
            .preview_device(&draft, Some(&credential), &check, 1, &active)
            .unwrap();
        assert_eq!(frame.data.len(), (frame.width * frame.height * 4) as usize);
        assert_eq!(app.devices(None).unwrap().len(), 1);
        desktop.discard_test(&draft);
        assert!(
            desktop
                .preview_device(&draft, Some(&credential), &check, 1, &active)
                .is_err()
        );
        pause_test.store(true, Ordering::Release);
        let check = thread::scope(|scope| {
            let late = scope.spawn(|| test_video(&credential));
            let (gateway, request) = pending.recv_timeout(Duration::from_secs(5)).unwrap();
            desktop.discard_test(&draft);
            let latest = test_video(&credential).unwrap();
            gateway.handle(request);
            assert!(matches!(late.join().unwrap(), Err(VmsError::Cancelled)));
            latest
        });
        draft.name = "Entry".into();
        assert!(
            desktop
                .add_device(None, &mut draft, Some(&credential), &check, false)
                .is_err()
        );
        let added = desktop
            .add_device(None, &mut draft, Some(&credential), &check, true)
            .unwrap();
        assert_eq!(added.len(), 1);
        assert_eq!(draft.name, "Entry");
        assert!(draft.credential_ref.is_none());
        assert_eq!(app.devices(None).unwrap().len(), 2);
        client.request_snapshot(&channel.id, "test.jpg").unwrap();
        assert!(app.audit_events(100).unwrap().iter().any(|event| {
            event.action == "live.snapshot.request" && event.detail == "test.jpg"
        }));
        let playback = desktop.stream(&channel.id, Want::Play(range)).unwrap();
        assert_frame(playback.source);
        let expired = desktop
            .stream(&channel.id, Want::Live(StreamQuality::Sub))
            .unwrap()
            .source;
        let auth = client.auth().unwrap();
        client.logout_before_close();
        assert!(matches!(
            client.request("/api/catalog", Some(&auth), None, None),
            Err(VmsError::Unauthenticated)
        ));
        assert_stream_failure(expired, FailureKind::Authentication);
        stop.store(true, Ordering::Relaxed);
        server_worker.join().unwrap();
    }

    #[test]
    fn site_link_viewer_watches_the_shop_without_signing_in() {
        const ADMIN: &str = "Admin-password1!";
        const CAMERA: &str = "Camera-password3!";
        vms_media::init().unwrap();
        let rtsp = vms_simulator::SimServer::start(&vms_simulator::SimConfig {
            port: 0,
            cameras: 1,
            width: 320,
            height: 240,
            credentials: Some(("camera".into(), CAMERA.into())),
            replay_secs: Some(3),
            ..Default::default()
        })
        .unwrap();
        let isapi = IsapiServer::start(IsapiConfig {
            port: 0,
            cameras: 1,
            username: "camera".into(),
            password: CAMERA.into(),
        })
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let app = AppService::new(
            Database::open(dir.path().join("shop.sqlite3")).unwrap(),
            Arc::new(MemorySecretStore::default()),
        );
        app.bootstrap_admin("admin", "Admin", ADMIN).unwrap();
        app.login("admin", ADMIN).unwrap();
        let site = Site::new("Shop", "UTC").unwrap();
        app.save_site(&site).unwrap();
        let mut device = Device::new(
            site.id.clone(),
            "Shop recorder",
            Vendor::Hikvision,
            "127.0.0.1",
        );
        device.http_port = isapi.port;
        device.rtsp_port = rtsp.port;
        let credential = DeviceCredential::new("camera", CAMERA);
        let probe = app.test_device(&device, Some(&credential), None).unwrap();
        let channel = app
            .add_device(None, &mut device, Some(&credential), &probe)
            .unwrap()
            .remove(0);

        let server = Server::http("127.0.0.1:0").unwrap();
        let direct = format!("http://{}", server.server_addr());
        let site_link = unified_vms_gateway::SiteLinkListener::bind("127.0.0.1:0").unwrap();
        let tunnel = format!("http://{}", site_link.server_addr());
        let gateway = unified_vms_gateway::Gateway::new(
            app.isolated_session(),
            false,
            dir.path(),
            &MemorySecretStore::default(),
        );
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let serving =
            thread::spawn(move || gateway.serve_until(server, Some(site_link), &stopping));

        assert!(matches!(
            Gateway::connect_read_only(&direct),
            Err(VmsError::Unauthenticated)
        ));
        let viewer = Arc::new(Gateway::connect_read_only(&tunnel).unwrap());
        let desktop = Backend::Remote(viewer.clone());
        let catalog = desktop.catalog().unwrap();
        assert_eq!(catalog.sites, std::slice::from_ref(&site));
        assert_eq!(catalog.devices[0].id, device.id);
        assert_eq!(catalog.channels[&device.id][0].id, channel.id);
        let user = desktop.current_user().unwrap();
        assert_eq!(user.username, vms_application::READ_ONLY_OWNER);
        assert_eq!(user.role, Role::Operator);
        for action in [Action::ViewLive, Action::ViewRecording, Action::Snapshot] {
            assert!(desktop.can_on_channel(&channel.id, action), "{action:?}");
        }
        assert!(!desktop.can_on_channel(&channel.id, Action::Ptz));
        assert!(!desktop.can_connect_devices());
        assert!(!desktop.can(Action::ViewAudit));

        let live = desktop
            .stream(&channel.id, Want::Live(StreamQuality::Sub))
            .unwrap();
        assert_frame(live.source);
        let range = TimeRange::new(
            Utc::now() - chrono::Duration::seconds(20),
            Utc::now() - chrono::Duration::seconds(17),
        )
        .unwrap();
        let (found, _) = desktop.search_recordings_with_attempts(&channel.id, range);
        assert!(!found.unwrap().is_empty());
        let playback = desktop.stream(&channel.id, Want::Play(range)).unwrap();
        assert_frame(playback.source);

        assert!(matches!(
            desktop.create_site(Site::new("Other", "UTC").unwrap()),
            Err(VmsError::PermissionDenied {
                action: Action::ManageDevice,
                ..
            })
        ));
        assert!(matches!(
            desktop.ptz_nudge(&channel.id, PtzMove::UP, Duration::from_millis(200)),
            Err(VmsError::PermissionDenied {
                action: Action::Ptz,
                ..
            })
        ));
        assert!(matches!(
            desktop.export_diagnostics(),
            Err(VmsError::PermissionDenied { .. })
        ));
        viewer.refresh().unwrap();
        assert_eq!(viewer.catalog().unwrap().sites, [site]);

        desktop.logout();
        assert!(desktop.current_user().is_none());
        stop.store(true, Ordering::Release);
        serving.join().unwrap().unwrap();
    }

    #[test]
    fn easy_connect_test_answer_lost_in_transit_is_released_once_by_its_attempt() {
        let server = Server::http("127.0.0.1:0").unwrap();
        let mut client = Gateway::new(&format!("http://{}", server.server_addr())).unwrap();
        client.http = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(1)))
            .build()
            .into();
        *client.session.write().unwrap() = Some((
            Auth::Cookie(SecretString::new("fixture".to_string())),
            Catalog {
                easy_connect: true,
                p2p_available: false,
                user: User::new("lab", "Lab", Role::SystemOwner).unwrap(),
                sites: vec![],
                devices: vec![],
                actions: vec![Action::ManageDevice],
            },
        ));
        let camera = Device::new(SiteId::new(), "Door", Vendor::Hikvision, "127.0.0.1");
        let receive = || {
            server
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap()
        };
        let read = |req: &mut tiny_http::Request| {
            serde_json::from_reader::<_, Value>(req.as_reader()).unwrap()
        };
        let mut attempts = std::collections::HashSet::new();
        for timeout in [true, false] {
            thread::scope(|scope| {
                let check =
                    scope.spawn(|| client.test_device(&camera, None, &AtomicBool::new(false)));
                let mut request = receive();
                assert_eq!(request.url(), "/api/connections/test");
                let body = read(&mut request);
                let id = body["attempt_id"].as_str().unwrap();
                assert!(attempts.insert(id.to_string()));
                if timeout {
                    assert!(matches!(check.join().unwrap(), Err(VmsError::Network(_))));
                    drop(request);
                } else {
                    request
                        .respond(tiny_http::Response::from_string("{"))
                        .unwrap();
                    assert!(matches!(check.join().unwrap(), Err(VmsError::Protocol(_))));
                }
                let mut cancel = receive();
                assert_eq!(cancel.url(), "/api/connections/cancel");
                assert_eq!(read(&mut cancel), json!({"attempt_id":id}));
                cancel.respond(tiny_http::Response::empty(204)).unwrap();
                client.discard_test(&camera.id);
            });
        }
        assert!(server.try_recv().unwrap().is_none());
    }

    fn assert_frame(source: MediaSource) {
        let session = LiveSession::start(source, LiveConfig::default());
        let deadline = Instant::now() + Duration::from_secs(16);
        while session.latest_frame().is_none() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(40));
        }
        assert!(session.latest_frame().is_some(), "{:?}", session.stats());
    }

    fn assert_stream_failure(source: MediaSource, expected: FailureKind) {
        let session = LiveSession::start(source, LiveConfig::default());
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let state = session.state();
            if let SessionState::Offline { failure, .. } = state {
                assert_eq!(failure, expected);
                assert_eq!(session.stats().reconnect_attempts, 0);
                return;
            }
            assert!(
                Instant::now() < deadline,
                "{state:?}: {:?}",
                session.stats()
            );
            thread::sleep(Duration::from_millis(20));
        }
    }
}
