//! Error, crash, trace and log reporting to Sentry.
//!
//! The DSN comes from `SENTRY_DSN` at run time, else from `SENTRY_DSN` at build time (set by the
//! release workflow), else reporting is off. Users can opt out with `VMS_TELEMETRY=0` or
//! `DO_NOT_TRACK=1`. Nothing that identifies the operator or the site is sent on purpose: no
//! default PII, a fixed server name instead of the hostname, the home directory replaced by `~`
//! and credentials in URIs redacted.
use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use sentry::protocol::{
    Breadcrumb, Context, DebugImage, Event, Log, LogAttribute, Stacktrace, Value,
};

/// Set once intentional window teardown begins so late GPUI 0.2.2 Windows close logs are dropped.
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);

/// Marks the process as shutting down so benign GPUI close-lifecycle errors are suppressed.
pub fn begin_shutdown() {
    SHUTTING_DOWN.store(true, Ordering::Relaxed);
}

fn is_benign_shutdown_noise(event: &Event<'_>, shutting_down: bool) -> bool {
    if !shutting_down || !event.exception.values.is_empty() {
        return false;
    }
    let from_gpui_log = event.logger.as_deref() == Some("log")
        || matches!(
            event.contexts.get("Rust Tracing Fields"),
            Some(Context::Other(map))
                if map
                    .get("log.file")
                    .and_then(Value::as_str)
                    .is_some_and(|f| f.contains("gpui-"))
        );
    if !from_gpui_log {
        return false;
    }
    let msg = event
        .message
        .as_deref()
        .or_else(|| event.logentry.as_ref().map(|e| e.message.as_str()))
        .unwrap_or_default();
    msg.contains("window not found") || msg.contains("Invalid window handle")
}

/// Target of events meant for the local log only; the Sentry layers drop it.
pub const LOCAL: &str = "unified_vms::local";

/// What replaces a value under a sensitive key.
const REDACTED: &str = "[redacted]";

/// Notes that the status bar shows an error. Status text can name sites, devices and
/// addresses, so only a fixed code is logged, and only locally.
pub fn status_error() {
    tracing::warn!(
        target: LOCAL,
        code = "status_error",
        "the status bar shows an error"
    );
}

fn env_set(name: &str, on: &[&str]) -> bool {
    std::env::var(name).is_ok_and(|v| on.iter().any(|o| v.trim().eq_ignore_ascii_case(o)))
}

fn opted_out() -> bool {
    env_set("VMS_TELEMETRY", &["0", "off", "false", "no"])
        || env_set("DO_NOT_TRACK", &["1", "true", "yes"])
}

fn dsn() -> Option<String> {
    if opted_out() {
        return None;
    }
    std::env::var("SENTRY_DSN")
        .ok()
        .or_else(|| option_env!("SENTRY_DSN").map(str::to_owned))
        .map(|d| d.trim().to_owned())
        .filter(|d| !d.is_empty())
}

/// Release name: `unified-vms@<tag>` for CI builds (`VMS_RELEASE`), else the crate version.
fn release() -> Option<Cow<'static, str>> {
    option_env!("VMS_RELEASE")
        .filter(|r| !r.is_empty())
        .map(|r| Cow::Owned(format!("unified-vms@{}", r.trim_start_matches('v'))))
        .or_else(|| sentry::release_name!())
}

fn home_dir() -> Option<String> {
    let home = std::env::var(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).ok()?;
    (home.len() > 1).then_some(home)
}

fn scrub(text: &str, home: Option<&str>) -> String {
    let text = redact_hashes(&vms_security::redact_text(text));
    match home {
        Some(h) => text.replace(h, "~"),
        None => text,
    }
}

/// Replaces PHC password hashes (`$argon2id$v=19$…`) with a marker.
fn redact_hashes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("$argon2") {
        out.push_str(&rest[..at]);
        out.push_str(REDACTED);
        let hash = &rest[at..];
        let end = hash
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ')' | ';'))
            .unwrap_or(hash.len());
        rest = &hash[end..];
    }
    out.push_str(rest);
    out
}

/// Whether a field, tag or attribute name suggests a secret, like `password`,
/// `device.pass`, `passphrase`, `password_hash`, `auth` or `token`.
fn sensitive_key(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    const PARTS: [&str; 10] = [
        "password",
        "passphrase",
        "secret",
        "token",
        "credential",
        "hash",
        "cookie",
        "authorization",
        "apikey",
        "verification",
    ];
    PARTS.iter().any(|p| key.contains(p))
        || key
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|w| matches!(w, "pass" | "passwd" | "pwd" | "auth" | "key"))
}

/// Masks `value` when `key` names a secret; otherwise scrubs the text it holds.
fn scrub_value(key: &str, value: &mut Value, home: Option<&str>) {
    if sensitive_key(key) {
        *value = Value::String(REDACTED.into());
        return;
    }
    match value {
        Value::String(s) => *s = scrub(s, home),
        Value::Array(items) => {
            for item in items {
                scrub_value(key, item, home);
            }
        }
        Value::Object(map) => scrub_entries(map.iter_mut(), home),
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

fn scrub_entries<'a>(
    entries: impl Iterator<Item = (&'a String, &'a mut Value)>,
    home: Option<&str>,
) {
    for (key, value) in entries {
        scrub_value(key, value, home);
    }
}

fn scrub_breadcrumb(b: &mut Breadcrumb, home: Option<&str>) {
    if let Some(m) = b.message.as_mut() {
        *m = scrub(m, home);
    }
    scrub_entries(b.data.iter_mut(), home);
}

/// Source paths of stack frames: a build from source under the home folder names it.
fn scrub_stacktrace(stack: Option<&mut Stacktrace>, home: Option<&str>) {
    let Some(stack) = stack else { return };
    for frame in &mut stack.frames {
        for text in [&mut frame.abs_path, &mut frame.filename, &mut frame.package]
            .into_iter()
            .flatten()
        {
            *text = scrub(text, home);
        }
        scrub_entries(frame.vars.iter_mut(), home);
    }
}

/// Paths of the loaded binaries, which the debug images integration adds to every event:
/// the app's own sits under the home folder when it was installed there.
fn scrub_debug_images(event: &mut Event<'static>, home: Option<&str>) {
    if event.debug_meta.images.is_empty() {
        return;
    }
    for image in &mut event.debug_meta.to_mut().images {
        let (name, debug_file) = match image {
            DebugImage::Apple(i) => (&mut i.name, None),
            DebugImage::Symbolic(i) => (&mut i.name, i.debug_file.as_mut()),
            DebugImage::Wasm(i) => (&mut i.code_file, i.debug_file.as_mut()),
            DebugImage::Proguard(_) => continue,
        };
        *name = scrub(name, home);
        if let Some(file) = debug_file {
            *file = scrub(file, home);
        }
    }
}

fn scrub_event(mut event: Event<'static>, home: Option<&str>) -> Event<'static> {
    for text in [
        &mut event.message,
        &mut event.culprit,
        &mut event.transaction,
    ]
    .into_iter()
    .flatten()
    {
        *text = scrub(text, home);
    }
    if let Some(entry) = event.logentry.as_mut() {
        entry.message = scrub(&entry.message, home);
        for p in &mut entry.params {
            scrub_value("", p, home);
        }
    }
    for e in event.exception.values.iter_mut() {
        if let Some(v) = e.value.as_mut() {
            *v = scrub(v, home);
        }
        if let Some(m) = e.mechanism.as_mut() {
            scrub_entries(m.data.iter_mut(), home);
        }
        scrub_stacktrace(e.stacktrace.as_mut(), home);
        scrub_stacktrace(e.raw_stacktrace.as_mut(), home);
    }
    for t in event.threads.values.iter_mut() {
        scrub_stacktrace(t.stacktrace.as_mut(), home);
        scrub_stacktrace(t.raw_stacktrace.as_mut(), home);
    }
    scrub_stacktrace(event.stacktrace.as_mut(), home);
    scrub_debug_images(&mut event, home);
    for b in event.breadcrumbs.values.iter_mut() {
        scrub_breadcrumb(b, home);
    }
    // Tracing fields land in "other" contexts; span data in the trace context.
    for context in event.contexts.values_mut() {
        match context {
            Context::Other(map) => scrub_entries(map.iter_mut(), home),
            Context::Trace(trace) => scrub_entries(trace.data.iter_mut(), home),
            _ => {}
        }
    }
    for (key, value) in event.tags.iter_mut() {
        *value = if sensitive_key(key) {
            REDACTED.into()
        } else {
            scrub(value, home)
        };
    }
    scrub_entries(event.extra.iter_mut(), home);
    event
}

fn scrub_log(mut log: Log, home: Option<&str>) -> Log {
    log.body = scrub(&log.body, home);
    for (key, LogAttribute(value)) in log.attributes.iter_mut() {
        scrub_value(key, value, home);
    }
    log
}

/// Client options with the scrubbing hooks. Transactions skip `before_send`: span data is
/// kept out by [`layers`], and scope tags and extras (which transactions carry too) must
/// only ever hold fixed values like the ones [`init`] sets.
fn client_options(debug: bool, home: Option<Arc<str>>) -> sentry::ClientOptions {
    let (h1, h2, h3) = (home.clone(), home.clone(), home);
    // Every trace while developing; a sample in the field.
    let mut options = sentry::ClientOptions::new()
        .traces_sample_rate(if debug { 1.0 } else { 0.1 })
        .send_default_pii(false);
    options.release = release();
    options.environment = Some(if debug { "development" } else { "production" }.into());
    // The OS hostname often names the operator or the site.
    options.server_name = Some("desktop".into());
    options.before_send = Some(Arc::new(move |e| {
        if is_benign_shutdown_noise(&e, SHUTTING_DOWN.load(Ordering::Relaxed)) {
            return None;
        }
        Some(scrub_event(e, h1.as_deref()))
    }));
    options.before_breadcrumb = Some(Arc::new(move |mut b| {
        scrub_breadcrumb(&mut b, h2.as_deref());
        Some(b)
    }));
    options.before_send_log = Some(Arc::new(move |l| Some(scrub_log(l, h3.as_deref()))));
    options
}

/// Start reporting. Keep the guard alive for the whole process; it flushes on drop.
pub fn init() -> Option<sentry::ClientInitGuard> {
    let dsn = dsn()?;
    let options = client_options(cfg!(debug_assertions), home_dir().map(Into::into));
    let guard = sentry::init((dsn, options));
    sentry::configure_scope(|scope| {
        scope.set_tag("arch", std::env::consts::ARCH);
        scope.set_tag("os.family", std::env::consts::OS);
    });
    Some(guard)
}

/// Send what is queued before the process exits without unwinding (`process::exit`, app quit).
pub fn flush() {
    if let Some(client) = sentry::Hub::current().client() {
        client.flush(Some(Duration::from_secs(2)));
    }
}

fn remote(meta: &tracing::Metadata<'_>) -> bool {
    meta.target() != LOCAL
}

/// Span fields would reach Sentry as span data, which no hook scrubs, so only spans
/// without fields are traced.
fn bare_span(meta: &tracing::Metadata<'_>) -> bool {
    meta.is_span() && meta.fields().is_empty() && remote(meta)
}

/// Tracing layers that forward spans, logs and errors to Sentry. Events for the local
/// log only ([`LOCAL`]) never reach them.
pub fn layers<S>() -> impl tracing_subscriber::Layer<S>
where
    S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
{
    use sentry::integrations::tracing::{ErrorLayer, LogLayer, SpanLayer};
    use tracing_subscriber::Layer;
    use tracing_subscriber::filter::{FilterExt, LevelFilter, filter_fn};
    SpanLayer::new()
        .with_filter(LevelFilter::INFO.and(filter_fn(bare_span)))
        .and_then(LogLayer::new().with_filter(LevelFilter::INFO.and(filter_fn(remote))))
        .and_then(ErrorLayer::new().with_filter(LevelFilter::ERROR.and(filter_fn(remote))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn scrub_hides_home_and_credentials() {
        let s = scrub(
            "open /Users/ana/Library/x failed for rtsp://admin:secret@10.0.0.5/ch1",
            Some("/Users/ana"),
        );
        assert!(s.contains("~/Library/x"), "{s}");
        assert!(!s.contains("ana"), "{s}");
        assert!(!s.contains("secret"), "{s}");
    }

    #[test]
    fn keys_naming_secrets_are_sensitive() {
        for key in [
            "password",
            "device.password",
            "pass",
            "new_pass",
            "passphrase",
            "password_hash",
            "pass_hash",
            "auth",
            "authorization",
            "token",
            "secret",
            "api_key",
            "verification_code",
        ] {
            assert!(sensitive_key(key), "{key}");
        }
        for key in [
            "host",
            "device",
            "code.line.number",
            "sentry.origin",
            "passage",
        ] {
            assert!(!sensitive_key(key), "{key}");
        }
    }

    #[test]
    fn hashes_are_redacted_from_text() {
        let s = scrub(
            "stored $argon2id$v=19$m=19456,t=2,p=1$c29tZXNhbHQ$aGFzaA for admin",
            None,
        );
        assert_eq!(s, "stored [redacted] for admin");
    }

    #[derive(Default)]
    struct Capture(Mutex<Vec<sentry::Envelope>>);

    impl sentry::Transport for Capture {
        fn send_envelope(&self, envelope: sentry::Envelope) {
            self.0.lock().unwrap().push(envelope);
        }
    }

    /// Runs `emit` with the app's tracing layers and Sentry hooks, and returns everything
    /// that would have been sent, serialized.
    fn sent_to_sentry(emit: impl FnOnce()) -> String {
        sent_with_home(None, emit)
    }

    /// [`sent_to_sentry`] with `home` as the home folder, and the debug images (the paths
    /// of the loaded binaries) added to events as the app's default integrations do.
    fn sent_with_home(home: Option<&str>, emit: impl FnOnce()) -> String {
        use sentry::integrations::debug_images::DebugImagesIntegration;
        use tracing_subscriber::prelude::*;
        let capture = Arc::new(Capture::default());
        let transport = capture.clone();
        let mut options = client_options(true, home.map(Into::into));
        if home.is_some() {
            options = options.add_integration(DebugImagesIntegration::new());
        }
        options.dsn = Some("https://public@sentry.invalid/1".parse().unwrap());
        options.transport = Some(Arc::new(move |_: &sentry::ClientOptions| {
            transport.clone() as Arc<dyn sentry::Transport>
        }));
        let client = Arc::new(sentry::Client::from(options));
        let hub = Arc::new(sentry::Hub::new(
            Some(client.clone()),
            Arc::new(sentry::Scope::default()),
        ));
        let subscriber = tracing_subscriber::registry().with(layers());
        sentry::Hub::run(hub, || tracing::subscriber::with_default(subscriber, emit));
        assert!(client.flush(Some(Duration::from_secs(5))));
        let mut out = Vec::new();
        for envelope in capture.0.lock().unwrap().iter() {
            envelope.to_writer(&mut out).unwrap();
            out.push(b'\n');
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    #[test]
    fn secrets_never_reach_sentry() {
        const PASSWORD: &str = "Hunter2-Dev1ce";
        const PASSPHRASE: &str = "K7Q2-M9XW-ZP4R-T6YB-H3ND";
        const HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$c29tZXNhbHQ$RdescudvJCsgt3ubbdWRWJTm";
        let sent = sent_to_sentry(|| {
            sentry::add_breadcrumb(sentry::Breadcrumb {
                message: Some(format!("opened rtsp://admin:{PASSWORD}@10.0.0.5/ch1")),
                data: [
                    ("password".to_string(), Value::from(PASSWORD)),
                    (
                        "url".to_string(),
                        Value::from(format!("http://admin:{PASSWORD}@cam")),
                    ),
                ]
                .into_iter()
                .collect(),
                ..Default::default()
            });
            // Fields named after secrets, and secrets inside text.
            let _startup = tracing::info_span!("startup").entered();
            tracing::info_span!("check", password = %PASSWORD).in_scope(|| {
                tracing::error!(
                    password = %PASSWORD,
                    passphrase = PASSPHRASE,
                    password_hash = HASH,
                    host = "10.0.0.5",
                    "device login failed for rtsp://admin:{PASSWORD}@10.0.0.5/ch1"
                );
            });
            tracing::warn!(
                device.pass = PASSWORD,
                "retrying the recorder with password={PASSWORD}&user=admin"
            );
            tracing::error!(tags.auth = %PASSWORD, "stored {HASH} for admin");
            // An event captured by hand, with secrets in its tags, extras and contexts.
            let mut event = Event {
                message: Some(format!("manual check of http://admin:{PASSWORD}@cam/")),
                ..Default::default()
            };
            event.tags.insert("auth".into(), PASSWORD.into());
            event.extra.insert("passphrase".into(), PASSPHRASE.into());
            let request: sentry::protocol::value::Map<String, Value> =
                [("user", "admin"), ("password", PASSWORD), ("hash", HASH)]
                    .into_iter()
                    .map(|(k, v)| (k.to_string(), Value::from(v)))
                    .collect();
            event.extra.insert("request".into(), Value::Object(request));
            event.contexts.insert(
                "device".into(),
                Context::Other(
                    [("pass".to_string(), Value::from(PASSWORD))]
                        .into_iter()
                        .collect(),
                ),
            );
            sentry::capture_event(event);
            tracing::info!(detail = %format!("passphrase={PASSPHRASE}"), "export ready");
            // Status bar text stays local, whatever it says.
            tracing::warn!(target: LOCAL, "status bar: {PASSWORD}");
            status_error();
        });
        // Something was sent: errors, logs and the field-less span.
        for expected in [
            "device login failed",
            "retrying the recorder",
            "export ready",
            "manual check",
            "startup",
            "10.0.0.5",
        ] {
            assert!(sent.contains(expected), "{expected} missing from:\n{sent}");
        }
        for secret in [PASSWORD, PASSPHRASE, "c29tZXNhbHQ", "RdescudvJCsgt3ub"] {
            assert!(!sent.contains(secret), "{secret} reached Sentry:\n{sent}");
        }
        assert!(!sent.contains("status bar"), "local events reached Sentry");
    }

    #[test]
    fn home_paths_never_reach_sentry() {
        use sentry::protocol::{Exception, Frame, Stacktrace, Thread};
        // The test binary's folder stands in for the home folder: the debug images name the
        // binary by its full path, as they name the app's under the person's home.
        let exe = std::env::current_exe().unwrap();
        let home = exe.parent().unwrap().to_string_lossy().into_owned();
        let source = format!("{home}/src/main.rs");
        let sent = sent_with_home(Some(&home), || {
            let frame = Frame {
                function: Some("unified_vms::main".into()),
                abs_path: Some(source.clone()),
                filename: Some(source.clone()),
                package: Some(source.clone()),
                ..Default::default()
            };
            let stack = Stacktrace {
                frames: vec![frame],
                ..Default::default()
            };
            let mut event = Event {
                message: Some("crashed".into()),
                stacktrace: Some(stack.clone()),
                ..Default::default()
            };
            event.exception.values.push(Exception {
                ty: "panic".into(),
                value: Some(format!("can't open {home}/data")),
                stacktrace: Some(stack.clone()),
                raw_stacktrace: Some(stack.clone()),
                ..Default::default()
            });
            event.threads.values.push(Thread {
                stacktrace: Some(stack.clone()),
                raw_stacktrace: Some(stack),
                ..Default::default()
            });
            sentry::capture_event(event);
        });
        assert!(sent.contains("debug_meta"), "no debug images:\n{sent}");
        assert!(
            sent.contains("unified_vms::main"),
            "no stack trace:\n{sent}"
        );
        // JSON escapes the separators of Windows paths.
        for path in [home.clone(), home.replace('\\', "\\\\")] {
            assert!(!sent.contains(&path), "{path} reached Sentry:\n{sent}");
        }
    }

    #[test]
    fn benign_gpui_shutdown_logs_are_dropped_only_during_shutdown() {
        use sentry::protocol::Exception;
        let gpui_ctx = || {
            let map = [(
                "log.file".to_string(),
                Value::from(r"C:\cargo\registry\gpui-0.2.2\src\platform\windows\window.rs"),
            )]
            .into_iter()
            .collect();
            [("Rust Tracing Fields".to_string(), Context::Other(map))]
                .into_iter()
                .collect()
        };
        let window_not_found = Event {
            message: Some("window not found".into()),
            contexts: gpui_ctx(),
            ..Default::default()
        };
        let invalid_hwnd = Event {
            message: Some(
                r#"Error { code: HRESULT(0x80070578), message: "Invalid window handle." }"#.into(),
            ),
            logger: Some("log".into()),
            ..Default::default()
        };
        let mut real_panic = Event {
            message: Some("window not found".into()),
            contexts: gpui_ctx(),
            ..Default::default()
        };
        real_panic.exception.values.push(Exception {
            ty: "panic".into(),
            value: Some("window not found".into()),
            ..Default::default()
        });
        let unrelated = Event {
            message: Some("database disk image is malformed".into()),
            logger: Some("log".into()),
            ..Default::default()
        };

        assert!(!is_benign_shutdown_noise(&window_not_found, false));
        assert!(!is_benign_shutdown_noise(&invalid_hwnd, false));
        assert!(is_benign_shutdown_noise(&window_not_found, true));
        assert!(is_benign_shutdown_noise(&invalid_hwnd, true));
        assert!(!is_benign_shutdown_noise(&real_panic, true));
        assert!(!is_benign_shutdown_noise(&unrelated, true));
    }
}
