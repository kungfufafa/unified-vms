//! Unified VMS desktop client.
//!
//! The UI only talks to `vms-application`; it never builds stream URIs or touches
//! credentials itself. Slow device calls run on the background executor.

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
    std::env::var_os("LOCALAPPDATA")
        .map(|p| PathBuf::from(p).join("UnifiedVMS"))
        .unwrap_or_else(|| PathBuf::from(".unified-vms"))
}

fn fatal(msg: String) -> ! {
    tracing::error!("{msg}");
    eprintln!("{msg}");
    std::process::exit(1)
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
    if let Err(e) = vms_media::init() {
        fatal(format!("GStreamer is not available: {e}"));
    }
    let dir = data_dir();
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
