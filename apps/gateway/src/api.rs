use std::io::Read;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tiny_http::{Header, Method, Request, Response, ResponseBox, StatusCode};
use vms_application::{AppService, CredentialChange, DeviceCredential};
use vms_domain::*;
use vms_vendors::ProbeResult;

use crate::{Gateway, Origin, auth, web};

pub(crate) mod connections;

pub(crate) struct ApiError {
    status: u16,
    detail: String,
    certificate: Option<Value>,
    device_problem: Option<DeviceProblem>,
}
pub(crate) type Result<T> = std::result::Result<T, ApiError>;

impl ApiError {
    pub(crate) fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status,
            detail: message.into(),
            certificate: None,
            device_problem: None,
        }
    }

    pub(crate) fn invalid(message: &'static str) -> Self {
        Self::new(400, message)
    }

    pub(crate) fn response(self) -> ResponseBox {
        let mut body = json!({ "error": self.detail });
        if let Some(certificate) = self.certificate {
            body["certificate"] = certificate;
        }
        if let Some(problem) = self.device_problem {
            body["device_problem"] = json!(problem);
        }
        json_response(self.status, body)
    }
}

impl From<VmsError> for ApiError {
    fn from(error: VmsError) -> Self {
        let status = match &error {
            VmsError::Unauthenticated => 401,
            VmsError::Cancelled => 409,
            VmsError::VendorAccount(problem) => match problem {
                AccountProblem::LinkExpired => 410,
                AccountProblem::Locked => 429,
                AccountProblem::NotAvailable
                | AccountProblem::SignInRequired
                | AccountProblem::VerifyInApp
                | AccountProblem::DeviceLimit
                | AccountProblem::AccessRevoked => 409,
                AccountProblem::CredentialsRejected
                | AccountProblem::CodeRejected
                | AccountProblem::WrongRegion => 422,
                AccountProblem::Unreachable => 503,
                AccountProblem::UnexpectedResponse => 502,
            },
            VmsError::PermissionDenied { .. } => 403,
            VmsError::NotFound { .. } | VmsError::RecordingGap { .. } => 404,
            VmsError::Device {
                problem: DeviceProblem::StreamNotFound,
                ..
            } => 404,
            VmsError::Validation(_) | VmsError::UnsupportedCapability { .. } => 400,
            VmsError::ResourceLimit(_) => 503,
            VmsError::Timeout(_) => 504,
            VmsError::Storage(_) | VmsError::SecretStore(_) | VmsError::Internal(_) => 500,
            _ => 502,
        };
        let detail = if status == 500 {
            tracing::warn!(name: "gateway.request_failed", error = %vms_security::redact_text(&error.to_string()), "gateway operation failed");
            "Gateway operation failed; check the server log.".into()
        } else {
            vms_security::redact_text(&error.to_string())
        };
        let device_problem = matches!(
            &error,
            VmsError::Device { .. } | VmsError::AuthenticationFailed
        )
        .then(|| error.device_problem());
        let certificate = match error {
            VmsError::CertificateUntrusted { fingerprint } => {
                Some(json!({ "presented": fingerprint }))
            }
            VmsError::CertificateMismatch {
                expected,
                presented,
            } => Some(json!({ "expected": expected, "presented": presented })),
            _ => None,
        };
        Self {
            status,
            detail,
            certificate,
            device_problem,
        }
    }
}

pub(crate) fn with_header<R: Read>(response: Response<R>, name: &str, value: &str) -> Response<R> {
    match Header::from_bytes(name, value) {
        Ok(header) => response.with_header(header),
        Err(_) => response,
    }
}

pub(crate) fn content<R: Read>(response: Response<R>, mime: &str) -> Response<R> {
    let response = with_header(response, "Content-Type", mime);
    let response = with_header(response, "Cache-Control", "no-store");
    with_header(response, "X-Content-Type-Options", "nosniff")
}

pub(crate) fn json_response(status: u16, body: impl Serialize) -> ResponseBox {
    let data = serde_json::to_vec(&body).unwrap_or_else(|_| b"null".to_vec());
    content(
        Response::from_data(data).with_status_code(StatusCode(status)),
        "application/json",
    )
    .boxed()
}

pub(crate) fn json_body<T: DeserializeOwned>(request: &mut Request) -> Result<T> {
    limited_json_body(request, 16 * 1024)
}

pub(crate) fn limited_json_body<T: DeserializeOwned>(
    request: &mut Request,
    max_body: u64,
) -> Result<T> {
    let mime = auth::header(request, "Content-Type").unwrap_or("");
    if !mime
        .split(';')
        .next()
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
    {
        return Err(ApiError::new(415, "Expected application/json."));
    }
    let mut bytes = zeroize::Zeroizing::new(Vec::new());
    request
        .as_reader()
        .take(max_body + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ApiError::invalid("Could not read request body."))?;
    if bytes.len() as u64 > max_body {
        return Err(ApiError::new(413, "Request body is too large."));
    }
    serde_json::from_slice(&bytes).map_err(|_| ApiError::invalid("Invalid JSON request body."))
}

fn same_origin(request: &Request) -> bool {
    if auth::header(request, "Sec-Fetch-Site") == Some("cross-site") {
        return false;
    }
    auth::header(request, "Origin").is_none_or(|origin| {
        let host = auth::header(request, "Host");
        origin
            .strip_prefix("https://")
            .or_else(|| origin.strip_prefix("http://"))
            .is_some_and(|origin_host| Some(origin_host) == host)
    })
}

impl Gateway {
    pub(crate) fn route(&self, request: &mut Request, origin: Origin) -> Result<ResponseBox> {
        let url = request.url().to_owned();
        let (path, query) = url.split_once('?').unwrap_or((&url, ""));
        let method = request.method().clone();
        if method == Method::Get
            && let Some(asset) = web::asset(path, self.browser_telemetry.as_ref())
        {
            return Ok(asset);
        }
        if !path.starts_with("/api/") {
            return Err(ApiError::new(404, "Not found."));
        }
        if (method != Method::Get || path == "/api/push/vapid-public-key") && !same_origin(request)
        {
            return Err(ApiError::new(403, "Cross-origin requests are not allowed."));
        }
        match (&method, path) {
            (Method::Get, "/api/config/telemetry") => {
                return Ok(json_response(200, &self.browser_telemetry));
            }
            (Method::Get, "/api/health") => {
                let session = self.sessions.get(request);
                let user = session.as_ref().and_then(|s| s.app.current_user());
                let mut health = json!({
                    "status": "ok",
                    "version": env!("CARGO_PKG_VERSION"),
                    "needs_bootstrap": self.app.needs_bootstrap()?,
                    "authenticated": user.is_some(),
                    "user": user,
                });
                if let Some(session) = session.filter(|_| user.is_some()) {
                    health["permissions"] = permissions(&session.app);
                }
                return Ok(json_response(200, health));
            }
            // The tunnel is strictly read-only: no bootstrap, no privileged sign-in. The
            // read-only owner at the chokepoint below already serves its reads. The agent
            // dials from loopback, so the loopback check below would let the owner create
            // the first administrator, and a failed sign-in changes the saved sign-in.
            (Method::Post, "/api/bootstrap" | "/api/auth/login") if origin == Origin::SiteLink => {
                return Err(ApiError::new(404, "Not found."));
            }
            (Method::Post, "/api/bootstrap" | "/api/auth/login") => {
                let ip = request
                    .remote_addr()
                    .map(|address| address.ip().to_canonical());
                let bootstrap = path == "/api/bootstrap";
                if bootstrap && (!ip.is_some_and(|ip| ip.is_loopback()) || self.secure_cookies) {
                    return Err(ApiError::new(
                        403,
                        "Bootstrap is only allowed from localhost; use the desktop app or connect from this machine",
                    ));
                }
                let input: Login = json_body(request)?;
                let app = self.app.isolated_session();
                if bootstrap {
                    if !app.needs_bootstrap()? {
                        return Err(ApiError::new(409, "An administrator already exists."));
                    }
                    let display_name = input
                        .display_name
                        .as_deref()
                        .ok_or_else(|| ApiError::invalid("Display name is required."))?;
                    app.bootstrap_admin(&input.username, display_name, &input.password)?;
                }
                let attempt = if bootstrap {
                    None
                } else {
                    let ip = ip
                        .ok_or_else(|| ApiError::new(403, "Cannot identify the client address."))?;
                    let reservation =
                        self.login_limit
                            .reserve(ip, Instant::now())
                            .ok_or_else(|| {
                                ApiError::new(
                                    429,
                                    "Too many failed sign-in attempts. Try again in a minute.",
                                )
                            })?;
                    Some((ip, reservation))
                };
                let result = app.login(&input.username, &input.password);
                if let Some((ip, reservation)) = attempt {
                    match &result {
                        Ok(_) => self.login_limit.succeeded(ip),
                        Err(VmsError::Unauthenticated) => {}
                        Err(_) => self.login_limit.cancel(ip, reservation),
                    }
                }
                let user = result?.user;
                let permissions = permissions(&app);
                self.sessions.revoke(request);
                let token = self.sessions.issue(app, user.id.clone());
                let response = json_response(
                    if bootstrap { 201 } else { 200 },
                    json!({ "user": user, "permissions": permissions }),
                );
                return Ok(with_header(
                    response,
                    "Set-Cookie",
                    &auth::cookie(Some(&token), self.secure_cookies),
                ));
            }
            (Method::Post, "/api/auth/logout") => {
                self.sessions.revoke(request);
                return Ok(with_header(
                    Response::empty(204),
                    "Set-Cookie",
                    &auth::cookie(None, self.secure_cookies),
                )
                .boxed());
            }
            _ => {}
        }
        let session = self
            .sessions
            .get(request)
            .or_else(|| (origin == Origin::SiteLink).then(|| Arc::clone(&self.read_only_owner)))
            .ok_or(VmsError::Unauthenticated)?;
        let app = &session.app;
        if path.starts_with("/api/connections/") {
            return connections::route(&self.streams, &session, request, &method, path);
        }
        if let Some(response) = crate::parity::route(&session, request, &method, path, query) {
            return response;
        }
        match (&method, path) {
            (Method::Get, "/api/catalog") => catalog(app),
            (Method::Post, "/api/diagnostics/export") => {
                let bytes = app.export_diagnostics(vms_diagnostics::Service::Gateway)?;
                Ok(with_header(
                    content(Response::from_data(bytes), "application/json"),
                    "Content-Disposition",
                    &format!("attachment; filename=\"{}\"", vms_diagnostics::FILE_NAME),
                )
                .boxed())
            }
            (Method::Get, "/api/exports") => self.exports.list(app),
            (Method::Get, "/api/alarms") => {
                session
                    .alarms
                    .status(app, self.push.is_some(), self.health.events())
            }
            (Method::Get, "/api/alarms/device-health") => {
                Ok(json_response(200, app.device_health_settings()?))
            }
            (Method::Put, "/api/alarms/device-health") => {
                let settings = json_body(request)?;
                app.save_device_health_settings(settings)?;
                Ok(json_response(200, settings))
            }
            (Method::Post, "/api/alarms/history") => {
                let input: AlarmHistoryInput = json_body(request)?;
                Ok(json_response(
                    200,
                    app.alarm_history(
                        &input.filter,
                        input.cursor.as_ref(),
                        input.limit.unwrap_or(50),
                    )?,
                ))
            }
            (Method::Post, "/api/alarms/acknowledge") => {
                let input: AlarmAckInput = json_body(request)?;
                Ok(json_response(
                    200,
                    app.acknowledge_alarm(&AlarmId::parse(input.id.as_str())?)?,
                ))
            }
            (Method::Post | Method::Put, "/api/alarms/notification-rules") => {
                let input: AlarmRulesInput = json_body(request)?;
                let target = match input.target {
                    NotificationTarget::Site(id) => {
                        NotificationTarget::Site(SiteId::parse(id.as_str())?)
                    }
                    NotificationTarget::Channel(id) => {
                        NotificationTarget::Channel(ChannelId::parse(id.as_str())?)
                    }
                };
                if method == Method::Put {
                    let rules = input
                        .rules
                        .ok_or_else(|| ApiError::invalid("Notification rules are required."))?;
                    app.set_notification_rules(&target, &rules)?;
                    Ok(Response::empty(204).boxed())
                } else {
                    Ok(json_response(200, app.notification_rules(&target)?))
                }
            }
            (Method::Get, "/api/push/vapid-public-key") => {
                let push = self.push.as_ref().ok_or_else(|| {
                    ApiError::new(503, "Web Push is unavailable on this gateway.")
                })?;
                session.alarms.authorize_push(app)?;
                Ok(json_response(200, json!({ "public_key": push.public_key })))
            }
            (
                Method::Post,
                "/api/push/subscribe" | "/api/push/unsubscribe" | "/api/push/status",
            ) if self.push.is_none() => Err(ApiError::new(
                503,
                "Web Push is unavailable on this gateway.",
            )),
            (Method::Post, "/api/push/subscribe") => {
                session.alarms.subscribe(app, json_body(request)?)?;
                Ok(Response::empty(204).boxed())
            }
            (Method::Post, "/api/push/unsubscribe" | "/api/push/status") => {
                #[derive(Deserialize)]
                struct Endpoint {
                    endpoint: String,
                }
                let input: Endpoint = json_body(request)?;
                if path == "/api/push/status" {
                    return Ok(json_response(
                        200,
                        json!({ "subscribed": session.alarms.subscribed(&input.endpoint) }),
                    ));
                }
                session.alarms.unsubscribe(&input.endpoint);
                Ok(Response::empty(204).boxed())
            }
            (Method::Get, "/api/talk/status") => Ok(self.talk.status(&session)),
            (Method::Post, "/api/alarms/watch") => {
                let input: AlarmInput = json_body(request)?;
                if input.enabled {
                    session
                        .alarms
                        .start(app, &self.alarm_workers, self.push.as_ref())?;
                } else {
                    session.alarms.stop_vendor_watch(app)?;
                }
                session
                    .alarms
                    .status(app, self.push.is_some(), self.health.events())
            }
            (Method::Get, "/api/sites") => Ok(json_response(200, app.sites()?)),
            (Method::Post, "/api/sites") => {
                let input: SiteInput = json_body(request)?;
                let mut site = Site::new(input.name, input.timezone)?;
                site.set_coordinates(input.latitude.flatten(), input.longitude.flatten())?;
                app.save_site(&site)?;
                Ok(json_response(201, site))
            }
            (Method::Get, "/api/users") => {
                let users = app
                    .users()?
                    .into_iter()
                    .map(|user| user_record(app, user))
                    .collect::<Result<Vec<_>>>()?;
                Ok(json_response(200, users))
            }
            (Method::Post, "/api/users") => {
                app.authorize(Action::ManageUsers, &AccessTarget::global())?;
                let input: UserCreateInput = json_body(request)?;
                let user = User::new(input.username, input.display_name, input.role)?;
                let grants = site_grants(&user, input.grants)?;
                app.create_user(&user, &input.password, &grants)?;
                Ok(json_response(201, user_record(app, user)?))
            }
            (Method::Get, "/api/devices") => {
                let devices = app
                    .devices(None)?
                    .iter()
                    .map(|device| {
                        let channels = if device.vendor == Vendor::GenericRtsp
                            && app.can_on_site(&device.site_id, Action::ManageDevice)
                        {
                            app.channels(&device.id)?
                        } else {
                            Vec::new()
                        };
                        Ok(device_view(device, &channels))
                    })
                    .collect::<VmsResult<Vec<_>>>()?;
                Ok(json_response(200, devices))
            }
            (Method::Get, "/api/devices/certificate/orphans") => {
                let pins: Vec<_> = app.orphan_certificate_pins()?.into_iter()
                    .map(|(host, port, fingerprint)| json!({ "host": host, "port": port, "fingerprint": fingerprint }))
                    .collect();
                Ok(json_response(200, pins))
            }
            (Method::Post, "/api/devices/certificate/orphans") => {
                #[derive(Deserialize)]
                struct Pin {
                    host: String,
                    port: u16,
                    fingerprint: String,
                }
                let pin: Pin = json_body(request)?;
                app.retire_orphan_certificate_pin(&pin.host, pin.port, &pin.fingerprint)?;
                Ok(json_response(200, json!({})))
            }
            (Method::Post, "/api/devices/certificate") => {
                let input: CertificateInput = json_body(request)?;
                let existing = input.existing.as_ref();
                match input.operation {
                    CertificateOperation::Inspect => match app
                        .inspect_device_certificate(&input.device, existing)
                    {
                        Ok(Some(fingerprint)) => Ok(json_response(
                            200,
                            json!({ "fingerprint": fingerprint, "trusted": true }),
                        )),
                        Ok(None) => Ok(json_response(200, json!({ "trusted": true }))),
                        Err(VmsError::CertificateTrustRequired {
                            fingerprint,
                            reason,
                        }) => Ok(json_response(
                            200,
                            json!({ "fingerprint": fingerprint, "trusted": false, "reason": reason }),
                        )),
                        Err(VmsError::CertificateUntrusted { fingerprint }) => Ok(json_response(
                            200,
                            json!({ "fingerprint": fingerprint, "trusted": false }),
                        )),
                        Err(error) => Err(error.into()),
                    },
                    CertificateOperation::Trust => {
                        let pin = input.fingerprint.as_deref().unwrap_or_default();
                        app.trust_device_certificate(&input.device, existing, pin)?;
                        Ok(json_response(200, json!({})))
                    }
                    CertificateOperation::Reset => {
                        app.reset_device_certificate(&input.device, existing)?;
                        Ok(json_response(200, json!({})))
                    }
                }
            }
            (Method::Post, "/api/devices" | "/api/devices/test") => {
                let input: DeviceInput = json_body(request)?;
                let new_site = input.new_site.clone();
                let (mut device, credential, paths) = input.build()?;
                let probe = app.test_device_with_rtsp_paths(
                    &device,
                    credential.as_ref(),
                    None,
                    paths
                        .as_ref()
                        .map(|(main, sub)| (main.as_str(), sub.as_deref())),
                )?;
                if path == "/api/devices/test" {
                    vms_vendors::discard_p2p_draft(&device);
                    return Ok(json_response(200, probe_view(&probe)));
                }
                let channels =
                    app.add_device(new_site.as_ref(), &mut device, credential.as_ref(), &probe);
                vms_vendors::discard_p2p_draft(&device);
                let channels = channels?;
                device.credential_ref = None;
                Ok(json_response(
                    201,
                    json!({ "device": device_view(&device, &channels), "record": device, "channels": channels }),
                ))
            }
            (Method::Get, "/api/channels") => {
                let sites = app.sites()?;
                let mut out = Vec::new();
                for device in app.devices(None)? {
                    let capabilities = app.capabilities(&device.id)?;
                    let site_name = sites
                        .iter()
                        .find(|site| site.id == device.site_id)
                        .map(|site| &site.name);
                    for channel in app.channels(&device.id)? {
                        let usable =
                            |kind| capabilities.status(kind, Some(channel.index)).is_usable();
                        let live = app.can_on_channel(&channel.id, Action::ViewLive);
                        let recordings = can_search_recordings(
                            capabilities
                                .status(CapabilityKind::RecordingSearch, Some(channel.index)),
                            device.vendor,
                        );
                        out.push(json!({
                            "id": channel.id, "name": channel.name, "index": channel.index,
                            "enabled": channel.enabled, "device_id": device.id, "device_name": device.name,
                            "brand": brand(device.vendor), "site_id": device.site_id, "site_name": site_name,
                            "live_status": if live && channel.enabled { self.streams.map_status(&channel.id) } else { "unknown" },
                            "capabilities": {
                                "live": live,
                                "snapshot": app.can_on_channel(&channel.id, Action::Snapshot),
                                "ptz": usable(CapabilityKind::Ptz) && app.can_on_channel(&channel.id, Action::Ptz),
                                "export": recordings && app.can_on_channel(&channel.id, Action::Export),
                                "alarms_supported": live && vms_application::alarms_supported(device.vendor),
                                "talk_supported": live && vms_application::talk_supported(device.vendor),
                                "recordings": recordings && app.can_on_channel(&channel.id, Action::ViewRecording),
                            }
                        }));
                    }
                }
                Ok(json_response(200, out))
            }
            _ => match path.split('/').collect::<Vec<_>>().as_slice() {
                ["", "api", "channels", id, "talk", operation] if method == Method::Post => {
                    let id = ChannelId::parse(id)?;
                    match *operation {
                        "start" => self.talk.start(&session, id),
                        "stop" => Ok(self.talk.stop(&session, &id)),
                        "audio" => self.talk.audio(request, &session, &id),
                        _ => Err(ApiError::new(404, "Not found.")),
                    }
                }
                ["", "api", "exports", filename] if method == Method::Get => {
                    let inline = parameter(query, "inline") == Some("1");
                    let range_header = auth::header(request, "Range").map(str::to_owned);
                    self.exports
                        .download(app, filename, inline, range_header.as_deref())
                }
                ["", "api", "sites", id] if method == Method::Put => {
                    let id = SiteId::parse(id)?;
                    app.authorize(Action::ManageDevice, &AccessTarget::site(id.clone()))?;
                    let mut site = app
                        .sites()?
                        .into_iter()
                        .find(|site| site.id == id)
                        .ok_or_else(|| VmsError::not_found("site", &id))?;
                    let input: SiteInput = json_body(request)?;
                    site.name = input.name.trim().into();
                    site.timezone = input.timezone.trim().into();
                    site.set_coordinates(
                        input.latitude.unwrap_or(site.latitude),
                        input.longitude.unwrap_or(site.longitude),
                    )?;
                    app.save_site(&site)?;
                    Ok(json_response(200, site))
                }
                ["", "api", "sites", id] if method == Method::Delete => {
                    app.delete_site(&SiteId::parse(id)?)?;
                    Ok(Response::empty(204).boxed())
                }
                ["", "api", "devices", id] if method == Method::Put => {
                    self.update_device(app, &DeviceId::parse(id)?, request)
                }
                ["", "api", "devices", id, "probe"] if method == Method::Post => {
                    let probe = app.probe_device(&DeviceId::parse(id)?)?;
                    Ok(json_response(200, probe_view(&probe)))
                }
                ["", "api", "devices", id] if method == Method::Delete => {
                    let id = DeviceId::parse(id)?;
                    let channels = app.channels(&id)?;
                    app.delete_device(&id)?;
                    self.streams.remove(&channels);
                    Ok(Response::empty(204).boxed())
                }
                ["", "api", "users", id] if method == Method::Put => {
                    let id = UserId::parse(id)?;
                    let existing = app
                        .users()?
                        .into_iter()
                        .find(|user| user.id == id)
                        .ok_or_else(|| VmsError::not_found("user", &id))?;
                    let input: UserUpdateInput = json_body(request)?;
                    let disabling = !existing.disabled && input.disabled;
                    let updated = User {
                        display_name: input.display_name.trim().into(),
                        role: input.role,
                        disabled: input.disabled,
                        ..existing
                    };
                    updated.validate()?;
                    let mut grants = site_grants(&updated, input.grants)?;
                    if !updated.role.implicit_global() {
                        grants.extend(app.user_grants(&id)?.into_iter().filter(|grant| {
                            updated.role.ceiling(grant.action)
                                && match &grant.scope {
                                    Scope::Global => true,
                                    Scope::Site(_) => false,
                                    Scope::Channel(id) => {
                                        !input.remove_camera_grants.iter().any(|removed| {
                                            &removed.channel_id == id
                                                && removed.action == grant.action
                                        })
                                    }
                                }
                        }));
                    }
                    app.update_user_access(&updated, &grants)?;
                    if disabling {
                        self.sessions.revoke_user(&id, None);
                    }
                    Ok(json_response(200, user_record(app, updated)?))
                }
                ["", "api", "users", id, "password"] if method == Method::Post => {
                    let actor = app.authorize(Action::ManageUsers, &AccessTarget::global())?;
                    let id = UserId::parse(id)?;
                    let input: PasswordInput = json_body(request)?;
                    app.reset_user_password(&id, &input.password)?;
                    let except_token = if actor.id == id {
                        auth::token(request)
                    } else {
                        None
                    };
                    self.sessions.revoke_user(&id, except_token);
                    Ok(Response::empty(204).boxed())
                }
                ["", "api", "channels", id, operation] => {
                    let id = ChannelId::parse(id)?;
                    match (&method, *operation) {
                        (
                            Method::Get,
                            "status" | "snapshot.jpg" | "stream.mjpeg" | "stream.mp4",
                        ) => {
                            if !app.can_on_channel(&id, Action::ViewLive) {
                                return Err(ApiError::new(
                                    403,
                                    "Live access is not available for this channel.",
                                ));
                            }
                            let quality = quality(query)?;
                            match *operation {
                                "status" => Ok(json_response(
                                    200,
                                    self.streams.status(
                                        &id,
                                        quality,
                                        parameter(query, "transport") == Some("mjpeg"),
                                    ),
                                )),
                                "snapshot.jpg" => self.streams.snapshot(app, id, quality),
                                "stream.mp4" => self.streams.fmp4(session, id, quality),
                                _ => self.streams.mjpeg(
                                    session,
                                    id,
                                    quality,
                                    parameter(query, "frames") == Some("1"),
                                ),
                            }
                        }
                        (Method::Get, "recordings") => {
                            let range = TimeRange::new(
                                timestamp(query, "start")?,
                                timestamp(query, "end")?,
                            )?;
                            Ok(json_response(200, app.search_recordings(&id, range)?))
                        }
                        (Method::Get, "playback.mp4") => {
                            let range = TimeRange::new(
                                timestamp(query, "start")?,
                                timestamp(query, "end")?,
                            )?;
                            self.streams.playback_fmp4(session, id, range)
                        }
                        (Method::Get, "playback.mjpeg" | "preview.mjpeg") => {
                            let range = TimeRange::new(
                                timestamp(query, "start")?,
                                timestamp(query, "end")?,
                            )?;
                            self.streams
                                .playback(session, id, range, *operation == "preview.mjpeg")
                        }
                        (Method::Post, "snapshot") => {
                            let file = json_body::<SnapshotInput>(request)?.file;
                            if file.len() > 255
                                || !file.ends_with(".jpg")
                                || file.contains(['/', '\\'])
                                || file.chars().any(char::is_control)
                            {
                                return Err(ApiError::invalid("Invalid snapshot file name."));
                            }
                            app.authorize_snapshot_request(&id, &file)?;
                            Ok(Response::empty(204).boxed())
                        }
                        (Method::Post, "exports") => {
                            let input: ExportInput = json_body(request)?;
                            self.exports
                                .create(app, &id, TimeRange::new(input.start, input.end)?)
                        }
                        (Method::Post, "ptz") => {
                            let input: PtzInput = json_body(request)?;
                            let mv = input.direction.movement();
                            match input.action {
                                PtzAction::Start => app.ptz(&id, mv, true)?,
                                PtzAction::Stop => app.ptz(&id, mv, false)?,
                                PtzAction::Nudge => {
                                    app.ptz_nudge(&id, mv, Duration::from_millis(250))?
                                }
                            }
                            Ok(Response::empty(204).boxed())
                        }
                        _ => Err(ApiError::new(404, "Not found.")),
                    }
                }
                _ => Err(ApiError::new(404, "Not found.")),
            },
        }
    }
    fn update_device(
        &self,
        app: &AppService,
        id: &DeviceId,
        request: &mut Request,
    ) -> Result<ResponseBox> {
        let find = || -> VmsResult<Option<Device>> {
            Ok(app
                .devices(None)?
                .into_iter()
                .find(|device| &device.id == id))
        };
        let Some(old) = find()? else {
            app.authorize(Action::ManageDevice, &AccessTarget::global())?;
            return Err(VmsError::not_found("device", id).into());
        };
        app.authorize(
            Action::ManageDevice,
            &AccessTarget::site(old.site_id.clone()),
        )?;
        let input: DeviceUpdateInput = json_body(request)?;
        let username = input
            .username
            .as_deref()
            .map(str::trim)
            .filter(|user| !user.is_empty());
        let password = input.password.filter(|password| !password.is_empty());
        if username.is_some() && password.is_none() {
            return Err(ApiError::invalid("A password is required with a username."));
        }
        let credential = if input.clear_credential {
            CredentialChange::Remove
        } else if let Some(password) = password {
            let username = match username {
                Some(username) => username.to_owned(),
                None => app
                    .device_username(id)?
                    .unwrap_or_else(|| default_username(old.vendor).to_owned()),
            };
            CredentialChange::Replace(DeviceCredential::new(username, password))
        } else {
            CredentialChange::Keep
        };
        let credential_changed = !matches!(credential, CredentialChange::Keep);
        let paths = (input.live_path.as_deref(), input.sub_path.as_deref());
        let paths = (paths.0.is_some() || paths.1.is_some()).then_some(paths);
        let updated = Device {
            site_id: input.site_id,
            name: input.name,
            host: input.host,
            http_port: input.http_port.unwrap_or(old.http_port),
            rtsp_port: input.rtsp_port.unwrap_or(old.rtsp_port),
            https: input.https,
            ..old.clone()
        };
        let old_channels = app.channels(id)?;
        let mut channels = app.update_device_with_rtsp_paths(&updated, credential, paths)?;
        let stored = find()?.ok_or_else(|| VmsError::not_found("device", id))?;
        if credential_changed
            || paths.is_some() && old_channels != channels
            || old.site_id != stored.site_id
            || old.host != stored.host
            || old.http_port != stored.http_port
            || old.rtsp_port != stored.rtsp_port
            || old.https != stored.https
        {
            self.streams.remove(&old_channels);
        }
        if stored.vendor == Vendor::Ezviz
            && (!old.host.eq_ignore_ascii_case(&stored.host)
                || old.rtsp_port != stored.rtsp_port
                || old.https != stored.https)
        {
            match app.refresh_stream_paths(&stored) {
                Ok(refreshed) => channels = refreshed,
                Err(error) => tracing::warn!(
                    device = %id,
                    error = %vms_security::redact_text(&error.to_string()),
                    "could not refresh stream paths after device address edit"
                ),
            }
        }
        Ok(json_response(
            200,
            json!({ "device": device_view(&stored, &channels), "channels": channels }),
        ))
    }
}

fn permissions(app: &AppService) -> Value {
    json!({
        "manage_users": app.can(Action::ManageUsers),
        "view_audit": app.can(Action::ViewAudit),
        "manage_shared_layouts": app.can(Action::ManageDevice),
        "import_setup": app.can(Action::ManageDevice),
        "discover_devices": app.can(Action::ManageDevice),
        "export_diagnostics": app.can(Action::ManageDevice),
        "manage_devices": app.can(Action::ManageDevice)
            || app.sites().unwrap_or_default().iter().any(|site| app.can_on_site(&site.id, Action::ManageDevice)),
    })
}

fn catalog(app: &vms_application::AppService) -> Result<ResponseBox> {
    let sites = app.sites()?;
    let mut devices = Vec::new();
    for mut device in app.devices(None)? {
        let visible = app.channels(&device.id)?;
        let capabilities = app.capabilities(&device.id)?;
        let capabilities: Vec<_> = capabilities
            .records()
            .iter()
            .filter(|record| {
                record
                    .channel_index
                    .is_none_or(|index| visible.iter().any(|channel| channel.index == index))
            })
            .collect();
        let channels = visible
            .into_iter()
            .map(|mut channel| {
                let actions: Vec<_> = Action::ALL
                    .into_iter()
                    .filter(|action| app.can_on_channel(&channel.id, *action))
                    .collect();
                channel.live_path_override = None;
                channel.sub_path_override = None;
                json!({ "channel": channel, "actions": actions })
            })
            .collect::<Vec<_>>();
        device.credential_ref = None;
        devices.push(json!({
            "device": device, "channels": channels, "capabilities": capabilities,
        }));
    }
    let actions: Vec<_> = Action::ALL
        .into_iter()
        .filter(|action| app.can(*action))
        .collect();
    let user = app.current_user().ok_or(VmsError::Unauthenticated)?;
    Ok(json_response(
        200,
        json!({ "user": user, "sites": sites, "devices": devices, "actions": actions,
            "easy_connect": app.can(Action::ManageDevice),
            "p2p_available": app.can(Action::ManageDevice) && vms_vendors::p2p_available() }),
    ))
}

#[derive(Deserialize)]
struct SnapshotInput {
    file: String,
}

#[derive(Deserialize)]
struct Login {
    username: String,
    password: String,
    display_name: Option<String>,
}

#[derive(Deserialize)]
struct ExportInput {
    start: DateTime<Utc>,
    end: DateTime<Utc>,
}

#[derive(Deserialize)]
struct AlarmHistoryInput {
    #[serde(default)]
    filter: AlarmFilter,
    cursor: Option<AlarmCursor>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
struct AlarmAckInput {
    id: AlarmId,
}

#[derive(Deserialize)]
struct AlarmRulesInput {
    target: NotificationTarget,
    rules: Option<NotificationRules>,
}

#[derive(Deserialize)]
struct AlarmInput {
    enabled: bool,
}

#[derive(Deserialize)]
struct SiteInput {
    name: String,
    timezone: String,
    #[serde(default, deserialize_with = "provided_coordinate")]
    latitude: Option<Option<f64>>,
    #[serde(default, deserialize_with = "provided_coordinate")]
    longitude: Option<Option<f64>>,
}

fn provided_coordinate<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<Option<f64>>, D::Error> {
    Option::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
struct SiteGrantInput {
    site_id: SiteId,
    action: Action,
}

#[derive(Deserialize)]
struct UserCreateInput {
    username: String,
    display_name: String,
    password: String,
    role: Role,
    grants: Vec<SiteGrantInput>,
}

#[derive(Deserialize)]
struct UserUpdateInput {
    display_name: String,
    role: Role,
    disabled: bool,
    grants: Vec<SiteGrantInput>,
    #[serde(default)]
    remove_camera_grants: Vec<CameraGrantInput>,
}

#[derive(Deserialize)]
struct CameraGrantInput {
    channel_id: ChannelId,
    action: Action,
}

#[derive(Deserialize)]
struct PasswordInput {
    password: String,
}

#[derive(Serialize)]
struct UserRecord {
    #[serde(flatten)]
    user: User,
    created_at: DateTime<Utc>,
    grants: Vec<Grant>,
}

fn user_record(app: &AppService, user: User) -> Result<UserRecord> {
    Ok(UserRecord {
        created_at: app.user_created_at(&user.id)?,
        grants: app.user_grants(&user.id)?,
        user,
    })
}

fn site_grants(user: &User, inputs: Vec<SiteGrantInput>) -> Result<Vec<Grant>> {
    inputs
        .into_iter()
        .map(|input| {
            if !input.action.is_scoped() || !user.role.ceiling(input.action) {
                return Err(ApiError::invalid(
                    "That action cannot be granted at site scope for this role.",
                ));
            }
            Ok(Grant {
                user_id: user.id.clone(),
                scope: Scope::Site(input.site_id),
                action: input.action,
            })
        })
        .collect()
}

#[derive(Deserialize)]
struct DeviceUpdateInput {
    site_id: SiteId,
    name: String,
    host: String,
    http_port: Option<u16>,
    rtsp_port: Option<u16>,
    #[serde(default)]
    https: bool,
    username: Option<String>,
    password: Option<String>,
    #[serde(default)]
    clear_credential: bool,
    live_path: Option<String>,
    sub_path: Option<String>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Mode {
    Local,
    Serial,
}

#[derive(Deserialize)]
struct DeviceInput {
    site_id: SiteId,
    new_site: Option<Site>,
    name: String,
    brand: Vendor,
    mode: Mode,
    host: String,
    http_port: Option<u16>,
    rtsp_port: Option<u16>,
    #[serde(default)]
    https: bool,
    username: Option<String>,
    password: Option<String>,
    live_path: Option<String>,
    sub_path: Option<String>,
}

#[derive(Deserialize)]
struct CertificateInput {
    device: Device,
    existing: Option<DeviceId>,
    operation: CertificateOperation,
    fingerprint: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum CertificateOperation {
    Inspect,
    Trust,
    Reset,
}

type Paths = Option<(String, Option<String>)>;

impl DeviceInput {
    fn build(self) -> Result<(Device, Option<vms_application::DeviceCredential>, Paths)> {
        let vendor = match (self.brand, self.mode) {
            (Vendor::Dahua, Mode::Serial) => Vendor::DahuaEasy4ip,
            (Vendor::Hikvision, Mode::Serial) => Vendor::HikConnect,
            (Vendor::Ezviz, Mode::Serial) => Vendor::EzvizCloud,
            (vendor, mode) if vendor.uses_serial() == matches!(mode, Mode::Serial) => vendor,
            _ => {
                return Err(ApiError::invalid(
                    "This brand does not support that connection mode.",
                ));
            }
        };
        let mut device = Device::new(self.site_id, self.name, vendor, self.host);
        device.https = self.https;
        device.rtsp_port = self.rtsp_port.unwrap_or(554);
        device.http_port = if matches!(vendor, Vendor::GenericRtsp | Vendor::Ezviz) {
            device.rtsp_port
        } else {
            self.http_port.unwrap_or(if self.https { 443 } else { 80 })
        };
        let default_user = default_username(vendor);
        let user = self
            .username
            .as_deref()
            .map(str::trim)
            .filter(|user| !user.is_empty());
        let credential = match self.password.filter(|password| !password.is_empty()) {
            Some(password) => Some(vms_application::DeviceCredential::new(
                user.unwrap_or(default_user),
                password,
            )),
            None if user.is_some() => {
                return Err(ApiError::invalid("A password is required with a username."));
            }
            None => None,
        };
        let paths = if vendor == Vendor::GenericRtsp {
            let main = self
                .live_path
                .filter(|path| !path.is_empty())
                .ok_or_else(|| ApiError::invalid("A main RTSP path is required."))?;
            validate_rtsp_path(&main)?;
            let sub = self.sub_path.filter(|path| !path.is_empty());
            if let Some(sub) = &sub {
                validate_rtsp_path(sub)?;
            }
            Some((main, sub))
        } else {
            None
        };
        Ok((device, credential, paths))
    }
}

fn default_username(vendor: Vendor) -> &'static str {
    match vendor {
        Vendor::Ezviz
        | Vendor::EzvizAccount
        | Vendor::HikConnectAccount
        | Vendor::DahuaEasy4ip
        | Vendor::Imou => "admin",
        Vendor::HikConnect => "isgp-team.hikcentralconnect.com",
        Vendor::EzvizCloud => "isgpopen.ezvizlife.com",
        _ => "",
    }
}

fn brand(vendor: Vendor) -> Vendor {
    match vendor {
        Vendor::DahuaEasy4ip => Vendor::Dahua,
        Vendor::HikConnect | Vendor::HikConnectAccount => Vendor::Hikvision,
        Vendor::EzvizCloud | Vendor::EzvizAccount => Vendor::Ezviz,
        other => other,
    }
}

fn can_search_recordings(status: CapabilityStatus, vendor: Vendor) -> bool {
    match status {
        CapabilityStatus::Supported | CapabilityStatus::Partial => true,
        CapabilityStatus::Unsupported | CapabilityStatus::RequiresIntegration => false,
        CapabilityStatus::Unknown => !matches!(
            vendor,
            Vendor::Ezviz
                | Vendor::GenericRtsp
                | Vendor::EzvizCloud
                | Vendor::HikConnect
                | Vendor::EzvizAccount
                | Vendor::HikConnectAccount
        ),
    }
}

fn device_view(device: &Device, channels: &[Channel]) -> Value {
    let mut view = json!({
        "id": device.id, "site_id": device.site_id, "name": device.name,
        "brand": brand(device.vendor), "vendor": device.vendor, "kind": device.kind,
        "mode": if device.vendor.uses_account() {
            "account"
        } else if device.vendor.uses_serial() {
            "serial"
        } else {
            "local"
        },
        "host": device.host, "http_port": device.http_port, "rtsp_port": device.rtsp_port,
        "https": device.https, "model": device.model,
    });
    if device.vendor == Vendor::GenericRtsp
        && let Some(channel) = channels.iter().find(|channel| channel.index == 1)
    {
        view["live_path"] = json!(channel.live_path_override);
        view["sub_path"] = json!(channel.sub_path_override);
    }
    view
}

fn probe_view(probe: &ProbeResult) -> Value {
    let channels: Vec<_> = probe
        .channels
        .iter()
        .map(|ch| json!({ "index": ch.index, "name": ch.name }))
        .collect();
    json!({
        "kind": probe.kind, "name": probe.name, "model": probe.model, "channels": channels,
        "firmware": probe.firmware, "serial": probe.serial, "device_time": probe.device_time, "probed_at": probe.probed_at,
        "capabilities": probe.capabilities.records(), "warnings": probe.warnings,
        "rtsp": format!("{:?}", probe.rtsp),
        "management_refused": probe.management_refused,
    })
}

pub(crate) fn parameter<'a>(query: &'a str, name: &str) -> Option<&'a str> {
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find_map(|(key, value)| (key == name).then_some(value))
}

fn quality(query: &str) -> Result<StreamQuality> {
    match parameter(query, "quality") {
        None | Some("sub") => Ok(StreamQuality::Sub),
        Some("main") => Ok(StreamQuality::Main),
        _ => Err(ApiError::invalid("Quality must be main or sub.")),
    }
}

fn timestamp(query: &str, name: &str) -> Result<DateTime<Utc>> {
    let raw =
        parameter(query, name).ok_or_else(|| ApiError::invalid("Start and end are required."))?;
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes
                .get(i + 1..i + 3)
                .and_then(|s| std::str::from_utf8(s).ok())
                .and_then(|s| u8::from_str_radix(s, 16).ok())
                .ok_or_else(|| ApiError::invalid("Invalid timestamp encoding."))?;
            decoded.push(hex);
            i += 3;
        } else {
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    std::str::from_utf8(&decoded)
        .ok()
        .and_then(|date| DateTime::parse_from_rfc3339(date).ok())
        .map(|date| date.with_timezone(&Utc))
        .ok_or_else(|| ApiError::invalid("Start and end must be RFC3339 timestamps."))
}

#[derive(Deserialize)]
struct PtzInput {
    direction: Direction,
    action: PtzAction,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum PtzAction {
    Start,
    Stop,
    Nudge,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Direction {
    Up,
    Down,
    Left,
    Right,
    ZoomIn,
    ZoomOut,
}

impl Direction {
    fn movement(self) -> PtzMove {
        match self {
            Self::Up => PtzMove::UP,
            Self::Down => PtzMove::DOWN,
            Self::Left => PtzMove::LEFT,
            Self::Right => PtzMove::RIGHT,
            Self::ZoomIn => PtzMove::ZOOM_IN,
            Self::ZoomOut => PtzMove::ZOOM_OUT,
        }
    }
}
