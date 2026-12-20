use tiny_http::{Response, ResponseBox};

use crate::api::{content, with_header};

pub(crate) fn asset(path: &str) -> Option<ResponseBox> {
    let (data, mime) = match path {
        "/" => (
            include_str!("../assets/index.html"),
            "text/html; charset=utf-8",
        ),
        "/app.js" => (
            include_str!("../assets/app.js"),
            "application/javascript; charset=utf-8",
        ),
        "/app.css" => (include_str!("../assets/app.css"), "text/css; charset=utf-8"),
        "/manifest.webmanifest" => (
            include_str!("../assets/manifest.webmanifest"),
            "application/manifest+json",
        ),
        "/icon.svg" => (include_str!("../assets/icon.svg"), "image/svg+xml"),
        _ => return None,
    };
    let response = content(Response::from_string(data), mime);
    Some(with_header(response, "Content-Security-Policy",
        "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' blob:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'").boxed())
}
