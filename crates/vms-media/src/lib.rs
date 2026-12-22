//! GStreamer media bridge (PRD §4.5, §7.3).
//!
//! One pipeline and one worker thread per tile, so a failing camera never blocks another.
//! Decoded frames go through a single-slot "latest frame" buffer: the UI always gets the
//! newest frame and stale frames are dropped instead of queued, bounding memory and latency.
//! Frames are scaled in the pipeline to the tile size so the grid never holds full 4K copies.
//!
//! Signing in to devices is guarded against lockouts: once the device refuses a password,
//! nothing sends it to the device again until it changes or a connection check passes, and a
//! device that offers only Basic sign-in gets no password (see [`RtspAttempt`], [`RtspGuard`],
//! [`clear_rejections`], [`note_rejection`], [`note_acceptance`] and [`note_proven`]). A
//! stream the device refuses while another stream worked with the password is re-proved: one
//! more sign-in, to the stream that worked last, tells a changed password (it then counts for
//! the device) from a stream this account may not open (it fails alone, [`Refused::Stream`]).
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

mod attempt;
mod breaker;
mod camera;
mod fmp4;
mod guard;
mod mic;
mod preflight;
mod reproof;
mod session;

pub use attempt::{Denied, Refused, RtspAttempt};
pub use breaker::{
    clear_rejections, has_worked, is_rejected, note_acceptance, note_proven, note_rejection,
};
pub use camera::LabelCamera;
pub use fmp4::{Fmp4Config, Fmp4Fragment, Fmp4Init, Fmp4Session, Fmp4Stats, FragmentWait};
pub use guard::{AuthRefusal, RtspGuard};
pub use mic::MicCapture;
pub use session::*;

use std::fmt;
use std::io::Read;
use std::sync::Arc;
use std::time::Instant;

use vms_domain::FailureKind;
use vms_security::SecretString;

/// Initialise GStreamer once per process.
pub fn init() -> Result<(), String> {
    gstreamer::init().map_err(|e| e.to_string())
}

pub type OpenMjpeg = Arc<dyn Fn() -> Result<Box<dyn Read + Send>, String> + Send + Sync>;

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
    OnvifReplay {
        uri: String,
        username: Option<String>,
        password: Option<SecretString>,
        prefer_tcp: bool,
        range: vms_domain::TimeRange,
    },
    /// Any URI GStreamer can open (e.g. `file:///` for exported clips).
    Uri(String),
    GatewayMjpeg {
        uri: String,
        open: OpenMjpeg,
    },
    /// Synthetic `videotestsrc` source for tests, benchmarks and demo mode.
    TestPattern {
        pattern: String,
    },
}

pub struct RtspSource<'a> {
    pub uri: &'a str,
    pub username: Option<&'a String>,
    pub password: Option<&'a SecretString>,
    pub prefer_tcp: bool,
    pub onvif_range: Option<vms_domain::TimeRange>,
}

impl MediaSource {
    pub fn rtsp(&self) -> Option<RtspSource<'_>> {
        let (uri, username, password, prefer_tcp, onvif_range) = match self {
            Self::Rtsp {
                uri,
                username,
                password,
                prefer_tcp,
            } => (uri, username, password, prefer_tcp, None),
            Self::OnvifReplay {
                uri,
                username,
                password,
                prefer_tcp,
                range,
            } => (uri, username, password, prefer_tcp, Some(*range)),
            _ => return None,
        };
        Some(RtspSource {
            uri,
            username: username.as_ref(),
            password: password.as_ref(),
            prefer_tcp: *prefer_tcp,
            onvif_range,
        })
    }
}

impl fmt::Debug for MediaSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rtsp {
                uri,
                username,
                prefer_tcp,
                ..
            }
            | Self::OnvifReplay {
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
            Self::GatewayMjpeg { uri, .. } => f
                .debug_struct("GatewayMjpeg")
                .field("uri", &vms_security::redact_uri(uri))
                .finish_non_exhaustive(),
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
///
/// An RTSP 403 (Forbidden) is [`FailureKind::AccessDenied`], not a refused password: the
/// account signed in but may not watch, and retrying can't fix that. Status codes only count
/// the way rtspsrc writes them ("Forbidden (403)"), so source positions in the debug text such
/// as `gstrtspsrc.c(7403)` don't change the class.
pub fn classify_error(text: &str) -> FailureKind {
    let t = text.to_ascii_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|n| t.contains(n));
    let status = |codes: &[u16]| codes.iter().any(|code| has_status(&t, *code));
    if status(&[404]) {
        FailureKind::NotFound
    } else if status(&[403]) {
        FailureKind::AccessDenied
    } else if status(&[401]) {
        FailureKind::Authentication
    } else if status(&[453, 503]) {
        FailureKind::DeviceLimit
    } else if has(&["forbidden"]) {
        FailureKind::AccessDenied
    } else if has(&["not found", "no such stream"]) && !has(&["plugin", "element"]) {
        FailureKind::NotFound
    } else if has(&["unauthorized", "authentication failed", "not authorized"]) {
        FailureKind::Authentication
    } else if has(&["not enough bandwidth", "service unavailable", "too many"]) {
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

/// Whether `text` carries status `code` as rtspsrc reports it: `({code})` at the start or
/// after white space, as in "Forbidden (403)".
fn has_status(text: &str, code: u16) -> bool {
    let needle = format!("({code})");
    text.match_indices(&needle).any(|(i, _)| {
        text[..i]
            .chars()
            .next_back()
            .is_none_or(char::is_whitespace)
    })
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
    fn rtsp_forbidden_is_a_permanent_access_failure() {
        // rtspsrc reports RTSP statuses as "{error} ({debug})".
        for text in [
            "Unhandled error (Forbidden (403))",
            "Could not open resource for reading. (Forbidden (403))",
            "FORBIDDEN",
        ] {
            let kind = classify_error(text);
            assert_eq!(kind, FailureKind::AccessDenied, "{text}");
            assert!(kind.is_permanent(), "{text}");
        }
        // Unless the device says the account isn't authorized at all.
        assert_eq!(
            classify_error("Unauthorized (401)"),
            FailureKind::Authentication
        );
    }

    #[test]
    fn statuses_count_only_as_rtspsrc_writes_them() {
        // rtspsrc: "{message} ({file}({line}): {function} (): {element}:\n{reason} ({code}))".
        let debug = |line: u32, reason: &str| {
            format!(
                "Unhandled error (../gst/rtsp/gstrtspsrc.c({line}): gst_rtspsrc_send (): \
                 /GstPipeline:pipeline0/GstRTSPSrc:src:\n{reason})"
            )
        };
        assert_eq!(
            classify_error(&debug(7502, "Session Full (453)")),
            FailureKind::DeviceLimit
        );
        assert_eq!(
            classify_error(&debug(7502, "Nope (403)")),
            FailureKind::AccessDenied
        );
        assert_eq!(
            classify_error(&debug(7502, "Nope (401)")),
            FailureKind::Authentication
        );
        assert_eq!(
            classify_error(&debug(7502, "Gone (404)")),
            FailureKind::NotFound
        );
        assert_eq!(
            classify_error(&debug(
                7502,
                "Authentication failed: stream not found (404)"
            )),
            FailureKind::NotFound
        );
        assert_eq!(
            classify_error(&debug(
                7502,
                "Stream unavailable; no authentication required (503)"
            )),
            FailureKind::DeviceLimit
        );
        // Line numbers that look like statuses don't count.
        for line in [401, 403, 404, 453, 503, 7403, 5401] {
            let text = format!(
                "Could not open resource for reading. (../gst/rtsp/gstrtspsrc.c({line}): \
                 gst_rtspsrc_retrieve_sdp (): /GstPipeline:p/GstRTSPSrc:src:\nFailed to connect.)"
            );
            assert_eq!(classify_error(&text), FailureKind::Transport, "{text}");
        }
        assert!(has_status("(401) at the start", 401));
        assert!(!has_status("x(401)", 401));
        assert!(!has_status("(4011)", 401));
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
