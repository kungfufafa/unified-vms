//! Unified VMS desktop client.
//!
//! The UI only talks to `vms-application`; it never builds stream URIs or touches
//! credentials itself. Slow device calls run on the background executor.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

mod grid;
mod login;
mod organize;
mod recording;
mod root;
mod sidebar;
mod text_input;
mod theme;
mod tile;
mod users;

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    App, AppContext, Application, Bounds, TitlebarOptions, WindowBounds, WindowOptions, px, size,
};
use tracing_subscriber::EnvFilter;
use vms_application::AppService;
use vms_storage::Database;

fn data_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("VMS_DATA_DIR") {
        return PathBuf::from(d);
    }
    let var = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let base = if cfg!(windows) {
        var("LOCALAPPDATA")
    } else if cfg!(target_os = "macos") {
        var("HOME").map(|h| h.join("Library/Application Support"))
    } else {
        var("XDG_DATA_HOME").or_else(|| var("HOME").map(|h| h.join(".local/share")))
    };
    base.map(|p| p.join("UnifiedVMS"))
        .unwrap_or_else(|| PathBuf::from(".unified-vms"))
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
    std::process::exit(1)
}

fn main() {
    let dir = data_dir();
    use_bundled_gstreamer(&dir);
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
    if let Err(e) = vms_media::init() {
        fatal(format!("GStreamer is not available: {e}"));
    }
    if let Err(e) = std::fs::create_dir_all(&dir) {
        fatal(format!(
            "cannot create data directory {}: {e}",
            dir.display()
        ));
    }
    let db =
        Database::open(dir.join("vms.sqlite3")).unwrap_or_else(|e| fatal(format!("database: {e}")));
    match db.fail_interrupted_exports() {
        Ok(n) if n > 0 => tracing::warn!(count = n, "marked interrupted exports as failed"),
        _ => {}
    }
    let app = Arc::new(AppService::new(db, vms_security::platform_store()));
    tracing::info!(data_dir = %dir.display(), secrets = app.secret_backend(), "starting Unified VMS");

    Application::new().run(move |cx: &mut App| {
        text_input::bind_keys(cx);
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
            cx.new(|cx| root::Root::new(app, window, cx))
        }) {
            fatal(format!("cannot open window: {e}"));
        }
        cx.on_window_closed(|cx| cx.quit()).detach();
        cx.activate(true);
    });
}
