#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

mod api;
mod auth;
mod streams;
#[cfg(test)]
mod tests;
mod web;

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use tiny_http::{Request, Server};
use vms_application::AppService;

pub struct Gateway {
    app: AppService,
    sessions: auth::Sessions,
    login_limit: auth::LoginLimit,
    streams: streams::Pool,
    secure_cookies: bool,
}

impl Gateway {
    pub fn new(app: AppService, secure_cookies: bool) -> Self {
        Self {
            app,
            sessions: auth::Sessions::default(),
            login_limit: auth::LoginLimit::default(),
            streams: streams::Pool::default(),
            secure_cookies,
        }
    }

    pub fn serve(self, server: Server) -> io::Result<()> {
        let gateway = Arc::new(self);
        let workers = Arc::new(AtomicUsize::new(0));
        loop {
            let Some(request) = server.recv_timeout(Duration::from_secs(5))? else {
                gateway.maintain();
                continue;
            };
            gateway.maintain();
            if workers.fetch_add(1, Ordering::Relaxed) >= 64 {
                workers.fetch_sub(1, Ordering::Relaxed);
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
    }

    fn maintain(&self) {
        self.streams.reap();
        self.sessions.reap();
        self.login_limit.reap();
    }

    pub fn handle(&self, mut request: Request) {
        let response = self
            .route(&mut request)
            .unwrap_or_else(api::ApiError::response);
        let _ = request.respond(response);
    }
}

struct Worker(Arc<AtomicUsize>);

impl Drop for Worker {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}
