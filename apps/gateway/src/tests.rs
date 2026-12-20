use std::io::{BufRead, BufReader, Read};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde_json::{Value, json};
use tiny_http::Server;
use ureq::{Agent, http::Response};
use vms_domain::{Role, User};
use vms_security::MemorySecretStore;
use vms_storage::Database;

use super::*;

const ACCOUNT: &str = "Admin-Password1";

struct Fixture {
    address: String,
    app: AppService,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    http: Agent,
}

impl Fixture {
    fn new() -> Self {
        let db = Database::open_in_memory().unwrap();
        let app = AppService::new(db, Arc::new(MemorySecretStore::default()));
        let gateway = Arc::new(Gateway::new(app.isolated_session(), false));
        let server = Server::http("127.0.0.1:0").unwrap();
        let address = format!("http://{}", server.server_addr());
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let worker = thread::spawn(move || {
            while !stopped.load(Ordering::Relaxed) {
                if let Some(request) = server.recv_timeout(Duration::from_millis(50)).unwrap() {
                    let gateway = Arc::clone(&gateway);
                    thread::spawn(move || gateway.handle(request));
                }
            }
        });
        let http = Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(10)))
            .build()
            .into();
        Self {
            address,
            app,
            stop,
            worker: Some(worker),
            http,
        }
    }

    fn get(&self, path: &str, cookie: &str) -> Response<ureq::Body> {
        self.http
            .get(format!("{}{path}", self.address))
            .header("Cookie", cookie)
            .call()
            .unwrap()
    }

    fn bearer(&self, path: &str, token: &str) -> Response<ureq::Body> {
        self.http
            .get(format!("{}{path}", self.address))
            .header("Authorization", format!("Bearer {token}"))
            .call()
            .unwrap()
    }

    fn post(&self, path: &str, data: Value, cookie: &str) -> Response<ureq::Body> {
        self.http
            .post(format!("{}{path}", self.address))
            .header("Cookie", cookie)
            .header("Content-Type", "application/json")
            .send(data.to_string())
            .unwrap()
    }

    fn bootstrap(&self) -> Response<ureq::Body> {
        self.post(
            "/api/bootstrap",
            json!({"username":"admin","display_name":"Admin","password":ACCOUNT}),
            "",
        )
    }

    fn login(&self, username: &str, password: &str) -> Response<ureq::Body> {
        self.post(
            "/api/auth/login",
            json!({"username":username,"password":password}),
            "",
        )
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            worker.join().unwrap();
        }
    }
}

fn body(mut response: Response<ureq::Body>, status: u16) -> Value {
    assert_eq!(response.status().as_u16(), status);
    let raw = response.body_mut().read_to_string().unwrap();
    serde_json::from_str(&raw).unwrap()
}

fn session(response: &Response<ureq::Body>) -> &str {
    let cookie = response
        .headers()
        .get("Set-Cookie")
        .unwrap()
        .to_str()
        .unwrap();
    assert!(cookie.contains("HttpOnly; SameSite=Lax; Path=/; Max-Age=43200"));
    cookie.split(';').next().unwrap()
}

#[test]
fn bootstrap_only_accepts_loopback_peers() {
    use tiny_http::{Header, Method, TestRequest};

    let f = Fixture::new();
    let gateway = Gateway::new(f.app.isolated_session(), false);
    let request = |addr: &str| {
        TestRequest::new()
            .with_method(Method::Post)
            .with_path("/api/bootstrap")
            .with_remote_addr(addr.parse().unwrap())
            .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
            .with_header(Header::from_bytes("X-Forwarded-For", "127.0.0.1").unwrap())
            .with_body(
                r#"{"username":"admin","display_name":"Admin","password":"Admin-Password1"}"#,
            )
            .into()
    };
    let denied = gateway
        .route(&mut request("192.0.2.10:2000"))
        .err()
        .unwrap();
    assert_eq!(denied.response().status_code().0, 403);
    assert!(f.app.needs_bootstrap().unwrap());
    assert_eq!(
        gateway
            .route(&mut request("[::1]:2000"))
            .ok()
            .unwrap()
            .status_code()
            .0,
        201
    );
}

#[test]
fn sign_in_rate_limit_is_per_ip_expires_and_resets_on_success() {
    let limit = auth::LoginLimit::default();
    let now = std::time::Instant::now();
    let client = "192.0.2.10".parse().unwrap();
    let other = "192.0.2.11".parse().unwrap();
    for _ in 0..10 {
        assert!(limit.reserve(client, now).is_some());
    }
    assert!(limit.reserve(client, now).is_none());
    assert!(limit.reserve(other, now).is_some());
    assert!(
        limit
            .reserve(client, now + Duration::from_secs(60))
            .is_some()
    );
    let f = Fixture::new();
    assert_eq!(f.bootstrap().status(), 201);
    for _ in 0..9 {
        assert_eq!(f.login("missing", "wrong password").status(), 401);
    }
    assert_eq!(f.login("admin", ACCOUNT).status(), 200);
    for _ in 0..10 {
        assert_eq!(f.login("missing", "wrong password").status(), 401);
    }
    assert_eq!(f.login("admin", ACCOUNT).status(), 429);
}

#[test]
fn health_bootstrap_login_and_logout_isolate_users() {
    let f = Fixture::new();
    let health = body(f.get("/api/health", ""), 200);
    assert_eq!(health["status"], "ok");
    assert_eq!(health["needs_bootstrap"], true);
    assert_eq!(health["authenticated"], false);
    assert!(health["user"].is_null());
    assert_eq!(f.get("/api/sites", "").status(), 401);
    let cross_site = f
        .http
        .post(format!("{}/api/bootstrap", f.address))
        .header("Content-Type", "application/json")
        .header("Origin", "https://elsewhere.example")
        .send(json!({"username":"admin","display_name":"Admin","password":ACCOUNT}).to_string())
        .unwrap();
    assert_eq!(cross_site.status(), 403);
    let response = f.bootstrap();
    assert_eq!(response.status(), 201);
    let cookie = session(&response).to_owned();
    let token = cookie.split_once('=').unwrap().1;
    assert_eq!(hex::decode(token).unwrap().len(), 32);
    assert_eq!(f.bootstrap().status(), 409);
    let health = body(f.bearer("/api/health", token), 200);
    assert_eq!(health["needs_bootstrap"], false);
    assert_eq!(health["authenticated"], true);
    assert_eq!(health["user"]["username"], "admin");
    assert_eq!(f.login("admin", "wrong password").status(), 401);
    let second = f.login("admin", ACCOUNT);
    assert_eq!(second.status(), 200);
    let second_cookie = session(&second);
    assert_ne!(second_cookie, cookie);

    f.app.login("admin", ACCOUNT).unwrap();
    let viewer = User::new("viewer", "Viewer", Role::Operator).unwrap();
    f.app.create_user(&viewer, "Viewer-Password2", &[]).unwrap();
    let viewer_response = f.login("viewer", "Viewer-Password2");
    assert_eq!(viewer_response.status(), 200);
    let viewer_cookie = session(&viewer_response);
    let site = json!({"name":"Office","timezone":"Asia/Jakarta"});
    assert_eq!(
        f.post("/api/sites", site.clone(), viewer_cookie).status(),
        403
    );
    assert_eq!(f.post("/api/sites", site, &cookie).status(), 201);
    assert_eq!(body(f.get("/api/sites", viewer_cookie), 200), json!([]));

    let logout = f.post("/api/auth/logout", Value::Null, &cookie);
    assert_eq!(logout.status(), 204);
    assert!(
        logout
            .headers()
            .get("Set-Cookie")
            .unwrap()
            .to_str()
            .unwrap()
            .contains("Max-Age=0")
    );
    assert_eq!(f.bearer("/api/sites", token).status(), 401);
    assert_eq!(f.get("/api/sites", second_cookie).status(), 200);
}

#[test]
fn sites_devices_and_channels_normal_empty_and_invalid() {
    let f = Fixture::new();
    let login = f.bootstrap();
    let cookie = session(&login);
    for path in ["/api/sites", "/api/devices", "/api/channels"] {
        assert_eq!(body(f.get(path, cookie), 200), json!([]));
    }
    assert_eq!(
        f.post(
            "/api/sites",
            json!({"name":"Office", "timezone":"Unknown/Nowhere"}),
            cookie
        )
        .status(),
        400
    );
    let site = body(
        f.post(
            "/api/sites",
            json!({"name":"Office", "timezone":"Asia/Jakarta"}),
            cookie,
        ),
        201,
    );
    assert_eq!(body(f.get("/api/sites", cookie), 200), json!([site]));
    let mut camera = json!({
        "site_id":site["id"], "name":"Entrance", "brand":"generic_rtsp",
        "mode":"local", "host":"127.0.0.1", "rtsp_port":8554, "live_path":"/live/main",
    });
    let lookup = body(f.post("/api/devices/test", camera.clone(), cookie), 200);
    assert_eq!(lookup["rtsp"], "NotChecked");
    assert_eq!(lookup["channels"][0]["name"], "Entrance");
    camera["live_path"] = json!("rtsp://127.0.0.1/bad");
    assert_eq!(f.post("/api/devices", camera.clone(), cookie).status(), 400);
    camera["live_path"] = json!("/live/main");
    let saved = body(f.post("/api/devices", camera.clone(), cookie), 201);
    assert_eq!(saved["channels"][0]["live_path_override"], "/live/main");
    assert_eq!(f.post("/api/devices", camera, cookie).status(), 400);
    let devices = body(f.get("/api/devices", cookie), 200);
    assert_eq!(devices, json!([saved["device"]]));
    assert!(devices[0].get("credential_ref").is_none());
    let channels = body(f.get("/api/channels", cookie), 200);
    let id = channels[0]["id"].as_str().unwrap();
    assert_eq!(channels[0]["device_name"], "Entrance");
    assert_eq!(channels[0]["site_name"], "Office");
    assert_eq!(channels[0]["brand"], "generic_rtsp");
    assert_eq!(
        channels[0]["capabilities"],
        json!({"live": true,"snapshot": true,"ptz": false,"recordings": false})
    );
    let status = format!("/api/channels/{id}/status");
    assert_eq!(body(f.get(&status, cookie), 200)["state"], "Idle");
    assert_eq!(f.get(&(status + "?quality=bad"), cookie).status(), 400);
    assert_eq!(
        f.get(&format!("/api/channels/{id}/recordings"), cookie)
            .status(),
        400
    );
    let unsupported = format!(
        "/api/channels/{id}/recordings?start=2026-01-02T10%3A00%3A00%2B07%3A00&end=2026-01-02T04%3A00%3A00Z"
    );
    assert!(
        body(f.get(&unsupported, cookie), 400)["error"]
            .as_str()
            .unwrap()
            .contains("not supported")
    );
    let device_id = devices[0]["id"].as_str().unwrap();
    let deleted = f
        .http
        .delete(format!("{}/api/devices/{device_id}", f.address))
        .header("Cookie", cookie)
        .call()
        .unwrap();
    assert_eq!(deleted.status(), 204);
    assert_eq!(body(f.get("/api/channels", cookie), 200), json!([]));
}

#[test]
fn same_host_rtsp_cameras_are_distinguished_by_video_port() {
    let f = Fixture::new();
    let login = f.bootstrap();
    let cookie = session(&login);
    let site = body(
        f.post(
            "/api/sites",
            json!({"name":"Office","timezone":"UTC"}),
            cookie,
        ),
        201,
    );
    let mut camera = json!({
        "site_id":site["id"], "name":"Entrance", "brand":"generic_rtsp",
        "mode":"local", "host":"127.0.0.1", "rtsp_port":8554, "live_path":"/live/main",
    });
    assert_eq!(f.post("/api/devices", camera.clone(), cookie).status(), 201);
    camera["rtsp_port"] = json!(8555);
    camera["name"] = json!("Back door");
    assert_eq!(f.post("/api/devices", camera.clone(), cookie).status(), 201);
    assert_eq!(f.post("/api/devices", camera, cookie).status(), 400);
}

#[test]
fn full_pool_evicts_the_least_recently_used_idle_slot_first() {
    let pool = streams::Pool::default();
    let now = std::time::Instant::now();
    let key = || (vms_domain::ChannelId::new(), vms_domain::StreamQuality::Sub);
    let active = pool.slot(key(), now);
    let idle_key = key();
    let idle = Arc::downgrade(&pool.slot(idle_key, now + Duration::from_secs(1)));
    let next_key = key();
    let next = Arc::downgrade(&pool.slot(next_key.clone(), now + Duration::from_secs(2)));
    for _ in 3..streams::MAX_STREAMS {
        drop(pool.slot(key(), now + Duration::from_secs(3)));
    }
    drop(pool.slot(key(), now + Duration::from_secs(4)));
    assert!(idle.upgrade().is_none());
    assert!(next.upgrade().is_some());
    assert_eq!(Arc::strong_count(&active), 2);
    drop(pool.slot(next_key, now + Duration::from_secs(5)));
    drop(pool.slot(key(), now + Duration::from_secs(6)));
    assert!(
        next.upgrade().is_some(),
        "recently used slot must not be evicted"
    );
}

#[test]
fn serves_public_html_manifest_and_icon() {
    let f = Fixture::new();
    let mut html = f.get("/", "");
    assert_eq!(html.status(), 200);
    assert_eq!(html.headers()["content-type"], "text/html; charset=utf-8");
    assert!(
        html.body_mut()
            .read_to_string()
            .unwrap()
            .contains("id=\"wall\"")
    );
    let manifest = f.get("/manifest.webmanifest", "");
    assert_eq!(
        manifest.headers()["content-type"],
        "application/manifest+json"
    );
    let manifest = body(manifest, 200);
    assert_eq!(manifest["name"], "Unified VMS");
    assert_eq!(manifest["display"], "standalone");
    assert_eq!(
        f.get(manifest["icons"][0]["src"].as_str().unwrap(), "")
            .status(),
        200
    );
    assert_eq!(f.get("/missing", "").status(), 404);
}

#[test]
fn streams_simulated_camera_and_shares_session_with_snapshot() {
    let simulator = vms_simulator::SimServer::start(&vms_simulator::SimConfig {
        port: 0,
        cameras: 1,
        width: 320,
        height: 180,
        ..Default::default()
    })
    .unwrap();
    vms_media::init().unwrap();
    let f = Fixture::new();
    let login = f.bootstrap();
    let cookie = session(&login);
    let site = body(
        f.post(
            "/api/sites",
            json!({"name":"Simulator","timezone":"UTC"}),
            cookie,
        ),
        201,
    );
    let camera = body(f.post("/api/devices", json!({
        "site_id":site["id"], "name":"Entrance", "brand":"generic_rtsp", "mode":"local",
        "host":"127.0.0.1", "rtsp_port":simulator.port, "live_path":"/ch1/main", "sub_path":"/ch1/sub"
    }), cookie), 201);
    let id = camera["channels"][0]["id"].as_str().unwrap();
    let path = |operation| format!("/api/channels/{id}/{operation}?quality=sub");
    assert_eq!(f.get(&path("stream.mjpeg"), "").status(), 401);
    let mut stream = f.get(&path("stream.mjpeg"), cookie);
    assert_eq!(stream.status(), 200);
    assert_eq!(
        stream.headers()["content-type"],
        "multipart/x-mixed-replace; boundary=uvmsframe"
    );
    let mut mjpeg = BufReader::new(stream.body_mut().as_reader());
    let mut first = String::new();
    mjpeg.read_line(&mut first).unwrap();
    assert_eq!(first, "--uvmsframe\r\n");
    first.clear();
    mjpeg.read_line(&mut first).unwrap();
    assert_eq!(first, "Content-Type: image/jpeg\r\n");
    let mut snapshot = f.get(&path("snapshot.jpg"), cookie);
    assert_eq!(snapshot.status(), 200);
    assert_eq!(snapshot.headers()["content-type"], "image/jpeg");
    let mut magic = [0; 2];
    snapshot
        .body_mut()
        .as_reader()
        .read_exact(&mut magic)
        .unwrap();
    assert_eq!(magic, [0xff, 0xd8]);
    let mut preview = f.get(&(path("stream.mjpeg") + "&frames=1"), cookie);
    assert_eq!(preview.status(), 200);
    let mut bytes = Vec::new();
    preview
        .body_mut()
        .as_reader()
        .read_to_end(&mut bytes)
        .unwrap();
    assert!(bytes.starts_with(b"--uvmsframe\r\n"));
    assert!(bytes.ends_with(b"--uvmsframe--\r\n"));
    let status = body(f.get(&path("status"), cookie), 200);
    assert_eq!(status["state"], "Playing");
    assert_eq!(status["stats"]["connects"], 1);

    // An edit made outside the gateway must invalidate the existing pooled sub stream.
    drop(stream);
    f.app.login("admin", ACCOUNT).unwrap();
    let mut channel: vms_domain::Channel =
        serde_json::from_value(camera["channels"][0].clone()).unwrap();
    channel.sub_path_override = Some("/ch1/main".into());
    f.app.save_channel(&channel).unwrap();
    let response = f.get(&(path("stream.mjpeg") + "&frames=1"), cookie);
    let replaced = body(f.get(&path("status"), cookie), 200);
    assert_eq!(response.status(), 200, "live session: {replaced}");
    assert_eq!(replaced["state"], "Playing");
    assert_eq!(replaced["stats"]["width"], 320);
}
