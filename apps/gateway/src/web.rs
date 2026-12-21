use tiny_http::{Response, ResponseBox};

use crate::api::{content, with_header};
use crate::telemetry::BrowserConfig;

pub(crate) fn asset(path: &str, telemetry: Option<&BrowserConfig>) -> Option<ResponseBox> {
    // Serve the very same artwork as GPUI. Keep it same-origin under the existing CSP.
    if let Some((bytes, mime)) = brand_asset(path) {
        return Some(content(Response::from_data(bytes), mime).boxed());
    }
    let (data, mime) = match path {
        "/" => (
            include_str!("../assets/index.html"),
            "text/html; charset=utf-8",
        ),
        "/app.js" => (
            include_str!("../assets/app.js"),
            "application/javascript; charset=utf-8",
        ),
        "/telemetry.js" => (
            include_str!("../assets/telemetry.js"),
            "application/javascript; charset=utf-8",
        ),
        "/app.css" => (include_str!("../assets/app.css"), "text/css; charset=utf-8"),
        "/licenses.txt" => (
            include_str!("../assets/licenses.txt"),
            "text/plain; charset=utf-8",
        ),
        "/sw.js" => (
            include_str!("../assets/sw.js"),
            "application/javascript; charset=utf-8",
        ),
        "/manifest.webmanifest" => (
            include_str!("../assets/manifest.webmanifest"),
            "application/manifest+json",
        ),
        "/icon.svg" => (include_str!("../assets/icon.svg"), "image/svg+xml"),
        _ => return None,
    };
    let response = content(Response::from_string(data), mime);
    let mut policy = String::from(
        "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' blob: data: https://tile.openstreetmap.org; media-src 'self' blob:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'",
    );
    if let ("/", Some(telemetry)) = (path, telemetry) {
        policy.push_str("; connect-src 'self' ");
        policy.push_str(&telemetry.envelope_url);
    }
    Some(with_header(response, "Content-Security-Policy", &policy).boxed())
}

fn brand_asset(path: &str) -> Option<(&'static [u8], &'static str)> {
    let (bytes, mime): (&[u8], &str) = match path {
        "/brand/logo.png" => (
            include_bytes!("../../../packaging/icons/unified-vms.png"),
            "image/png",
        ),
        "/brand/auth-control-room.jpg" => (
            include_bytes!("../../desktop/assets/auth-control-room.jpg"),
            "image/jpeg",
        ),
        "/brand/auth-uvms-vault.jpg" => (
            include_bytes!("../../desktop/assets/auth-uvms-vault.jpg"),
            "image/jpeg",
        ),
        "/brand/hikvision-dark.svg" => (
            include_bytes!("../../desktop/assets/brands/hikvision-dark.svg"),
            "image/svg+xml",
        ),
        "/brand/hikvision-light.svg" => (
            include_bytes!("../../desktop/assets/brands/hikvision-light.svg"),
            "image/svg+xml",
        ),
        "/brand/dahua-dark.svg" => (
            include_bytes!("../../desktop/assets/brands/dahua-dark.svg"),
            "image/svg+xml",
        ),
        "/brand/dahua-light.svg" => (
            include_bytes!("../../desktop/assets/brands/dahua-light.svg"),
            "image/svg+xml",
        ),
        "/brand/ezviz-dark.png" => (
            include_bytes!("../../desktop/assets/brands/ezviz-dark.png"),
            "image/png",
        ),
        "/brand/ezviz-light.png" => (
            include_bytes!("../../desktop/assets/brands/ezviz-light.png"),
            "image/png",
        ),
        "/brand/imou-dark.svg" => (
            include_bytes!("../../desktop/assets/brands/imou-dark.svg"),
            "image/svg+xml",
        ),
        "/brand/imou-light.svg" => (
            include_bytes!("../../desktop/assets/brands/imou-light.svg"),
            "image/svg+xml",
        ),
        _ => return None,
    };
    Some((bytes, mime))
}
