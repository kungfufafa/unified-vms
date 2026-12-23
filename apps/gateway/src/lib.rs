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
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tiny_http::{ListenAddr, Request, Server};
use vms_application::AppService;

/// Which listener accepted a request. Only the listener is trusted: a header or the peer
/// address can't tell a tunnelled request apart, since the Site Link agent connects from
/// loopback too.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Origin {
    /// The `--listen` listener: every API request needs a sign-in.
    Direct,
    /// The [`SiteLinkListener`]: a request without a sign-in is served as the read-only owner.
    SiteLink,
}

/// The listener the Site Link agent forwards tunnelled connections to. It binds only a
/// loopback address, so nothing off this machine reaches it: the internet's trust boundary
/// stays at the hub, which admits only the owner. A process on this machine can reach it too,
/// and gets the same read-only view of the cameras.
pub struct SiteLinkListener(Server);

impl SiteLinkListener {
    pub fn bind(address: &str) -> io::Result<Self> {
        let address = address
            .parse::<SocketAddr>()
            .ok()
            .filter(|address| address.ip().is_loopback())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "the Site Link listener needs a loopback address such as 127.0.0.1:8090",
                )
            })?;
        Server::http(address).map(Self).map_err(io::Error::other)
    }

    pub fn server_addr(&self) -> ListenAddr {
        self.0.server_addr()
    }
}

pub struct Gateway {
    app: AppService,
    sessions: auth::Sessions,
    /// Served to [`Origin::SiteLink`] requests that carry no session.
    read_only_owner: Arc<auth::SessionInfo>,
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
            read_only_owner: Arc::new(auth::SessionInfo::read_only_owner(&app)),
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
        self.serve_until(server, None, &AtomicBool::new(false))
    }

    /// Serves `server` and, when given, `site_link` until `stopping` is set or either
    /// listener fails.
    pub fn serve_until(
        self,
        server: Server,
        site_link: Option<SiteLinkListener>,
        stopping: &AtomicBool,
    ) -> io::Result<()> {
        let gateway = Arc::new(self);
        let health = health::Health::start(&gateway)?;
        let workers = Arc::new(AtomicUsize::new(0));
        let done = AtomicBool::new(false);
        let halted = || stopping.load(Ordering::Acquire) || done.load(Ordering::Acquire);
        let serve = |server: &Server, origin| {
            let served = gateway.accept(server, origin, &workers, &halted);
            done.store(true, Ordering::Release);
            served
        };
        let served = thread::scope(|scope| {
            let site_link = match &site_link {
                Some(SiteLinkListener(server)) => Some(
                    thread::Builder::new()
                        .name("gateway-site-link".into())
                        .spawn_scoped(scope, || serve(server, Origin::SiteLink))?,
                ),
                None => None,
            };
            let direct = serve(&server, Origin::Direct);
            let site_link = site_link.map_or(Ok(()), |listener| {
                listener
                    .join()
                    .unwrap_or_else(|_| Err(io::Error::other("the Site Link listener panicked")))
            });
            direct.and(site_link)
        });
        drop(health);
        drop(server);
        drop(site_link);
        // Streaming responses can outlive shutdown. Give workers a bounded window
        // to finish before the Sentry guard drains and closes the transport.
        let deadline = Instant::now() + Duration::from_secs(2);
        while workers.load(Ordering::Acquire) != 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        served
    }

    fn accept(
        self: &Arc<Self>,
        server: &Server,
        origin: Origin,
        workers: &Arc<AtomicUsize>,
        halted: &impl Fn() -> bool,
    ) -> io::Result<()> {
        let maintenance_interval = Duration::from_secs(5);
        let mut last_maintenance = Instant::now();
        while !halted() {
            let request = server.recv_timeout(Duration::from_millis(250))?;
            if halted() {
                break;
            }
            if request.is_some() || last_maintenance.elapsed() >= maintenance_interval {
                self.maintain();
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
            let worker = Worker(Arc::clone(workers));
            let gateway = Arc::clone(self);
            thread::Builder::new().spawn(move || {
                let _worker = worker;
                gateway.handle_from(request, origin);
            })?;
        }
        Ok(())
    }

    fn maintain(&self) {
        self.streams.reap();
        self.sessions.reap();
        self.login_limit.reap();
    }

    pub fn handle(&self, request: Request) {
        self.handle_from(request, Origin::Direct);
    }

    fn handle_from(&self, mut request: Request, origin: Origin) {
        let response = telemetry::trace_request(&mut request, |request| {
            self.route(request, origin)
                .unwrap_or_else(api::ApiError::response)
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
