use std::env;
use std::sync::Arc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use sentry::integrations::panic::PanicIntegration;
use sentry::protocol::{
    Context, Event, Exception, Frame, Level, Mechanism, SpanStatus, Stacktrace,
};
use sentry::transports::UreqHttpTransportOptions;
use sentry::{Transport, TransportFactory, TransportOptions};
use serde::Serialize;
use tiny_http::{Request, ResponseBox};

const ENVIRONMENT: &str = if cfg!(debug_assertions) {
    "development"
} else {
    "production"
};
const SAMPLE_RATE: f32 = 0.1;
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
const HTTP_ERROR: &str = "Gateway HTTP server error";
const DISCONNECTS: &str = "Repeated gateway live stream disconnects";
const GROUPS: [&str; 6] = [
    "gateway authentication",
    "gateway configuration",
    "gateway media",
    "gateway API",
    "gateway web assets",
    "gateway capacity",
];

fn release() -> String {
    let version = option_env!("VMS_RELEASE")
        .filter(|version| !version.is_empty())
        .unwrap_or(env!("CARGO_PKG_VERSION"));
    format!("unified-vms-gateway@{}", version.trim_start_matches('v'))
}

fn opted_out() -> bool {
    let matches = |name, values: &[&str]| {
        env::var(name).is_ok_and(|v| {
            values
                .iter()
                .any(|value| v.trim().eq_ignore_ascii_case(value))
        })
    };
    matches("VMS_TELEMETRY", &["0", "off", "false", "no"])
        || matches("DO_NOT_TRACK", &["1", "true", "yes"])
}

fn parse_dsn(value: &str) -> Option<sentry::types::Dsn> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    match value.parse() {
        Ok(dsn) => Some(dsn),
        Err(_) => {
            eprintln!("Ignoring invalid gateway Sentry DSN.");
            None
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BrowserConfig {
    dsn: String,
    environment: &'static str,
    release: String,
    traces_sample_rate: f32,
    #[serde(skip)]
    pub(crate) envelope_url: String,
}

impl BrowserConfig {
    pub(crate) fn from_env() -> Option<Self> {
        if opted_out() {
            return None;
        }
        match env::var("SENTRY_BROWSER_DSN") {
            Ok(value) if value.trim().is_empty() => None,
            Err(env::VarError::NotPresent) => None,
            value => {
                let config = value.ok().and_then(|value| Self::parse(&value));
                if config.is_none() {
                    eprintln!(
                        "Warning: SENTRY_BROWSER_DSN rejected; expected a public HTTPS Sentry DSN without a password, query, or fragment."
                    );
                }
                config
            }
        }
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        let dsn: sentry::types::Dsn = value.parse().ok()?;
        if !value.starts_with("https://")
            || value.contains(['?', '#'])
            || dsn.secret_key().is_some()
            || !dsn.public_key().bytes().all(|b| b.is_ascii_alphanumeric())
            || !dsn
                .path()
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/-._".contains(&b))
        {
            return None;
        }
        // Serialize only the explicitly configured public DSN, never the server DSN.
        let mut url = dsn.envelope_api_url();
        let envelope_url = url.to_string();
        url.set_path(&format!("{}{}", dsn.path(), dsn.project_id()));
        url.set_username(dsn.public_key()).ok()?;
        Some(Self {
            dsn: url.to_string(),
            environment: ENVIRONMENT,
            release: release(),
            traces_sample_rate: SAMPLE_RATE,
            envelope_url,
        })
    }
}

pub fn init() -> Option<sentry::ClientInitGuard> {
    if opted_out() {
        return None;
    }
    let value = env::var("SENTRY_DSN").ok()?;
    let dsn = parse_dsn(&value)?;
    Some(sentry::init(client_options(dsn)))
}

pub fn shutdown(guard: Option<sentry::ClientInitGuard>) {
    let Some(guard) = guard else { return };
    let (sender, receiver) = mpsc::channel();
    let (finished, completion) = mpsc::channel();
    let worker = thread::Builder::new()
        .name("sentry-shutdown".into())
        .spawn(move || {
            if let Ok(guard) = receiver.recv() {
                drop(guard);
                let _ = finished.send(());
            }
        });
    if let Err(error) = worker {
        // Dropping the guard here could block the main thread during transport teardown.
        std::mem::forget(guard);
        eprintln!("Warning: failed to start Sentry shutdown worker: {error}");
        return;
    }
    if let Err(error) = sender.send(guard) {
        std::mem::forget(error.0);
    }
    if completion.recv_timeout(SHUTDOWN_TIMEOUT).is_err() {
        eprintln!("Warning: gateway exited before Sentry finished draining.");
    }
}

struct GatewayTransport;

impl TransportFactory for GatewayTransport {
    fn create_transport_with_options(&self, options: TransportOptions) -> Arc<dyn Transport> {
        let proxy = if options.dsn.scheme() == sentry::types::Scheme::Https {
            options
                .https_proxy
                .as_deref()
                .or(options.http_proxy.as_deref())
        } else {
            options.http_proxy.as_deref()
        };
        let agent = ureq::Agent::config_builder()
            .proxy(proxy.and_then(|proxy| ureq::Proxy::new(proxy).ok()))
            .tls_config(
                ureq::tls::TlsConfig::builder()
                    .provider(ureq::tls::TlsProvider::Rustls)
                    .disable_verification(options.accept_invalid_certs)
                    .build(),
            )
            .timeout_connect(Some(SHUTDOWN_TIMEOUT))
            .timeout_recv_response(Some(SHUTDOWN_TIMEOUT))
            .timeout_recv_body(Some(SHUTDOWN_TIMEOUT))
            .timeout_global(Some(SHUTDOWN_TIMEOUT))
            .build()
            .new_agent();
        Arc::new(
            UreqHttpTransportOptions::from(options)
                .with_agent(agent)
                .build(),
        )
    }
}

fn client_options(dsn: sentry::types::Dsn) -> sentry::ClientOptions {
    let mut options = sentry::ClientOptions::new()
        .traces_sample_rate(SAMPLE_RATE)
        .send_default_pii(false);
    options.dsn = Some(dsn);
    options.release = Some(release().into());
    options.environment = Some(ENVIRONMENT.into());
    options.server_name = Some("gateway".into());
    options.default_integrations = false;
    options.transport = Some(Arc::new(GatewayTransport));
    options.shutdown_timeout = SHUTDOWN_TIMEOUT;
    options.before_send = Some(Arc::new(|event| Some(scrub_event(event))));
    options.add_integration(PanicIntegration::new())
}

pub(crate) fn enabled() -> bool {
    sentry::Hub::current()
        .client()
        .is_some_and(|client| client.is_enabled())
}

fn scrub_stack(stack: Stacktrace) -> Stacktrace {
    Stacktrace {
        frames: stack
            .frames
            .into_iter()
            .map(|frame| Frame {
                function: frame.function.map(|name| vms_security::redact_text(&name)),
                filename: frame.filename.and_then(|path| {
                    let name = path.rsplit(['/', '\\']).next()?;
                    (name.ends_with(".rs")
                        && name
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b)))
                    .then(|| name.to_owned())
                }),
                lineno: frame.lineno,
                colno: frame.colno,
                in_app: frame.in_app,
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    }
}

fn scrub_event(mut event: Event<'static>) -> Event<'static> {
    // Panic payloads and request metadata can contain credentials or site/operator details.
    // Keep only fixed diagnostics and source locations rather than guessing what is sensitive.
    let message = match event.message.as_deref() {
        Some(HTTP_ERROR) => Some(HTTP_ERROR.into()),
        Some(DISCONNECTS) => Some(DISCONNECTS.into()),
        _ => None,
    };
    let status = event.tags.remove("http.status_code").filter(|value| {
        value
            .parse::<u16>()
            .is_ok_and(|code| (500..600).contains(&code))
    });
    let mut clean = Event {
        event_id: event.event_id,
        timestamp: event.timestamp,
        level: event.level,
        platform: "native".into(),
        server_name: Some("gateway".into()),
        release: event.release,
        environment: event.environment,
        sdk: event.sdk,
        message,
        transaction: event
            .transaction
            .filter(|name| GROUPS.contains(&name.as_str())),
        exception: event
            .exception
            .values
            .into_iter()
            .map(|exception| Exception {
                ty: "panic".into(),
                mechanism: Some(Mechanism {
                    ty: "panic".into(),
                    handled: Some(false),
                    ..Default::default()
                }),
                stacktrace: exception.stacktrace.map(scrub_stack),
                ..Default::default()
            })
            .collect::<Vec<_>>()
            .into(),
        ..Default::default()
    };
    if let Some(status) = status {
        clean.fingerprint = vec![
            "gateway-http-error".into(),
            clean.transaction.clone().unwrap_or_default().into(),
            status.clone().into(),
        ]
        .into();
        clean.tags.insert("http.status_code".into(), status);
    }
    if let Some(Context::Trace(mut trace)) = event.contexts.remove("trace") {
        trace.op = Some("http.server".into());
        trace.description = None;
        trace.origin = None;
        trace.data.clear();
        clean.contexts.insert("trace".into(), Context::Trace(trace));
    }
    clean
}

fn request_group(request: &Request) -> &'static str {
    let path = request.url().split('?').next().unwrap_or_default();
    match path.split('/').nth(2) {
        Some("auth" | "bootstrap") if path.starts_with("/api/") => GROUPS[0],
        Some("health" | "config") if path.starts_with("/api/") => GROUPS[1],
        Some("channels" | "playback" | "talk") if path.starts_with("/api/") => GROUPS[2],
        _ if path.starts_with("/api/") => GROUPS[3],
        _ => GROUPS[4],
    }
}

pub(crate) fn trace_request(
    request: &mut Request,
    respond: impl FnOnce(&mut Request) -> ResponseBox,
) -> ResponseBox {
    if !enabled() {
        return respond(request);
    }
    // Request URLs, bodies, cookies and headers are never added to transactions.
    let group = request_group(request);
    let transaction =
        sentry::start_transaction(sentry::TransactionContext::new(group, "http.server"));
    let response = sentry::with_scope(
        |scope| scope.set_span(Some(transaction.clone().into())),
        || {
            let response = respond(request);
            let status = response.status_code().0;
            transaction.set_tag("http.status_code", status);
            transaction.set_status(match status {
                500..=599 => SpanStatus::InternalError,
                401 => SpanStatus::Unauthenticated,
                403 => SpanStatus::PermissionDenied,
                404 => SpanStatus::NotFound,
                400..=499 => SpanStatus::InvalidArgument,
                _ => SpanStatus::Ok,
            });
            if (500..600).contains(&status) {
                capture_http_error(group, status);
            }
            response
        },
    );
    transaction.finish();
    response
}

pub(crate) fn capture_http_error(group: &'static str, status: u16) {
    if !enabled() {
        return;
    }
    sentry::capture_event(Event {
        message: Some(HTTP_ERROR.into()),
        level: Level::Error,
        tags: [("http.status_code".into(), status.to_string())].into(),
        transaction: Some(group.into()),
        ..Default::default()
    });
}

pub(crate) fn capture_disconnects() {
    sentry::capture_message(DISCONNECTS, Level::Warning);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[derive(Default)]
    struct Capture(parking_lot::Mutex<Vec<sentry::Envelope>>);

    impl sentry::Transport for Capture {
        fn send_envelope(&self, envelope: sentry::Envelope) {
            self.0.lock().push(envelope);
        }
    }

    #[test]
    fn capture_records_event_and_request_trace_without_request_data() {
        let capture = Arc::new(Capture::default());
        let transport = capture.clone();
        let mut options = client_options("https://public@sentry.invalid/1".parse().unwrap())
            .traces_sample_rate(1.0);
        options.transport = Some(Arc::new(move |_: &sentry::ClientOptions| {
            transport.clone() as Arc<dyn sentry::Transport>
        }));
        let client = Arc::new(sentry::Client::from(options));
        let hub = Arc::new(sentry::Hub::new(
            Some(client),
            Arc::new(sentry::Scope::default()),
        ));
        sentry::Hub::run(hub, || {
            let mut request = tiny_http::TestRequest::new()
                .with_method(tiny_http::Method::Get)
                .with_path("/api/channels/site-private/live?token=private")
                .with_header("Authorization: Bearer private".parse().unwrap())
                .into();
            let response = trace_request(&mut request, |_| tiny_http::Response::empty(502).boxed());
            assert_eq!(response.status_code().0, 502);
            capture_disconnects();
        });
        let mut data = Vec::new();
        for envelope in capture.0.lock().iter() {
            envelope.to_writer(&mut data).unwrap();
        }
        let data = String::from_utf8(data).unwrap();
        assert!(data.contains(HTTP_ERROR));
        assert!(data.contains(DISCONNECTS));
        assert!(data.contains("http.server"));
        assert!(data.contains(r#""type":"transaction""#));
        assert!(!data.contains("private"), "{data}");
        assert!(!data.contains("Authorization"), "{data}");
    }

    #[test]
    fn events_exclude_private_payloads_headers_urls_and_source_paths() {
        let event = serde_json::from_value(json!({
            "message": "password=private",
            "server_name": "private-host",
            "user": { "email": "private@example.com", "ip_address": "192.0.2.1" },
            "request": {
                "url": "https://private:private@site.example/live?token=private",
                "headers": { "Authorization": "Bearer private", "Cookie": "session=private" },
                "data": "password=private"
            },
            "extra": { "nested": {"password": "private"} },
            "tags": { "authorization": "private" },
            "contexts": { "trace": { "description": "private", "data": { "password": "private" } } },
            "exception": { "values": [{
                "type": "panic",
                "value": "private",
                "stacktrace": { "frames": [{
                    "filename": "/home/private/gateway.rs",
                    "abs_path": "/home/private/gateway.rs",
                    "lineno": 42,
                    "vars": { "token": "private" }
                }] }
            }] }
        })).unwrap();
        let serialized = serde_json::to_string(&scrub_event(event)).unwrap();
        for secret in [
            "private",
            "192.0.2.1",
            "Authorization",
            "Cookie",
            "site.example",
            "/home/",
        ] {
            assert!(!serialized.contains(secret), "{serialized}");
        }
        assert!(serialized.contains("gateway.rs"));
        assert!(serialized.contains("panic"));
    }

    #[test]
    fn fixed_http_error_diagnostics_are_preserved() {
        let event = scrub_event(Event {
            message: Some(HTTP_ERROR.into()),
            transaction: Some(GROUPS[0].into()),
            tags: [("http.status_code".into(), "500".into())].into(),
            ..Default::default()
        });
        assert_eq!(event.message.as_deref(), Some(HTTP_ERROR));
        assert_eq!(event.transaction.as_deref(), Some(GROUPS[0]));
        assert_eq!(event.tags["http.status_code"], "500");
    }
}
