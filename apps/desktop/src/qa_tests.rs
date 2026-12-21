//! End-to-end headless GPUI window + synthetic recorder QA suite.
//!
//! Exercises real `Root` windows (`VisualTestContext`), keyboard shortcuts, focus restoration,
//! modal/menu occlusion, Taffy flex bounds at 1440x900 and 1280x800, live GStreamer RTSP
//! decoding against `SimServer`, ISAPI playback search against `IsapiServer`, audit hash
//! verification/CSV export, user RBAC boundaries, and clean sign-out isolation.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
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

use crate::alarms::AlarmRow;
use crate::audit_ui::ChainStatus;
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
    let (view, vcx) = cx.add_window_view(|window, cx| Root::new(app, window, cx));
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

    // Add device modal: SmartPSS import & network scan buttons stay inside the dialog card
    // both while idle and when showing the wider busy "Searching…" spinner button.
    vcx.update_window(win_handle, |_, window, cx| {
        view.update(cx, |root, cx| {
            root.open_add_device(None, window, cx);
        });
    })
    .unwrap();
    redraw(vcx);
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
