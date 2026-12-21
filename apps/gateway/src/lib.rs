#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

mod alarms;
mod api;
mod auth;
mod exports;
mod health;
mod parity;
mod push;
mod streams;
mod talk;
mod telemetry;
#[cfg(test)]
mod tests;
mod web;

pub use telemetry::{init as init_telemetry, shutdown as shutdown_telemetry};

use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tiny_http::{Request, Server};
use vms_application::AppService;

pub struct Gateway {
    app: AppService,
    sessions: auth::Sessions,
    login_limit: auth::LoginLimit,
    streams: streams::Pool,
    exports: exports::Exports,
    alarm_workers: Arc<Mutex<usize>>,
    health: health::Health,
    push: Option<push::Push>,
    talk: talk::Manager,
    secure_cookies: bool,
    browser_telemetry: Option<telemetry::BrowserConfig>,
}

impl Gateway {
    pub fn new(
        app: AppService,
        secure_cookies: bool,
        data_dir: &Path,
        secrets: &dyn vms_security::SecretStore,
    ) -> Self {
        let push = match push::Push::new(secrets) {
            Ok(push) => Some(push),
            Err(error) => {
                tracing::warn!(error = %vms_security::redact_text(&error.to_string()), "Web Push is unavailable");
                None
            }
        };
        Self {
            app,
            sessions: auth::Sessions::default(),
            login_limit: auth::LoginLimit::default(),
            streams: streams::Pool::default(),
            exports: exports::Exports::new(data_dir.join("exports")),
            alarm_workers: Arc::default(),
            health: health::Health::default(),
            push,
            talk: talk::Manager::default(),
            secure_cookies,
            browser_telemetry: telemetry::BrowserConfig::from_env(),
        }
    }

    pub fn serve(self, server: Server) -> io::Result<()> {
        self.serve_until(server, &AtomicBool::new(false))
    }

    pub fn serve_until(self, server: Server, stopping: &AtomicBool) -> io::Result<()> {
        let gateway = Arc::new(self);
        let health = health::Health::start(&gateway)?;
        let workers = Arc::new(AtomicUsize::new(0));
        let maintenance_interval = Duration::from_secs(5);
        let mut last_maintenance = Instant::now();
        while !stopping.load(Ordering::Acquire) {
            let request = server.recv_timeout(Duration::from_millis(250))?;
            if stopping.load(Ordering::Acquire) {
                break;
            }
            if request.is_some() || last_maintenance.elapsed() >= maintenance_interval {
                gateway.maintain();
                last_maintenance = Instant::now();
            }
            let Some(request) = request else {
                continue;
            };
            if workers.fetch_add(1, Ordering::Relaxed) >= 64 {
                workers.fetch_sub(1, Ordering::Relaxed);
                telemetry::capture_http_error("gateway capacity", 503);
                let _ = request.respond(tiny_http::Response::empty(503));
                continue;
            }
            let worker = Worker(Arc::clone(&workers));
            let gateway = Arc::clone(&gateway);
            thread::Builder::new().spawn(move || {
                let _worker = worker;
                gateway.handle(request);
            })?;
        }
        drop(health);
        drop(server);
        // Streaming responses can outlive shutdown. Give workers a bounded window
        // to finish before the Sentry guard drains and closes the transport.
        let deadline = Instant::now() + Duration::from_secs(2);
        while workers.load(Ordering::Acquire) != 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }

    fn maintain(&self) {
        self.streams.reap();
        self.sessions.reap();
        self.login_limit.reap();
    }

    pub fn handle(&self, mut request: Request) {
        let response = telemetry::trace_request(&mut request, |request| {
            self.route(request).unwrap_or_else(api::ApiError::response)
        });
        let _ = request.respond(response);
    }
}

struct Worker(Arc<AtomicUsize>);

impl Drop for Worker {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}
