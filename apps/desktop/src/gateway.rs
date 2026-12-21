use std::net::IpAddr;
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
    origin: String,
    http: ureq::Agent,
    session: RwLock<Option<(SecretString, Catalog)>>,
    pub alarm_watch: Mutex<()>,
}

#[derive(Deserialize)]
pub struct SetupTicket {
    pub ticket: String,
    pub summary: SetupSummary,
    pub preview: SetupPreview,
}

#[derive(Deserialize)]
struct Probe {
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
            origin: format!("{scheme}://{authority}"),
            http: config.build().into(),
            session: RwLock::new(None),
            alarm_watch: Mutex::new(()),
        })
    }

    pub fn origin(&self) -> &str {
        &self.origin
    }

    fn cookie(&self) -> VmsResult<SecretString> {
        self.session
            .read()
            .ok()
            .and_then(|state| state.as_ref().map(|(cookie, _)| cookie.clone()))
            .ok_or(VmsError::Unauthenticated)
    }

    pub fn catalog(&self) -> VmsResult<Catalog> {
        self.session
            .read()
            .ok()
            .and_then(|state| state.as_ref().map(|(_, catalog)| catalog.clone()))
            .ok_or(VmsError::Unauthenticated)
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
            Some(&self.cookie()?),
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
    ) -> VmsResult<ProbeResult> {
        let probe: Probe = self.parity(
            &Method::POST,
            "/api/devices/test",
            Some(device_input(device, credential, None, None)),
            Action::ManageDevice,
        )?;
        Ok(probe.into())
    }

    pub fn test_rtsp_device(
        &self,
        device: &Device,
        path: &str,
        credential: Option<&DeviceCredential>,
    ) -> VmsResult<ProbeResult> {
        let probe: Probe = self.parity(
            &Method::POST,
            "/api/devices/test",
            Some(device_input(device, credential, None, Some(path))),
            Action::ManageDevice,
        )?;
        let mut probe = ProbeResult::from(probe);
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
    ) -> VmsResult<Vec<Channel>> {
        #[derive(Deserialize)]
        struct Added {
            record: Device,
            channels: Vec<Channel>,
        }
        let result: Added = self.parity(
            &Method::POST,
            "/api/devices",
            Some(device_input(
                device,
                credential,
                site,
                probe
                    .channels
                    .first()
                    .and_then(|ch| ch.live_path.as_deref()),
            )),
            Action::ManageDevice,
        )?;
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
        self.request_method(method, path, Some(&self.cookie()?), data, Some(action))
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
        let cookie = SecretString::new(format!("uvms_session={cookie}"));
        let catalog: Catalog = match decode(self.request("/api/catalog", Some(&cookie), None, None))
        {
            Ok(catalog) => catalog,
            Err(error) => {
                let _ = self.request("/api/auth/logout", Some(&cookie), Some(Value::Null), None);
                return Err(error);
            }
        };
        let user = catalog.user.clone();
        *self
            .session
            .write()
            .map_err(|_| VmsError::Unauthenticated)? = Some((cookie, catalog));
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
        let (cookie, _) = self.session.write().ok()?.take()?;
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
        let cookie = self.cookie()?;
        let new = decode(self.request("/api/catalog", Some(&cookie), None, None))?;
        let mut state = self
            .session
            .write()
            .map_err(|_| VmsError::Unauthenticated)?;
        let Some((_, catalog)) = state.as_mut().filter(|(current, _)| current == &cookie) else {
            return Ok(false);
        };
        let changed = *catalog != new;
        *catalog = new;
        Ok(changed)
    }

    fn request(
        &self,
        path: &str,
        cookie: Option<&SecretString>,
        data: Option<Value>,
        action: Option<Action>,
    ) -> VmsResult<Response<ureq::Body>> {
        let method = if data.is_some() {
            Method::POST
        } else {
            Method::GET
        };
        self.request_method(&method, path, cookie, data, action)
    }

    fn request_method(
        &self,
        method: &Method,
        path: &str,
        cookie: Option<&SecretString>,
        data: Option<Value>,
        action: Option<Action>,
    ) -> VmsResult<Response<ureq::Body>> {
        let url = format!("{}{path}", self.origin);
        let auth = cookie.map(SecretString::expose).unwrap_or_default();
        let response = match data {
            Some(data) if *method == Method::PUT => self
                .http
                .put(url)
                .header("Cookie", auth)
                .header("Content-Type", "application/json")
                .send(data.to_string()),
            Some(data) => self
                .http
                .post(url)
                .header("Cookie", auth)
                .header("Content-Type", "application/json")
                .send(data.to_string()),
            None if *method == Method::POST => {
                self.http.post(url).header("Cookie", auth).send_empty()
            }
            None if *method == Method::DELETE => {
                self.http.delete(url).header("Cookie", auth).call()
            }
            None => self.http.get(url).header("Cookie", auth).call(),
        };
        let mut response =
            response.map_err(|_| VmsError::Network("Could not reach the gateway.".into()))?;
        let status = response.status().as_u16();
        if (200..300).contains(&status) {
            return Ok(response);
        }
        if status == 401 {
            if let Ok(mut state) = self.session.write()
                && state
                    .as_ref()
                    .is_some_and(|(active, _)| Some(active) == cookie)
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
            Ok(body) => vms_security::redact_text(&body.error),
            Err(_) => format!("Gateway returned HTTP {status}."),
        };
        Err(VmsError::Network(detail))
    }

    pub fn source(&self, path: &str) -> VmsResult<MediaSource> {
        let uri = format!("{}{path}", self.origin);
        let request_uri = uri.clone();
        let cookie = self.cookie()?;
        let http = self.http.clone();
        Ok(MediaSource::GatewayMjpeg {
            uri,
            open: std::sync::Arc::new(move || {
                let timeout = Some(Duration::from_secs(10));
                let response = http
                    .get(&request_uri)
                    .header("Cookie", cookie.expose())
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
            Some(&self.cookie()?),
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
            Some(&self.cookie()?),
            Some(json!({ "direction": direction, "action": "nudge" })),
            Some(Action::Ptz),
        )
        .map(drop)
    }

    pub fn request_snapshot(&self, id: &ChannelId, file: &str) -> VmsResult<()> {
        self.request(
            &format!("/api/channels/{id}/snapshot"),
            Some(&self.cookie()?),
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
            Some(&self.cookie()?),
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
            Some(&self.cookie()?),
            Some(json!({ "filter": filter, "cursor": cursor, "limit": limit })),
            Some(Action::ViewLive),
        ))
    }

    pub fn acknowledge_alarm(&self, id: &AlarmId) -> VmsResult<StoredAlarm> {
        decode(self.request(
            "/api/alarms/acknowledge",
            Some(&self.cookie()?),
            Some(json!({ "id": id })),
            Some(Action::ViewLive),
        ))
    }

    pub fn notification_rules(&self, target: &NotificationTarget) -> VmsResult<NotificationRules> {
        decode(self.request(
            "/api/alarms/notification-rules",
            Some(&self.cookie()?),
            Some(json!({ "target": target })),
            Some(Action::ManageDevice),
        ))
    }

    pub fn device_health_settings(&self) -> VmsResult<DeviceHealthSettings> {
        decode(self.request(
            "/api/alarms/device-health",
            Some(&self.cookie()?),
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
            Some(&self.cookie()?),
            Some(json!({ "target": target, "rules": rules })),
            Some(Action::ManageDevice),
        )
        .map(drop)
    }

    pub fn save_device_health_settings(&self, settings: DeviceHealthSettings) -> VmsResult<()> {
        self.request_method(
            &Method::PUT,
            "/api/alarms/device-health",
            Some(&self.cookie()?),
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

fn invalid_address() -> VmsError {
    VmsError::Validation("Use an HTTPS gateway origin (HTTP is allowed only on localhost).".into())
}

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
        let server_worker = thread::spawn(move || {
            while !worker_stop.load(Ordering::Relaxed) {
                if let Some(request) = server.recv_timeout(Duration::from_millis(40)).unwrap() {
                    let gateway = gateway.clone();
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
            Some(&client.cookie().unwrap()),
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
        let cookie = client.cookie().unwrap();
        client.logout_before_close();
        assert!(matches!(
            client.request("/api/catalog", Some(&cookie), None, None),
            Err(VmsError::Unauthenticated)
        ));
        assert_stream_failure(expired, FailureKind::Authentication);
        stop.store(true, Ordering::Relaxed);
        server_worker.join().unwrap();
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
