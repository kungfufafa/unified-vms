use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde_json::{Value, json};
use tiny_http::Server;
use ureq::{Agent, http::Response};
use vms_domain::{Channel, Device, Role, Site, TimeRange, User, Vendor};
use vms_security::MemorySecretStore;
use vms_storage::{Database, ExportJob, ExportState};

use super::*;

const ACCOUNT: &str = "Admin-Password1";

#[test]
fn diagnostics_download_is_authorized_audited_and_sanitized() {
    use tracing_subscriber::prelude::*;
    use vms_security::DeviceCredential;

    let journal = vms_diagnostics::Journal::default();
    tracing::subscriber::with_default(tracing_subscriber::registry().with(journal.layer()), || {
        tracing::warn!(
            token = "trace-token",
            "rtsp://trace-user:trace-password@host/private-path /home/trace-home"
        );
    });
    let f = Fixture::with_diagnostics(&MemorySecretStore::default(), journal);
    let owner = f.bootstrap();
    let cookie = session(&owner).to_owned();
    let admin = cookie.as_str();
    f.app.login("admin", ACCOUNT).unwrap();
    let site = Site::new("private-site", "UTC").unwrap();
    f.app.save_site(&site).unwrap();
    let mut device = Device::new(site.id, "private-device", Vendor::Hikvision, "private-host");
    device.model = Some("private-model".into());
    device.firmware = Some("private-firmware".into());
    device.serial = Some("private-serial".into());
    let credential = DeviceCredential::new("private-user", "private-password");
    f.app.save_device(&mut device, Some(&credential)).unwrap();

    let operator = json!({ "username":"operator", "display_name":"Operator", "password":ACCOUNT, "role":"operator", "grants":[] });
    assert_eq!(f.post("/api/users", operator, admin).status(), 201);
    let login = f.login("operator", ACCOUNT);
    let op = session(&login).to_owned();
    assert_eq!(body(login, 200)["permissions"]["export_diagnostics"], false);
    assert_eq!(body(owner, 201)["permissions"]["export_diagnostics"], true);

    let path = "/api/diagnostics/export";
    assert_eq!(f.post(path, Value::Null, "").status(), 401);
    assert_eq!(f.post(path, Value::Null, &op).status(), 403);
    assert_eq!(
        f.http
            .post(format!("{}{path}", f.address))
            .header("Cookie", admin)
            .header("Origin", "https://example.invalid")
            .send_empty()
            .unwrap()
            .status(),
        403
    );
    let mut result = f.post(path, Value::Null, admin);
    assert_eq!(result.status(), 200);
    assert_eq!(result.headers()["Content-Type"], "application/json");
    assert_eq!(result.headers()["Cache-Control"], "no-store");
    assert_eq!(
        result.headers()["Content-Disposition"],
        "attachment; filename=\"unified-vms-diagnostics.json\""
    );
    let text = result.body_mut().read_to_string().unwrap();
    assert!(!text.contains("trace-"));
    assert!(!text.contains("private-"));
    assert!(!text.contains(ACCOUNT));
    assert!(!text.contains(device.credential_ref.unwrap().as_str()));
    let bundle: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(bundle["system"]["service"], "gateway");
    assert_eq!(
        bundle["devices"],
        json!([{ "vendor": "hikvision", "kind": "unknown", "count": 1 }])
    );
    assert_eq!(bundle["logs"][0]["level"], "WARN");
    let audit = body(f.get("/api/audit", admin), 200);
    let events: Vec<_> = audit
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["action"] == "diagnostics.export")
        .collect();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["outcome"], "success");
    assert_eq!(events[0]["detail"], "");
}

#[test]
fn parity_audit_filters_csv_and_verification_require_view_audit() {
    let f = Fixture::new();
    let owner = f.bootstrap();
    let admin = session(&owner);
    let op = json!({ "username":"op", "display_name":"Operator", "password":ACCOUNT, "role":"operator", "grants":[] });
    assert_eq!(f.post("/api/users", op, admin).status(), 201);
    assert_eq!(f.login("op", "wrong").status(), 401);
    let login = f.login("op", ACCOUNT);
    let op = session(&login);
    let query = "?category=sign_in&failed_only=true&q=%20OP%20";
    let rows = body(f.get(&format!("/api/audit{query}"), admin), 200);
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["action"], "auth.login");
    assert_eq!(rows[0]["outcome"], "failed");
    let mut csv = f.get(&format!("/api/audit/csv{query}"), admin);
    assert_eq!(csv.status(), 200);
    assert_eq!(csv.headers()["Content-Type"], "text/csv; charset=utf-8");
    assert!(
        csv.body_mut()
            .read_to_string()
            .unwrap()
            .contains(",auth.login,")
    );
    assert!(
        body(f.post("/api/audit/verify", Value::Null, admin), 200)["verified"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert_eq!(f.get("/api/audit", "").status(), 401);
    assert_eq!(f.get("/api/audit", op).status(), 403);
    assert_eq!(f.get("/api/audit/csv", op).status(), 403);
    assert_eq!(f.post("/api/audit/verify", Value::Null, op).status(), 403);
}

#[test]
fn parity_layouts_can_be_opened_edited_and_removed_by_their_owner() {
    let f = Fixture::new();
    let owner = f.bootstrap();
    let admin = session(&owner);
    let op = json!({ "username":"op", "display_name":"Operator", "password":ACCOUNT, "role":"operator", "grants":[] });
    let account = body(f.post("/api/users", op, admin), 201);
    let login = f.login("op", ACCOUNT);
    let op = session(&login);
    let mut layout = json!({ "name":"Lobby", "grid":"One", "slots":[null] });
    let shared = body(f.post("/api/layouts", layout.clone(), admin), 201);
    let shared_path = format!("/api/layouts/{}", shared["id"].as_str().unwrap());
    assert_eq!(f.post("/api/layouts", layout.clone(), op).status(), 403);
    assert_eq!(f.put(&shared_path, shared.clone(), op).status(), 403);
    assert_eq!(f.delete(&shared_path, op).status(), 403);
    layout["owner"] = account["id"].clone();
    assert_eq!(f.post("/api/layouts", layout.clone(), admin).status(), 403);
    let mut saved = body(f.post("/api/layouts", layout, op), 201);
    let path = format!("/api/layouts/{}", saved["id"].as_str().unwrap());
    assert_eq!(body(f.get(&path, op), 200), saved);
    assert_eq!(body(f.get("/api/layouts", admin), 200), json!([shared]));
    assert_eq!(f.get(&path, admin).status(), 404);
    saved["name"] = json!("Updated");
    assert_eq!(body(f.put(&path, saved.clone(), op), 200), saved);
    assert_eq!(f.delete(&path, op).status(), 204);
    assert_eq!(f.get(&path, op).status(), 404);
}

#[test]
fn parity_setup_preview_is_session_bound_and_discovery_rejects_operators() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    const PASSPHRASE: &str = "Kopi susu gula aren 2026";
    let source = Fixture::new();
    assert_eq!(source.bootstrap().status(), 201);
    source.app.login("admin", ACCOUNT).unwrap();
    let mut site = Site::new("Imported annex", "UTC").unwrap();
    site.set_coordinates(Some(-6.2), Some(106.84)).unwrap();
    source.app.save_site(&site).unwrap();
    let exported = source
        .app
        .export_setup(Default::default(), ACCOUNT, PASSPHRASE)
        .unwrap();
    let setup = json!({ "file": STANDARD.encode(exported.bytes), "passphrase": PASSPHRASE });

    let f = Fixture::new();
    let owner = f.bootstrap();
    let admin = session(&owner);
    let op = json!({ "username":"op", "display_name":"Operator", "password":ACCOUNT, "role":"operator", "grants":[] });
    assert_eq!(f.post("/api/users", op, admin).status(), 201);
    let login = f.login("op", ACCOUNT);
    let op = session(&login);
    assert_eq!(f.post("/api/setup/open", setup.clone(), op).status(), 403);
    assert_eq!(f.post("/api/setup/import", Value::Null, op).status(), 403);
    assert_eq!(
        f.post("/api/devices/discover", Value::Null, "").status(),
        401
    );
    assert_eq!(
        f.post("/api/devices/discover", Value::Null, op).status(),
        403
    );
    assert!(body(f.post("/api/devices/discover", Value::Null, admin), 200).is_array());

    let opened = body(f.post("/api/setup/open", setup, admin), 200);
    assert_eq!(opened["summary"]["counts"]["sites"], 1);
    assert_eq!(opened["preview"]["stats"]["sites"]["created"], 1);
    assert_eq!(body(f.get("/api/sites", admin), 200), json!([]));
    let apply = json!({ "ticket": opened["ticket"], "merge_sites_by_name": true });
    let another_session = f.login("admin", ACCOUNT);
    assert_eq!(
        f.post(
            "/api/setup/import",
            apply.clone(),
            session(&another_session)
        )
        .status(),
        409
    );
    assert_eq!(
        body(f.post("/api/setup/import", apply.clone(), admin), 200)["stats"]["sites"]["created"],
        1
    );
    assert_eq!(f.post("/api/setup/import", apply, admin).status(), 409);
    assert_eq!(
        body(f.get("/api/sites", admin), 200)[0]["name"],
        "Imported annex"
    );
    let imported = body(f.get("/api/sites", admin), 200);
    assert_eq!(imported[0]["latitude"], -6.2);
    assert_eq!(imported[0]["longitude"], 106.84);
    let camera = f.add_channel(Vendor::GenericRtsp);
    assert_eq!(
        f.post(
            &format!("/api/devices/{}/probe", camera.device_id),
            Value::Null,
            op
        )
        .status(),
        403
    );
}

struct Fixture {
    address: String,
    app: AppService,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    http: Agent,
    data_dir: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        Self::with_push_secrets(&MemorySecretStore::default())
    }

    fn with_push_secrets(secrets: &dyn vms_security::SecretStore) -> Self {
        Self::with_diagnostics(secrets, vms_diagnostics::Journal::default())
    }

    fn with_telemetry(
        secrets: &dyn vms_security::SecretStore,
        browser_telemetry: Option<telemetry::BrowserConfig>,
    ) -> Self {
        Self::with_config(
            secrets,
            vms_diagnostics::Journal::default(),
            browser_telemetry,
            |app| app,
        )
    }

    fn with_diagnostics(
        secrets: &dyn vms_security::SecretStore,
        journal: vms_diagnostics::Journal,
    ) -> Self {
        Self::with_config(secrets, journal, None, |app| app)
    }

    /// A gateway whose EZVIZ sign-in reaches only the synthetic service on `port`.
    fn with_ezviz(port: u16) -> Self {
        let connector = vms_application::EzvizFamilyConnector::on_loopback(
            vms_domain::AccountProvider::Ezviz,
            port,
        );
        Self::with_config(
            &MemorySecretStore::default(),
            vms_diagnostics::Journal::default(),
            None,
            |app| app.with_account_connector(Arc::new(connector)),
        )
    }

    fn with_config(
        secrets: &dyn vms_security::SecretStore,
        journal: vms_diagnostics::Journal,
        browser_telemetry: Option<telemetry::BrowserConfig>,
        prepare: impl FnOnce(AppService) -> AppService,
    ) -> Self {
        let data_dir = std::env::temp_dir().join(format!("uvms-gateway-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&data_dir).unwrap();
        let db = Database::open(data_dir.join("vms.sqlite3")).unwrap();
        let app = prepare(
            AppService::new(db, Arc::new(MemorySecretStore::default())).with_diagnostics(journal),
        );
        let mut gateway = Gateway::new(app.isolated_session(), false, &data_dir, secrets);
        gateway.browser_telemetry = browser_telemetry;
        let gateway = Arc::new(gateway);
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
            // Only a guard against a hang. A busy machine needs more than 10 s for an export.
            .timeout_global(Some(Duration::from_secs(60)))
            .build()
            .into();
        Self {
            address,
            app,
            stop,
            worker: Some(worker),
            http,
            data_dir,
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

    fn put(&self, path: &str, data: Value, cookie: &str) -> Response<ureq::Body> {
        self.http
            .put(format!("{}{path}", self.address))
            .header("Cookie", cookie)
            .header("Content-Type", "application/json")
            .send(data.to_string())
            .unwrap()
    }

    fn delete(&self, path: &str, cookie: &str) -> Response<ureq::Body> {
        self.http
            .delete(format!("{}{path}", self.address))
            .header("Cookie", cookie)
            .call()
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

    fn add_channel(&self, vendor: Vendor) -> Channel {
        let db = Database::open(self.data_dir.join("vms.sqlite3")).unwrap();
        let site = Site::new(format!("{} test site", vendor.as_str()), "UTC").unwrap();
        db.upsert_site(&site).unwrap();
        let host = if vendor == Vendor::GenericRtsp {
            "127.0.0.2"
        } else if vendor.uses_account() {
            "SIMQ10000001"
        } else {
            "127.0.0.1"
        };
        let mut device = Device::new(site.id, "Test recorder", vendor, host);
        device.http_port = 1;
        device.rtsp_port = 1;
        db.upsert_device(&device).unwrap();
        let channel = Channel::new(device.id, 1, "Test camera").unwrap();
        db.upsert_channel(&channel).unwrap();
        channel
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            worker.join().unwrap();
        }
        let _ = std::fs::remove_dir_all(&self.data_dir);
    }
}

fn body(mut response: Response<ureq::Body>, status: u16) -> Value {
    let raw = response.body_mut().read_to_string().unwrap();
    assert_eq!(response.status().as_u16(), status, "{raw}");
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
fn catalog_edits_and_removals_are_scoped_and_validate_existing_records() {
    let f = Fixture::new();
    let anonymous = body(f.get("/api/health", ""), 200);
    assert!(anonymous.get("permissions").is_none());
    let bootstrap = f.bootstrap();
    let admin = session(&bootstrap).to_string();
    let all = json!({
        "manage_users": true, "manage_devices": true, "view_audit": true,
        "manage_shared_layouts": true, "import_setup": true, "discover_devices": true,
        "export_diagnostics": true
    });
    assert_eq!(body(bootstrap, 201)["permissions"], all);
    assert_eq!(body(f.get("/api/health", &admin), 200)["permissions"], all);

    let channel = f.add_channel(Vendor::GenericRtsp);
    let device = &body(f.get("/api/devices", &admin), 200)[0];
    let site_id = device["site_id"].as_str().unwrap();
    let site_path = format!("/api/sites/{site_id}");
    let device_path = format!("/api/devices/{}", channel.device_id);
    let rename = json!({"name":" Renamed site ", "timezone":"Asia/Jakarta"});
    let edited = body(f.put(&site_path, rename.clone(), &admin), 200);
    assert_eq!(edited["id"], site_id);
    assert_eq!(edited["name"], "Renamed site");
    assert_eq!(edited["timezone"], "Asia/Jakarta");
    assert_eq!(f.delete(&site_path, &admin).status(), 400);
    assert_eq!(
        f.put(&site_path, json!({"name":"Site","timezone":"bad"}), &admin)
            .status(),
        400
    );

    let edit = json!({
        "site_id":site_id, "name":" Updated recorder ", "host":"127.0.0.3",
        "rtsp_port":8554, "http_port":1234, "https":false
    });
    let result = body(f.put(&device_path, edit.clone(), &admin), 200);
    assert_eq!(result["device"]["id"], channel.device_id.as_str());
    assert_eq!(result["device"]["name"], "Updated recorder");
    assert_eq!(result["device"]["vendor"], "generic_rtsp");
    assert_eq!(result["device"]["http_port"], 1234);
    assert_eq!(result["device"]["rtsp_port"], 8554);
    assert_eq!(result["channels"][0]["id"], channel.id.as_str());

    let mut replace = edit.clone();
    replace["username"] = json!("camera-user");
    for empty in [replace.clone(), {
        let mut with_empty_password = replace.clone();
        with_empty_password["password"] = json!("");
        with_empty_password
    }] {
        assert_eq!(
            body(f.put(&device_path, empty, &admin), 400)["error"],
            "A password is required with a username."
        );
    }
    replace["password"] = json!(ACCOUNT);
    let replacement = body(f.put(&device_path, replace, &admin), 200);
    assert!(replacement["device"].get("credential_ref").is_none());
    assert!(replacement["device"].get("password").is_none());
    let mut rotate = edit.clone();
    rotate["username"] = json!(" ");
    rotate["password"] = json!("New camera password");
    assert_eq!(f.put(&device_path, rotate, &admin).status(), 200);
    f.app.login("admin", ACCOUNT).unwrap();
    assert_eq!(
        f.app
            .device_username(&channel.device_id)
            .unwrap()
            .as_deref(),
        Some("camera-user")
    );
    let mut moved = edit.clone();
    moved["host"] = json!("127.0.0.4");
    assert_eq!(f.put(&device_path, moved.clone(), &admin).status(), 400);
    moved["clear_credential"] = json!(true);
    assert_eq!(
        body(f.put(&device_path, moved, &admin), 200)["device"]["host"],
        "127.0.0.4"
    );

    let operator = json!({
        "username":"op", "display_name":"Operator", "password":ACCOUNT, "role":"operator",
        "grants":[{"site_id":site_id, "action":"view_live"}]
    });
    assert_eq!(f.post("/api/users", operator, &admin).status(), 201);
    let login = f.login("op", ACCOUNT);
    let op = session(&login).to_string();
    assert_eq!(
        body(login, 200)["permissions"],
        json!({
            "manage_users": false, "manage_devices": false, "view_audit": false,
            "manage_shared_layouts": false, "import_setup": false, "discover_devices": false,
            "export_diagnostics": false
        })
    );
    assert_eq!(f.put(&site_path, rename.clone(), &op).status(), 403);
    assert_eq!(f.delete(&site_path, &op).status(), 403);
    assert_eq!(f.put(&device_path, edit.clone(), &op).status(), 403);
    assert_eq!(f.delete(&device_path, &op).status(), 403);
    assert_eq!(f.get("/api/users", &op).status(), 403);
    assert_eq!(f.post("/api/users", json!({}), &op).status(), 403);
    assert_eq!(
        f.put(
            &format!("/api/users/{}", vms_domain::UserId::new()),
            json!({}),
            &op
        )
        .status(),
        403
    );
    assert_eq!(
        f.post(
            &format!("/api/users/{}/password", vms_domain::UserId::new()),
            json!({}),
            &op
        )
        .status(),
        403
    );

    assert_eq!(f.delete(&device_path, &admin).status(), 204);
    assert_eq!(f.put(&device_path, edit, &admin).status(), 404);
    assert_eq!(f.delete(&site_path, &admin).status(), 204);
    assert_eq!(f.put(&site_path, rename, &admin).status(), 404);
    assert_eq!(body(f.get("/api/sites", &admin), 200), json!([]));
    assert_eq!(body(f.get("/api/devices", &admin), 200), json!([]));
}

#[test]
fn device_address_edit_keeps_capabilities_and_serial_without_probing() {
    use vms_domain::{CapabilityKind, CapabilityRecord, CapabilitySet, CapabilityStatus};

    let f = Fixture::new();
    let login = f.bootstrap();
    let cookie = session(&login);
    let channel = f.add_channel(Vendor::Hikvision);
    let mut db = Database::open(f.data_dir.join("vms.sqlite3")).unwrap();
    let mut device = db.device(&channel.device_id).unwrap();
    device.serial = Some("saved-recorder-serial".into());
    db.upsert_device(&device).unwrap();
    db.replace_capabilities(
        &device.id,
        &CapabilitySet::new(vec![CapabilityRecord::new(
            CapabilityKind::Ptz,
            CapabilityStatus::Supported,
            "fixture",
            chrono::Utc::now(),
        )]),
    )
    .unwrap();
    let ptz = || body(f.get("/api/channels", cookie), 200)[0]["capabilities"]["ptz"].clone();
    let recorder = Server::http("127.0.0.1:0").unwrap();
    let port = recorder.server_addr().to_ip().unwrap().port();
    assert_eq!(ptz(), true);
    let edit = f.put(
        &format!("/api/devices/{}", device.id),
        json!({
            "site_id": device.site_id,
            "name": device.name,
            "host": device.host,
            "http_port": port,
            "https": false,
            "username": "camera-user",
            "password": "fixture-password",
        }),
        cookie,
    );
    assert_eq!(edit.status(), 200);
    assert!(recorder.try_recv().unwrap().is_none());
    assert_eq!(ptz(), true);
    let saved = db.device(&device.id).unwrap();
    assert_eq!(saved.http_port, port);
    assert_eq!(saved.serial, device.serial);
}

#[test]
fn ezviz_address_edit_refreshes_paths_after_save_and_keeps_them_on_failure() {
    let simulator = vms_simulator::SimServer::start(&vms_simulator::SimConfig {
        port: 0,
        cameras: 1,
        width: 320,
        height: 180,
        credentials: Some(("admin".into(), "SIMCODE".into())),
        ..Default::default()
    })
    .unwrap();
    let f = Fixture::new();
    let login = f.bootstrap();
    let cookie = session(&login);
    let mut channel = f.add_channel(Vendor::Ezviz);
    channel.live_path_override = Some("/old/main".into());
    channel.sub_path_override = Some("/old/sub".into());
    let db = Database::open(f.data_dir.join("vms.sqlite3")).unwrap();
    db.upsert_channel(&channel).unwrap();
    let mut device = db.device(&channel.device_id).unwrap();
    device.serial = Some("saved-camera".into());
    db.upsert_device(&device).unwrap();
    let edit = |port, password| {
        body(
            f.put(
                &format!("/api/devices/{}", device.id),
                json!({
                    "site_id": device.site_id, "name": device.name, "host": device.host,
                    "rtsp_port": port, "https": false, "username": "admin", "password": password,
                }),
                cookie,
            ),
            200,
        )
    };
    let failed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let failed_port = failed.local_addr().unwrap().port();
    drop(failed);
    edit(failed_port, "OLDCODE");
    assert_eq!(db.device(&device.id).unwrap().rtsp_port, failed_port);
    assert_eq!(db.channels(&device.id).unwrap(), vec![channel.clone()]);

    let response = edit(simulator.port, "SIMCODE");
    let live = response["channels"][0]["live_path_override"]
        .as_str()
        .unwrap();
    let sub = response["channels"][0]["sub_path_override"]
        .as_str()
        .unwrap();
    assert_ne!(live, "/old/main");
    assert_ne!(sub, "/old/sub");
    let saved = db.device(&device.id).unwrap();
    assert_eq!(saved.rtsp_port, simulator.port);
    assert_eq!(saved.serial, device.serial);
    channel.live_path_override = Some(live.to_owned());
    channel.sub_path_override = Some(sub.to_owned());
    assert_eq!(db.channels(&device.id).unwrap(), vec![channel]);
}

#[test]
fn alarm_watch_reconnects_to_the_edited_device_address() {
    check_alarm_watch_edit("endpoint");
}

#[test]
fn alarm_watch_keeps_its_stream_and_event_after_a_video_port_edit() {
    check_alarm_watch_edit("video");
}

#[test]
fn alarm_watch_reconnects_when_the_channel_list_changes() {
    check_alarm_watch_edit("channels");
}

fn check_alarm_watch_edit(change: &str) {
    let original = Server::http("127.0.0.1:0").unwrap();
    let target = Server::http("127.0.0.1:0").unwrap();
    let original_port = original.server_addr().to_ip().unwrap().port();
    let target_port = target.server_addr().to_ip().unwrap().port();
    let f = Fixture::new();
    let login = f.bootstrap();
    let cookie = session(&login);
    let channel = f.add_channel(Vendor::Hikvision);
    let db = Database::open(f.data_dir.join("vms.sqlite3")).unwrap();
    let device = db.device(&channel.device_id).unwrap();
    let edit = |port, video_port| {
        f.put(
        &format!("/api/devices/{}", device.id),
        json!({"site_id":device.site_id, "name":device.name, "host":device.host, "http_port":port, "rtsp_port":video_port, "https":false, "username":"camera-user", "password":"fixture-password"}),
        cookie,
    )
    };
    assert_eq!(edit(original_port, 554).status(), 200);
    assert_eq!(
        f.post("/api/alarms/watch", json!({"enabled":true}), cookie)
            .status(),
        200
    );
    let first = original
        .recv_timeout(Duration::from_secs(3))
        .unwrap()
        .unwrap();
    assert_eq!(first.url(), "/ISAPI/Event/notification/alertStream");
    first
        .respond(
            tiny_http::Response::empty(401).with_header(
                tiny_http::Header::from_bytes(
                    "WWW-Authenticate",
                    "Digest realm=\"Hikvision\", nonce=\"fixture\"",
                )
                .unwrap(),
            ),
        )
        .unwrap();
    let authenticated = original
        .recv_timeout(Duration::from_secs(3))
        .unwrap()
        .unwrap();
    assert_eq!(edit(original_port, 8554).status(), 200);
    if change == "endpoint" {
        assert_eq!(edit(target_port, 8554).status(), 200);
    } else if change == "channels" {
        db.upsert_channel(&Channel::new(device.id.clone(), 2, "New camera").unwrap())
            .unwrap();
    }
    if change == "video" {
        let target = json!({"kind":"channel","id":channel.id});
        assert_eq!(
            f.put(
                "/api/alarms/notification-rules",
                json!({"target":target,"rules":{"mutes":[{"from":"2020-01-01T00:00:00Z"}]}}),
                cookie
            )
            .status(),
            204
        );
        let mut renamed = channel.clone();
        renamed.name = "Renamed camera".into();
        db.upsert_channel(&renamed).unwrap();
        let (finish, hold) = std::sync::mpsc::channel();
        let response = thread::spawn(move || {
            use std::io::Write;

            let mut stream = authenticated.into_writer();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{ALARM_XML}\r\n",
                ALARM_XML.len()
            )
            .unwrap();
            stream.flush().unwrap();
            let _ = hold.recv_timeout(Duration::from_secs(5));
            stream.write_all(b"0\r\n\r\n").unwrap();
            stream.flush().unwrap();
        });
        let until = std::time::Instant::now() + Duration::from_secs(3);
        loop {
            let status = body(f.get("/api/alarms", cookie), 200);
            if status["events"][0]["channel_id"] == channel.id.as_str() {
                assert_eq!(status["supported_devices"][0]["connected"], true);
                assert_eq!(status["supported_devices"][0]["state"], "connected");
                assert_eq!(status["supported_devices"][0]["error"], Value::Null);
                assert_eq!(status["events"][0]["notify"], false);
                break;
            }
            assert!(std::time::Instant::now() < until, "alarm event was lost");
            thread::sleep(Duration::from_millis(10));
        }
        let history = body(f.post("/api/alarms/history", json!({}), cookie), 200);
        assert_eq!(history["events"][0]["channel_id"], channel.id.as_str());
        assert_eq!(history["events"][0]["kind"], "motion");
        assert!(original.try_recv().unwrap().is_none());
        finish.send(()).unwrap();
        response.join().unwrap();
        let until = std::time::Instant::now() + Duration::from_secs(3);
        loop {
            let status = body(f.get("/api/alarms", cookie), 200);
            if status["supported_devices"][0]["state"] == "reconnecting" {
                assert_eq!(status["watching"], true);
                assert_eq!(status["supported_devices"][0]["connected"], false);
                assert!(
                    status["supported_devices"][0]["error"]
                        .as_str()
                        .unwrap()
                        .contains("trying to reconnect")
                );
                break;
            }
            assert!(
                std::time::Instant::now() < until,
                "disconnect was not surfaced"
            );
            thread::sleep(Duration::from_millis(10));
        }
        original
            .recv_timeout(Duration::from_secs(7))
            .unwrap()
            .unwrap()
            .respond(tiny_http::Response::empty(403))
            .unwrap();
        let until = std::time::Instant::now() + Duration::from_secs(3);
        loop {
            let status = body(f.get("/api/alarms", cookie), 200);
            if status["supported_devices"][0]["state"] == "failed" {
                assert_eq!(status["watching"], false);
                assert_eq!(status["supported_devices"][0]["connected"], false);
                assert!(
                    status["supported_devices"][0]["error"]
                        .as_str()
                        .is_some_and(|e| !e.is_empty())
                );
                break;
            }
            assert!(
                std::time::Instant::now() < until,
                "fatal watcher error was not surfaced"
            );
            thread::sleep(Duration::from_millis(10));
        }
        return;
    }
    authenticated
        .respond(tiny_http::Response::from_string(ALARM_XML))
        .unwrap();
    let next = if change == "endpoint" {
        &target
    } else {
        &original
    }
    .recv_timeout(Duration::from_secs(7))
    .unwrap()
    .expect("alarm worker did not reconnect");
    assert_eq!(next.url(), "/ISAPI/Event/notification/alertStream");
    assert_eq!(body(f.get("/api/alarms", cookie), 200)["events"], json!([]));
    next.respond(tiny_http::Response::empty(403)).unwrap();
    if change == "endpoint" {
        assert!(
            original.try_recv().unwrap().is_none(),
            "alarm worker reconnected to the old HTTP port"
        );
    }
}

const ALARM_XML: &str = "<EventNotificationAlert><channelID>1</channelID><eventType>VMD</eventType><eventState>active</eventState></EventNotificationAlert>";

#[test]
fn alarm_history_scopes_filters_pages_and_audits_acknowledgments() {
    let f = Fixture::new();
    let login = f.bootstrap();
    let admin = session(&login);
    let camera = f.add_channel(Vendor::Hikvision);
    let private = f.add_channel(Vendor::GenericRtsp);
    let db = Database::open(f.data_dir.join("vms.sqlite3")).unwrap();
    let device = db.device(&camera.device_id).unwrap();
    let at: chrono::DateTime<chrono::Utc> = "2026-05-04T10:00:00Z".parse().unwrap();
    let record = |kind, seconds| {
        db.record_alarm(
            &device,
            &camera,
            kind,
            at + chrono::Duration::seconds(seconds),
        )
        .unwrap()
    };
    record(vms_domain::AlarmKind::Motion, 0);
    record(vms_domain::AlarmKind::Motion, 30);
    record(vms_domain::AlarmKind::Motion, 120);
    record(vms_domain::AlarmKind::Tamper, 130);
    db.record_alarm(
        &db.device(&private.device_id).unwrap(),
        &private,
        vms_domain::AlarmKind::Motion,
        at + chrono::Duration::seconds(140),
    )
    .unwrap();
    let account = json!({"username":"operator","display_name":"Operator","password":ACCOUNT,"role":"operator",
        "grants":[{"site_id":device.site_id,"action":"view_live"}]});
    assert_eq!(f.post("/api/users", account, admin).status(), 201);
    let login = f.login("operator", ACCOUNT);
    let operator = session(&login);
    assert_eq!(f.post("/api/alarms/history", json!({}), "").status(), 401);
    let private_filter = json!({"filter":{"channel_id":private.id}});
    let hidden = body(
        f.post("/api/alarms/history", private_filter.clone(), admin),
        200,
    );
    let hidden_id = &hidden["events"][0]["id"];
    let not_visible = body(f.post("/api/alarms/history", private_filter, operator), 200);
    assert_eq!(not_visible["events"], json!([]));
    assert_eq!(not_visible["unacknowledged"], 0);
    assert_eq!(
        f.post("/api/alarms/acknowledge", json!({"id":hidden_id}), operator)
            .status(),
        404
    );
    let filter = json!({"site_id":device.site_id,"channel_id":camera.id,"kind":"motion",
        "from":at, "to":at+chrono::Duration::minutes(4),"acknowledged":false});
    let first = body(
        f.post(
            "/api/alarms/history",
            json!({"filter":filter,"limit":1}),
            operator,
        ),
        200,
    );
    assert_eq!(first["events"].as_array().unwrap().len(), 1);
    assert_eq!(first["unacknowledged"], 2);
    let second = body(
        f.post(
            "/api/alarms/history",
            json!({"filter":filter,"limit":1,"cursor":first["next"]}),
            operator,
        ),
        200,
    );
    let alarm = &second["events"][0];
    assert_eq!(alarm["first_at"], json!(at));
    assert_eq!(alarm["last_at"], json!(at + chrono::Duration::seconds(30)));
    assert_eq!(second["next"], Value::Null);
    assert_eq!(second["unacknowledged"], 2);
    let ack = json!({"id":alarm["id"]});
    let updated = body(
        f.post("/api/alarms/acknowledge", ack.clone(), operator),
        200,
    );
    assert_eq!(updated["acknowledgment"]["username"], "operator");
    assert_eq!(
        body(f.post("/api/alarms/acknowledge", ack, admin), 200),
        updated
    );
    let acknowledged_page = body(
        f.post(
            "/api/alarms/history",
            json!({"filter":{"acknowledged":true}}),
            operator,
        ),
        200,
    );
    assert_eq!(acknowledged_page["events"], json!([updated]));
    assert_eq!(acknowledged_page["unacknowledged"], 2);
    assert_eq!(
        db.audit_events(100)
            .unwrap()
            .iter()
            .filter(|a| a.action == "alarm.acknowledge")
            .count(),
        1
    );
    db.verify_audit_chain().unwrap();
    let latest = &first["events"][0];
    let acknowledged = body(
        f.post(
            "/api/alarms/acknowledge",
            json!({"id":latest["id"]}),
            operator,
        ),
        200,
    );
    record(vms_domain::AlarmKind::Motion, 150);
    let repeated = body(
        f.post("/api/alarms/history", json!({"filter":filter}), operator),
        200,
    );
    assert_eq!(repeated["events"].as_array().unwrap().len(), 1);
    assert_ne!(repeated["events"][0]["id"], acknowledged["id"]);
    assert_eq!(
        repeated["events"][0]["first_at"],
        json!(at + chrono::Duration::seconds(150))
    );
    assert_eq!(
        db.alarm(&vms_domain::AlarmId::parse(acknowledged["id"].as_str().unwrap()).unwrap())
            .unwrap()
            .last_at,
        at + chrono::Duration::seconds(120)
    );
    assert_eq!(
        f.put(
            "/api/alarms/notification-rules",
            json!({"target":{"kind":"site","id":device.site_id},"rules":{}}),
            operator
        )
        .status(),
        403
    );
}

#[test]
fn user_management_round_trips_grants_and_enforces_roles() {
    const REPLACEMENT: &str = "Replacement-Password2";
    let f = Fixture::new();
    let bootstrap = f.bootstrap();
    let owner = session(&bootstrap);
    let owner_id = body(f.get("/api/health", owner), 200)["user"]["id"].clone();
    let owner_path = format!("/api/users/{}", owner_id.as_str().unwrap());
    let site = body(
        f.post("/api/sites", json!({"name":"HQ","timezone":"UTC"}), owner),
        201,
    );
    let site_id = &site["id"];
    let existing = body(f.get("/api/users", owner), 200);
    assert_eq!(existing.as_array().unwrap().len(), 1);
    assert_eq!(existing[0]["grants"], json!([]));

    let create = json!({
        "username":"staff", "display_name":"Staff", "password":ACCOUNT, "role":"supervisor",
        "grants":[{"site_id":site_id,"action":"export"}]
    });
    let staff = body(f.post("/api/users", create, owner), 201);
    let staff_path = format!("/api/users/{}", staff["id"].as_str().unwrap());
    assert_eq!(
        staff["grants"][0]["scope"],
        json!({"kind":"site","id":site_id})
    );
    assert_eq!(staff["grants"][0]["action"], "export");
    assert!(chrono::DateTime::parse_from_rfc3339(staff["created_at"].as_str().unwrap()).is_ok());
    assert!(staff.get("password").is_none() && staff.get("password_hash").is_none());

    let camera = f.add_channel(Vendor::GenericRtsp);
    let staff_id = vms_domain::UserId::parse(staff["id"].as_str().unwrap()).unwrap();
    let mut db = Database::open(f.data_dir.join("vms.sqlite3")).unwrap();
    let mut staff_grants = db.grants(&staff_id).unwrap();
    staff_grants.push(vms_domain::Grant {
        user_id: staff_id.clone(),
        scope: vms_domain::Scope::Channel(camera.id.clone()),
        action: vms_domain::Action::ViewLive,
    });
    db.set_grants(&staff_id, &staff_grants).unwrap();

    let edit = json!({
        "display_name":"Shift staff", "role":"operator", "disabled":false,
        "grants":[{"site_id":site_id, "action":"view_recording"}]
    });
    let edited = body(f.put(&staff_path, edit.clone(), owner), 200);
    assert_eq!(edited["username"], "staff");
    assert_eq!(edited["display_name"], "Shift staff");
    assert_eq!(edited["created_at"], staff["created_at"]);
    assert!(
        edited["grants"]
            .as_array()
            .unwrap()
            .iter()
            .any(|grant| grant["action"] == "view_recording")
    );
    assert!(
        edited["grants"]
            .as_array()
            .unwrap()
            .iter()
            .any(|grant| grant["scope"] == json!({"kind":"channel","id":camera.id}))
    );
    let roster = body(f.get("/api/users", owner), 200);
    assert!(roster.as_array().unwrap().contains(&edited));
    let mut remove_exception = edit.clone();
    remove_exception["remove_camera_grants"] =
        json!([{"channel_id":camera.id, "action":"view_live"}]);
    let after_removal = body(f.put(&staff_path, remove_exception, owner), 200);
    assert_eq!(after_removal["grants"].as_array().unwrap().len(), 1);
    assert_eq!(after_removal["grants"][0]["action"], "view_recording");
    let staff_login = f.login("staff", ACCOUNT);
    let staff_cookie = session(&staff_login);
    assert_eq!(
        f.put(&staff_path, json!({"grants":[]}), owner).status(),
        400
    );
    assert_eq!(
        f.post(
            &format!("{staff_path}/password"),
            json!({"password":"weak"}),
            owner
        )
        .status(),
        400
    );
    assert_eq!(f.get("/api/sites", staff_cookie).status(), 200);
    assert_eq!(
        f.post(
            &format!("{staff_path}/password"),
            json!({"password":REPLACEMENT}),
            owner
        )
        .status(),
        204
    );
    assert_eq!(f.get("/api/sites", staff_cookie).status(), 401);
    assert_eq!(f.login("staff", ACCOUNT).status(), 401);
    let replacement_login = f.login("staff", REPLACEMENT);
    assert_eq!(replacement_login.status(), 200);
    let replacement_cookie = session(&replacement_login);
    let mut disable = edit.clone();
    disable["disabled"] = json!(true);
    assert_eq!(
        body(f.put(&staff_path, disable, owner), 200)["disabled"],
        true
    );
    assert_eq!(f.get("/api/sites", replacement_cookie).status(), 401);
    assert_eq!(f.login("staff", REPLACEMENT).status(), 401);
    assert_eq!(
        f.put(
            &owner_path,
            json!({"display_name":"Admin","role":"administrator","disabled":false,"grants":[]}),
            owner
        )
        .status(),
        400
    );
    assert_eq!(
        f.put(
            &owner_path,
            json!({"display_name":"Admin","role":"system_owner","disabled":true,"grants":[]}),
            owner
        )
        .status(),
        400
    );

    assert_eq!(f.post("/api/users", json!({
        "username":"manager","display_name":"Manager","password":ACCOUNT,"role":"administrator","grants":[]
    }), owner).status(), 201);
    let login = f.login("manager", ACCOUNT);
    let manager = session(&login);
    assert_eq!(f.post("/api/users", json!({
        "username":"owner2","display_name":"Owner Two","password":ACCOUNT,"role":"system_owner","grants":[]
    }), manager).status(), 403);
    let mut promotion = edit;
    promotion["role"] = json!("system_owner");
    assert_eq!(f.put(&staff_path, promotion, manager).status(), 403);
    assert_eq!(
        f.put(
            &owner_path,
            json!({"display_name":"Admin","role":"system_owner","disabled":false,"grants":[]}),
            manager
        )
        .status(),
        403
    );
    assert_eq!(
        f.post(
            &format!("{owner_path}/password"),
            json!({"password":REPLACEMENT}),
            manager
        )
        .status(),
        403
    );
}

#[test]
fn self_password_reset_keeps_only_the_callers_session() {
    let f = Fixture::new();
    let bootstrap = f.bootstrap();
    let caller = session(&bootstrap);
    let sibling = f.login("admin", ACCOUNT);
    let sibling = session(&sibling);
    let id = body(f.get("/api/health", caller), 200)["user"]["id"].clone();
    let path = format!("/api/users/{}/password", id.as_str().unwrap());

    assert_eq!(f.get("/api/sites", sibling).status(), 200);
    assert_eq!(
        f.post(&path, json!({"password":"Replacement-Password2"}), caller)
            .status(),
        204
    );
    assert_eq!(f.get("/api/sites", caller).status(), 200);
    assert_eq!(f.get("/api/sites", sibling).status(), 401);
}

#[test]
fn bootstrap_only_accepts_loopback_peers_on_the_direct_listener() {
    use tiny_http::{Header, Method, TestRequest};

    let f = Fixture::new();
    let gateway = Gateway::new(
        f.app.isolated_session(),
        false,
        &f.data_dir,
        &MemorySecretStore::default(),
    );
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
        .route(&mut request("192.0.2.10:2000"), Origin::Direct)
        .err()
        .unwrap();
    assert_eq!(denied.response().status_code().0, 403);
    assert!(f.app.needs_bootstrap().unwrap());
    let tunnelled = gateway
        .route(&mut request("127.0.0.1:2000"), Origin::SiteLink)
        .err()
        .unwrap();
    assert_eq!(tunnelled.response().status_code().0, 404);
    assert!(f.app.needs_bootstrap().unwrap());
    assert_eq!(
        gateway
            .route(&mut request("[::1]:2000"), Origin::Direct)
            .ok()
            .unwrap()
            .status_code()
            .0,
        201
    );
}

#[test]
fn site_link_listener_serves_cameras_read_only_without_a_sign_in() {
    let simulator = test_rtsp_camera();
    vms_media::init().unwrap();
    let f = Fixture::new();
    let owner = f.bootstrap();
    let admin = session(&owner);
    let site = body(
        f.post("/api/sites", json!({"name":"Shop","timezone":"UTC"}), admin),
        201,
    );
    let camera = body(f.post("/api/devices", json!({
        "site_id":site["id"], "name":"Entrance", "brand":"generic_rtsp", "mode":"local",
        "host":"127.0.0.1", "rtsp_port":simulator.port, "live_path":"/ch1/main", "sub_path":"/ch1/sub"
    }), admin), 201);
    let (device, id) = (&camera["device"]["id"], &camera["channels"][0]["id"]);

    let server = Server::http("127.0.0.1:0").unwrap();
    let direct = format!("http://{}", server.server_addr());
    let site_link = SiteLinkListener::bind("127.0.0.1:0").unwrap();
    let tunnel = format!("http://{}", site_link.server_addr());
    let gateway = Gateway::new(
        f.app.isolated_session(),
        false,
        &f.data_dir,
        &MemorySecretStore::default(),
    );
    let stop = Arc::new(AtomicBool::new(false));
    let stopping = Arc::clone(&stop);
    let serving = thread::spawn(move || gateway.serve_until(server, Some(site_link), &stopping));
    let get = |base: &str, path: &str, cookie: &str| {
        f.http
            .get(format!("{base}{path}"))
            .header("Cookie", cookie)
            .call()
            .unwrap()
    };
    let post = |path: &str, data: Value| {
        f.http
            .post(format!("{tunnel}{path}"))
            .header("Content-Type", "application/json")
            .send(data.to_string())
            .unwrap()
    };

    assert_eq!(get(&direct, "/api/catalog", "").status(), 401);
    let catalog = body(get(&tunnel, "/api/catalog", ""), 200);
    assert_eq!(catalog["user"]["username"], "site-link-owner");
    assert_eq!(
        catalog["actions"],
        json!(["view_live", "view_recording", "snapshot"])
    );
    assert_eq!(catalog["devices"][0]["channels"][0]["channel"]["id"], *id);
    let mut live = get(
        &tunnel,
        &format!(
            "/api/channels/{}/stream.mjpeg?quality=sub",
            id.as_str().unwrap()
        ),
        "",
    );
    assert_eq!(live.status(), 200);
    let mut first = String::new();
    BufReader::new(live.body_mut().as_reader())
        .read_line(&mut first)
        .unwrap();
    assert_eq!(first, "--uvmsframe\r\n");
    drop(live);

    let channel = |operation: &str| format!("/api/channels/{}/{operation}", id.as_str().unwrap());
    let refused = [
        post("/api/sites", json!({"name":"Other","timezone":"UTC"})),
        post(&channel("ptz"), json!({"direction":"up","action":"start"})),
        post(
            &channel("exports"),
            json!({"start":"2026-01-01T00:00:00Z","end":"2026-01-01T00:01:00Z"}),
        ),
        get(&tunnel, "/api/users", ""),
        get(&tunnel, "/api/audit", ""),
        f.http
            .delete(format!("{tunnel}/api/devices/{}", device.as_str().unwrap()))
            .call()
            .unwrap(),
    ];
    for response in refused {
        assert_eq!(response.status(), 403);
    }
    let bootstrap = post(
        "/api/bootstrap",
        json!({"username":"tunnel","display_name":"Tunnel","password":ACCOUNT}),
    );
    assert_eq!(bootstrap.status(), 404);
    let catalog = body(get(&tunnel, "/api/catalog", ""), 200);
    assert_eq!(catalog["devices"].as_array().unwrap().len(), 1);

    // No sign-in over the tunnel, and a failed one leaves the saved sign-in alone.
    f.app.set_remembered_login("admin", ACCOUNT, true).unwrap();
    for password in [ACCOUNT, "wrong-password"] {
        let login = post(
            "/api/auth/login",
            json!({"username":"admin","password":password}),
        );
        assert_eq!(login.status(), 404);
    }
    assert!(f.app.remembered_login().unwrap().auto_login);
    assert_eq!(
        body(get(&tunnel, "/api/catalog", ""), 200)["user"]["username"],
        "site-link-owner"
    );

    stop.store(true, Ordering::Release);
    serving.join().unwrap().unwrap();
}

#[test]
fn read_only_owner_session_outlives_a_sign_in() {
    use tiny_http::{Header, TestRequest};

    let f = Fixture::new();
    f.bootstrap();
    let app = f.app.isolated_session();
    let user = app.login("admin", ACCOUNT).unwrap().user;
    let sessions = auth::Sessions::default();
    let token = sessions.issue(app, user.id);
    let cookie = Header::from_bytes("Cookie", format!("uvms_session={token}")).unwrap();
    let signed_in = sessions
        .get(&TestRequest::new().with_header(cookie).into())
        .unwrap();
    let read_only_owner = auth::SessionInfo::read_only_owner(&f.app);

    // A sign-in lasts 12 hours; a viewer at the center may watch for longer.
    let later = std::time::Instant::now() + Duration::from_secs(13 * 60 * 60);
    assert!(signed_in.fresh() && !signed_in.fresh_at(later));
    assert!(read_only_owner.fresh() && read_only_owner.fresh_at(later));
}

#[test]
fn site_link_listener_refuses_addresses_off_this_machine() {
    for address in ["0.0.0.0:0", "[::]:0", "192.0.2.10:8090"] {
        let refused = SiteLinkListener::bind(address).err().unwrap();
        assert_eq!(refused.kind(), std::io::ErrorKind::InvalidInput);
    }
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
fn site_coordinates_are_editable_and_filtered_by_site_grants() {
    let f = Fixture::new();
    let owner = f.bootstrap();
    let admin = session(&owner);
    let mut jakarta = json!({"name":"Jakarta", "timezone":"Asia/Jakarta", "latitude":-6.2088, "longitude":106.8456});
    let mut maluku =
        json!({"name":"Maluku", "timezone":"Asia/Jayapura", "latitude":-3.7, "longitude":128.19});
    let private = body(f.post("/api/sites", maluku.clone(), admin), 201);
    let public = body(f.post("/api/sites", jakarta.clone(), admin), 201);
    assert_eq!(public["latitude"], jakarta["latitude"]);
    assert_eq!(public["longitude"], jakarta["longitude"]);
    let site_path = format!("/api/sites/{}", public["id"].as_str().unwrap());
    let account = json!({"username":"jakarta", "display_name":"Jakarta operator", "password":ACCOUNT,
        "role":"operator", "grants":[{"site_id":public["id"], "action":"view_live"}]});
    assert_eq!(f.post("/api/users", account, admin).status(), 201);
    let login = f.login("jakarta", ACCOUNT);
    let operator = session(&login);
    assert_eq!(body(f.get("/api/sites", operator), 200), json!([public]));
    assert_eq!(
        body(f.get("/api/sites", admin), 200),
        json!([public, private])
    );
    assert_eq!(f.put(&site_path, jakarta.clone(), operator).status(), 403);
    maluku["longitude"] = json!(181);
    assert_eq!(f.post("/api/sites", maluku, admin).status(), 400);
    jakarta["latitude"] = json!(null);
    assert_eq!(f.put(&site_path, jakarta.clone(), admin).status(), 400);
    jakarta["latitude"] = json!(-6.22);
    assert_eq!(
        body(f.put(&site_path, jakarta.clone(), admin), 200)["latitude"],
        -6.22
    );
    jakarta["latitude"] = json!(null);
    jakarta["longitude"] = json!(null);
    let cleared = body(f.put(&site_path, jakarta, admin), 200);
    assert_eq!(cleared["latitude"], Value::Null);
    assert_eq!(cleared["longitude"], Value::Null);
    assert_eq!(body(f.get("/api/sites", operator), 200), json!([cleared]));
}

#[test]
fn site_updates_preserve_coordinates_omitted_by_older_clients() {
    let f = Fixture::new();
    let owner = f.bootstrap();
    let admin = session(&owner);
    let site = body(
        f.post(
            "/api/sites",
            json!({"name":"Jakarta", "timezone":"Asia/Jakarta", "latitude":-6.2, "longitude":106.8}),
            admin,
        ),
        201,
    );
    let path = format!("/api/sites/{}", site["id"].as_str().unwrap());
    let renamed = body(
        f.put(
            &path,
            json!({"name":"Jakarta HQ", "timezone":"Asia/Jakarta"}),
            admin,
        ),
        200,
    );
    assert_eq!(renamed["name"], "Jakarta HQ");
    assert_eq!(renamed["latitude"], site["latitude"]);
    assert_eq!(renamed["longitude"], site["longitude"]);
    assert_eq!(body(f.get("/api/sites", admin), 200), json!([renamed]));
}

#[test]
fn sites_devices_and_channels_normal_empty_and_invalid() {
    let simulator = test_rtsp_camera();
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
        "mode":"local", "host":"127.0.0.1", "rtsp_port":simulator.port, "live_path":"/nonexistent",
    });
    let missing = body(f.post("/api/devices/test", camera.clone(), cookie), 404);
    assert_eq!(missing["error"], "no stream at /nonexistent (RTSP 404)");
    assert_eq!(f.post("/api/devices", camera.clone(), cookie).status(), 404);
    camera["live_path"] = json!("/ch1/main");
    camera["sub_path"] = json!("/nonexistent");
    assert_eq!(
        body(f.post("/api/devices/test", camera.clone(), cookie), 404)["error"],
        missing["error"]
    );
    camera["verify_rtsp"] = json!(true);
    assert_eq!(
        body(f.post("/api/devices/test", camera.clone(), cookie), 404)["error"],
        missing["error"]
    );
    camera["sub_path"] = json!("/ch1/sub");
    let lookup = body(f.post("/api/devices/test", camera.clone(), cookie), 200);
    assert_eq!(lookup["rtsp"], "Verified");
    assert_eq!(lookup["channels"][0]["name"], "Entrance");
    camera["live_path"] = json!("rtsp://127.0.0.1/bad");
    assert_eq!(f.post("/api/devices", camera.clone(), cookie).status(), 400);
    camera["live_path"] = json!("/ch1/main");
    let saved = body(f.post("/api/devices", camera.clone(), cookie), 201);
    assert_eq!(saved["channels"][0]["live_path_override"], "/ch1/main");
    assert_eq!(f.post("/api/devices", camera, cookie).status(), 400);
    let devices = body(f.get("/api/devices", cookie), 200);
    assert_eq!(devices, json!([saved["device"]]));
    assert!(devices[0].get("credential_ref").is_none());
    let channels = body(f.get("/api/channels", cookie), 200);
    let id = channels[0]["id"].as_str().unwrap();
    assert_eq!(channels[0]["device_name"], "Entrance");
    assert_eq!(channels[0]["site_name"], "Office");
    assert_eq!(channels[0]["brand"], "generic_rtsp");
    assert_eq!(channels[0]["live_status"], "unknown");
    assert_eq!(
        channels[0]["capabilities"],
        json!({"live": true,"snapshot": true,"ptz": false,"recordings": false,
              "export": false, "alarms_supported": false, "talk_supported": false})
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
fn export_filename_validation() {
    for name in ["camera-01_20260102T000000Z.mp4", "a.b.mp4", "0.mp4"] {
        assert!(exports::valid_filename(name), "{name}");
    }
    for name in [
        "",
        ".mp4",
        "a.MP4",
        "a.mp4.json",
        "a..b.mp4",
        "../a.mp4",
        "a/b.mp4",
        "a\\b.mp4",
        "%2fa.mp4",
        "a\".mp4",
        "é.mp4",
        "a b.mp4",
    ] {
        assert!(!exports::valid_filename(name), "{name}");
    }
}

#[test]
fn export_creation_list_and_download_check_access() {
    let f = Fixture::new();
    let login = f.bootstrap();
    let cookie = session(&login);
    let channel = f.add_channel(Vendor::GenericRtsp);
    let create = format!("/api/channels/{}/exports", channel.id);
    let start = "2026-01-02T00:00:00Z";
    let end = "2026-01-02T00:01:00Z";
    let valid = json!({"start": start, "end": end});
    assert_eq!(f.post(&create, valid.clone(), "").status(), 401);
    assert_eq!(f.get("/api/exports", "").status(), 401);
    assert_eq!(body(f.get("/api/exports", cookie), 200), json!([]));
    assert_eq!(
        f.post(&create, json!({"start":"bad","end":end}), cookie)
            .status(),
        400
    );
    assert_eq!(
        f.post(&create, json!({"start":end,"end":start}), cookie)
            .status(),
        400
    );
    assert_eq!(
        f.post(
            &create,
            json!({"start":start,"end":"2026-01-02T02:00:00Z"}),
            cookie
        )
        .status(),
        400
    );
    assert_eq!(f.post(&create, valid.clone(), cookie).status(), 502);
    assert_eq!(f.get("/api/exports/invalid..mp4", cookie).status(), 400);
    assert_eq!(f.get("/api/exports/missing.mp4", cookie).status(), 404);

    let range = TimeRange::new(start.parse().unwrap(), end.parse().unwrap()).unwrap();
    let mut job = ExportJob::new(channel.id, None, range);
    job.state = ExportState::Completed;
    let name = format!("Test_camera_20260102T000000Z_{}.mp4", job.id);
    let dir = f.data_dir.join("exports");
    std::fs::create_dir(&dir).unwrap();
    let file = dir.join(&name);
    std::fs::write(&file, b"fixture").unwrap();
    std::fs::write(dir.join("untracked.mp4"), b"ignored").unwrap();
    job.output_path = Some(file.display().to_string());
    Database::open(f.data_dir.join("vms.sqlite3"))
        .unwrap()
        .save_export_job(&job)
        .unwrap();
    let url = format!("/api/exports/{name}");
    let listed = body(f.get("/api/exports", cookie), 200);
    assert_eq!(listed.as_array().unwrap().len(), 1);
    assert_eq!(listed[0]["name"], name);
    assert_eq!(listed[0]["bytes"], 7);
    assert_eq!(listed[0]["download_url"], url);
    assert!(listed[0]["modified_at"].is_string());
    let mut download = f.get(&url, cookie);
    assert_eq!(download.status(), 200);
    assert_eq!(download.headers()["Content-Type"], "video/mp4");
    assert_eq!(
        download.headers()["Content-Disposition"],
        format!("attachment; filename=\"{name}\"")
    );
    assert_eq!(download.body_mut().read_to_string().unwrap(), "fixture");
    assert_eq!(f.get(&url, "").status(), 401);

    f.app.login("admin", ACCOUNT).unwrap();
    let viewer = User::new("viewer", "Viewer", Role::Operator).unwrap();
    f.app.create_user(&viewer, "Viewer-Password2", &[]).unwrap();
    let login = f.login("viewer", "Viewer-Password2");
    let viewer = session(&login);
    assert_eq!(f.post(&create, valid, viewer).status(), 403);
    assert_eq!(body(f.get("/api/exports", viewer), 200), json!([]));
    assert_eq!(f.get(&url, viewer).status(), 404);
}

#[test]
fn export_post_creates_a_downloadable_clip_from_a_simulated_recorder() {
    use vms_simulator::isapi::{IsapiConfig, IsapiServer};

    vms_media::init().unwrap();
    let rtsp = vms_simulator::SimServer::start(&vms_simulator::SimConfig {
        port: 0,
        cameras: 1,
        width: 320,
        height: 240,
        credentials: Some(("viewer".into(), "Sim-pass-123".into())),
        replay_secs: Some(3),
        ..Default::default()
    })
    .unwrap();
    let isapi = IsapiServer::start(IsapiConfig {
        port: 0,
        cameras: 1,
        username: "viewer".into(),
        password: "Sim-pass-123".into(),
    })
    .unwrap();
    let f = Fixture::new();
    let login = f.bootstrap();
    let cookie = session(&login);
    let site = body(
        f.post("/api/sites", json!({"name":"Lab","timezone":"UTC"}), cookie),
        201,
    );
    let recorder = body(
        f.post(
            "/api/devices",
            json!({
                "site_id":site["id"], "name":"Simulator", "brand":"hikvision", "mode":"local",
                "host":"127.0.0.1", "http_port":isapi.port, "rtsp_port":rtsp.port,
                "username":"viewer", "password":"Sim-pass-123",
            }),
            cookie,
        ),
        201,
    );
    let channel = recorder["channels"][0]["id"].as_str().unwrap();
    let now = chrono::Utc::now();
    let start = now - chrono::Duration::seconds(20);
    let end = start + chrono::Duration::seconds(3);
    let export = body(
        f.post(
            &format!("/api/channels/{channel}/exports"),
            json!({"start":start,"end":end}),
            cookie,
        ),
        200,
    );
    let filename = export["filename"].as_str().unwrap();
    assert!(exports::valid_filename(filename));
    assert_eq!(export["sha256"].as_str().unwrap().len(), 64);
    let bytes = export["bytes"].as_u64().unwrap();
    assert!(bytes > 1_000);
    let mut file = f.get(export["download_url"].as_str().unwrap(), cookie);
    assert_eq!(file.status(), 200);
    assert_eq!(
        std::io::copy(&mut file.body_mut().as_reader(), &mut std::io::sink()).unwrap(),
        bytes
    );
}

#[test]
fn alarm_endpoints_report_supported_devices_and_handle_empty_watches() {
    let f = Fixture::new();
    let login = f.bootstrap();
    let cookie = session(&login);
    let enabled = json!({"enabled":true});
    let empty = json!({"supported_devices": [], "events": [], "watching": false, "push_available": true, "health_available": false});
    assert_eq!(f.get("/api/alarms", "").status(), 401);
    assert_eq!(
        f.post("/api/alarms/watch", enabled.clone(), "").status(),
        401
    );
    assert_eq!(body(f.get("/api/alarms", cookie), 200), empty);
    assert_eq!(
        body(f.post("/api/alarms/watch", enabled, cookie), 200),
        empty
    );
    assert_eq!(
        f.post("/api/alarms/watch", json!({"enabled":"true"}), cookie)
            .status(),
        400
    );
    let channel = f.add_channel(Vendor::Hikvision);
    let active = body(
        f.post("/api/alarms/watch", json!({"enabled":true}), cookie),
        200,
    );
    assert_eq!(
        active["supported_devices"][0]["id"],
        channel.device_id.as_str()
    );
    let status = body(
        f.post("/api/alarms/watch", json!({"enabled":false}), cookie),
        200,
    );
    assert_eq!(
        status["supported_devices"][0]["id"],
        channel.device_id.as_str()
    );
    assert_eq!(status["watching"], false);
    assert_eq!(status["supported_devices"][0]["connected"], false);
    assert_eq!(status["events"], json!([]));
    let channels = body(f.get("/api/channels", cookie), 200);
    assert_eq!(channels[0]["capabilities"]["alarms_supported"], true);
    assert_eq!(channels[0]["capabilities"]["talk_supported"], true);
}

#[test]
fn gateway_serves_alarms_when_web_push_is_unavailable() {
    use vms_domain::CredentialRef;
    use vms_security::{DeviceCredential, SecretStore};

    let secrets = MemorySecretStore::default();
    secrets
        .put(
            &CredentialRef::from_raw(format!("{}gateway-vapid", CredentialRef::AUTH_PREFIX)),
            &DeviceCredential::new("vapid", "invalid key"),
        )
        .unwrap();
    let f = Fixture::with_push_secrets(&secrets);
    let login = f.bootstrap();
    let cookie = session(&login);
    assert_eq!(
        body(f.get("/api/alarms", cookie), 200)["push_available"],
        false
    );
    assert_eq!(
        body(
            f.post("/api/alarms/watch", json!({"enabled":true}), cookie),
            200
        )["push_available"],
        false
    );
    assert_eq!(f.get("/api/push/vapid-public-key", cookie).status(), 503);
    for path in ["subscribe", "unsubscribe", "status"] {
        assert_eq!(
            f.post(&format!("/api/push/{path}"), json!({}), cookie)
                .status(),
            503
        );
    }
}

#[test]
fn push_subscriptions_are_scoped_to_an_authorized_active_watch() {
    let recorder = Server::http("127.0.0.1:0").unwrap();
    let port = recorder.server_addr().to_ip().unwrap().port();
    let f = Fixture::new();
    let login = f.bootstrap();
    let cookie = session(&login);
    assert_eq!(
        f.put(
            "/api/alarms/device-health",
            json!({
                "enabled": false, "offline_after_seconds": 300, "check_interval_seconds": 30,
                "cooldown_seconds": 300
            }),
            cookie
        )
        .status(),
        200
    );
    let key = "/api/push/vapid-public-key";
    let endpoint = "https://fcm.googleapis.com/fcm/send/fixture";
    let mut sub = json!({"endpoint":endpoint,"keys":{
        "p256dh":"BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4",
        "auth":"BTBZMqHH6r4Tts7J_aSIgg"
    }});
    let status = |cookie| {
        body(
            f.post("/api/push/status", json!({"endpoint": endpoint}), cookie),
            200,
        )["subscribed"]
            .clone()
    };
    assert_eq!(f.get(key, "").status(), 401);
    assert_eq!(f.get(key, cookie).status(), 403);
    let channel = f.add_channel(Vendor::Hikvision);
    let device = Database::open(f.data_dir.join("vms.sqlite3"))
        .unwrap()
        .device(&channel.device_id)
        .unwrap();
    assert_eq!(
        f.put(
            &format!("/api/devices/{}", device.id),
            json!({
                "site_id":device.site_id,"name":device.name,"host":"127.0.0.1","http_port":port,
                "rtsp_port":554,"https":false,"username":"camera-user","password":"fixture-password"
            }),
            cookie
        )
        .status(),
        200
    );
    assert!(
        body(f.get(key, cookie), 200)["public_key"]
            .as_str()
            .is_some_and(|s| s.len() == 87)
    );
    assert_eq!(
        f.http
            .get(format!("{}{key}", f.address))
            .header("Cookie", cookie)
            .header("Origin", "https://elsewhere.example")
            .call()
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        f.post("/api/push/subscribe", sub.clone(), cookie).status(),
        409
    );
    assert_eq!(
        f.post("/api/alarms/watch", json!({"enabled":true}), cookie)
            .status(),
        200
    );
    let held = recorder
        .recv_timeout(Duration::from_secs(3))
        .unwrap()
        .unwrap();
    sub["endpoint"] = json!("https://127.0.0.1/private");
    assert_eq!(
        f.post("/api/push/subscribe", sub.clone(), cookie).status(),
        400
    );
    sub["endpoint"] = json!(endpoint);
    assert_eq!(
        f.post("/api/push/subscribe", sub.clone(), cookie).status(),
        204
    );
    assert_eq!(status(cookie), true);
    assert_eq!(
        f.post(
            "/api/push/unsubscribe",
            json!({"endpoint":endpoint}),
            cookie
        )
        .status(),
        204
    );
    assert_eq!(status(cookie), false);
    assert_eq!(f.post("/api/push/subscribe", sub, cookie).status(), 204);
    assert_eq!(
        f.post("/api/alarms/watch", json!({"enabled":false}), cookie)
            .status(),
        200
    );
    assert_eq!(status(cookie), false);
    held.respond(tiny_http::Response::empty(403)).unwrap();
}

#[test]
fn device_health_is_automatic_persisted_and_scoped_to_live_access() {
    use std::net::TcpListener;
    use vms_domain::DeviceKind;

    let f = Fixture::new();
    let login = f.bootstrap();
    let admin = session(&login);
    let path = "/api/alarms/device-health";
    let defaults = body(f.get(path, admin), 200);
    assert_eq!(defaults["offline_after_seconds"], 300);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let db = Database::open(f.data_dir.join("vms.sqlite3")).unwrap();
    let site = Site::new("Monitored devices", "UTC").unwrap();
    db.upsert_site(&site).unwrap();
    let mut camera = Device::new(
        site.id.clone(),
        "Entry camera",
        Vendor::GenericRtsp,
        "127.0.0.1",
    );
    camera.kind = DeviceKind::IpCamera;
    camera.rtsp_port = listener.local_addr().unwrap().port();
    db.upsert_device(&camera).unwrap();
    let channel = Channel::new(camera.id.clone(), 1, "Entry").unwrap();
    db.upsert_channel(&channel).unwrap();
    assert_eq!(f.get(path, "").status(), 401);

    let operator = |username, grants| {
        json!({
            "username": username, "display_name":username, "password":ACCOUNT,
            "role":"operator", "grants":grants
        })
    };
    assert_eq!(
        f.post(
            "/api/users",
            operator(
                "viewer",
                json!([
                    {"site_id": site.id, "action": "view_live"}
                ])
            ),
            admin
        )
        .status(),
        201
    );
    assert_eq!(
        f.post("/api/users", operator("other", json!([])), admin)
            .status(),
        201
    );
    let viewer_login = f.login("viewer", ACCOUNT);
    let other_login = f.login("other", ACCOUNT);
    let viewer = session(&viewer_login);
    let other = session(&other_login);
    assert_eq!(f.get(path, viewer).status(), 403);
    assert_eq!(f.put(path, defaults, viewer).status(), 403);
    let mut config = json!({
        "enabled": true, "offline_after_seconds": 2, "check_interval_seconds": 3, "cooldown_seconds": 5
    });
    assert_eq!(f.put(path, config.clone(), admin).status(), 400);
    config["check_interval_seconds"] = json!(1);
    assert_eq!(body(f.put(path, config.clone(), admin), 200), config);
    assert_eq!(body(f.get(path, admin), 200), config);
    assert_eq!(
        serde_json::from_str::<Value>(&db.setting("alarms.device_health").unwrap().unwrap())
            .unwrap(),
        config
    );
    let status = body(f.get("/api/alarms", viewer), 200);
    assert_eq!(status["watching"], false);
    assert_eq!(status["health_available"], true);
    assert_eq!(f.get("/api/push/vapid-public-key", viewer).status(), 200);
    assert_eq!(f.get("/api/push/vapid-public-key", other).status(), 403);
    let subscription = json!({
        "endpoint": "https://fcm.googleapis.com/fcm/send/device-health-fixture",
        "keys": {
            "p256dh": "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4",
            "auth": "BTBZMqHH6r4Tts7J_aSIgg"
        }
    });
    assert_eq!(
        f.post("/api/push/subscribe", subscription.clone(), other)
            .status(),
        403
    );
    assert_eq!(
        f.post("/api/push/subscribe", subscription, viewer).status(),
        204
    );

    let socket = listener.local_addr().unwrap();
    let health_server = Server::http("127.0.0.1:0").unwrap();
    let health_base = format!("http://{}", health_server.server_addr());
    let gateway = Gateway::new(
        f.app.isolated_session(),
        false,
        &f.data_dir,
        &MemorySecretStore::default(),
    );
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    let worker = thread::spawn(move || gateway.serve_until(health_server, None, &stopped).unwrap());
    let access = |username| {
        f.http
            .post(format!("{health_base}/api/auth/login"))
            .header("Content-Type", "application/json")
            .send(json!({"username":username,"password":ACCOUNT}).to_string())
            .unwrap()
    };
    let viewer_login = access("viewer");
    let other_login = access("other");
    let alarms = |cookie| {
        body(
            f.http
                .get(format!("{health_base}/api/alarms"))
                .header("Cookie", cookie)
                .call()
                .unwrap(),
            200,
        )
    };
    let wait = |kind| {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            let status = alarms(session(&viewer_login));
            let events = status["events"].as_array().unwrap();
            if events.first().is_some_and(|event| event["kind"] == kind) {
                return events.clone();
            }
            assert!(Instant::now() < until, "missing {kind}: {status}");
            thread::sleep(Duration::from_millis(100));
        }
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        assert_eq!(alarms(session(&viewer_login))["events"], json!([]));
        drop(listener);
        let events = wait("Device offline");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["device_name"], "Entry camera");
        assert!(events[0].get("channel_id").is_none());
        assert_eq!(alarms(session(&other_login))["events"], json!([]));
        let _listener = TcpListener::bind(socket).unwrap();
        let events = wait("Device recovered");
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["device_id"], camera.id.as_str());
        assert_eq!(alarms(session(&other_login))["events"], json!([]));
    }));
    stop.store(true, Ordering::Release);
    worker.join().unwrap();
    result.unwrap();
}

#[test]
fn talk_endpoints_report_idle_and_reject_unknown_or_unsupported_channels() {
    let f = Fixture::new();
    let login = f.bootstrap();
    let cookie = session(&login);
    let generic = f.add_channel(Vendor::GenericRtsp);
    let supported = f.add_channel(Vendor::Hikvision);
    let talk =
        |channel: &Channel, operation| format!("/api/channels/{}/talk/{operation}", channel.id);
    let idle = json!({"active":false,"channel_id":null});
    assert_eq!(f.get("/api/talk/status", "").status(), 401);
    assert_eq!(
        f.post(&talk(&supported, "stop"), Value::Null, "").status(),
        401
    );
    assert_eq!(body(f.get("/api/talk/status", cookie), 200), idle);
    assert_eq!(
        f.post(&talk(&generic, "start"), Value::Null, cookie)
            .status(),
        400
    );
    assert_eq!(
        f.post(
            &format!("/api/channels/{}/talk/start", uuid::Uuid::new_v4()),
            Value::Null,
            cookie
        )
        .status(),
        404
    );
    assert_eq!(
        body(f.post(&talk(&supported, "start"), Value::Null, cookie), 200),
        json!({"active":true,"channel_id":supported.id})
    );
    assert_eq!(
        body(f.post(&talk(&supported, "stop"), Value::Null, cookie), 200),
        json!({"active":false})
    );
    assert_eq!(body(f.get("/api/talk/status", cookie), 200), idle);
    let response = f
        .http
        .post(format!("{}{}", f.address, talk(&supported, "audio")))
        .header("Cookie", cookie)
        .header("Content-Type", "application/octet-stream")
        .send(&[0x55u8; 160][..])
        .unwrap();
    assert_eq!(response.status(), 409);
}

#[test]
fn same_host_rtsp_cameras_are_distinguished_by_video_port() {
    let first = test_rtsp_camera();
    let second = test_rtsp_camera();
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
        "mode":"local", "host":"127.0.0.1", "rtsp_port":first.port, "live_path":"/ch1/main",
    });
    assert_eq!(f.post("/api/devices", camera.clone(), cookie).status(), 201);
    camera["rtsp_port"] = json!(second.port);
    camera["name"] = json!("Back door");
    assert_eq!(f.post("/api/devices", camera.clone(), cookie).status(), 201);
    body(f.post("/api/devices", camera, cookie), 400);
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
fn public_telemetry_config_only_exposes_a_valid_browser_dsn() {
    let secrets = MemorySecretStore::default();
    for rejected in [
        "",
        "https://public:server-secret@sentry.example/42",
        "https://public@sentry.example/42?token=private",
    ] {
        let config = telemetry::BrowserConfig::parse(rejected);
        assert!(config.is_none());
        let f = Fixture::with_telemetry(&secrets, config);
        assert_eq!(body(f.get("/api/config/telemetry", ""), 200), Value::Null);
        assert!(
            !f.get("/", "").headers()["content-security-policy"]
                .to_str()
                .unwrap()
                .contains("connect-src")
        );
    }
    let f = Fixture::with_telemetry(
        &secrets,
        telemetry::BrowserConfig::parse("https://public@sentry.example/prefix/42"),
    );
    let config = f.get("/api/config/telemetry", "nvms_session=private");
    assert_eq!(config.headers()["cache-control"], "no-store");
    let config = body(config, 200);
    assert_eq!(config["dsn"], "https://public@sentry.example/prefix/42");
    assert_eq!(config.as_object().unwrap().len(), 4);
    assert!(
        config["release"]
            .as_str()
            .unwrap()
            .starts_with("unified-vms-gateway@")
    );
    assert!(config["environment"].is_string());
    assert!(config["tracesSampleRate"].is_number());
    let html = f.get("/", "");
    assert!(
        html.headers()["content-security-policy"]
            .to_str()
            .unwrap()
            .ends_with("connect-src 'self' https://sentry.example/prefix/api/42/envelope/")
    );
}

#[test]
fn serves_public_html_react_bundle_manifest_and_icon() {
    let f = Fixture::new();
    let mut html = f.get("/", "");
    assert_eq!(html.status(), 200);
    assert_eq!(html.headers()["content-type"], "text/html; charset=utf-8");
    assert!(
        html.headers()["content-security-policy"]
            .to_str()
            .unwrap()
            .contains("img-src 'self' blob: data: https://tile.openstreetmap.org;")
    );
    let html = html.body_mut().read_to_string().unwrap();
    assert!(html.contains("id=\"root\""));
    assert!(html.contains("href=\"/licenses.txt\""));
    assert!(!html.contains("/telemetry.js"));
    let telemetry = f.get("/telemetry.js", "");
    assert_eq!(telemetry.status(), 200);
    assert_eq!(
        telemetry.headers()["content-type"],
        "application/javascript; charset=utf-8"
    );
    let mut licenses = f.get("/licenses.txt", "");
    assert_eq!(licenses.status(), 200);
    assert!(
        licenses
            .body_mut()
            .read_to_string()
            .unwrap()
            .contains("leaflet")
    );
    for (path, mime) in [
        ("/app.js", "application/javascript; charset=utf-8"),
        ("/app.css", "text/css; charset=utf-8"),
    ] {
        assert!(html.contains(path));
        let mut asset = f.get(path, "");
        assert_eq!(asset.status(), 200);
        assert_eq!(asset.headers()["content-type"], mime);
        assert!(!asset.body_mut().read_to_string().unwrap().is_empty());
    }
    let manifest = f.get("/manifest.webmanifest", "");
    let mut sw = f.get("/sw.js", "");
    assert_eq!(
        sw.headers()["content-type"],
        "application/javascript; charset=utf-8"
    );
    assert!(
        sw.body_mut()
            .read_to_string()
            .unwrap()
            .contains("notificationclick")
    );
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
fn serves_shared_gpui_artwork_before_authentication() {
    let f = Fixture::new();
    for (path, mime, signature) in [
        ("/brand/logo.png", "image/png", &b"\x89PNG"[..]),
        (
            "/brand/auth-control-room.jpg",
            "image/jpeg",
            &b"\xff\xd8\xff"[..],
        ),
        (
            "/brand/auth-uvms-vault.jpg",
            "image/jpeg",
            &b"\xff\xd8\xff"[..],
        ),
        ("/brand/ezviz-dark.png", "image/png", &b"\x89PNG"[..]),
        ("/brand/ezviz-light.png", "image/png", &b"\x89PNG"[..]),
        ("/brand/hikvision-dark.svg", "image/svg+xml", &b"<svg"[..]),
        ("/brand/hikvision-light.svg", "image/svg+xml", &b"<svg"[..]),
        ("/brand/dahua-dark.svg", "image/svg+xml", &b"<svg"[..]),
        ("/brand/dahua-light.svg", "image/svg+xml", &b"<svg"[..]),
        ("/brand/imou-dark.svg", "image/svg+xml", &b"<svg"[..]),
        ("/brand/imou-light.svg", "image/svg+xml", &b"<svg"[..]),
    ] {
        let mut asset = f.get(path, "");
        assert_eq!(asset.status(), 200, "{path}");
        assert_eq!(asset.headers()["content-type"], mime, "{path}");
        let bytes = asset.body_mut().read_to_vec().unwrap();
        assert!(
            bytes.windows(signature.len()).any(|part| part == signature),
            "{path}"
        );
    }
    assert_eq!(f.get("/brand/missing.svg", "").status(), 404);
}

fn test_rtsp_camera() -> vms_simulator::SimServer {
    vms_simulator::SimServer::start(&vms_simulator::SimConfig {
        port: 0,
        cameras: 1,
        width: 320,
        height: 180,
        ..Default::default()
    })
    .unwrap()
}

#[test]
fn easy_connect_onvif_uses_the_selected_source_without_saving_it() {
    vms_media::init().unwrap();
    let camera = vms_simulator::SimServer::start(&vms_simulator::SimConfig {
        port: 0,
        cameras: 2,
        width: 320,
        height: 240,
        credentials: Some(("operator".into(), "test-camera-pass".into())),
        ..Default::default()
    })
    .unwrap();
    let server = Server::http("127.0.0.1:0").unwrap();
    let port = server.server_addr().to_ip().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let worker_stop = stop.clone();
    // Fixture for the metadata exchange only. RTSP performs the real Digest challenge.
    let worker = thread::spawn(move || {
        while !worker_stop.load(Ordering::Relaxed) {
            let Some(mut request) = server.recv_timeout(Duration::from_millis(50)).unwrap() else {
                continue;
            };
            let mut body = String::new();
            request.as_reader().read_to_string(&mut body).unwrap();
            let reply = if body.contains("GetSystemDateAndTime") {
                "<GetSystemDateAndTimeResponse/>"
            } else if body.contains("GetDeviceInformation") {
                "<GetDeviceInformationResponse><Model>Sim</Model></GetDeviceInformationResponse>"
            } else if body.contains("GetCapabilities") {
                "<Capabilities><Media><XAddr>/media</XAddr></Media></Capabilities>"
            } else if body.contains("GetServices") {
                "<GetServicesResponse/>"
            } else if body.contains("GetProfiles") {
                "<Profiles token='front'><Name>Front</Name><VideoSourceConfiguration><SourceToken>first</SourceToken></VideoSourceConfiguration></Profiles>
                 <Profiles token='gate'><Name>Gate</Name><VideoSourceConfiguration><SourceToken>second</SourceToken></VideoSourceConfiguration></Profiles>"
            } else if body.contains("GetStreamUri") && body.contains(">gate<") {
                "<MediaUri><Uri>rtsp://127.0.0.1/ch2/main</Uri></MediaUri>"
            } else {
                "<MediaUri><Uri>rtsp://127.0.0.1/offline</Uri></MediaUri>"
            };
            request
                .respond(tiny_http::Response::from_string(format!(
                    "<Envelope><Body>{reply}</Body></Envelope>"
                )))
                .unwrap();
        }
    });
    let f = Fixture::new();
    let login = f.bootstrap();
    let owner = session(&login);
    let site = body(
        f.post("/api/sites", json!({"name":"Site","timezone":"UTC"}), owner),
        201,
    );
    let draft = json!({"site_id":site["id"], "name":"NVR","brand":"onvif","mode":"local","host":"127.0.0.1",
        "http_port":port,"rtsp_port":camera.port,"username":"operator","password":"test-camera-pass"});
    let check = body(f.post("/api/connections/test", draft, owner), 200);
    assert!(!check.to_string().contains("test-camera-pass"));
    assert_eq!(check["channels"].as_array().unwrap().len(), 2);
    let request = |index| {
        f.post(
            "/api/connections/preview",
            json!({"ticket":check["ticket"],"index":index}),
            owner,
        )
    };
    assert_ne!(request(1).status(), 200);
    assert_eq!(request(2).status(), 200);
    stop.store(true, Ordering::Relaxed);
    worker.join().unwrap();
    assert_eq!(body(f.get("/api/devices", owner), 200), json!([]));
}

#[test]
fn easy_connect_device_problems_keep_their_retry_information_on_the_wire() {
    use vms_domain::DeviceProblem;
    for problem in [
        DeviceProblem::Locked {
            unlock_in_s: Some(60),
        },
        DeviceProblem::CredentialsRejected {
            tries_left: Some(1),
        },
        DeviceProblem::AccessDenied,
        DeviceProblem::RtspUnavailable,
        DeviceProblem::WrongBrand {
            detected: Some(vms_domain::Vendor::Hikvision),
        },
    ] {
        let wire = serde_json::to_value(&problem).unwrap();
        assert_eq!(wire["kind"], problem.code());
        assert_eq!(
            serde_json::from_value::<DeviceProblem>(wire).unwrap(),
            problem
        );
    }
}

#[test]
fn easy_connect_previews_one_unsaved_channel_and_imports_only_once() {
    let simulator = test_rtsp_camera();
    vms_media::init().unwrap();
    let f = Fixture::new();
    let login = f.bootstrap();
    let owner = session(&login);
    let second = f.login("admin", ACCOUNT);
    let other = session(&second);
    let site = body(
        f.post(
            "/api/sites",
            json!({"name":"Office","timezone":"UTC"}),
            owner,
        ),
        201,
    );
    let camera = json!({
        "site_id":site["id"], "name":"Door", "brand":"generic_rtsp", "mode":"local",
        "host":"127.0.0.1", "rtsp_port":simulator.port, "live_path":"/ch1/main", "sub_path":"/ch1/sub"
    });
    let post =
        |op: &str, input: Value, user: &str| f.post(&format!("/api/connections/{op}"), input, user);
    let check = || body(post("test", camera.clone(), owner), 200);
    let cancelled = check();
    let cancel = json!({"ticket":cancelled["ticket"]});
    assert_eq!(post("cancel", cancel.clone(), owner).status(), 204);
    assert_eq!(post("save", cancel, owner).status(), 410);
    let checked = check();
    assert!(checked["duplicate"].is_null());
    let ticket = &checked["ticket"];
    let preview = json!({"ticket":ticket,"index":1});
    let save = json!({"ticket":ticket});
    assert_eq!(post("preview", preview.clone(), other).status(), 410);
    assert_eq!(post("save", save.clone(), other).status(), 410);
    let unverified = body(post("save", save.clone(), owner), 400);
    assert!(unverified.to_string().contains("Preview a channel"));
    assert_eq!(
        post("preview", json!({"ticket":ticket,"index":2}), owner).status(),
        400
    );
    let mut response = post("preview", preview, owner);
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(response.headers()["content-type"], "image/jpeg");
    let jpeg = response.body_mut().read_to_vec().unwrap();
    let frame = image::load_from_memory(&jpeg).unwrap();
    assert!(frame.width() > 0 && frame.height() > 0);
    assert_eq!(body(f.get("/api/devices", owner), 200), json!([]));
    assert_eq!(
        post("save", json!({"ticket":ticket, "host":"192.0.2.7"}), owner).status(),
        400
    );
    let added = body(post("save", save.clone(), owner), 201);
    assert_eq!(post("save", save, owner).status(), 410);
    let id = added["channels"][0]["id"].as_str().unwrap();
    assert_eq!(
        f.get(&format!("/api/channels/{id}/stream.mjpeg?frames=1"), owner)
            .status(),
        200
    );
    let duplicate = check();
    assert_eq!(duplicate["duplicate"], "Door");
    assert_eq!(
        post(
            "save",
            json!({"ticket":duplicate["ticket"],"inventory_only":true}),
            owner
        )
        .status(),
        400
    );
    assert_eq!(
        body(f.get("/api/devices", owner), 200)
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let audit = body(f.get("/api/audit", owner), 200);
    let events = audit.as_array().unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|row| row["action"] == "device.test")
            .count(),
        3
    );
    assert!(!audit.to_string().contains(ticket.as_str().unwrap()));
}

#[test]
fn easy_connect_cancelled_attempt_never_leaves_a_hidden_draft() {
    let simulator = test_rtsp_camera();
    vms_media::init().unwrap();
    let f = Fixture::new();
    let login = f.bootstrap();
    let owner = session(&login);
    let site = body(
        f.post("/api/sites", json!({"name":"Lab","timezone":"UTC"}), owner),
        201,
    );
    let camera = |port: u16, attempt: &str| {
        json!({"site_id":site["id"], "name":"Door", "brand":"generic_rtsp", "mode":"local",
            "host":"127.0.0.1", "rtsp_port":port, "live_path":"/ch1/main", "attempt_id":attempt})
    };
    let post = |op: &str, input: Value| f.post(&format!("/api/connections/{op}"), input, owner);
    let cancel = |attempt: &str| post("cancel", json!({"attempt_id":attempt})).status();
    let alive = |ticket: &Value| post("preview", json!({"ticket":ticket,"index":2})).status();
    let attempt = || uuid::Uuid::new_v4().to_string();

    // Hold the first response until Stop. The gateway must not answer its challenge.
    let device = Server::http("127.0.0.1:0").unwrap();
    let port = device.server_addr().to_ip().unwrap().port();
    let recorder = |attempt: &str| {
        json!({"site_id":site["id"], "name":"Lab camera", "brand":"hikvision", "mode":"local",
            "host":"127.0.0.1", "http_port":port, "username":"viewer", "password":"fixture", "attempt_id":attempt})
    };
    let stopped = attempt();
    let late = thread::scope(|scope| {
        let test = scope.spawn(|| post("test", recorder(&stopped)));
        let first = device
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert!(
            first
                .headers()
                .iter()
                .all(|h| !h.field.equiv("Authorization"))
        );
        assert_eq!(cancel(&stopped), 204);
        assert_eq!(cancel(&stopped), 204, "cancel is idempotent");
        let challenge = tiny_http::Header::from_bytes(
            "WWW-Authenticate",
            r#"Digest realm="Camera", nonce="0123456789", qop="auth", algorithm=MD5"#,
        )
        .unwrap();
        first
            .respond(tiny_http::Response::empty(401).with_header(challenge))
            .unwrap();
        test.join().unwrap()
    });
    let late = body(late, 409);
    assert!(late.get("ticket").is_none(), "{late}");
    assert!(
        device.try_recv().unwrap().is_none(),
        "a stopped test attempted sign-in"
    );

    // Stop pressed after the gateway answered but before the browser read the ticket.
    let unread = attempt();
    let checked = body(post("test", camera(simulator.port, &unread)), 200);
    let second = f.login("admin", ACCOUNT);
    let foreign = session(&second);
    assert_eq!(
        f.post(
            "/api/connections/cancel",
            json!({"attempt_id":unread}),
            foreign
        )
        .status(),
        204
    );
    assert_eq!(
        alive(&checked["ticket"]),
        400,
        "a live draft refuses a missing channel"
    );
    assert_eq!(cancel(&unread), 204);
    assert_eq!(alive(&checked["ticket"]), 410);
    assert_eq!(cancel(&unread), 204);

    // The cancel overtook its test: the device is never contacted.
    let overtaken = attempt();
    assert_eq!(cancel(&overtaken), 204);
    assert_eq!(post("test", recorder(&overtaken)).status(), 409);
    assert!(device.try_recv().unwrap().is_none());

    // An attempt can't be reused to replace the draft it already produced.
    let reused = attempt();
    let first = body(post("test", camera(simulator.port, &reused)), 200);
    assert_eq!(post("test", camera(simulator.port, &reused)).status(), 409);
    assert_eq!(alive(&first["ticket"]), 400);
    assert_eq!(
        post("cancel", json!({"ticket":first["ticket"]})).status(),
        204
    );
    assert_eq!(alive(&first["ticket"]), 410);

    // Failed and refused checks release their place, so the session can keep testing.
    for _ in 0..40 {
        let blocked = json!({"site_id":site["id"],"name":"Lab", "brand":"hikvision",
            "mode":"serial", "host":"ABC123456","password":"fixture","attempt_id":attempt()});
        assert_eq!(post("test", blocked).status(), 400);
    }
    let fresh = body(post("test", camera(simulator.port, &attempt())), 200);
    assert_eq!(alive(&fresh["ticket"]), 400);
    assert_eq!(body(f.get("/api/devices", owner), 200), json!([]));
}

#[test]
fn easy_connect_authorizes_before_parsing_and_refuses_token_transports() {
    let f = Fixture::new();
    let login = f.bootstrap();
    let owner = session(&login);
    let op = json!({"username":"op","display_name":"Operator","password":ACCOUNT,"role":"operator","grants":[]});
    assert_eq!(f.post("/api/users", op, owner).status(), 201);
    let operator = f.login("op", ACCOUNT);
    let op = session(&operator);
    for method in ["accounts", "test", "save", "cancel", "preview"] {
        let path = format!("/api/connections/{method}");
        assert_eq!(f.post(&path, Value::Null, op).status(), 403);
        assert_eq!(f.post(&path, Value::Null, "").status(), 401);
    }
    assert_eq!(f.get("/api/connections/options", op).status(), 403);
    let accounts = "/api/connections/accounts";
    let panel = body(f.post(accounts, json!({"action":"list"}), owner), 200);
    assert_eq!(panel["capabilities"].as_array().unwrap().len(), 4);
    assert!(
        panel["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .all(|cap| cap["availability"]["kind"] == "unavailable")
    );
    let site = body(
        f.post("/api/sites", json!({"name":"Shop","timezone":"UTC"}), owner),
        201,
    );
    for provider in ["hik_connect", "dmss", "ezviz", "imou_life"] {
        let request = json!({"action":"begin","provider":provider,"site":site["id"],"region":"ID",
            "username":"synthetic-account","password":"never-forward"});
        let error = body(f.post(accounts, request, owner), 409);
        assert!(!error.to_string().contains("never-forward"));
        assert!(!error.to_string().contains("synthetic-account"));
    }
    assert_eq!(
        body(f.post(accounts, json!({"action":"list"}), owner), 200)["accounts"],
        json!([])
    );
    let options = body(f.get("/api/connections/options", owner), 200);
    assert_eq!(options.as_array().unwrap().len(), 4);
    for row in options.as_array().unwrap() {
        assert!(!row["account_reason"].as_str().unwrap().is_empty());
    }
    for brand in ["hikvision", "ezviz"] {
        let input = json!({"site_id":vms_domain::SiteId::new(),"name":"Camera","brand":brand,"mode":"serial","host":"ABC123456","password":"never-forward"});
        let response = body(f.post("/api/connections/test", input, owner), 400);
        assert!(!response.to_string().contains("never-forward"));
    }
}

#[test]
fn the_stream_status_says_why_a_camera_has_no_video() {
    let f = Fixture::new();
    let login = f.bootstrap();
    let cookie = session(&login);
    let channel = f.add_channel(Vendor::EzvizAccount);
    let path = |rest: &str| format!("/api/channels/{}/{rest}", channel.id);
    let problem = |query: &str| body(f.get(&path(query), cookie), 200)["problem"].clone();
    assert_eq!(problem("status?quality=main&transport=mjpeg"), Value::Null);

    let failed = f.get(&path("stream.mjpeg?quality=main&frames=1"), cookie);
    assert!(failed.status().as_u16() >= 400);
    let told = problem("status?quality=main&transport=mjpeg");
    assert!(
        told.as_str()
            .is_some_and(|t| t.starts_with("no linked account lists this camera")),
        "{told}"
    );
    assert_eq!(problem("status?quality=sub&transport=mjpeg"), Value::Null);
}

#[test]
fn an_ezviz_trial_signs_in_answers_its_checks_and_imports_over_the_web_api() {
    use vms_simulator::account_service::{
        AccountService, CODE, IMAGE_TEXT, Verification, sample_account,
    };

    const PASSWORD: &str = "Synthetic+pw 1";
    let mut account = sample_account("owner@example.com", PASSWORD, "apiisgp.ezvizlife.com");
    account.verification = Verification::Email;
    account.image_check = true;
    let vendor = AccountService::start(vec![account], 9).unwrap();
    let f = Fixture::with_ezviz(vendor.port);
    let login = f.bootstrap();
    let owner = session(&login);
    let accounts = "/api/connections/accounts";
    let send = |request: Value, status| body(f.post(accounts, request, owner), status);
    let ezviz = |panel: &Value| {
        panel["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["provider"] == "ezviz")
            .unwrap()["availability"]
            .clone()
    };
    let site = body(
        f.post("/api/sites", json!({"name":"Shop","timezone":"UTC"}), owner),
        201,
    )["id"]
        .clone();
    let begin = json!({"action":"begin","provider":"ezviz","site":site,"region":null,
        "username":"owner@example.com","password":PASSWORD});
    let trial = |enabled: bool| json!({"action":"trial","provider":"ezviz","enabled":enabled});

    // Off until an administrator turns it on; an operator can't, and nothing reaches the vendor.
    let off = ezviz(&send(json!({"action":"list"}), 200));
    assert_eq!(
        (&off["kind"], &off["reason"]),
        (&json!("unavailable"), &json!("trial_off"))
    );
    send(begin.clone(), 409);
    let op = json!({"username":"op","display_name":"Operator","password":ACCOUNT,"role":"operator","grants":[]});
    assert_eq!(f.post("/api/users", op, owner).status(), 201);
    let operator = f.login("op", ACCOUNT);
    assert_eq!(
        f.post(accounts, trial(true), session(&operator)).status(),
        403
    );
    send(
        json!({"action":"trial","provider":"dmss","enabled":true}),
        409,
    );
    assert_eq!(vendor.requests(), 0);

    assert_eq!(ezviz(&send(trial(true), 200))["kind"], "trial");
    let asked = send(begin, 200)["challenge"].clone();
    assert_eq!(asked["prompt"]["kind"], "image");
    assert!(
        asked["prompt"]["url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/gif;base64,")
    );
    let verify = |asked: &Value, code: &str| {
        send(
            json!({"action":"verify","link":asked["link"],"code":code}),
            200,
        )
    };
    let asked = verify(&asked, "0000")["challenge"].clone();
    assert_eq!(
        (&asked["prompt"]["kind"], &asked["wrong"]),
        (&json!("image"), &json!(true))
    );
    let asked = verify(&asked, IMAGE_TEXT)["challenge"].clone();
    assert_eq!(
        (&asked["prompt"]["kind"], &asked["wrong"]),
        (&json!("sent"), &json!(false))
    );
    let panel = verify(&asked, CODE);
    assert_eq!(panel["challenge"], Value::Null);
    assert_eq!(panel["sync_error"], Value::Null);
    let cameras = panel["cameras"].as_array().unwrap();
    assert_eq!(cameras.len(), 5);
    assert!(
        cameras
            .iter()
            .all(|c| c["relayed"] == true && c["importable"] == true)
    );
    let wire = panel.to_string();
    for private in ["owner@example.com", PASSWORD, CODE, "SIMQ10000001"] {
        assert!(!wire.contains(private), "{private}");
    }

    let chosen: Vec<_> = cameras.iter().map(|c| c["id"].clone()).collect();
    let imported = send(
        json!({"action":"import","account":panel["selected"],"site":site,"cameras":chosen,
            "save_without_video_check":true}),
        200,
    );
    assert!(
        imported["results"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["outcome"]["kind"] == "saved")
    );
    let devices = body(f.get("/api/devices", owner), 200);
    let recorder = devices
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["vendor"] == "ezviz_account")
        .unwrap()
        .clone();
    assert_eq!(
        (&recorder["brand"], &recorder["mode"]),
        (&json!("ezviz"), &json!("account"))
    );

    // The label's code may be saved later. The camera stays an account camera.
    let id = recorder["id"].as_str().unwrap();
    let edit = json!({"site_id":site,"name":recorder["name"],"host":recorder["host"],
        "password":"ABCDEF"});
    let saved = body(f.put(&format!("/api/devices/{id}"), edit, owner), 200);
    assert!(!saved.to_string().contains("ABCDEF"));
    f.app.login("admin", ACCOUNT).unwrap();
    let id = vms_domain::DeviceId::parse(id).unwrap();
    assert_eq!(
        f.app.device_username(&id).unwrap().as_deref(),
        Some("admin")
    );

    // Unlinking keeps the cameras and ends the vendor session.
    send(json!({"action":"unlink","account":panel["selected"]}), 200);
    assert_eq!(vendor.open_sessions(), 0);
    assert_eq!(
        body(f.get("/api/devices", owner), 200)
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(ezviz(&send(trial(false), 200))["reason"], "trial_off");
}

#[test]
fn generic_rtsp_path_edit_recovers_live_status_without_replacing_the_channel() {
    let simulator = test_rtsp_camera();
    vms_media::init().unwrap();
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
        "site_id":site["id"], "name":"Entrance", "brand":"generic_rtsp", "mode":"local",
        "host":"127.0.0.1", "rtsp_port":simulator.port, "live_path":"/ch1/main",
        "sub_path":"/ch1/sub",
    });
    let added = body(f.post("/api/devices", camera.clone(), cookie), 201);
    let device = format!("/api/devices/{}", added["device"]["id"].as_str().unwrap());
    let id = added["channels"][0]["id"].as_str().unwrap();
    let watch = format!("/api/channels/{id}/stream.mjpeg?quality=main&frames=1");
    let status = format!("/api/channels/{id}/status?quality=main");
    assert_eq!(f.get(&watch, cookie).status(), 200);

    camera["live_path"] = json!("rtsp://127.0.0.1/invalid");
    camera["name"] = json!("Not saved");
    assert_eq!(f.put(&device, camera.clone(), cookie).status(), 400);
    let stored = body(f.get("/api/devices", cookie), 200);
    assert_eq!(stored[0]["live_path"], "/ch1/main");
    assert_eq!(stored[0]["name"], "Entrance");

    camera["name"] = json!("Entrance");
    camera["live_path"] = json!("/nonexistent");
    camera.as_object_mut().unwrap().remove("sub_path");
    let edited = body(f.put(&device, camera.clone(), cookie), 200);
    assert_eq!(edited["channels"][0]["id"], id);
    assert_eq!(edited["device"]["live_path"], "/nonexistent");
    assert_eq!(edited["device"]["sub_path"], "/ch1/sub");
    assert_eq!(f.get(&watch, cookie).status(), 504);
    let failed = body(f.get(&status, cookie), 200);
    assert_eq!(
        failed["state"]["Offline"]["failure"], "not_found",
        "{failed}"
    );
    assert_eq!(failed["label"], "Offline: Stream not found");
    assert_eq!(failed["stats"]["wrong_passwords"], 0);

    camera["live_path"] = json!("/ch1/main");
    camera["sub_path"] = json!("");
    let recovered = body(f.put(&device, camera, cookie), 200);
    assert_eq!(recovered["channels"][0]["id"], id);
    assert_eq!(recovered["device"]["sub_path"], Value::Null);
    assert_eq!(f.get(&watch, cookie).status(), 200);
    assert_eq!(body(f.get(&status, cookie), 200)["state"], "Playing");
}

#[test]
fn streams_simulated_camera_and_shares_session_with_snapshot() {
    let simulator = test_rtsp_camera();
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

#[test]
fn streams_h264_fmp4_passthrough_and_reports_codec_in_status() {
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
        "site_id":site["id"], "name":"Gate", "brand":"generic_rtsp", "mode":"local",
        "host":"127.0.0.1", "rtsp_port":simulator.port, "live_path":"/ch1/main", "sub_path":"/ch1/sub"
    }), cookie), 201);
    let id = camera["channels"][0]["id"].as_str().unwrap();
    let path = |op| format!("/api/channels/{id}/{op}?quality=sub");

    assert_eq!(f.get(&path("stream.mp4"), "").status(), 401);

    let mut stream = f.get(&path("stream.mp4"), cookie);
    assert_eq!(stream.status(), 200);
    assert_eq!(stream.headers()["content-type"], "video/mp4");
    assert_eq!(stream.headers()["x-vms-transport"], "fmp4");
    let codec = stream.headers()["x-vms-codec"].to_str().unwrap().to_owned();
    assert!(codec.starts_with("avc1."), "unexpected codec: {codec}");

    // Read until we have the ftyp + moov init segment and at least one moof + mdat fragment.
    let mut reader = stream.body_mut().as_reader();
    let mut collected = Vec::new();
    let mut buf = [0u8; 4096];
    let mut saw_moof = false;
    let mut saw_mdat = false;
    for _ in 0..128 {
        let n = reader.read(&mut buf).unwrap();
        assert!(n > 0, "stream ended before delivering fMP4 fragment");
        collected.extend_from_slice(&buf[..n]);
        if collected.windows(4).any(|w| w == b"moof") {
            saw_moof = true;
        }
        if collected.windows(4).any(|w| w == b"mdat") {
            saw_mdat = true;
        }
        if saw_moof && saw_mdat {
            break;
        }
    }
    assert_eq!(&collected[4..8], b"ftyp");
    assert!(collected.windows(4).any(|w| w == b"moov"));
    assert!(saw_moof && saw_mdat, "expected moof+mdat fragment");

    let status = body(f.get(&path("status"), cookie), 200);
    assert_eq!(status["state"], "Playing");
    assert_eq!(status["transport"], "fmp4");
    assert_eq!(status["codec"], codec);
    // A viewer showing the MJPEG fallback reads the MJPEG session, not the fMP4 one.
    let mjpeg_status = body(f.get(&(path("status") + "&transport=mjpeg"), cookie), 200);
    assert_ne!(mjpeg_status["transport"], "fmp4");

    // MJPEG fallback remains available alongside fMP4.
    let mut fallback = f.get(&(path("stream.mjpeg") + "&frames=1"), cookie);
    assert_eq!(fallback.status(), 200);
    let mut mjpeg_bytes = Vec::new();
    fallback
        .body_mut()
        .as_reader()
        .read_to_end(&mut mjpeg_bytes)
        .unwrap();
    assert!(mjpeg_bytes.starts_with(b"--uvmsframe\r\n"));
}

/// The `mvhd` duration of an MP4, in seconds.
fn mp4_duration_secs(bytes: &[u8]) -> f64 {
    let at = bytes.windows(4).position(|w| w == b"mvhd").unwrap();
    let body = &bytes[at + 4..];
    let be32 = |range: std::ops::Range<usize>| u32::from_be_bytes(body[range].try_into().unwrap());
    if body[0] == 1 {
        let duration = u64::from_be_bytes(body[24..32].try_into().unwrap());
        duration as f64 / f64::from(be32(20..24))
    } else {
        f64::from(be32(16..20)) / f64::from(be32(12..16))
    }
}

#[test]
fn recorder_exports_are_as_long_as_the_requested_range() {
    use vms_simulator::isapi::{IsapiConfig, IsapiServer};

    vms_media::init().unwrap();
    // No replay length: the recorder keeps sending past the range end, as a live replay can.
    let rtsp = vms_simulator::SimServer::start(&vms_simulator::SimConfig {
        port: 0,
        cameras: 1,
        width: 320,
        height: 180,
        credentials: Some(("viewer".into(), "Sim-pass-123".into())),
        ..Default::default()
    })
    .unwrap();
    let isapi = IsapiServer::start(IsapiConfig {
        port: 0,
        cameras: 1,
        username: "viewer".into(),
        password: "Sim-pass-123".into(),
    })
    .unwrap();
    let f = Fixture::new();
    let login = f.bootstrap();
    let cookie = session(&login);
    let site = body(
        f.post("/api/sites", json!({"name":"Lab","timezone":"UTC"}), cookie),
        201,
    );
    let recorder = body(
        f.post(
            "/api/devices",
            json!({
                "site_id":site["id"], "name":"Simulator", "brand":"hikvision", "mode":"local",
                "host":"127.0.0.1", "http_port":isapi.port, "rtsp_port":rtsp.port,
                "username":"viewer", "password":"Sim-pass-123",
            }),
            cookie,
        ),
        201,
    );
    let channel = recorder["channels"][0]["id"].as_str().unwrap();
    let now = chrono::Utc::now();
    let clip = body(
        f.post(
            &format!("/api/channels/{channel}/exports"),
            json!({
                "start": (now - chrono::Duration::seconds(60)).to_rfc3339(),
                "end": (now - chrono::Duration::seconds(57)).to_rfc3339(),
            }),
            cookie,
        ),
        200,
    );
    let mut file = f.get(clip["download_url"].as_str().unwrap(), cookie);
    assert_eq!(file.status(), 200);
    let secs = mp4_duration_secs(&file.body_mut().read_to_vec().unwrap());
    assert!(
        (2.0..=3.2).contains(&secs),
        "exported {secs:.2} s for a 3 s range"
    );
}

#[test]
fn playback_ranges_are_cut_to_one_hour_before_reaching_the_recorder() {
    let start = chrono::Utc::now();
    let day = TimeRange::new(start, start + chrono::Duration::hours(6)).unwrap();
    let capped = crate::streams::cap_playback_range(day);
    assert_eq!(capped.start, start);
    assert_eq!(capped.end, start + chrono::Duration::hours(1));
    let short = TimeRange::new(start, start + chrono::Duration::minutes(5)).unwrap();
    assert_eq!(crate::streams::cap_playback_range(short), short);
}

#[test]
fn exports_support_inline_preview_and_byte_range_requests() {
    let f = Fixture::new();
    let login = f.bootstrap();
    let cookie = session(&login);
    let camera = f.add_channel(Vendor::GenericRtsp);
    f.app.login("admin", ACCOUNT).unwrap();
    let now = chrono::Utc::now();
    let job = ExportJob {
        id: vms_domain::ExportId::new(),
        channel_id: camera.id.clone(),
        range: TimeRange::new(now - chrono::Duration::seconds(30), now).unwrap(),
        state: ExportState::Completed,
        output_path: None,
        sha256: Some("abc123".into()),
        bytes: Some(32),
        error: None,
        requested_by: None,
        created_at: now,
        finished_at: Some(now),
    };
    let name = format!("clip_{}.mp4", job.id);
    let dir = f.data_dir.join("exports");
    std::fs::create_dir_all(&dir).unwrap();
    let file_path = dir.join(&name);
    let payload: Vec<u8> = (0u8..32).collect();
    std::fs::write(&file_path, &payload).unwrap();
    let mut stored = job;
    stored.output_path = Some(file_path.to_string_lossy().into_owned());
    let db = Database::open(f.data_dir.join("vms.sqlite3")).unwrap();
    db.save_export_job(&stored).unwrap();

    // Standard download has attachment disposition and advertises Accept-Ranges.
    let dl = f.get(&format!("/api/exports/{name}"), cookie);
    assert_eq!(dl.status(), 200);
    assert_eq!(dl.headers()["accept-ranges"], "bytes");
    assert!(
        dl.headers()["content-disposition"]
            .to_str()
            .unwrap()
            .starts_with("attachment;")
    );

    // Inline playback with Range header returns 206 Partial Content.
    let mut partial = f
        .http
        .get(&format!("{}/api/exports/{name}?inline=1", f.address))
        .header("Cookie", cookie)
        .header("Range", "bytes=4-15")
        .call()
        .unwrap();
    assert_eq!(partial.status(), 206);
    assert_eq!(partial.headers()["content-range"], "bytes 4-15/32");
    assert!(
        partial.headers()["content-disposition"]
            .to_str()
            .unwrap()
            .starts_with("inline;")
    );
    let slice = partial.body_mut().read_to_vec().unwrap();
    assert_eq!(slice, &payload[4..=15]);

    // Out-of-bounds range returns 416.
    let oob = f
        .http
        .get(&format!("{}/api/exports/{name}?inline=1", f.address))
        .header("Cookie", cookie)
        .header("Range", "bytes=100-200")
        .call()
        .unwrap();
    assert_eq!(oob.status(), 416);
    assert_eq!(oob.headers()["content-range"], "bytes */32");
}

#[test]
fn streams_h264_fmp4_playback_from_simulated_recorder() {
    use vms_simulator::isapi::{IsapiConfig, IsapiServer};

    vms_media::init().unwrap();
    let rtsp = vms_simulator::SimServer::start(&vms_simulator::SimConfig {
        port: 0,
        cameras: 1,
        width: 320,
        height: 180,
        credentials: Some(("viewer".into(), "Sim-pass-123".into())),
        replay_secs: Some(3),
        ..Default::default()
    })
    .unwrap();
    let isapi = IsapiServer::start(IsapiConfig {
        port: 0,
        cameras: 1,
        username: "viewer".into(),
        password: "Sim-pass-123".into(),
    })
    .unwrap();
    let f = Fixture::new();
    let login = f.bootstrap();
    let cookie = session(&login);
    let site = body(
        f.post("/api/sites", json!({"name":"Lab","timezone":"UTC"}), cookie),
        201,
    );
    let recorder = body(
        f.post(
            "/api/devices",
            json!({
                "site_id":site["id"], "name":"Simulator", "brand":"hikvision", "mode":"local",
                "host":"127.0.0.1", "http_port":isapi.port, "rtsp_port":rtsp.port,
                "username":"viewer", "password":"Sim-pass-123",
            }),
            cookie,
        ),
        201,
    );
    let channel = recorder["channels"][0]["id"].as_str().unwrap();
    let now = chrono::Utc::now();
    let start = (now - chrono::Duration::seconds(20)).to_rfc3339();
    let end = (now - chrono::Duration::seconds(17)).to_rfc3339();
    let url = format!("/api/channels/{channel}/playback.mp4?start={start}&end={end}");
    let mut playback = f.get(&url, cookie);
    assert_eq!(playback.status(), 200);
    assert_eq!(playback.headers()["content-type"], "video/mp4");
    assert_eq!(playback.headers()["x-vms-transport"], "fmp4");
    assert!(
        playback.headers()["x-vms-codec"]
            .to_str()
            .unwrap()
            .starts_with("avc1.")
    );
    let bytes = playback.body_mut().read_to_vec().unwrap();
    assert!(bytes.len() > 1_000);
    assert_eq!(&bytes[4..8], b"ftyp");
    assert!(bytes.windows(4).any(|w| w == b"moov"));
    assert!(bytes.windows(4).any(|w| w == b"moof"));
    assert!(bytes.windows(4).any(|w| w == b"mdat"));
}

#[test]
fn slow_fmp4_response_delivers_the_requested_video_range() {
    // The recorder keeps sending past the requested ten seconds.
    let rtsp = vms_simulator::SimServer::start(&vms_simulator::SimConfig {
        port: 0,
        cameras: 1,
        width: 320,
        height: 180,
        fps: 25,
        credentials: Some(("viewer".into(), "Sim-pass-123".into())),
        replay_secs: Some(13),
        ..Default::default()
    })
    .unwrap();
    let f = Fixture::new();
    assert_eq!(f.bootstrap().status(), 201);
    let channel = f.add_channel(Vendor::Hikvision);
    let db = Database::open(f.data_dir.join("vms.sqlite3")).unwrap();
    let mut device = db.device(&channel.device_id).unwrap();
    device.rtsp_port = rtsp.port;
    let app = f.app.isolated_session();
    let user = app.login("admin", ACCOUNT).unwrap().user;
    let credential = vms_security::DeviceCredential::new("viewer", "Sim-pass-123");
    app.save_device(&mut device, Some(&credential)).unwrap();
    let sessions = auth::Sessions::default();
    let token = sessions.issue(app, user.id);
    let request = tiny_http::TestRequest::new()
        .with_header(
            tiny_http::Header::from_bytes("Authorization", format!("Bearer {token}")).unwrap(),
        )
        .into();
    let session = sessions.get(&request).unwrap();
    let start = chrono::Utc::now() - chrono::Duration::minutes(1);
    let range = TimeRange::new(start, start + chrono::Duration::seconds(10)).unwrap();
    let response = streams::Pool::default()
        .playback_fmp4(session, channel.id, range)
        .unwrap_or_else(|err| err.response());
    assert_eq!(response.status_code().0, 200);

    // Pause the response reader itself so socket buffering cannot hide a full playback queue.
    thread::sleep(Duration::from_secs(11));
    let mut video = Vec::new();
    response.into_reader().read_to_end(&mut video).unwrap();
    let frames: u32 = video
        .windows(12)
        .filter(|w| &w[..4] == b"trun")
        .map(|w| u32::from_be_bytes(w[8..12].try_into().unwrap()))
        .sum();
    assert!(
        (245..=255).contains(&frames),
        "received {frames} frames for a 10 s range at 25 fps"
    );
}

/// A browser opens several connections at once and keeps them open.
#[test]
fn connections_opened_together_are_all_answered() {
    use std::io::{Read, Write};
    use std::net::TcpStream;

    let gateway = Fixture::new();
    let address = gateway.address.trim_start_matches("http://");
    let ask = || {
        let mut connection = TcpStream::connect(address).unwrap();
        write!(
            connection,
            "GET /api/health HTTP/1.1\r\nHost: {address}\r\n\r\n"
        )
        .unwrap();
        connection
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let answered = connection.read(&mut [0; 64]).is_ok();
        (connection, answered)
    };
    let mut unanswered = 0;
    let mut open = Vec::new();
    for _ in 0..200 {
        let together = std::sync::Barrier::new(8);
        let burst: Vec<_> = thread::scope(|scope| {
            let asks: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        together.wait();
                        ask()
                    })
                })
                .collect();
            asks.into_iter().map(|ask| ask.join().unwrap()).collect()
        });
        unanswered += burst.iter().filter(|(_, answered)| !answered).count();
        // One connection of the last burst ends, which leaves one idle thread for the next.
        open = burst;
        open.pop();
        thread::sleep(Duration::from_millis(5));
    }
    drop(open);
    assert_eq!(unanswered, 0);
}
