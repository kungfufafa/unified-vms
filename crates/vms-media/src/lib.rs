//! GStreamer media bridge (PRD §4.5, §7.3).
//!
//! One pipeline and one worker thread per tile, so a failing camera never blocks another.
//! Decoded frames go through a single-slot "latest frame" buffer: the UI always gets the
//! newest frame and stale frames are dropped instead of queued, bounding memory and latency.
//! Frames are scaled in the pipeline to the tile size so the grid never holds full 4K copies.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

mod session;

pub use session::*;

use std::fmt;
use std::sync::Arc;
use std::time::Instant;

use vms_domain::FailureKind;
use vms_security::SecretString;

/// Initialise GStreamer once per process.
pub fn init() -> Result<(), String> {
    gstreamer::init().map_err(|e| e.to_string())
}

/// Where a session pulls video from. Credentials stay out of the URI and are handed to
/// `rtspsrc` as properties, so they never show up in pipeline descriptions or logs.
#[derive(Clone)]
pub enum MediaSource {
    Rtsp {
        uri: String,
        username: Option<String>,
        password: Option<SecretString>,
        prefer_tcp: bool,
    },
    /// Any URI GStreamer can open (e.g. `file:///` for exported clips).
    Uri(String),
    /// Synthetic `videotestsrc` source for tests, benchmarks and demo mode.
    TestPattern { pattern: String },
}

impl fmt::Debug for MediaSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rtsp {
                uri,
                username,
                prefer_tcp,
                ..
            } => f
                .debug_struct("Rtsp")
                .field("uri", &vms_security::redact_uri(uri))
                .field("username", &username.as_ref().map(|_| "***"))
                .field("prefer_tcp", prefer_tcp)
                .finish(),
            Self::Uri(u) => f
                .debug_tuple("Uri")
                .field(&vms_security::redact_uri(u))
                .finish(),
            Self::TestPattern { pattern } => f
                .debug_struct("TestPattern")
                .field("pattern", pattern)
                .finish(),
        }
    }
}

/// A decoded BGRA frame, tightly packed (`width * 4` bytes per row).
#[derive(Clone)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub data: Arc<[u8]>,
    pub received_at: Instant,
}

impl fmt::Debug for Frame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Frame({}x{})", self.width, self.height)
    }
}

/// Map a GStreamer error text to a failure class (PRD §4.5 diagnostics).
pub fn classify_error(text: &str) -> FailureKind {
    let t = text.to_ascii_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|n| t.contains(n));
    if has(&["401", "unauthorized", "authentication", "not authorized"]) {
        FailureKind::Authentication
    } else if has(&["404", "not found", "no such stream"]) && !has(&["plugin", "element"]) {
        FailureKind::NotFound
    } else if has(&[
        "453",
        "503",
        "not enough bandwidth",
        "service unavailable",
        "too many",
    ]) {
        FailureKind::DeviceLimit
    } else if has(&[
        "missing plugin",
        "no suitable plugins",
        "decoder",
        "not-negotiated",
        "codec",
    ]) {
        FailureKind::Codec
    } else if has(&[
        "could not connect",
        "connection",
        "timeout",
        "timed out",
        "could not open",
        "could not read",
        "unreachable",
        "refused",
    ]) {
        FailureKind::Transport
    } else {
        FailureKind::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_common_errors() {
        assert_eq!(
            classify_error("Unauthorized (401)"),
            FailureKind::Authentication
        );
        assert_eq!(classify_error("Not Found (404)"), FailureKind::NotFound);
        assert_eq!(
            classify_error("Could not connect to server. (Timeout)"),
            FailureKind::Transport
        );
        assert_eq!(
            classify_error("Your GStreamer installation is missing a plug-in. no suitable plugins"),
            FailureKind::Codec
        );
        assert_eq!(
            classify_error("Not Enough Bandwidth (453)"),
            FailureKind::DeviceLimit
        );
        assert_eq!(classify_error("weird"), FailureKind::Unknown);
    }

    #[test]
    fn debug_never_prints_credentials() {
        let s = MediaSource::Rtsp {
            uri: "rtsp://10.0.0.5:554/x".into(),
            username: Some("admin".into()),
            password: Some(SecretString::new("hunter2-secret")),
            prefer_tcp: true,
        };
        let d = format!("{s:?}");
        assert!(!d.contains("hunter2") && !d.contains("admin"));
    }
}
