//! End-to-end headless GPUI window + synthetic recorder QA suite.
//!
//! Exercises real `Root` windows (`VisualTestContext`), keyboard shortcuts, focus restoration,
//! modal/menu occlusion, Taffy flex bounds at 1440x900 and 1280x800, live GStreamer RTSP
//! decoding against `SimServer`, ISAPI playback search against `IsapiServer`, audit hash
//! verification/CSV export, user RBAC boundaries, and clean sign-out isolation.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AppContext, Entity, Keystroke, Modifiers, Pixels, Point, Size, TestAppContext, VisualContext,
    VisualTestContext, px, size,
};
use vms_application::AppService;
use vms_domain::{
    Action, AlarmKind, CameraGroup, ChannelId, Device, GridSize, RecordingKind, RecordingSpan,
    Role, Site, SiteId, TimeRange, Vendor,
};
use vms_security::{DeviceCredential, MemorySecretStore, SecretStore};
use vms_simulator::isapi::{IsapiConfig, IsapiServer};
use vms_simulator::{SimConfig, SimServer};
use vms_storage::{AuditOutcome, Database, NewAuditEvent};
use vms_vendors::RtspStatus;

use crate::alarms::AlarmRow;
use crate::audit_ui::ChainStatus;
use crate::connect_rules::{Alternative, ItemOutcome, Method, account_cards};
use crate::device_wizard::{PictureState, Step, TestState};
use crate::dialog::Dialog;
use crate::events::EventRow;
use crate::root::{Page, Root, Screen};

struct TestDataGuard {
    _dir: tempfile::TempDir,
}

impl TestDataGuard {
    fn new() -> (Self, std::path::PathBuf) {
        let dir = tempfile::tempdir().expect("temp data dir");
        let path = dir.path().to_path_buf();
        crate::set_test_data_dir(Some(path.clone()));
        (Self { _dir: dir }, path)
    }
}

impl Drop for TestDataGuard {
    fn drop(&mut self) {
        crate::set_test_data_dir(None);
    }
}

fn init_app_context(cx: &mut TestAppContext) {
    let _ = vms_media::init();
    cx.update(|cx| {
        crate::theme::init();
        crate::text_input::bind_keys(cx);
        crate::dialog::bind_keys(cx);
        crate::palette::bind_keys(cx);
    });
}

fn open_root_window(
    cx: &mut TestAppContext,
    app: impl Into<crate::backend::Backend>,
    win_size: Size<Pixels>,
) -> (Entity<Root>, &mut VisualTestContext) {
    let secrets = Arc::new(MemorySecretStore::persistent_for_tests());
    let (view, vcx) =
        cx.add_window_view(|window, cx| Root::new(app, crate::data_dir(), secrets, window, cx));
    vcx.simulate_resize(win_size);
    let _ = vcx.refresh();
    vcx.run_until_parked();
    (view, vcx)
}

#[gpui::test]
async fn qa_gateway_fleet_does_not_treat_redacted_credentials_as_missing(cx: &mut TestAppContext) {
    let (_guard, _data_dir) = TestDataGuard::new();
    init_app_context(cx);

    let gateway = Arc::new(crate::gateway::Gateway::new("http://127.0.0.1:1").unwrap());
    let app = Arc::new(AppService::new(
        Database::open_in_memory().unwrap(),
        Arc::new(MemorySecretStore::persistent_for_tests()),
    ));
    let (view, vcx) = open_root_window(
        cx,
        crate::backend::Backend::Remote(gateway),
        size(px(1440.), px(900.)),
    );
    view.update(vcx, |root, _| {
        let recorder = Device::new(SiteId::new(), "Recorder", Vendor::Hikvision, "192.0.2.1");
        let id = recorder.id.clone();
        root.devices.push(recorder);

        assert!(!root.device_needs_password(&root.devices[0]));
        assert_eq!(root.fleet_counts(), (0, 0, 1, 0));
        assert_eq!(root.fleet_pulse().0, "0 cams · 1 device");

        root.device_health.insert(
            id.clone(),
            crate::root::DeviceHealth::Failed {
                problem: vms_domain::DeviceProblem::PasswordMissing,
                detail: String::new(),
            },
        );
        assert!(root.device_needs_password(&root.devices[0]));
        assert_eq!(root.fleet_pulse().0, "0 cams · 1 device · 1 attention");

        root.device_health.remove(&id);
        root.app = app.into();
        assert!(root.device_needs_password(&root.devices[0]));
        assert_eq!(root.fleet_pulse().0, "0 cams · 0/1 OK · 1 attention");
    });
}

#[gpui::test]
async fn qa_a_site_link_fleet_opens_on_the_workspace_without_signing_in(cx: &mut TestAppContext) {
    let (_guard, _data_dir) = TestDataGuard::new();
    init_app_context(cx);

    let fleet = Arc::new(crate::site_fleet::Fleet::new(
        "127.0.0.1:9".parse().unwrap(),
        vms_sitelink::OwnerToken::parse("fleet-start-in-main-ok").unwrap(),
        None,
        None,
    ));
    let (view, vcx) = open_root_window(
        cx,
        crate::backend::Backend::Fleet(fleet),
        size(px(1440.), px(900.)),
    );

    view.read_with(vcx, |root, _| assert_eq!(root.screen, Screen::Main));
    assert!(vcx.debug_bounds("login-form-col").is_none());
}

/// Opens Add shop from the sidebar and asks for a code for a shop named `name`.
fn ask_for_shop_code(vcx: &mut VisualTestContext, win_size: Size<Pixels>, name: &str) {
    let add = assert_bounds_within(vcx, "add-shop", win_size, 12.);
    vcx.simulate_click(add.center(), Modifiers::none());
    redraw(vcx);
    vcx.simulate_input(name);
    vcx.simulate_keystrokes("enter");
    redraw(vcx);
}

/// The code the open Add shop dialog shows, and what its QR encodes, if it shows one.
fn shown_pairing(
    view: &Entity<Root>,
    vcx: &mut VisualTestContext,
) -> Option<(vms_sitelink::Code, String)> {
    view.read_with(vcx, |root, _| match &root.dialog {
        Some(Dialog::AddShop(d)) => match &d.stage {
            crate::add_shop::Stage::Pairing(pairing) => {
                Some((pairing.code.clone(), pairing.scan()))
            }
            crate::add_shop::Stage::Naming { .. } => None,
        },
        _ => None,
    })
}

/// The code the open Add shop dialog shows, if it shows one.
fn shown_shop_code(view: &Entity<Root>, vcx: &mut VisualTestContext) -> Option<vms_sitelink::Code> {
    shown_pairing(view, vcx).map(|(code, _)| code)
}

#[gpui::test]
async fn qa_a_fleet_adds_the_shop_that_pairs_with_the_code_it_shows(cx: &mut TestAppContext) {
    use crate::add_shop::{CODE_TTL, POLL, Problem};
    use crate::site_fleet::Shop;
    use crate::site_link_config::SiteLinkConfig;
    use vms_sitelink::LinkState;

    let (_guard, data_dir) = TestDataGuard::new();
    init_app_context(cx);
    let owner = vms_sitelink::OwnerToken::parse("fleet-add-shop-owner").unwrap();
    let hub = vms_sitelink::Hub::bind("127.0.0.1:0", "127.0.0.1:0", owner.clone()).unwrap();
    let north = crate::site_fleet::tests::ShopLab::open("North", 320, 240);
    let fleet = Arc::new(crate::site_fleet::Fleet::new(
        hub.center_addr(),
        owner,
        None,
        None,
    ));
    let win_size = size(px(1440.), px(900.));
    let (view, vcx) = open_root_window(cx, crate::backend::Backend::Fleet(fleet.clone()), win_size);
    assert!(vcx.debug_bounds("shop-0").is_none());

    ask_for_shop_code(vcx, win_size, "Somewhere else");
    let (dismissed, scan) = shown_pairing(&view, vcx).expect("a code");
    assert_eq!(
        scan,
        dismissed.as_str(),
        "a plaintext fleet's QR is the code alone"
    );
    let qr = vcx.debug_bounds("shop-qr").expect("a QR");
    assert_eq!(qr.size.width, qr.size.height);
    assert!(vcx.debug_bounds("shop-code").is_some());
    vcx.simulate_keystrokes("escape");
    redraw(vcx);
    view.read_with(vcx, |root, _| assert!(root.dialog.is_none()));

    ask_for_shop_code(vcx, win_size, "North");
    let expired = shown_shop_code(&view, vcx).expect("a code");
    vcx.executor().advance_clock(CODE_TTL);
    redraw(vcx);
    view.read_with(vcx, |root, _| match &root.dialog {
        Some(Dialog::AddShop(d)) => assert!(matches!(d.problem, Some(Problem::Expired))),
        _ => panic!("the dialog closed when its code expired"),
    });
    assert_eq!(shown_shop_code(&view, vcx), None);

    vcx.simulate_keystrokes("enter");
    redraw(vcx);
    let code = shown_shop_code(&view, vcx).expect("a new code");
    assert_ne!(code, expired);
    let _agent = north.pair_with_code(&hub, &code);
    vcx.executor().advance_clock(POLL);
    redraw(vcx);

    let shops = fleet.shops();
    let [(Shop { name, .. }, LinkState::Online)] = shops.as_slice() else {
        panic!("{shops:?}");
    };
    assert_eq!(name, "North");
    view.read_with(vcx, |root, _| {
        assert!(root.dialog.is_none());
        assert!(root.devices.iter().any(|device| device.id == north.device));
    });
    assert!(vcx.debug_bounds("shop-0").is_some());
    let saved = SiteLinkConfig::load(&data_dir).expect("the shop is saved");
    assert_eq!(saved.hub, hub.center_addr());
    assert_eq!(saved.shops, [shops[0].0.clone()]);

    let _late = north.pair_with_code(&hub, &dismissed);
    vcx.executor().advance_clock(POLL);
    redraw(vcx);
    assert_eq!(fleet.shops().len(), 1);
    assert_eq!(SiteLinkConfig::load(&data_dir).unwrap().shops.len(), 1);
    north.close();
}

#[gpui::test]
async fn qa_a_pinned_fleet_shows_one_scan_that_pairs_its_shop_over_tls(cx: &mut TestAppContext) {
    use crate::add_shop::POLL;
    use crate::site_fleet::Shop;
    use crate::site_link_config::SiteLinkConfig;
    use vms_sitelink::{Hub, HubIdentity, IdentityPem, Invite, LinkState, OwnerToken};

    let (_guard, data_dir) = TestDataGuard::new();
    init_app_context(cx);
    let owner = OwnerToken::parse("fleet-invite-shop-owner").unwrap();
    let identity = HubIdentity::from_pem(&IdentityPem::generate().unwrap()).unwrap();
    let pin = identity.fingerprint().clone();
    let hub = Hub::bind_tls("127.0.0.1:0", "127.0.0.1:0", owner.clone(), &identity).unwrap();
    let north = crate::site_fleet::tests::ShopLab::open("North", 320, 240);
    let fleet = Arc::new(crate::site_fleet::Fleet::new(
        hub.center_addr(),
        owner,
        Some(pin.clone()),
        Some(hub.agent_addr()),
    ));
    let win_size = size(px(1440.), px(900.));
    let (view, vcx) = open_root_window(cx, crate::backend::Backend::Fleet(fleet.clone()), win_size);

    ask_for_shop_code(vcx, win_size, "North");
    let (code, scan) = shown_pairing(&view, vcx).expect("a code");
    assert_eq!(
        scan,
        format!(
            "sitelink://v1/{}/{}/{}",
            hub.agent_addr(),
            pin.as_str(),
            code.as_str()
        )
    );
    assert!(vcx.debug_bounds("shop-qr").is_some());
    assert!(vcx.debug_bounds("shop-code").is_some());

    let _agent = north.pair_with_invite(&Invite::parse(&scan).unwrap());
    vcx.executor().advance_clock(POLL);
    redraw(vcx);

    let shops = fleet.shops();
    let [(Shop { name, .. }, LinkState::Online)] = shops.as_slice() else {
        panic!("{shops:?}");
    };
    assert_eq!(name, "North");
    view.read_with(vcx, |root, _| {
        assert!(root.dialog.is_none());
        assert!(root.devices.iter().any(|device| device.id == north.device));
    });
    let saved = SiteLinkConfig::load(&data_dir).expect("the shop is saved");
    assert_eq!(saved.agent, Some(hub.agent_addr()));
    assert_eq!(saved.shops, [shops[0].0.clone()]);
    north.close();
}

#[gpui::test]
async fn qa_an_empty_fleet_asks_for_its_first_shop(cx: &mut TestAppContext) {
    use crate::site_fleet::Shop;

    let (_guard, _data_dir) = TestDataGuard::new();
    init_app_context(cx);
    let fleet = Arc::new(crate::site_fleet::Fleet::new(
        "127.0.0.1:9".parse().unwrap(),
        vms_sitelink::OwnerToken::parse("fleet-first-shop-owner").unwrap(),
        None,
        None,
    ));
    let win_size = size(px(1440.), px(900.));
    let (view, vcx) = open_root_window(cx, crate::backend::Backend::Fleet(fleet.clone()), win_size);

    assert!(vcx.debug_bounds("no-cameras-assigned").is_none());
    let add = assert_bounds_within(vcx, "first-shop", win_size, 12.);
    vcx.simulate_click(add.center(), Modifiers::none());
    redraw(vcx);
    view.read_with(vcx, |root, _| {
        assert!(matches!(root.dialog, Some(Dialog::AddShop(_))));
    });

    vcx.simulate_keystrokes("escape");
    fleet
        .join(Shop {
            site: SiteId::new(),
            name: "North".into(),
        })
        .unwrap();
    view.update(vcx, |_, cx| cx.notify());
    redraw(vcx);
    assert!(vcx.debug_bounds("no-cameras-assigned").is_some());
}

const HUB_PIN: &str = "3f1c9a0e3f1c9a0e3f1c9a0e3f1c9a0e3f1c9a0e3f1c9a0e3f1c9a0e3f1c9a0e";

/// Types `hub`, `fingerprint`, `token` and the shop connection address `agent` into the open
/// shop console settings and presses Enter.
fn enter_site_link(
    view: &Entity<Root>,
    vcx: &mut VisualTestContext,
    hub: &str,
    fingerprint: &str,
    token: &str,
    agent: &str,
) {
    with_root(view, vcx, |root, _, cx| {
        let Some(Dialog::SiteLink(d)) = &root.dialog else {
            panic!("the shop console settings are not open");
        };
        d.hub.update(cx, |t, cx| t.set_text(hub.to_string(), cx));
        d.fingerprint
            .update(cx, |t, cx| t.set_text(fingerprint.to_string(), cx));
        d.token
            .update(cx, |t, cx| t.set_text(token.to_string(), cx));
        d.agent
            .update(cx, |t, cx| t.set_text(agent.to_string(), cx));
    });
    vcx.simulate_keystrokes("enter");
    redraw(vcx);
}

/// A fresh install's window and its password store.
fn fresh_install(
    cx: &mut TestAppContext,
    win_size: Size<Pixels>,
) -> (Entity<Root>, &mut VisualTestContext, Arc<dyn SecretStore>) {
    init_app_context(cx);
    let app = Arc::new(AppService::new(
        Database::open_in_memory().unwrap(),
        Arc::new(MemorySecretStore::persistent_for_tests()),
    ));
    let (view, vcx) = open_root_window(cx, app, win_size);
    let secrets = view.read_with(vcx, |root, _| {
        assert!(root.bootstrap);
        root.secrets.clone()
    });
    (view, vcx, secrets)
}

#[gpui::test]
async fn qa_a_fresh_install_saves_the_shop_console_for_its_next_launch(cx: &mut TestAppContext) {
    use crate::site_link_config::{SiteLinkConfig, load_owner, load_plan};

    let (_guard, data_dir) = TestDataGuard::new();
    let win_size = size(px(1440.), px(900.));
    let (view, vcx, secrets) = fresh_install(cx, win_size);
    let hub = "203.0.113.7:7443";
    let agent = "203.0.113.7:7700";

    let open = assert_bounds_within(vcx, "first-run-console", win_size, 12.);
    vcx.simulate_click(open.center(), Modifiers::none());
    redraw(vcx);
    let typed_pin = format!(" {} ", HUB_PIN.to_uppercase());
    enter_site_link(
        &view,
        vcx,
        hub,
        &typed_pin,
        "site-link-owner-token-1",
        &format!(" {agent} "),
    );

    let plan = load_plan(&data_dir, secrets.as_ref()).expect("the next launch opens the console");
    assert_eq!(plan.fleet.hub(), hub.parse().unwrap());
    assert_eq!(plan.fleet.fingerprint(), Some(HUB_PIN));
    assert_eq!(plan.fleet.agent(), Some(agent.parse().unwrap()));
    assert!(plan.shops.is_empty());
    assert!(vcx.debug_bounds("site-link-reopen").is_some());
    view.read_with(vcx, |root, _| assert!(root.app.fleet().is_none()));

    vcx.simulate_keystrokes("escape");
    redraw(vcx);
    vcx.simulate_click(open.center(), Modifiers::none());
    redraw(vcx);
    view.read_with(vcx, |root, cx| match &root.dialog {
        Some(Dialog::SiteLink(d)) => {
            assert_eq!(d.hub.read(cx).text(), hub);
            assert_eq!(d.fingerprint.read(cx).text(), HUB_PIN);
            assert_eq!(d.agent.read(cx).text(), agent);
            assert!(d.token.read(cx).text().is_empty());
            assert!(d.token_saved);
        }
        _ => panic!("the shop console settings did not open again"),
    });
    for step in ["site-link-leave", "site-link-leave-confirm"] {
        let button = vcx.debug_bounds(step).expect(step);
        vcx.simulate_click(button.center(), Modifiers::none());
        redraw(vcx);
    }

    assert_eq!(SiteLinkConfig::load(&data_dir), None);
    assert!(load_owner(secrets.as_ref()).is_none());
    assert!(vcx.debug_bounds("site-link-reopen").is_some());
}

#[gpui::test]
async fn qa_a_shop_console_with_a_bad_hub_fingerprint_token_or_shop_address_saves_nothing(
    cx: &mut TestAppContext,
) {
    use crate::site_link_config::{SiteLinkConfig, load_owner};
    use crate::site_link_setup::Stage;

    let (_guard, data_dir) = TestDataGuard::new();
    let (view, vcx, secrets) = fresh_install(cx, size(px(1440.), px(900.)));
    with_root(&view, vcx, |root, window, cx| {
        root.open_site_link(window, cx)
    });

    let token = "site-link-owner-token-1";
    let agent = "203.0.113.7:7700";
    for (hub, fingerprint, token, agent, bad) in [
        ("not-an-address", HUB_PIN, token, agent, "hub"),
        ("203.0.113.7:7443", "", token, agent, "fingerprint"),
        (
            "203.0.113.7:7443",
            "not-a-fingerprint",
            token,
            agent,
            "fingerprint",
        ),
        (
            "127.0.0.1:7701",
            "not-a-fingerprint",
            token,
            "",
            "fingerprint",
        ),
        ("203.0.113.7:7443", HUB_PIN, "too-short", agent, "token"),
        ("203.0.113.7:7443", HUB_PIN, "", agent, "token"),
        (
            "203.0.113.7:7443",
            HUB_PIN,
            token,
            "not-an-address",
            "agent",
        ),
        ("203.0.113.7:7443", HUB_PIN, token, "203.0.113.7", "agent"),
    ] {
        enter_site_link(&view, vcx, hub, fingerprint, token, agent);
        view.read_with(vcx, |root, _| match &root.dialog {
            Some(Dialog::SiteLink(d)) => {
                let case = format!("{hub} {fingerprint:?} {token:?} {agent:?}");
                assert!(matches!(d.stage, Stage::Editing), "{case}");
                let shown: Vec<_> = [
                    ("hub", &d.hub_error),
                    ("fingerprint", &d.fingerprint_error),
                    ("token", &d.token_error),
                    ("agent", &d.agent_error),
                ]
                .into_iter()
                .filter_map(|(field, error)| error.is_some().then_some(field))
                .collect();
                assert_eq!(shown, [bad], "{case}");
            }
            _ => panic!("the shop console settings closed"),
        });
        assert_eq!(SiteLinkConfig::load(&data_dir), None);
        assert!(load_owner(secrets.as_ref()).is_none());
    }
}

fn redraw(vcx: &mut VisualTestContext) {
    let _ = vcx.refresh();
    vcx.run_until_parked();
}

fn assert_bounds_within(
    vcx: &mut VisualTestContext,
    selector: &'static str,
    win_size: Size<Pixels>,
    min_h: f32,
) -> gpui::Bounds<Pixels> {
    let bounds = vcx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("missing debug bounds for '{selector}' at {win_size:?}"));
    assert!(
        bounds.size.width > px(10.) && bounds.size.height >= px(min_h),
        "unexpected size for '{selector}': {bounds:?} in {win_size:?}"
    );
    assert!(
        bounds.bottom() <= win_size.height + px(1.),
        "bottom overflow for '{selector}': {bounds:?} exceeds {win_size:?}"
    );
    assert!(
        bounds.right() <= win_size.width + px(1.),
        "right overflow for '{selector}': {bounds:?} exceeds {win_size:?}"
    );
    bounds
}

fn assert_brand_grid_2x2(
    vcx: &mut VisualTestContext,
    container: gpui::Bounds<Pixels>,
    selectors: [&'static str; 4],
    win_size: Size<Pixels>,
) {
    let [hik, dahua, ezviz, imou] = selectors.map(|sel| {
        let b = assert_bounds_within(vcx, sel, win_size, 72.);
        assert!(
            b.origin.x >= container.origin.x - px(1.)
                && b.right() <= container.right() + px(1.)
                && b.origin.y >= container.origin.y - px(1.)
                && b.bottom() <= container.bottom() + px(1.),
            "brand card '{sel}' escaped container {container:?}: {b:?}"
        );
        assert!(
            b.size.width >= px(200.),
            "brand card '{sel}' too narrow: {b:?}"
        );
        b
    });
    assert!(
        dahua.origin.x >= hik.right() + px(8.),
        "top row cards overlap: {hik:?} vs {dahua:?}"
    );
    assert!(
        ezviz.origin.y >= hik.bottom() + px(8.),
        "bottom row not below top row: {hik:?} vs {ezviz:?}"
    );
    assert!(
        imou.origin.x >= ezviz.right() + px(8.),
        "bottom row cards overlap: {ezviz:?} vs {imou:?}"
    );
}

/// The step of the open Add device wizard, if one is open.
fn wizard_step(view: &Entity<Root>, vcx: &mut VisualTestContext) -> Option<Step> {
    view.read_with(vcx, |root, _| match &root.dialog {
        Some(Dialog::Device(w)) => Some(w.step),
        _ => None,
    })
}

/// Runs `f` on the root with its window.
fn with_root<R>(
    view: &Entity<Root>,
    vcx: &mut VisualTestContext,
    f: impl FnOnce(&mut Root, &mut gpui::Window, &mut gpui::Context<Root>) -> R,
) -> R {
    let handle = vcx.window_handle();
    vcx.update_window(handle, |_, window, cx| {
        view.update(cx, |root, cx| f(root, window, cx))
    })
    .unwrap()
}

/// Lets background work (device calls, decoding) run until `done` holds, for up to ~`secs`.
fn wait_for(
    view: &Entity<Root>,
    vcx: &mut VisualTestContext,
    secs: u64,
    done: impl Fn(&Root) -> bool,
) -> bool {
    for _ in 0..secs * 25 {
        if view.read_with(vcx, |root, _| done(root)) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(40));
        vcx.executor().advance_clock(Duration::from_millis(40));
        redraw(vcx);
    }
    view.read_with(vcx, |root, _| done(root))
}

/// A signed-in System Owner on the Live page, with one site.
fn signed_in(
    cx: &mut TestAppContext,
    win_size: Size<Pixels>,
) -> (Arc<AppService>, Site, Entity<Root>, &mut VisualTestContext) {
    signed_in_with(cx, win_size, std::convert::identity)
}

fn signed_in_with(
    cx: &mut TestAppContext,
    win_size: Size<Pixels>,
    setup: impl FnOnce(AppService) -> AppService,
) -> (Arc<AppService>, Site, Entity<Root>, &mut VisualTestContext) {
    let app = Arc::new(setup(AppService::new(
        Database::open_in_memory().unwrap(),
        Arc::new(MemorySecretStore::persistent_for_tests()),
    )));
    let owner = app
        .bootstrap_admin("dimas.p", "Dimas Pratama", "Correct-horse-9")
        .unwrap();
    app.login("dimas.p", "Correct-horse-9").unwrap();
    let site = Site::new("HQ Jakarta", "Asia/Jakarta").unwrap();
    app.save_site(&site).unwrap();
    let (view, vcx) = open_root_window(cx, app.clone(), win_size);
    with_root(&view, vcx, |root, window, cx| {
        root.show_main(&owner, window, cx)
    });
    redraw(vcx);
    (app, site, view, vcx)
}

fn dispatch_palette_shortcut(vcx: &mut VisualTestContext) {
    #[cfg(target_os = "macos")]
    let key = "cmd-k";
    #[cfg(not(target_os = "macos"))]
    let key = "ctrl-k";
    vcx.simulate_keystrokes(key);
}

#[gpui::test]
async fn qa_onboarding_focus_hotkeys_palette_and_account_menu(cx: &mut TestAppContext) {
    let (_guard, _data_dir) = TestDataGuard::new();
    init_app_context(cx);

    let db = Database::open_in_memory().unwrap();
    let app = Arc::new(AppService::new(
        db,
        Arc::new(MemorySecretStore::persistent_for_tests()),
    ));
    let win_size = size(px(1440.), px(900.));
    let (view, vcx) = open_root_window(cx, app.clone(), win_size);

    view.read_with(vcx, |root, _| {
        assert_eq!(root.screen, Screen::Login);
        assert!(root.bootstrap);
    });
    redraw(vcx);
    let form_col = assert_bounds_within(vcx, "login-form-col", win_size, 750.);
    let header = vcx
        .debug_bounds("login-header")
        .expect("login-header bounds");
    let fields = vcx
        .debug_bounds("login-fields")
        .expect("login-fields bounds");
    let submit = vcx
        .debug_bounds("login-submit")
        .expect("login-submit bounds");
    assert!(
        fields.origin.y - header.bottom() >= px(20.),
        "header/fields gap collapsed on bootstrap: {header:?} -> {fields:?}"
    );
    assert!(
        submit.origin.y - fields.bottom() >= px(20.),
        "fields/submit gap collapsed on bootstrap: {fields:?} -> {submit:?}"
    );
    assert!(form_col.size.height >= px(750.));

    // Bootstrap first System Owner and sign in cleanly into Main workspace.
    let owner = app
        .bootstrap_admin("dimas.p", "Dimas Pratama", "Correct-horse-9")
        .unwrap();
    app.login("dimas.p", "Correct-horse-9").unwrap();
    let win_handle = vcx.window_handle();
    vcx.update_window(win_handle, |_, window, cx| {
        view.update(cx, |root, cx| {
            root.show_main(&owner, window, cx);
        });
    })
    .unwrap();
    redraw(vcx);

    let focused_after_show = vcx
        .update_window(win_handle, |_, window, cx| {
            view.read(cx).workspace_focus.is_focused(window)
        })
        .unwrap();
    view.read_with(vcx, |root, _| {
        assert_eq!(root.screen, Screen::Main);
        assert_eq!(root.page, Page::Live);
    });
    assert!(
        focused_after_show,
        "workspace_focus must hold focus after show_main"
    );

    let rail = assert_bounds_within(vcx, "left-rail", win_size, 500.);
    let topbar = assert_bounds_within(vcx, "topbar", win_size, 40.);
    assert!((rail.size.width - px(52.)).abs() < px(1.5));
    assert!((topbar.size.height - px(48.)).abs() < px(1.5));
    assert!(topbar.origin.x >= rail.right() - px(1.));
    assert_bounds_within(vcx, "sidebar", win_size, 400.);
    let live_empty = assert_bounds_within(vcx, "live-empty", win_size, 300.);
    assert_brand_grid_2x2(
        vcx,
        live_empty,
        [
            "empty-brand-hikvision",
            "empty-brand-dahua",
            "empty-brand-ezviz",
            "empty-brand-imou",
        ],
        win_size,
    );

    // `?` opens Shortcuts modal when workspace has focus; Escape closes & returns focus.
    vcx.dispatch_keystroke(
        win_handle,
        Keystroke::parse("?").unwrap_or_else(|_| Keystroke {
            modifiers: Modifiers {
                shift: true,
                ..Modifiers::none()
            },
            key: "?".into(),
            key_char: Some("?".into()),
        }),
    );
    redraw(vcx);
    view.read_with(vcx, |root, _| {
        assert!(matches!(root.dialog, Some(Dialog::Shortcuts)));
    });
    vcx.simulate_keystrokes("escape");
    redraw(vcx);
    let focused_after_esc = vcx
        .update_window(win_handle, |_, window, cx| {
            view.read(cx).workspace_focus.is_focused(window)
        })
        .unwrap();
    view.read_with(vcx, |root, _| {
        assert!(root.dialog.is_none());
    });
    assert!(focused_after_esc);

    // Cmd/Ctrl+K palette keyboard navigation: down / up / filter / enter.
    dispatch_palette_shortcut(vcx);
    redraw(vcx);
    view.read_with(vcx, |root, _| {
        assert!(root.palette.open);
        assert_eq!(root.palette.selected, 0);
    });
    assert_bounds_within(vcx, "palette-card", win_size, 150.);
    vcx.simulate_keystrokes("down");
    redraw(vcx);
    view.read_with(vcx, |root, _| assert_eq!(root.palette.selected, 1));
    vcx.simulate_keystrokes("up");
    redraw(vcx);
    view.read_with(vcx, |root, _| assert_eq!(root.palette.selected, 0));

    vcx.simulate_keystrokes("a u d i t");
    redraw(vcx);
    vcx.simulate_keystrokes("enter");
    redraw(vcx);
    let focused_after_palette = vcx
        .update_window(win_handle, |_, window, cx| {
            view.read(cx).workspace_focus.is_focused(window)
        })
        .unwrap();
    view.read_with(vcx, |root, _| {
        assert!(!root.palette.open);
        assert_eq!(root.page, Page::Audit);
    });
    assert!(focused_after_palette);

    // Account menu backdrop occludes clicks beneath it without clicking left-rail buttons.
    vcx.update_window(win_handle, |_, _window, cx| {
        view.update(cx, |root, cx| {
            root.account_menu_open = true;
            cx.notify();
        });
    })
    .unwrap();
    redraw(vcx);
    let pop = assert_bounds_within(vcx, "account-menu-pop", win_size, 100.);
    for sel in ["account-menu-name", "account-menu-role"] {
        let b = assert_bounds_within(vcx, sel, win_size, 14.);
        assert!(
            b.size.width >= px(200.),
            "account menu line '{sel}' collapsed to ellipsis: {b:?}"
        );
        assert!(
            b.origin.x >= pop.origin.x - px(1.)
                && b.right() <= pop.right() + px(1.)
                && b.origin.y >= pop.origin.y - px(1.)
                && b.bottom() <= pop.bottom() + px(1.),
            "account menu line '{sel}' outside popover {pop:?}: {b:?}"
        );
    }
    vcx.simulate_click(Point::new(px(26.), px(120.)), Modifiers::none());
    redraw(vcx);
    view.read_with(vcx, |root, _| {
        assert!(!root.account_menu_open);
        assert_eq!(
            root.page,
            Page::Audit,
            "backdrop click must not leak to rail"
        );
    });

    // Add device opens on how to connect: the five ways stay inside the dialog card.
    vcx.update_window(win_handle, |_, window, cx| {
        view.update(cx, |root, cx| {
            root.open_add_device(None, window, cx);
        });
    })
    .unwrap();
    redraw(vcx);
    assert_eq!(wizard_step(&view, vcx), Some(Step::Method));
    let dlg_method = assert_bounds_within(vcx, "dialog-card", win_size, 300.);
    for sel in [
        "wizard-method-account",
        "wizard-method-find",
        "wizard-method-label",
        "wizard-method-serial",
        "wizard-method-address",
        "wizard-method-advanced",
    ] {
        let b = assert_bounds_within(vcx, sel, win_size, 40.);
        assert!(
            b.origin.x >= dlg_method.origin.x && b.right() <= dlg_method.right(),
            "method row '{sel}' escaped the dialog: {b:?} vs {dlg_method:?}"
        );
    }

    // Advanced setup keeps the brand list, SmartPSS import and the network scan; their
    // buttons stay inside the dialog card both while idle and when showing the wider busy
    // "Searching…" spinner button.
    let advanced = vcx
        .debug_bounds("wizard-method-advanced")
        .expect("advanced setup row");
    vcx.simulate_click(advanced.center(), Modifiers::none());
    redraw(vcx);
    assert_eq!(wizard_step(&view, vcx), Some(Step::Brand));
    let dlg = assert_bounds_within(vcx, "dialog-card", win_size, 300.);
    assert_brand_grid_2x2(
        vcx,
        dlg,
        [
            "wizard-brand-card-hikvision",
            "wizard-brand-card-dahua",
            "wizard-brand-card-ezviz",
            "wizard-brand-card-imou",
        ],
        win_size,
    );
    crate::theme::toggle_mode().unwrap();
    redraw(vcx);
    let dlg_light = assert_bounds_within(vcx, "dialog-card", win_size, 300.);
    assert_brand_grid_2x2(
        vcx,
        dlg_light,
        [
            "wizard-brand-card-hikvision",
            "wizard-brand-card-dahua",
            "wizard-brand-card-ezviz",
            "wizard-brand-card-imou",
        ],
        win_size,
    );
    crate::theme::toggle_mode().unwrap();
    redraw(vcx);
    let smartpss_btn = assert_bounds_within(vcx, "smartpss-import-btn", win_size, 24.);
    let find_btn = assert_bounds_within(vcx, "find-devices-btn", win_size, 24.);
    assert!(
        smartpss_btn.right() <= dlg.right() - px(16.),
        "SmartPSS button overflows dialog: {smartpss_btn:?} vs {dlg:?}"
    );
    assert!(
        find_btn.right() <= dlg.right() - px(16.),
        "Find-devices button overflows dialog: {find_btn:?} vs {dlg:?}"
    );
    vcx.update_window(win_handle, |_, _window, cx| {
        view.update(cx, |root, cx| {
            root.found.searching = Some(1);
            cx.notify();
        });
    })
    .unwrap();
    redraw(vcx);
    let dlg_busy = assert_bounds_within(vcx, "dialog-card", win_size, 300.);
    let find_busy_btn = assert_bounds_within(vcx, "find-devices-btn", win_size, 24.);
    assert!(
        find_busy_btn.right() <= dlg_busy.right() - px(16.),
        "Busy 'Searching…' button overflows dialog: {find_busy_btn:?} vs {dlg_busy:?}"
    );
    vcx.simulate_keystrokes("escape");
    redraw(vcx);

    // Sign out and verify Sign-In form & wrapping footer bounds at 1440x900 and short 1024x520.
    vcx.update_window(win_handle, |_, window, cx| {
        view.update(cx, |root, cx| {
            root.logout(window, cx);
        });
    })
    .unwrap();
    for check_size in [win_size, size(px(1024.), px(520.))] {
        vcx.simulate_resize(check_size);
        redraw(vcx);
        view.read_with(vcx, |root, _| {
            assert_eq!(root.screen, Screen::Login);
            assert!(!root.bootstrap);
        });
        let col = assert_bounds_within(vcx, "login-form-col", check_size, 400.);
        let hdr = vcx.debug_bounds("login-header").expect("login-header");
        let flds = vcx.debug_bounds("login-fields").expect("login-fields");
        let sub = vcx.debug_bounds("login-submit").expect("login-submit");
        let footer = vcx.debug_bounds("login-footer").expect("login-footer");
        assert!(
            flds.origin.y - hdr.bottom() >= px(20.),
            "header/fields gap collapsed at {check_size:?}: {hdr:?} -> {flds:?}"
        );
        assert!(
            sub.origin.y - flds.bottom() >= px(20.),
            "fields/submit gap collapsed at {check_size:?}: {flds:?} -> {sub:?}"
        );
        assert!(
            footer.right() <= col.right() + px(1.),
            "login footer clipped past form column at {check_size:?}: {footer:?} vs {col:?}"
        );
        assert!(
            footer.size.height >= px(28.),
            "expected login footer hint to wrap across lines at {check_size:?}: {footer:?}"
        );
    }
}

#[gpui::test]
async fn qa_live_simulator_streaming_maximize_tour_inspector_and_playback(cx: &mut TestAppContext) {
    let (_guard, _data_dir) = TestDataGuard::new();
    init_app_context(cx);

    let rtsp = SimServer::start(&SimConfig {
        port: 0,
        cameras: 3,
        width: 320,
        height: 240,
        fps: 15,
        credentials: Some(("viewer".into(), "Sim-pass-123".into())),
        replay_secs: Some(3),
        ..SimConfig::default()
    })
    .unwrap();
    let isapi = IsapiServer::start(IsapiConfig {
        port: 0,
        cameras: 3,
        username: "viewer".into(),
        password: "Sim-pass-123".into(),
    })
    .unwrap();

    let db = Database::open_in_memory().unwrap();
    let app = Arc::new(AppService::new(
        db,
        Arc::new(MemorySecretStore::persistent_for_tests()),
    ));
    let owner = app
        .bootstrap_admin("dimas.p", "Dimas Pratama", "Correct-horse-9")
        .unwrap();
    app.login("dimas.p", "Correct-horse-9").unwrap();

    let site = Site::new("HQ Jakarta", "Asia/Jakarta").unwrap();
    let mut dev = Device::new(
        site.id.clone(),
        "Sim Hik NVR",
        Vendor::Hikvision,
        "127.0.0.1",
    );
    dev.http_port = isapi.port;
    dev.rtsp_port = rtsp.port;
    let cred = DeviceCredential::new("viewer", "Sim-pass-123");
    let probe = app.test_device(&dev, Some(&cred), None).unwrap();
    let channels = app
        .add_device(Some(&site), &mut dev, Some(&cred), &probe)
        .unwrap();
    assert_eq!(channels.len(), 3);

    let mut group = CameraGroup::new("Floor 1", Some(site.id.clone())).unwrap();
    group.members = channels.iter().map(|c| c.id.clone()).collect();
    app.save_group(&group).unwrap();

    let win_size = size(px(1440.), px(900.));
    let (view, vcx) = open_root_window(cx, app.clone(), win_size);
    let win_handle = vcx.window_handle();

    vcx.update_window(win_handle, |_, window, cx| {
        view.update(cx, |root, cx| {
            root.show_main(&owner, window, cx);
        });
    })
    .unwrap();

    // Let GStreamer pipeline connect to SimServer RTSP Digest stream & produce a decoded frame.
    let mut got_live_frame = false;
    for _ in 0..150 {
        std::thread::sleep(Duration::from_millis(40));
        vcx.executor().advance_clock(Duration::from_millis(40));
        redraw(vcx);
        if view.read_with(vcx, |root, _| {
            root.tiles[0].state() == vms_domain::SessionState::Playing
                && root.tiles[0].image.is_some()
        }) {
            got_live_frame = true;
            break;
        }
    }
    assert!(
        got_live_frame,
        "expected tile 0 to stream real H.264 frames from SimServer"
    );

    // Double-click focus maximize + channel assignment updates maximized slot instead of hiding it.
    vcx.update_window(win_handle, |_, window, cx| {
        view.update(cx, |root, cx| {
            root.toggle_maximize(0, window, cx);
            assert_eq!(root.maximized_tile, Some(0));
            root.assign_channel(&channels[1], window, cx);
            assert_eq!(root.maximized_tile, Some(1));
            root.toggle_maximize(1, window, cx);
            assert_eq!(root.maximized_tile, None);
        });
    })
    .unwrap();
    redraw(vcx);

    // Location view + 1x1 Tour survives set_group_page().
    vcx.update_window(win_handle, |_, window, cx| {
        view.update(cx, |root, cx| {
            root.open_group(group.id.clone(), window, cx);
            root.set_grid(GridSize::One, window, cx);
            root.toggle_tour(cx);
            assert!(root.tour.is_some());
            root.set_group_page(1, window, cx);
            assert!(
                root.tour.is_some(),
                "tour timer must survive set_group_page"
            );
            root.toggle_tour(cx);
        });
    })
    .unwrap();
    redraw(vcx);

    // Right inspector & Attention drawer fit cleanly at 1440x900 and 1280x800.
    vcx.update_window(win_handle, |_, window, cx| {
        view.update(cx, |root, cx| {
            root.open_free_view(window, cx);
            root.inspector_open = true;
            cx.notify();
        });
    })
    .unwrap();
    redraw(vcx);
    assert_bounds_within(vcx, "camera-inspector", win_size, 300.);
    assert_bounds_within(vcx, "insp-scroll", win_size, 150.);

    let compact_size = size(px(1280.), px(800.));
    vcx.simulate_resize(compact_size);
    redraw(vcx);
    assert_bounds_within(vcx, "camera-inspector", compact_size, 300.);
    assert_bounds_within(vcx, "insp-scroll", compact_size, 150.);

    vcx.update_window(win_handle, |_, _window, cx| {
        view.update(cx, |root, cx| {
            root.inspector_open = false;
            root.attention_open = true;
            cx.notify();
        });
    })
    .unwrap();
    redraw(vcx);
    assert_bounds_within(vcx, "attention-drawer", compact_size, 250.);

    vcx.simulate_resize(win_size);
    vcx.update_window(win_handle, |_, window, cx| {
        view.update(cx, |root, cx| {
            root.attention_open = false;
            root.open_recordings(0, window, cx);
        });
    })
    .unwrap();
    redraw(vcx);

    // Recordings search against IsapiServer returns spans & starts under-wall playback while keeping live grid visible.
    vcx.update_window(win_handle, |_, window, cx| {
        view.update(cx, |root, cx| {
            assert!(!root.rec.spans.is_empty(), "ISAPI search must return spans");
            let range = root.rec.spans[0].range;
            root.play(range, window, cx);
        });
    })
    .unwrap();
    redraw(vcx);

    let grid_b = assert_bounds_within(vcx, "live-grid", win_size, 150.);
    let rec_b = assert_bounds_within(vcx, "recordings-content", win_size, 150.);
    assert!(
        rec_b.origin.y >= grid_b.bottom() - px(2.),
        "recordings tray ({rec_b:?}) must sit below live-grid ({grid_b:?})"
    );

    vcx.update_window(win_handle, |_, window, cx| {
        view.update(cx, |root, cx| {
            let first = chrono::Utc::now() - chrono::Duration::hours(1);
            let row = AlarmRow {
                channel: channels[0].id.clone(),
                camera: channels[0].name.clone(),
                device: dev.name.clone(),
                kind: AlarmKind::Motion,
                first,
                last: first + chrono::Duration::minutes(5),
                notified: false,
            };
            let free = vec![Some(channels[1].id.clone())];
            root.apply_slots(GridSize::One, &free, window, cx);
            root.open_group(group.id.clone(), window, cx);
            root.set_grid(GridSize::One, window, cx);
            root.set_group_page(1, window, cx);
            let target_view = crate::location_rules::ActiveView::Group {
                id: group.id.clone(),
                page: 0,
                locked: true,
            };
            root.switch_page(Page::Events, window, cx);
            root.toggle_tour(cx);
            assert!(root.tour.is_some());
            root.view_alarm(&row.channel, window, cx);
            assert_eq!(root.active_view, target_view);
            assert!(root.tour.is_none());
            assert_eq!(root.tile_slots()[root.selected], Some(row.channel.clone()));
            assert!(!root.show_recordings);
            root.set_group_page(1, window, cx);
            root.switch_page(Page::Events, window, cx);
            root.toggle_tour(cx);
            root.play_alarm_pre_roll(&row, window, cx);
            assert_eq!(root.page, Page::Live);
            assert_eq!(root.active_view, target_view);
            assert!(root.tour.is_some());
            assert!(root.show_recordings);
            assert_eq!(root.rec.channel.as_ref(), Some(&row.channel));
            assert_eq!(
                root.rec.range,
                Some(
                    TimeRange::new(
                        first - chrono::Duration::seconds(30),
                        first + chrono::Duration::seconds(30),
                    )
                    .unwrap()
                )
            );
            let tour = root.tour;
            root.play_alarm_pre_roll(&row, window, cx);
            assert_eq!(root.tour, tour);
            root.open_free_view(window, cx);
            assert_eq!(root.tile_slots(), free);
        });
    })
    .unwrap();
}

#[gpui::test]
async fn qa_all_pages_layout_audit_verify_csv_users_and_operator_rbac(cx: &mut TestAppContext) {
    let (_guard, data_dir) = TestDataGuard::new();
    init_app_context(cx);

    let isapi = IsapiServer::start(IsapiConfig {
        port: 0,
        cameras: 2,
        username: "viewer".into(),
        password: "Sim-pass-123".into(),
    })
    .unwrap();

    let mut db = Database::open_in_memory().unwrap();
    // Seed 60 audit entries so Audit table & Fleet/Users layouts exercise real overflow behavior.
    for i in 0..60 {
        db.append_audit(&NewAuditEvent {
            user_id: None,
            username: Some("dimas.p".into()),
            action: "device.probe".into(),
            target: format!("cam-{i:02}"),
            outcome: AuditOutcome::Success,
            detail: format!("synthetic seed row #{i}"),
        })
        .unwrap();
    }

    let app = Arc::new(AppService::new(
        db,
        Arc::new(MemorySecretStore::persistent_for_tests()),
    ));
    let owner = app
        .bootstrap_admin("dimas.p", "Dimas Pratama", "Correct-horse-9")
        .unwrap();
    app.login("dimas.p", "Correct-horse-9").unwrap();

    let site = Site::new("HQ Jakarta", "Asia/Jakarta").unwrap();
    let mut dev = Device::new(site.id.clone(), "Sim NVR", Vendor::Hikvision, "127.0.0.1");
    dev.http_port = isapi.port;
    dev.rtsp_port = 8554;
    let cred = DeviceCredential::new("viewer", "Sim-pass-123");
    let probe = app.test_device(&dev, Some(&cred), None).unwrap();
    let channels = app
        .add_device(Some(&site), &mut dev, Some(&cred), &probe)
        .unwrap();

    let win_large = size(px(1440.), px(900.));
    let win_small = size(px(1280.), px(800.));
    let (view, vcx) = open_root_window(cx, app.clone(), win_large);
    let win_handle = vcx.window_handle();

    vcx.update_window(win_handle, |_, window, cx| {
        view.update(cx, |root, cx| {
            root.show_main(&owner, window, cx);
        });
    })
    .unwrap();
    redraw(vcx);

    // Check Fleet, Audit, Users, Events, Settings layout bounds at BOTH 1440x900 and 1280x800.
    for win_size in [win_large, win_small] {
        vcx.simulate_resize(win_size);

        for (page, selectors) in [
            (
                Page::Fleet,
                vec![("page-fleet", 300.), ("fleet-rows", 200.)],
            ),
            (
                Page::Audit,
                vec![
                    ("page-audit", 300.),
                    ("audit-rows", 200.),
                    ("audit-detail", 200.),
                ],
            ),
            (
                Page::Users,
                vec![("page-users", 300.), ("users-roster", 56.)],
            ),
            (Page::Events, vec![("page-events", 300.)]),
            (Page::Settings, vec![("page-settings", 300.)]),
        ] {
            vcx.update_window(win_handle, |_, window, cx| {
                view.update(cx, |root, cx| {
                    root.switch_page(page, window, cx);
                });
            })
            .unwrap();
            redraw(vcx);
            for (sel, min_h) in selectors {
                assert_bounds_within(vcx, sel, win_size, min_h);
            }
        }
    }

    // Verify audit chain & CSV export on Audit page.
    vcx.simulate_resize(win_large);
    vcx.update_window(win_handle, |_, window, cx| {
        view.update(cx, |root, cx| {
            root.switch_page(Page::Audit, window, cx);
            root.verify_audit_chain_async(cx);
        });
    })
    .unwrap();
    redraw(vcx);

    view.read_with(vcx, |root, _| {
        assert!(
            matches!(root.audit_ui.chain, ChainStatus::Verified(n) if n >= 60),
            "expected verified chain, got {:?}",
            root.audit_ui.chain
        );
        assert_eq!(
            root.audit.first().map(|e| e.action.as_str()),
            Some("audit.verify")
        );
    });

    vcx.update_window(win_handle, |_, _window, cx| {
        view.update(cx, |root, cx| {
            root.export_audit_csv(cx);
        });
    })
    .unwrap();
    redraw(vcx);

    let export_dir = data_dir.join("exports");
    let csv_files: Vec<_> = fs::read_dir(&export_dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "csv"))
        .collect();
    assert_eq!(csv_files.len(), 1, "expected CSV file in {export_dir:?}");
    let csv_body = fs::read_to_string(&csv_files[0]).unwrap();
    assert!(csv_body.contains("audit.verify"));

    // Create a ViewLive-only Operator via Users UI & verify password reset clears transient input.
    vcx.update_window(win_handle, |_, window, cx| {
        view.update(cx, |root, cx| {
            root.switch_page(Page::Users, window, cx);
            root.admin
                .new_name
                .update(cx, |t, cx| t.set_text("budi.op", cx));
            root.admin
                .new_display
                .update(cx, |t, cx| t.set_text("Budi Operator", cx));
            root.admin
                .new_pass
                .update(cx, |t, cx| t.set_text("Operator-pass-9", cx));
            root.admin.new_role = Role::Operator;
            root.admin.new_grants = vec![(site.id.clone(), Action::ViewLive)];
            root.create_user(cx);
        });
    })
    .unwrap();
    redraw(vcx);

    vcx.update_window(win_handle, |_, _window, cx| {
        view.update(cx, |root, cx| {
            root.admin
                .reset_pass
                .update(cx, |t, cx| t.set_text("Updated-pass-99", cx));
            root.reset_selected_password(cx);
        });
    })
    .unwrap();
    redraw(vcx);

    view.read_with(vcx, |root, cx| {
        assert!(!root.admin.reset_open);
        assert!(root.admin.reset_pass.read(cx).text().is_empty());
    });

    // Sign out clears transient state & returns to Login screen.
    vcx.update_window(win_handle, |_, window, cx| {
        view.update(cx, |root, cx| {
            root.logout(window, cx);
        });
    })
    .unwrap();
    redraw(vcx);

    view.read_with(vcx, |root, cx| {
        assert_eq!(root.screen, Screen::Login);
        assert_eq!(root.grid, GridSize::Four);
        assert_eq!(root.tiles.len(), 4);
        assert!(root.login.user.read(cx).text().is_empty());
        assert!(root.login.pass.read(cx).text().is_empty());
    });

    // Sign in via UI login form as ViewLive-only Operator ("budi.op" / "Updated-pass-99").
    vcx.update_window(win_handle, |_, window, cx| {
        view.update(cx, |root, cx| {
            root.login
                .user
                .update(cx, |t, cx| t.set_text("budi.op", cx));
            root.login
                .pass
                .update(cx, |t, cx| t.set_text("Updated-pass-99", cx));
            root.submit_login(window, cx);
        });
    })
    .unwrap();
    redraw(vcx);

    // Operator RBAC boundaries: no ManageDevice, ManageUsers, ViewAudit, Update, or Recording access.
    vcx.update_window(win_handle, |_, window, cx| {
        view.update(cx, |root, cx| {
            assert_eq!(root.screen, Screen::Main);
            assert!(!root.perms.manage_device);
            assert!(!root.perms.manage_users);
            assert!(!root.perms.view_audit);
            assert!(root.perms.view_recording.is_empty());

            root.switch_page(Page::Fleet, window, cx);
            assert_eq!(root.page, Page::Live);

            root.open_update_dialog(window, cx);
            assert!(root.dialog.is_none());

            let cid: ChannelId = channels[0].id.clone();
            assert!(!root.can_search_recordings(&cid));
            root.open_recordings(0, window, cx);
            assert!(!root.show_recordings);

            let now = chrono::Utc::now();
            let range = TimeRange::new(now - chrono::Duration::seconds(30), now).unwrap();
            let fake_row = AlarmRow {
                channel: cid.clone(),
                camera: "Cam 1".into(),
                device: "Sim NVR".into(),
                kind: AlarmKind::Motion,
                first: now,
                last: now,
                notified: false,
            };
            root.play_alarm_pre_roll(&fake_row, window, cx);
            assert!(!root.show_recordings);

            let fake_event = EventRow {
                channel: cid,
                camera: "Cam 1".into(),
                device: "Sim NVR".into(),
                span: RecordingSpan {
                    range,
                    kind: RecordingKind::Motion,
                },
            };
            root.play_event(&fake_event, window, cx);
            assert!(!root.show_recordings);

            root.logout(window, cx);
        });
    })
    .unwrap();
    redraw(vcx);

    // Verify zero `denied` audit rows were spammed during Operator navigation/blocking checks.
    app.login("dimas.p", "Correct-horse-9").unwrap();
    let recent = app.audit_events(50).unwrap();
    assert!(
        recent
            .iter()
            .all(|e| !(e.username.as_deref() == Some("budi.op") && e.outcome == "denied")),
        "Operator UI guards must block actions cleanly without backend Denied audit spam"
    );
}

struct FlexClipProbeView;

impl gpui::Render for FlexClipProbeView {
    fn render(
        &mut self,
        _window: &mut gpui::Window,
        _cx: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        use crate::theme::one_line;
        use gpui::{InteractiveElement, ParentElement, Styled, div};

        div()
            .w(px(276.))
            .p(px(12.))
            .flex()
            .items_center()
            .gap(px(10.))
            .child(div().flex_none().size(px(30.)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .items_start()
                    .child(
                        one_line("System Owner Account")
                            .debug_selector(|| "flex-clip-probe".into()),
                    ),
            )
    }
}

#[gpui::test]
fn single_line_clip_does_not_collapse_inside_flex_1(cx: &mut TestAppContext) {
    init_app_context(cx);
    let (_view, vcx) = cx.add_window_view(|_, _| FlexClipProbeView);
    vcx.simulate_resize(size(px(400.), px(200.)));
    redraw(vcx);

    let bounds = vcx
        .debug_bounds("flex-clip-probe")
        .expect("missing flex-clip-probe bounds");
    assert!(
        bounds.size.width > px(90.),
        "clipped text inside flex_1 collapsed instead of rendering full label: {bounds:?}"
    );
}

#[test]
fn no_raw_truncate_calls_outside_theme_truncate_at() {
    let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut violations = Vec::new();
    for entry in fs::read_dir(&src_dir).expect("read apps/desktop/src") {
        let path = entry.expect("dir entry").path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.ends_with(".rs") || name == "qa_tests.rs" {
            continue;
        }
        let body = fs::read_to_string(&path).expect("read source file");
        let code_count = body
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .map(|line| line.matches(".truncate()").count())
            .sum::<usize>();
        let limit = if name == "theme.rs" { 1 } else { 0 };
        if code_count > limit {
            violations.push(format!(
                "{name}: {code_count} raw .truncate() calls (limit {limit})"
            ));
        }
    }
    assert!(
        violations.is_empty(),
        "raw .truncate() calls bypass SingleLineExt::truncate_at: {violations:?}"
    );
}

#[gpui::test]
async fn qa_remember_me_auto_login_and_forgot_password_workstation_reset(cx: &mut TestAppContext) {
    let (_guard, _data_dir) = TestDataGuard::new();
    init_app_context(cx);

    let db = Database::open_in_memory().unwrap();
    let secrets = Arc::new(MemorySecretStore::persistent_for_tests());
    let app = Arc::new(AppService::new(db, secrets.clone()));
    let win_size = size(px(1440.), px(900.));
    let (view, vcx) = open_root_window(cx, app.clone(), win_size);
    let win_handle = vcx.window_handle();

    // Bootstrap first System Owner with Remember me + Auto sign-in enabled.
    vcx.update_window(win_handle, |_, window, cx| {
        view.update(cx, |root, cx| {
            root.login
                .user
                .update(cx, |t, cx| t.set_text("owner.vms", cx));
            root.login
                .display
                .update(cx, |t, cx| t.set_text("VMS Owner", cx));
            root.login
                .pass
                .update(cx, |t, cx| t.set_text("Correct-horse-9", cx));
            root.login
                .repeat
                .update(cx, |t, cx| t.set_text("Correct-horse-9", cx));
            root.login.remember_me = true;
            root.login.auto_login = true;
            root.submit_login(window, cx);
        });
    })
    .unwrap();
    redraw(vcx);

    view.read_with(vcx, |root, _| {
        assert_eq!(root.screen, Screen::Main);
        assert!(!root.bootstrap);
    });
    let saved = app.remembered_login().expect("remembered login saved");
    assert_eq!(saved.username, "owner.vms");
    assert_eq!(saved.password.expose(), "Correct-horse-9");
    assert!(saved.auto_login);

    // Seed a device credential to confirm factory reset removes app secrets too.
    let site = Site::new("Gudang", "Asia/Jakarta").unwrap();
    app.save_site(&site).unwrap();
    let mut dev = Device::new(site.id, "NVR 1", Vendor::Hikvision, "10.0.0.9");
    let dev_key = vms_domain::CredentialRef::for_device(&dev.id);
    app.save_device(&mut dev, Some(&DeviceCredential::new("admin", "NvrPass!1")))
        .unwrap();

    // Manual sign out returns to Login with pre-filled credentials (no auto-submit).
    vcx.update_window(win_handle, |_, window, cx| {
        view.update(cx, |root, cx| {
            root.logout(window, cx);
        });
    })
    .unwrap();
    redraw(vcx);

    view.read_with(vcx, |root, cx| {
        assert_eq!(root.screen, Screen::Login);
        assert!(root.login.remember_me);
        assert!(root.login.auto_login);
        assert_eq!(root.login.user.read(cx).text(), "owner.vms");
        assert_eq!(root.login.pass.read(cx).text(), "Correct-horse-9");
    });

    // Check Login screen layout bounds at 1440x900 and 1280x800.
    for check_size in [size(px(1440.), px(900.)), size(px(1280.), px(800.))] {
        vcx.simulate_resize(check_size);
        redraw(vcx);
        let col = assert_bounds_within(vcx, "login-form-col", check_size, 400.);
        let hdr = vcx.debug_bounds("login-header").expect("login-header");
        let flds = vcx.debug_bounds("login-fields").expect("login-fields");
        let sub = vcx.debug_bounds("login-submit").expect("login-submit");
        let remember = vcx
            .debug_bounds("login-remember")
            .expect("login-remember bounds");
        let auto = vcx.debug_bounds("login-auto").expect("login-auto bounds");
        let reset = vcx
            .debug_bounds("login-reset-btn")
            .expect("login-reset-btn bounds");
        assert!(flds.origin.y - hdr.bottom() >= px(20.));
        assert!(sub.origin.y - flds.bottom() >= px(20.));
        for b in [remember, auto, reset] {
            assert!(
                b.origin.x >= col.origin.x - px(1.) && b.right() <= col.right() + px(1.),
                "login control escaped form column at {check_size:?}: {b:?} vs {col:?}"
            );
        }
    }

    // Fresh Root window with auto sign-in automatically unlocks Main workspace.
    let (reopened, vcx2) = open_root_window(cx, app.clone(), win_size);
    reopened.read_with(vcx2, |root, _| {
        assert_eq!(root.screen, Screen::Main);
    });

    // Sign out, open Reset dialog, verify RESET gate blocks empty confirm, then reset.
    let win2 = vcx2.window_handle();
    vcx2.update_window(win2, |_, window, cx| {
        reopened.update(cx, |root, cx| {
            root.logout(window, cx);
            root.open_reset_workstation(window, cx);
        });
    })
    .unwrap();
    redraw(vcx2);

    vcx2.update_window(win2, |_, window, cx| {
        reopened.update(cx, |root, cx| {
            root.confirm_reset_workstation(window, cx);
        });
    })
    .unwrap();
    redraw(vcx2);
    reopened.read_with(vcx2, |root, _| {
        assert!(matches!(root.dialog, Some(Dialog::ResetWorkstation(_))));
        assert!(!root.bootstrap);
    });

    vcx2.update_window(win2, |_, window, cx| {
        reopened.update(cx, |root, cx| {
            if let Some(Dialog::ResetWorkstation(d)) = &root.dialog {
                d.confirm.update(cx, |t, cx| t.set_text("RESET", cx));
            }
            root.confirm_reset_workstation(window, cx);
        });
    })
    .unwrap();
    redraw(vcx2);

    reopened.read_with(vcx2, |root, _| {
        assert!(root.dialog.is_none());
        assert_eq!(root.screen, Screen::Login);
        assert!(root.bootstrap);
        assert!(!root.login.remember_me);
        assert!(!root.login.auto_login);
    });
    assert!(app.needs_bootstrap().unwrap());
    assert!(app.remembered_login().is_none());
    assert_eq!(secrets.get(&dev_key).unwrap(), None);

    // Creating a new System Owner succeeds immediately after reset.
    vcx2.update_window(win2, |_, window, cx| {
        reopened.update(cx, |root, cx| {
            root.login
                .user
                .update(cx, |t, cx| t.set_text("new.owner", cx));
            root.login
                .display
                .update(cx, |t, cx| t.set_text("New Owner", cx));
            root.login
                .pass
                .update(cx, |t, cx| t.set_text("Fresh-owner-26!", cx));
            root.login
                .repeat
                .update(cx, |t, cx| t.set_text("Fresh-owner-26!", cx));
            root.submit_login(window, cx);
        });
    })
    .unwrap();
    redraw(vcx2);

    reopened.read_with(vcx2, |root, _| {
        assert_eq!(root.screen, Screen::Main);
    });
}

#[gpui::test]
async fn qa_account_verification_selects_only_permitted_cameras(cx: &mut TestAppContext) {
    use crate::gateway::simulated_accounts as sim;
    let (_guard, _data_dir) = TestDataGuard::new();
    init_app_context(cx);
    let win_size = size(px(1440.), px(1440.));
    let vendor = Arc::new(sim::hik_connect());
    let (app, site, view, vcx) = signed_in_with(cx, win_size, |service| {
        service.with_account_connector(vendor.clone())
    });
    let click = |vcx: &mut VisualTestContext, id: &'static str| {
        let bounds = assert_bounds_within(vcx, id, win_size, 12.);
        vcx.simulate_click(bounds.center(), Modifiers::none());
        redraw(vcx);
    };
    with_root(&view, vcx, |root, window, cx| {
        root.open_add_device(None, window, cx);
    });
    redraw(vcx);
    click(vcx, "wizard-method-account");
    click(vcx, "account-add-hik_connect");
    let check_focus = |root: &mut Root, window: &mut gpui::Window, cx: &mut gpui::Context<Root>| {
        root.dialog
            .as_ref()
            .unwrap()
            .focus_order(cx)
            .iter()
            .position(|field| field.is_focused(window))
    };
    assert_eq!(with_root(&view, vcx, check_focus), Some(0), "add");
    click(vcx, "account-region-ID");
    assert_eq!(with_root(&view, vcx, check_focus), Some(0), "region");
    vcx.simulate_input("andi.wijaya@example.com");
    redraw(vcx);
    vcx.simulate_keystrokes("tab");
    redraw(vcx);
    assert_eq!(with_root(&view, vcx, check_focus), Some(1), "password");
    vcx.simulate_input("hik-Owner-pw1");
    vcx.simulate_keystrokes("enter");
    redraw(vcx);
    assert_eq!(vendor.sign_ins(), 1);
    vcx.simulate_input(sim::CODE);
    click(vcx, "account-verify");
    click(vcx, "account-all");
    assert!(app.devices(None).unwrap().is_empty());
    assert!(vcx.debug_bounds("account-import").is_none());
    click(vcx, "account-confirm");
    click(vcx, "account-import");
    let devices = app.devices(Some(&site.id)).unwrap();
    assert_eq!(devices.len(), 1);
    assert_eq!(app.channels(&devices[0].id).unwrap().len(), 3);
    assert_eq!(vendor.sign_ins(), 1);
    vcx.simulate_keystrokes("escape");
    redraw(vcx);
    assert_eq!(wizard_step(&view, vcx), None);
}

#[gpui::test]
async fn qa_account_lists_stay_separate_for_four_providers(cx: &mut TestAppContext) {
    use crate::gateway::simulated_accounts as sim;
    use vms_application::AccountConnector;

    let (_guard, _data_dir) = TestDataGuard::new();
    init_app_context(cx);
    let win_size = size(px(1280.), px(900.));
    let providers = [
        (
            Arc::new(sim::hik_connect()),
            "account-add-hik_connect",
            true,
            5,
        ),
        (Arc::new(sim::dmss()), "account-add-dmss", false, 2),
        (Arc::new(sim::ezviz()), "account-add-ezviz", true, 2),
        (Arc::new(sim::imou()), "account-add-imou_life", false, 1),
    ];
    let (app, site, view, vcx) = signed_in_with(cx, win_size, |service| {
        providers.iter().fold(service, |app, (sim, ..)| {
            app.with_account_connector(sim.clone())
        })
    });
    app.delete_site(&site.id).unwrap();
    let click = |vcx: &mut VisualTestContext, id: &'static str| {
        let bounds = assert_bounds_within(vcx, id, win_size, 12.);
        vcx.simulate_click(bounds.center(), Modifiers::none());
        redraw(vcx);
    };
    with_root(&view, vcx, |root, window, cx| {
        root.reload();
        root.open_add_device(None, window, cx);
    });
    redraw(vcx);
    click(vcx, "wizard-method-account");
    for (index, (vendor, add, code, count)) in providers.iter().enumerate() {
        let (username, password, region) = {
            let state = vendor.state.lock();
            let fixture = &state.accounts[0];
            (fixture.username, fixture.password, fixture.region)
        };
        if index == 2 {
            click(vcx, "account-new-site");
            vcx.simulate_input("First account site");
            click(vcx, "account-site-create");
            assert_eq!(app.sites().unwrap().len(), 1);
            assert_eq!(wizard_step(&view, vcx), Some(Step::AccountSite));
            with_root(&view, vcx, |root, window, cx| root.wizard_back(window, cx));
            redraw(vcx);
            assert_eq!(wizard_step(&view, vcx), Some(Step::Account));
            click(vcx, "account-new-site");
            vcx.simulate_input("Second account site");
            click(vcx, "account-site-create");
            assert_eq!(app.sites().unwrap().len(), 2);
        }
        click(vcx, add);
        if index == 0 {
            assert_bounds_within(vcx, "account-site-create", win_size, 12.);
            with_root(&view, vcx, |root, window, cx| root.wizard_back(window, cx));
            redraw(vcx);
            assert_eq!(wizard_step(&view, vcx), Some(Step::Account));
            assert!(app.sites().unwrap().is_empty());
            click(vcx, add);
            vcx.simulate_keystrokes("enter");
            redraw(vcx);
            assert!(app.sites().unwrap().is_empty());
            vcx.simulate_input("First account site");
            vcx.simulate_keystrokes("tab");
            #[cfg(target_os = "macos")]
            vcx.simulate_keystrokes("cmd-a");
            #[cfg(not(target_os = "macos"))]
            vcx.simulate_keystrokes("ctrl-a");
            vcx.simulate_input("Asia/Jakarta");
            click(vcx, "account-site-create");
            assert_eq!(vendor.sign_ins(), 0);
        }
        if vendor.provider() == vms_domain::AccountProvider::HikConnect {
            click(vcx, "account-region-ID");
        }
        vcx.simulate_input(username);
        vcx.simulate_keystrokes("tab");
        redraw(vcx);
        vcx.simulate_input(password);
        vcx.simulate_keystrokes("enter");
        redraw(vcx);
        assert_eq!(vendor.sign_ins(), 1, "{add}");
        assert_eq!(vendor.open_sign_ins(), usize::from(*code), "{add}");
        if *code {
            vcx.simulate_input(sim::CODE);
            click(vcx, "account-verify");
        }
        let linked = app.vendor_accounts().unwrap();
        assert_eq!(linked.len(), index + 1, "{add}");
        let account = linked
            .iter()
            .find(|a| a.provider == vendor.provider())
            .unwrap();
        let sites = app.sites().unwrap();
        let expected_site = if index < 2 {
            "First account site"
        } else {
            "Second account site"
        };
        let destination = sites.iter().find(|s| s.id == account.site_id).unwrap();
        assert_eq!(destination.name, expected_site);
        assert_eq!(destination.timezone, "Asia/Jakarta");
        assert_eq!(account.region.as_str(), region);
        assert_eq!(app.account_cameras(&account.id).unwrap().len(), *count);
        assert_eq!(vendor.open_sign_ins(), 0);
    }
    assert!(app.devices(None).unwrap().is_empty());
}

#[gpui::test]
async fn qa_guided_accounts_offer_working_routes_and_the_label_reads_only(cx: &mut TestAppContext) {
    let (_guard, _data_dir) = TestDataGuard::new();
    init_app_context(cx);
    let win_size = size(px(1440.), px(900.));
    let (_app, _site, view, vcx) = signed_in(cx, win_size);

    // An account card says the sign-in isn't available, why, and one way that works today.
    // The step has no sign-in fields.
    with_root(&view, vcx, |root, window, cx| {
        root.open_add_device(None, window, cx);
        root.choose_method(Method::Account, window, cx);
    });
    redraw(vcx);
    assert_eq!(wizard_step(&view, vcx), Some(Step::Account));
    let dlg = assert_bounds_within(vcx, "dialog-card", win_size, 300.);
    for sel in [
        "wizard-account-hikvision",
        "wizard-account-dahua",
        "wizard-account-ezviz",
        "wizard-account-imou",
    ] {
        let b = vcx
            .debug_bounds(sel)
            .unwrap_or_else(|| panic!("missing account card '{sel}'"));
        assert!(
            b.origin.x >= dlg.origin.x && b.right() <= dlg.right(),
            "account card '{sel}' escaped the dialog: {b:?} vs {dlg:?}"
        );
    }
    view.update(vcx, |root, cx| match &root.dialog {
        Some(Dialog::Device(w)) => assert!(
            w.focus_order(cx).is_empty(),
            "the account step must not ask for a username or password"
        ),
        _ => panic!("expected the Add device wizard"),
    });
    for card in account_cards(vms_application::easy_connect::connection_options) {
        let options = vms_application::easy_connect::connection_options(card.brand);
        match card.alternative {
            Alternative::Label(brand) => assert_eq!(brand, card.brand),
            Alternative::Find => assert!(
                options.p2p.is_none(),
                "{:?} has a serial-number route but its card offers the search",
                card.brand
            ),
        }
    }

    with_root(&view, vcx, |root, window, cx| {
        root.account_alternative(Alternative::Label(Vendor::Imou), window, cx);
    });
    redraw(vcx);
    assert_eq!(wizard_step(&view, vcx), Some(Step::Label));
    with_root(&view, vcx, |root, window, cx| {
        let Some(Dialog::Device(w)) = &mut root.dialog else {
            panic!("expected the Add device wizard");
        };
        let g = w.guided.as_deref_mut().expect("guided wizard");
        assert_eq!(g.brand, Some(Vendor::Imou));
        g.serial_input
            .update(cx, |t, cx| t.set_text("not a serial!", cx));
        root.use_typed_serial(window, cx);
    });
    view.read_with(vcx, |root, _| {
        let Some(Dialog::Device(w)) = &root.dialog else {
            panic!("expected the Add device wizard");
        };
        let g = w.guided.as_deref().unwrap();
        assert!(g.serial.is_none() && g.serial_error.is_some());
    });
    with_root(&view, vcx, |root, window, cx| {
        let Some(Dialog::Device(w)) = &mut root.dialog else {
            panic!("expected the Add device wizard");
        };
        let g = w.guided.as_deref_mut().unwrap();
        g.serial_input
            .update(cx, |t, cx| t.set_text("9f02a7pazb3c1d4", cx));
        root.use_typed_serial(window, cx);
    });
    redraw(vcx);
    view.read_with(vcx, |root, _| {
        let Some(Dialog::Device(w)) = &root.dialog else {
            panic!("expected the Add device wizard");
        };
        let g = w.guided.as_deref().unwrap();
        assert_eq!(g.serial.as_deref(), Some("9F02A7PAZB3C1D4"));
        assert!(
            g.code.is_none(),
            "a typed serial number carries no safety code"
        );
        assert!(
            matches!(w.test, TestState::Idle),
            "reading a serial number sends nothing"
        );
    });
    assert_bounds_within(vcx, "guided-serial-masked", win_size, 10.);
    assert_bounds_within(vcx, "guided-route-local", win_size, 30.);
    let p2p = view.read_with(vcx, |root, _| root.offers_p2p(Vendor::Imou));
    assert_eq!(
        vcx.debug_bounds("guided-route-p2p").is_some(),
        p2p,
        "the P2P route shows exactly when Imou P2P is available"
    );

    // Back returns the way it came: the account cards, then the methods.
    with_root(&view, vcx, |root, window, cx| root.wizard_back(window, cx));
    assert_eq!(wizard_step(&view, vcx), Some(Step::Account));
    with_root(&view, vcx, |root, window, cx| root.wizard_back(window, cx));
    assert_eq!(wizard_step(&view, vcx), Some(Step::Method));
    vcx.simulate_keystrokes("escape");
    redraw(vcx);
    assert_eq!(wizard_step(&view, vcx), None);
}

#[gpui::test]
async fn qa_guided_find_confirms_destinations_then_imports_each_device(cx: &mut TestAppContext) {
    let (_guard, _data_dir) = TestDataGuard::new();
    init_app_context(cx);
    let win_size = size(px(1440.), px(900.));
    let (app, site, view, vcx) = signed_in(cx, win_size);
    let found = |address: &str, model: Option<&str>, vendor| vms_vendors::discovery::Discovered {
        address: address.into(),
        model: model.map(str::to_string),
        vendor,
        serial: None,
    };

    // A search that is already waiting sends nothing new; its answer is injected.
    with_root(&view, vcx, |root, window, cx| {
        root.found.searching = Some(u64::MAX);
        root.open_add_device(None, window, cx);
        root.choose_method(Method::Find, window, cx);
        root.found.searching = None;
        root.found.searched = true;
        root.found.list = vec![
            found("127.0.0.1", Some("DS-7608NI-K2"), Some(Vendor::Hikvision)),
            found("127.0.0.3", None, None),
            found("192.0.2.44", Some("DHI-NVR4104"), Some(Vendor::Dahua)),
        ];
        cx.notify();
    });
    redraw(vcx);
    assert_eq!(wizard_step(&view, vcx), Some(Step::Find));
    for sel in ["guided-found-0", "guided-found-1", "guided-found-2"] {
        assert_bounds_within(vcx, sel, win_size, 20.);
    }

    // Nothing ticked: nothing to confirm. Two ticked: their destinations are confirmed first,
    // and one whose brand is unknown needs an adapter before anything goes on.
    with_root(&view, vcx, |root, window, cx| {
        root.continue_picked(window, cx);
    });
    assert_eq!(wizard_step(&view, vcx), Some(Step::Find));
    with_root(&view, vcx, |root, window, cx| {
        root.toggle_pick("127.0.0.1".into(), cx);
        root.toggle_pick("127.0.0.3".into(), cx);
        root.continue_picked(window, cx);
    });
    assert_eq!(wizard_step(&view, vcx), Some(Step::Destinations));
    with_root(&view, vcx, |root, window, cx| {
        root.confirm_destinations(window, cx);
    });
    assert_eq!(
        wizard_step(&view, vcx),
        Some(Step::Destinations),
        "a device without an adapter can't be confirmed"
    );
    with_root(&view, vcx, |root, window, cx| {
        root.set_adapter("127.0.0.3".into(), Vendor::Onvif, cx);
        root.confirm_destinations(window, cx);
    });
    redraw(vcx);
    assert_eq!(wizard_step(&view, vcx), Some(Step::Bulk));

    // Meanwhile 127.0.0.3 was added elsewhere: the import counts it without sending it
    // anything. The other device fails on its own; nothing is saved.
    let password = "Wrong-pass-731";
    with_root(&view, vcx, |root, window, cx| {
        root.devices.push(Device::new(
            site.id.clone(),
            "Gate camera",
            Vendor::Onvif,
            "127.0.0.3",
        ));
        let Some(Dialog::Device(w)) = &mut root.dialog else {
            panic!("expected the Add device wizard");
        };
        w.user.update(cx, |t, cx| t.set_text("admin", cx));
        w.pass.update(cx, |t, cx| t.set_text(password, cx));
        root.start_bulk(window, cx);
    });
    let finished = |root: &Root| match &root.dialog {
        Some(Dialog::Device(w)) => w
            .guided
            .as_deref()
            .and_then(|g| g.bulk.as_ref())
            .is_some_and(|b| b.running.is_none()),
        _ => false,
    };
    assert!(wait_for(&view, vcx, 60, finished), "the import didn't end");
    redraw(vcx);
    assert_bounds_within(vcx, "guided-bulk-summary", win_size, 10.);
    let first = view.read_with(vcx, |root, _| {
        let Some(Dialog::Device(w)) = &root.dialog else {
            panic!("expected the Add device wizard");
        };
        let bulk = w.guided.as_deref().unwrap().bulk.as_ref().unwrap();
        assert_eq!(bulk.items.len(), 2);
        assert_eq!(bulk.items[1].outcome, ItemOutcome::Duplicate);
        assert!(
            matches!(bulk.items[0].outcome, ItemOutcome::Failed { .. }),
            "unexpected outcome {:?}",
            bulk.items[0].outcome
        );
        let (status, _) = root.status.clone().expect("import summary");
        assert_eq!(status.as_ref(), "2 selected → 1 already added, 1 failed");
        for text in bulk
            .items
            .iter()
            .flat_map(|i| [i.line.as_deref(), i.help.as_deref()])
            .flatten()
            .chain([status.as_ref()])
        {
            assert!(!text.contains(password), "a password leaked into: {text}");
        }
        bulk.items[0].outcome.clone()
    });
    assert!(
        app.devices(None).unwrap().is_empty(),
        "nothing may be saved"
    );

    // Retry runs only the device that failed and may be retried; the duplicate stays counted.
    with_root(&view, vcx, |root, window, cx| {
        root.start_bulk(window, cx);
        let Some(Dialog::Device(w)) = &root.dialog else {
            panic!("expected the Add device wizard");
        };
        let bulk = w.guided.as_deref().unwrap().bulk.as_ref().unwrap();
        assert_eq!(bulk.items[1].outcome, ItemOutcome::Duplicate);
        if crate::connect_rules::retries(&first) {
            assert_eq!(bulk.items[0].outcome, ItemOutcome::Running);
        } else {
            assert_eq!(
                bulk.items[0].outcome, first,
                "a device that refused the password isn't sent it again"
            );
        }
    });
    assert!(wait_for(&view, vcx, 60, finished), "the retry didn't end");
    vcx.simulate_keystrokes("escape");
    redraw(vcx);
    assert_eq!(wizard_step(&view, vcx), None);
}

#[gpui::test]
async fn qa_cancelled_probe_spends_no_sign_in_and_retest_uses_a_new_draft(cx: &mut TestAppContext) {
    let (_guard, _data_dir) = TestDataGuard::new();
    init_app_context(cx);
    let camera = IsapiServer::start(IsapiConfig {
        port: 0,
        cameras: 1,
        username: "viewer".into(),
        password: "Sim-pass-123".into(),
    })
    .unwrap();
    let (app, _site, view, vcx) = signed_in(cx, size(px(1280.), px(800.)));
    let submit = |root: &mut Root, window: &mut gpui::Window, cx: &mut gpui::Context<Root>| {
        let Some(Dialog::Device(w)) = &root.dialog else {
            panic!("expected the device form");
        };
        w.host.update(cx, |t, cx| t.set_text("127.0.0.1", cx));
        w.user.update(cx, |t, cx| t.set_text("viewer", cx));
        w.pass
            .update(cx, |t, cx| t.set_text("wrong-on-purpose", cx));
        w.http_port
            .update(cx, |t, cx| t.set_text(camera.port.to_string(), cx));
        root.confirm_device_wizard(window, cx);
        let Some(Dialog::Device(w)) = &root.dialog else {
            panic!("expected a test");
        };
        let TestState::Running { tried, .. } = &w.test else {
            panic!("test did not start");
        };
        tried.draft.id.clone()
    };
    with_root(&view, vcx, |root, window, cx| {
        root.open_add_device(Some(Vendor::Hikvision), window, cx);
        let first = submit(root, window, cx);
        root.stop_test(cx);
        assert_ne!(submit(root, window, cx), first);
        root.cancel_dialog(window, cx);
    });
    vcx.run_until_parked();
    assert_eq!(wizard_step(&view, vcx), None);
    assert_eq!(camera.credentialed_requests(), 0);
    assert!(app.devices(None).unwrap().is_empty());

    with_root(&view, vcx, |root, window, cx| {
        root.open_add_device(Some(Vendor::Hikvision), window, cx);
        submit(root, window, cx);
        root.wizard_back(window, cx);
        root.cancel_dialog(window, cx);
    });
    vcx.run_until_parked();
    assert_eq!(camera.credentialed_requests(), 0);

    with_root(&view, vcx, |root, window, cx| {
        root.open_add_device(Some(Vendor::Hikvision), window, cx);
        submit(root, window, cx);
    });
    vcx.run_until_parked();
    assert_eq!(camera.credentialed_requests(), 1);
    assert!(app.devices(None).unwrap().is_empty());
}

#[gpui::test]
async fn qa_changing_the_connection_target_requires_a_fresh_password(cx: &mut TestAppContext) {
    use gpui::Focusable;
    let (_guard, _data_dir) = TestDataGuard::new();
    init_app_context(cx);
    let (app, _site, view, vcx) = signed_in(cx, size(px(1280.), px(800.)));
    with_root(&view, vcx, |root, window, cx| {
        root.open_add_device(Some(Vendor::Hikvision), window, cx);
        let Some(Dialog::Device(w)) = &root.dialog else {
            panic!("expected the Add device wizard");
        };
        w.host.update(cx, |t, cx| t.set_text("192.0.2.1", cx));
        w.pass.update(cx, |t, cx| t.set_text("test-only", cx));
        window.focus(&w.host.focus_handle(cx));
    });
    vcx.simulate_keystrokes("2");
    redraw(vcx);
    with_root(&view, vcx, |root, window, cx| {
        let Some(Dialog::Device(w)) = &root.dialog else {
            panic!("expected the Add device wizard");
        };
        assert_eq!(w.host.read(cx).text(), "192.0.2.12");
        assert!(w.pass.read(cx).text().is_empty(), "address changed");
        w.pass.update(cx, |t, cx| t.set_text("test-only", cx));
        root.choose_brand(Vendor::Dahua, window, cx);
        let Some(Dialog::Device(w)) = &root.dialog else {
            panic!("expected a Dahua form");
        };
        assert!(w.pass.read(cx).text().is_empty(), "adapter changed");
        w.pass.update(cx, |t, cx| t.set_text("test-only", cx));
        root.wizard_back(window, cx);
        let Some(Dialog::Device(w)) = &root.dialog else {
            panic!("expected the wizard to stay open");
        };
        assert!(w.pass.read(cx).text().is_empty(), "left the form");
    });
    assert!(app.devices(None).unwrap().is_empty());
}

#[gpui::test]
async fn qa_guided_review_checks_one_picture_then_opens_only_that_camera(cx: &mut TestAppContext) {
    guided_recorder_review(cx, None, false);
}

#[gpui::test]
async fn qa_account_video_uses_the_chosen_recorder_channel(cx: &mut TestAppContext) {
    guided_recorder_review(cx, Some(2), false);
}

/// The picture on screen proves live video, whatever the test before it found.
#[gpui::test]
async fn qa_a_picture_after_an_unanswered_video_check_opens_the_camera(cx: &mut TestAppContext) {
    guided_recorder_review(cx, None, true);
}

/// A video port in front of `to` that never answers its first caller.
fn slow_to_wake(to: u16) -> u16 {
    let front = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = front.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let mut callers = front.incoming().flatten();
        let _unanswered = callers.next();
        for caller in callers {
            let device = TcpStream::connect(("127.0.0.1", to)).unwrap();
            for (mut from, mut into) in [
                (caller.try_clone().unwrap(), device.try_clone().unwrap()),
                (device, caller),
            ] {
                std::thread::spawn(move || {
                    let _ = std::io::copy(&mut from, &mut into);
                    let _ = into.shutdown(Shutdown::Both);
                });
            }
        }
    });
    port
}

fn guided_recorder_review(cx: &mut TestAppContext, requested: Option<u32>, slow_video: bool) {
    let (_guard, _data_dir) = TestDataGuard::new();
    init_app_context(cx);
    let rtsp = SimServer::start(&SimConfig {
        port: 0,
        cameras: 3,
        width: 320,
        height: 240,
        fps: 15,
        credentials: Some(("viewer".into(), "Sim-pass-123".into())),
        ..SimConfig::default()
    })
    .unwrap();
    let isapi = IsapiServer::start(IsapiConfig {
        port: 0,
        cameras: 3,
        username: "viewer".into(),
        password: "Sim-pass-123".into(),
    })
    .unwrap();
    let rtsp_port = if slow_video {
        slow_to_wake(rtsp.port)
    } else {
        rtsp.port
    };
    let win_size = size(px(1440.), px(900.));
    let (app, _site, view, vcx) = signed_in(cx, win_size);

    with_root(&view, vcx, |root, window, cx| {
        root.open_add_device(Some(Vendor::Hikvision), window, cx);
        if let Some(channel) = requested {
            let route = vms_domain::ImportRoute {
                vendor: Vendor::Hikvision,
                host: "127.0.0.1".into(),
            };
            root.check_account_camera(route, "Gate".into(), channel, window, cx);
        }
        let Some(Dialog::Device(w)) = &mut root.dialog else {
            panic!("expected the Add device wizard");
        };
        assert_eq!(w.step, Step::Connect);
        assert_eq!(w.base.vendor, Vendor::Hikvision);
        w.host.update(cx, |t, cx| t.set_text("127.0.0.1", cx));
        w.user.update(cx, |t, cx| t.set_text("viewer", cx));
        w.pass.update(cx, |t, cx| t.set_text("Sim-pass-123", cx));
        w.http_port
            .update(cx, |t, cx| t.set_text(isapi.port.to_string(), cx));
        w.rtsp_port
            .update(cx, |t, cx| t.set_text(rtsp_port.to_string(), cx));
        root.confirm_device_wizard(window, cx);
    });
    redraw(vcx);
    assert_bounds_within(vcx, "guided-method-hikvision", win_size, 10.);
    let picture_done = |root: &Root| match &root.dialog {
        Some(Dialog::Device(w)) => w.guided.as_deref().is_some_and(|g| {
            matches!(
                g.picture.state,
                PictureState::Shown(_) | PictureState::Failed { .. }
            )
        }),
        _ => false,
    };
    assert!(
        wait_for(&view, vcx, 60, picture_done),
        "no picture check ended"
    );
    redraw(vcx);

    let expected = requested.unwrap_or(1);
    view.read_with(vcx, |root, _| {
        let Some(Dialog::Device(w)) = &root.dialog else {
            panic!("expected the Add device wizard");
        };
        assert_eq!(w.step, Step::Review);
        let TestState::Passed(tested) = &w.test else {
            panic!("expected a passed test");
        };
        if slow_video {
            assert_eq!(tested.probe.rtsp, RtspStatus::Unreachable);
        }
        let g = w.guided.as_deref().unwrap();
        assert_eq!(g.picture.channel, Some(expected));
        match &g.picture.state {
            PictureState::Shown(_) => {}
            PictureState::Failed { title, help, .. } => {
                panic!("expected a picture from the simulator: {title}: {help}")
            }
            _ => unreachable!(),
        }
    });
    assert_bounds_within(vcx, "guided-picture", win_size, 100.);
    assert_bounds_within(vcx, "guided-picture-proof", win_size, 10.);

    with_root(&view, vcx, |root, window, cx| {
        root.confirm_device_wizard(window, cx)
    });
    assert!(
        wait_for(&view, vcx, 30, |root| root.dialog.is_none()),
        "the device wasn't saved"
    );
    let devices = app.devices(None).unwrap();
    assert_eq!(devices.len(), 1);
    let channels = app.channels(&devices[0].id).unwrap();
    assert_eq!(channels.len(), 3, "every camera is saved");
    let verified = channels.iter().find(|c| c.index == expected).unwrap();
    view.read_with(vcx, |root, _| {
        let open: Vec<&ChannelId> = root
            .tiles
            .iter()
            .filter_map(|t| t.channel.as_ref().map(|(id, _)| id))
            .collect();
        assert_eq!(open, vec![&verified.id], "only the checked camera opens");
    });
}
