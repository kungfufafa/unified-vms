//! Unified VMS desktop client.
//!
//! The UI uses the desktop backend to reach the local application service or a
//! gateway. Slow device and network calls run on the background executor.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

mod account_panel;
mod add_shop;
mod alarm_history;
mod alarms;
mod assets;
mod audit_ui;
mod backend;
mod connect_rules;
mod device_rules;
mod device_tools;
mod device_wizard;
mod dialog;
mod events;
mod fleet;
mod gateway;
mod grid;
mod inspector;
mod label_qr;
mod live_tools;
mod location_rules;
mod login;
mod organize;
mod palette;
mod problem_text;
#[cfg(test)]
mod qa_tests;
mod recording;
mod root;
mod settings_ui;
mod setup_transfer;
mod sidebar;
mod site_fleet;
mod site_link_config;
mod site_link_setup;
mod smartpss;
mod telemetry;
mod text_input;
mod theme;
mod tile;
mod update_ui;
mod updater;
mod users;

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    App, AppContext, Application, Bounds, TitlebarOptions, WindowBounds, WindowOptions, px, size,
};
use tracing_subscriber::EnvFilter;
use vms_application::AppService;
use vms_storage::Database;

#[cfg(test)]
std::thread_local! {
    static TEST_DATA_DIR: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn set_test_data_dir(dir: Option<PathBuf>) {
    TEST_DATA_DIR.with(|slot| *slot.borrow_mut() = dir);
}

fn data_dir() -> PathBuf {
    #[cfg(test)]
    if let Some(dir) = TEST_DATA_DIR.with(|slot| slot.borrow().clone()) {
        return dir;
    }
    #[cfg(test)]
    if let Some(d) = std::env::var_os("VMS_DATA_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(d);
    }
    #[cfg(test)]
    {
        std::env::temp_dir().join(format!("unified-vms-unit-{}", std::process::id()))
    }
    #[cfg(not(test))]
    {
        vms_security::default_data_dir()
    }
}

/// Points GStreamer at the runtime shipped with the release, unless the environment already
/// chooses a plugin path: `..\lib\gstreamer-1.0` next to `bin\unified-vms.exe` on Windows and
/// `Contents/Frameworks/GStreamer/plugins` inside the macOS app bundle.
fn use_bundled_gstreamer(data_dir: &std::path::Path) {
    let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(PathBuf::from))
    else {
        return;
    };
    let (plugins, scanner) = if cfg!(windows) {
        let prefix = exe_dir.join("..");
        (
            prefix.join("lib").join("gstreamer-1.0"),
            prefix
                .join("libexec")
                .join("gstreamer-1.0")
                .join("gst-plugin-scanner.exe"),
        )
    } else if cfg!(target_os = "macos") {
        let prefix = exe_dir.join("../Frameworks/GStreamer");
        (
            prefix.join("plugins"),
            prefix.join("libexec").join("gst-plugin-scanner"),
        )
    } else {
        return;
    };
    if !plugins.is_dir() || std::env::var_os("GST_PLUGIN_SYSTEM_PATH_1_0").is_some() {
        return;
    }
    // SAFETY: called at the start of `main`, before any other thread exists.
    unsafe {
        std::env::set_var("GST_PLUGIN_SYSTEM_PATH_1_0", &plugins);
        std::env::set_var("GST_PLUGIN_SCANNER_1_0", scanner);
        std::env::set_var("GST_REGISTRY_1_0", data_dir.join("gstreamer-registry.bin"));
    }
}

fn fatal(msg: String) -> ! {
    tracing::error!("{msg}");
    eprintln!("{msg}");
    telemetry::flush();
    std::process::exit(1)
}

/// A packaged .app gets its icon from Info.plist; a bare binary (`cargo run`) would show the
/// generic executable icon in the Dock and app switcher, so set it at runtime.
#[cfg(target_os = "macos")]
fn set_dock_icon() {
    use objc2::AllocAnyThread;
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::{MainThreadMarker, NSBundle, NSData};

    if NSBundle::mainBundle()
        .bundlePath()
        .to_string()
        .ends_with(".app")
    {
        return;
    }
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let data = NSData::with_bytes(include_bytes!("../../../packaging/icons/unified-vms.icns"));
    let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) else {
        tracing::warn!("cannot decode the app icon");
        return;
    };
    // SAFETY: runs on the main thread (checked above) with a valid, retained NSImage.
    unsafe { NSApplication::sharedApplication(mtm).setApplicationIconImage(Some(&image)) };
}

fn reset_local_data(dir: &std::path::Path) -> Result<(), String> {
    vms_security::platform_store(dir)
        .clear_app_credentials()
        .map_err(|e| format!("failed to clear saved credentials: {e}"))?;
    for name in [
        "vms.sqlite3",
        "vms.sqlite3-wal",
        "vms.sqlite3-shm",
        "credentials.vault",
        "credentials.key",
        "gstreamer-registry.bin",
        "appearance",
        site_link_config::FILE,
    ] {
        let path = dir.join(name);
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("failed to remove {}: {e}", path.display())),
        }
    }
    let updates = dir.join("updates");
    match std::fs::remove_dir_all(&updates) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("failed to remove {}: {e}", updates.display())),
    }
    // Succeeds only when empty (keeps exported MP4 clips in `exports/`).
    let _ = std::fs::remove_dir(dir);
    Ok(())
}

fn main() {
    let dir = data_dir();
    if std::env::args_os()
        .skip(1)
        .any(|a| a == "--reset-local-data")
    {
        if let Err(e) = reset_local_data(&dir) {
            eprintln!("{e}");
            std::process::exit(1);
        }
        return;
    }
    use_bundled_gstreamer(&dir);
    // Before any other thread starts, so every thread reports through the same client.
    let _sentry = telemetry::init();
    let diagnostics = vms_diagnostics::Journal::default();
    {
        use tracing_subscriber::prelude::*;
        // The HTTP client logs raw request bytes, Digest answers included, at debug and
        // trace level: keep those out of the log whatever RUST_LOG asks for.
        let filter = ["ureq=info", "ureq_proto=off"]
            .into_iter()
            .filter_map(|d| d.parse().ok())
            .fold(
                EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
                EnvFilter::add_directive,
            );
        tracing_subscriber::registry()
            .with(tracing_subscriber::fmt::layer().with_filter(filter))
            .with(diagnostics.layer())
            .with(telemetry::layers())
            .init();
    }
    let startup = tracing::info_span!("startup").entered();
    if let Err(e) = vms_media::init() {
        fatal(format!("GStreamer is not available: {e}"));
    }
    if let Err(e) = std::fs::create_dir_all(&dir) {
        fatal(format!(
            "cannot create data directory {}: {e}",
            dir.display()
        ));
    }
    let store = vms_security::platform_store(&dir);
    let app = match std::env::var("UVMS_GATEWAY_URL") {
        Ok(address) => backend::Backend::Remote(Arc::new(
            gateway::Gateway::new(&address).unwrap_or_else(|e| fatal(e.to_string())),
        )),
        Err(std::env::VarError::NotPresent) => {
            if let Some(plan) = site_link_config::load_plan(&dir, store.as_ref()) {
                let fleet = plan.fleet.clone();
                // Joining waits on the network, so the window opens without waiting for it.
                std::thread::spawn(move || {
                    for shop in plan.shops {
                        if let Err(error) = fleet.join(shop) {
                            tracing::warn!(%error, "cannot open a shop's Site Link port");
                        }
                    }
                });
                backend::Backend::Fleet(plan.fleet)
            } else {
                let db = Database::open(dir.join("vms.sqlite3"))
                    .unwrap_or_else(|e| fatal(format!("database: {e}")));
                match db.fail_interrupted_exports() {
                    Ok(n) if n > 0 => {
                        tracing::warn!(count = n, "marked interrupted exports as failed")
                    }
                    _ => {}
                }
                Arc::new(
                    AppService::new(db, store.clone())
                        .with_vendor_accounts()
                        .with_diagnostics(diagnostics),
                )
                .into()
            }
        }
        Err(_) => fatal("UVMS_GATEWAY_URL is not valid text".into()),
    };
    tracing::info!(name: "desktop.started", data_dir = %dir.display(), backend = app.secret_backend(), "starting Unified VMS");
    drop(startup);

    Application::new()
        .with_assets(assets::Assets)
        .run(move |cx: &mut App| {
            theme::init();
            #[cfg(target_os = "macos")]
            set_dock_icon();
            text_input::bind_keys(cx);
            dialog::bind_keys(cx);
            palette::bind_keys(cx);
            let bounds = Bounds::centered(None, size(px(1440.), px(900.)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Unified VMS".into()),
                    ..Default::default()
                }),
                app_id: Some("unified-vms".into()),
                ..Default::default()
            };
            let app = app.clone();
            if let Err(e) = cx.open_window(options, |window, cx| {
                cx.new(|cx| root::Root::new(app, dir, store, window, cx))
            }) {
                fatal(format!("cannot open window: {e}"));
            }
            cx.on_window_closed(|cx| {
                telemetry::begin_shutdown();
                telemetry::flush();
                cx.quit()
            })
            .detach();
            cx.activate(true);
        });
}
