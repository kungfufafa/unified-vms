//! Per-connection sign-in guard for rtspsrc (live view, playback and clip export).
//!
//! GStreamer's rtspsrc 1.28 answers every 401, and every 404 that carries a challenge, by
//! sending the same user-id and user-pw again, up to 8 times per request, so one wrong saved
//! password counts several times toward the device's lockout. It also answers a challenge
//! that offers only Basic with the password in clear text.
//!
//! The guard hooks rtspsrc's `before-send` signal (GStreamer 1.14 and later) and its `on-sdp`
//! signal. rtspsrc adds the Authorization header while it writes a request, after
//! `before-send` ran: a request that already carries one is a request rtspsrc sends again
//! after the device answered the credentials it carried with a challenge. Until the stream
//! description arrives, such a request is cancelled, so each request (one OPTIONS and one
//! DESCRIBE per connect) carries the password at most once. A request with Basic credentials
//! is always cancelled. Once the description arrived the device has accepted the password,
//! and nothing else is guarded. After a cancelled request nothing more goes out.
//!
//! One exception: some devices close the connection after every challenge. rtspsrc then
//! writes its answer to the challenge into the closed connection, connects again and sends
//! the same request, header included, on the new one; that copy is the first the device
//! reads. When the pre-check saw the device close the connection after a challenge, each
//! method may go out with the password once more that way.
//!
//! For the same reason the guard can't see the first request rtspsrc answers a Basic challenge
//! with: the pre-check in `preflight` keeps the password from a device that offers only Basic,
//! and a device that asks for Basic only after it accepted Digest isn't caught.
//!
//! The decisions live in [`GuardState`], a plain state machine; the GStreamer glue only reads
//! the request and asks it.

use std::ffi::c_char;
use std::fmt;
use std::sync::{Arc, Once};

use gstreamer as gst;
use gstreamer::glib;
use gstreamer::glib::translate::ToGlibPtr;
use gstreamer::prelude::*;
use gstreamer_rtsp::rtsp_message::RTSPMessage;
use gstreamer_rtsp::{RTSPAuthMethod, RTSPHeaderField, ffi as rtsp_ffi};
use parking_lot::Mutex;
use vms_domain::{DeviceProblem, TimeRange};

/// Why a video session may not sign in to a device.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AuthRefusal {
    /// The device refused the saved password. It isn't sent again until it changes or a
    /// connection check of the device passes.
    Rejected,
    /// The device asks for Basic sign-in, which would send the password unencrypted.
    Basic,
}

impl AuthRefusal {
    /// Short text for logs and error details. It never holds credentials.
    pub fn detail(self) -> &'static str {
        match self {
            Self::Rejected => "the device refused the saved password",
            Self::Basic => "the device asks for a sign-in method this app doesn't support",
        }
    }

    /// The device problem the refusal stands for.
    pub fn problem(self) -> DeviceProblem {
        match self {
            Self::Rejected => DeviceProblem::CredentialsRejected { tries_left: None },
            Self::Basic => DeviceProblem::UnsupportedAuth,
        }
    }
}

/// What a request's Authorization header holds when rtspsrc is about to send it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Authorization {
    /// No header: the request goes out for the first time. rtspsrc may still add the
    /// password while writing it, when the connection already had a challenge.
    None,
    /// Basic credentials.
    Basic,
    /// Digest, or another scheme: the request already went out with them.
    Other,
}

/// The guard's decisions for one rtspsrc, that is one connect.
#[derive(Debug, Default)]
pub(crate) struct GuardState {
    /// The stream description arrived: the device accepted the password.
    described: bool,
    /// Why the first request was cancelled, and its RTSP method (a `GstRTSPMethod` bit).
    refused: Option<(AuthRefusal, u32)>,
    /// The device closes the connection after a challenge, so rtspsrc's first answer to one
    /// goes into the closed connection and out again on a new one.
    closes_after_challenge: bool,
    /// Methods (`GstRTSPMethod` bits) whose credentials went out again on a new connection.
    resent: u32,
}

impl GuardState {
    /// Whether rtspsrc may send a request with RTSP `method` (a `GstRTSPMethod` bit) whose
    /// Authorization header holds `auth`.
    pub(crate) fn allow(&mut self, method: u32, auth: Authorization) -> bool {
        if self.refused.is_some() {
            return false;
        }
        let refusal = match auth {
            Authorization::Basic => AuthRefusal::Basic,
            _ if self.described => return true,
            Authorization::None => return true,
            // rtspsrc connected again after its answer to the challenge went into the
            // connection the device closed: the device hasn't read that password yet.
            Authorization::Other
                if self.closes_after_challenge && method != 0 && self.resent & method == 0 =>
            {
                self.resent |= method;
                return true;
            }
            // The request carried the password once already, and the device challenged it.
            Authorization::Other => AuthRefusal::Rejected,
        };
        self.refused = Some((refusal, method));
        false
    }

    /// The stream description arrived.
    pub(crate) fn describe(&mut self) {
        self.described = true;
    }

    pub(crate) fn described(&self) -> bool {
        self.described
    }

    pub(crate) fn refusal(&self) -> Option<AuthRefusal> {
        self.refused.map(|(refusal, _)| refusal)
    }
}

/// The guard of one connect attempt, shared by rtspsrc's signal handlers and the code that
/// runs the pipeline. Clones share the state.
#[derive(Clone, Default)]
pub struct RtspGuard(Arc<Mutex<GuardState>>);

impl fmt::Debug for RtspGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.0.lock();
        f.debug_struct("RtspGuard")
            .field("described", &state.described)
            .field("refusal", &state.refusal())
            .finish()
    }
}

/// Warns once per process that rtspsrc can't be guarded.
static UNGUARDED: Once = Once::new();

impl RtspGuard {
    pub fn new() -> Self {
        Self::default()
    }

    /// Why the guard cancelled a request, if it did.
    pub fn refusal(&self) -> Option<AuthRefusal> {
        self.0.lock().refusal()
    }

    /// Whether the stream description arrived, which means the device accepted the password.
    pub fn described(&self) -> bool {
        self.0.lock().described()
    }

    /// The device closes the connection after a challenge: each method may go out with the
    /// password once more, on the connection rtspsrc opens again.
    pub(crate) fn expect_reconnects(&self) {
        self.0.lock().closes_after_challenge = true;
    }

    /// The guard's state, for tests that play rtspsrc's part.
    #[cfg(test)]
    pub(crate) fn state(&self) -> parking_lot::MutexGuard<'_, GuardState> {
        self.0.lock()
    }

    /// Connects the guard to `src`'s `before-send` and `on-sdp` signals. Without them
    /// (GStreamer before 1.14) it logs once and leaves rtspsrc as it is.
    pub(crate) fn install_with_range(&self, src: &gst::Element, onvif_range: Option<TimeRange>) {
        let ty = src.type_();
        let has = |name: &str| glib::subclass::SignalId::lookup(name, ty).is_some();
        if !has("before-send") || !has("on-sdp") {
            UNGUARDED.call_once(|| {
                tracing::warn!(
                    "rtspsrc has no before-send signal (GStreamer before 1.14): a refused \
                     password may be sent again"
                );
            });
            return;
        }
        let state = Arc::clone(&self.0);
        src.connect("before-send", false, move |args| {
            let msg = args.get(1).and_then(|v| v.get::<&RTSPMessage>().ok());
            let request = msg.and_then(inspect);
            let allow = match request {
                Some((method, auth)) => {
                    let mut state = state.lock();
                    let first = state.refused.is_none();
                    let allow = state.allow(method, auth);
                    if !allow
                        && first
                        && let Some((refusal, method)) = state.refused
                    {
                        tracing::warn!(
                            method = method_name(method),
                            reason = refusal.detail(),
                            "cancelled an rtspsrc request"
                        );
                    }
                    allow
                }
                // Not a request (or unreadable): nothing to guard.
                None => true,
            };
            if allow
                && matches!(request, Some((rtsp_ffi::GST_RTSP_PLAY, _)))
                && let (Some(msg), Some(range)) = (msg, onvif_range)
            {
                onvif_play_headers(msg, range);
            }
            Some(allow.to_value())
        });
        let state = Arc::clone(&self.0);
        src.connect("on-sdp", false, move |_| {
            state.lock().describe();
            None
        });
    }
}

fn onvif_play_headers(msg: &RTSPMessage, range: TimeRange) {
    let start = range.start.format("%Y%m%dT%H%M%S%.3fZ");
    let end = range.end.format("%Y%m%dT%H%M%S%.3fZ");
    // SAFETY: the before-send signal lends a mutable RTSP request for header changes.
    unsafe {
        rtsp_ffi::gst_rtsp_message_remove_header(
            msg.to_glib_none().0,
            rtsp_ffi::GST_RTSP_HDR_RANGE,
            -1,
        );
    }
    msg.add_header(RTSPHeaderField::Range, &format!("clock={start}-{end}"));
    msg.add_header(RTSPHeaderField::Require, "onvif-replay");
}

/// The method of a request and what its Authorization header holds; None for a message that
/// isn't a request.
fn inspect(msg: &RTSPMessage) -> Option<(u32, Authorization)> {
    let mut method: rtsp_ffi::GstRTSPMethod = rtsp_ffi::GST_RTSP_INVALID;
    let mut uri: *const c_char = std::ptr::null();
    let mut version: rtsp_ffi::GstRTSPVersion = rtsp_ffi::GST_RTSP_VERSION_INVALID;
    // SAFETY: `msg` is a live GstRTSPMessage that the signal lends for the whole call.
    // gst_rtsp_message_get_type and gst_rtsp_message_parse_request only read it; the latter
    // runs only on a request and writes the three out-pointers, which point to locals. `uri`
    // then points into the message and is never read.
    let parsed = unsafe {
        let ptr = msg.as_ptr();
        rtsp_ffi::gst_rtsp_message_get_type(ptr) == rtsp_ffi::GST_RTSP_MESSAGE_REQUEST
            && rtsp_ffi::gst_rtsp_message_parse_request(ptr, &mut method, &mut uri, &mut version)
                == rtsp_ffi::GST_RTSP_OK
    };
    if !parsed {
        return None;
    }
    let credentials = msg.parse_auth_credentials();
    let auth = if credentials
        .iter()
        .any(|c| c.scheme() == RTSPAuthMethod::Basic)
    {
        Authorization::Basic
    } else if credentials.is_empty() {
        Authorization::None
    } else {
        Authorization::Other
    };
    Some((method, auth))
}

fn method_name(method: u32) -> &'static str {
    match method {
        rtsp_ffi::GST_RTSP_OPTIONS => "OPTIONS",
        rtsp_ffi::GST_RTSP_DESCRIBE => "DESCRIBE",
        rtsp_ffi::GST_RTSP_SETUP => "SETUP",
        rtsp_ffi::GST_RTSP_PLAY => "PLAY",
        rtsp_ffi::GST_RTSP_PAUSE => "PAUSE",
        rtsp_ffi::GST_RTSP_TEARDOWN => "TEARDOWN",
        rtsp_ffi::GST_RTSP_GET_PARAMETER => "GET_PARAMETER",
        rtsp_ffi::GST_RTSP_SET_PARAMETER => "SET_PARAMETER",
        _ => "other",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Authorization::{Basic, None as Plain, Other as Digest};

    const OPTIONS: u32 = rtsp_ffi::GST_RTSP_OPTIONS;
    const DESCRIBE: u32 = rtsp_ffi::GST_RTSP_DESCRIBE;
    const SETUP: u32 = rtsp_ffi::GST_RTSP_SETUP;
    const PLAY: u32 = rtsp_ffi::GST_RTSP_PLAY;
    const TEARDOWN: u32 = rtsp_ffi::GST_RTSP_TEARDOWN;

    #[test]
    fn options_then_describe_are_allowed() {
        let mut g = GuardState::default();
        // OPTIONS, then DESCRIBE, then DESCRIBE again after its challenge: rtspsrc adds the
        // password while writing that one, so it still has no header here.
        assert!(g.allow(OPTIONS, Plain));
        assert!(g.allow(DESCRIBE, Plain));
        assert!(g.allow(DESCRIBE, Plain));
        assert_eq!(g.refusal(), None);
        // A device that challenges OPTIONS: OPTIONS carries the password once, then a fresh
        // DESCRIBE goes out with it on the same connection.
        let mut g = GuardState::default();
        assert!(g.allow(OPTIONS, Plain));
        assert!(g.allow(OPTIONS, Plain));
        assert!(g.allow(DESCRIBE, Plain));
        assert_eq!(g.refusal(), None);
    }

    #[test]
    fn a_repeated_credentialed_request_is_cancelled() {
        for method in [DESCRIBE, OPTIONS] {
            let mut g = GuardState::default();
            assert!(g.allow(OPTIONS, Plain));
            assert!(g.allow(method, Plain));
            // The device challenged the credentials: rtspsrc sends the request again with
            // the header it added last time.
            assert!(!g.allow(method, Digest), "{}", method_name(method));
            assert_eq!(g.refusal(), Some(AuthRefusal::Rejected));
            assert_eq!(g.refused, Some((AuthRefusal::Rejected, method)));
            // rtspsrc keeps looping: every further try is cancelled too, and so is anything
            // else, even a request without credentials.
            for _ in 0..8 {
                assert!(!g.allow(method, Digest));
            }
            assert!(!g.allow(TEARDOWN, Plain));
            assert_eq!(g.refusal(), Some(AuthRefusal::Rejected));
        }
    }

    /// The guard of a connect to a device that closes the connection after a challenge.
    fn closing() -> GuardState {
        GuardState {
            closes_after_challenge: true,
            ..GuardState::default()
        }
    }

    #[test]
    fn a_device_that_closes_after_a_challenge_reads_each_method_once() {
        let mut g = closing();
        // DESCRIBE, its challenge and the device closing the connection; rtspsrc's answer
        // goes into the closed connection, then out again on a new one.
        assert!(g.allow(OPTIONS, Plain));
        assert!(g.allow(DESCRIBE, Plain));
        assert!(g.allow(DESCRIBE, Plain));
        assert!(g.allow(DESCRIBE, Digest), "the device hasn't read it yet");
        assert_eq!(g.refusal(), None);
        // The device read that one and challenged it again: refused.
        assert!(!g.allow(DESCRIBE, Digest));
        assert_eq!(g.refused, Some((AuthRefusal::Rejected, DESCRIBE)));
        assert!(!g.allow(SETUP, Plain));

        // Each method once: OPTIONS, then DESCRIBE on the next connection.
        let mut g = closing();
        assert!(g.allow(OPTIONS, Plain));
        assert!(g.allow(OPTIONS, Plain));
        assert!(g.allow(OPTIONS, Digest));
        assert!(g.allow(DESCRIBE, Plain));
        assert!(g.allow(DESCRIBE, Plain));
        assert!(g.allow(DESCRIBE, Digest));
        g.describe();
        assert!(g.allow(SETUP, Digest));
        assert_eq!(g.refusal(), None);
        // Basic stays cancelled.
        let mut g = closing();
        assert!(!g.allow(DESCRIBE, Basic));
        assert_eq!(g.refusal(), Some(AuthRefusal::Basic));
    }

    #[test]
    fn basic_is_cancelled_before_and_after_the_description() {
        let mut g = GuardState::default();
        assert!(g.allow(OPTIONS, Plain));
        assert!(!g.allow(OPTIONS, Basic));
        assert_eq!(g.refusal(), Some(AuthRefusal::Basic));

        let mut g = GuardState::default();
        assert!(g.allow(DESCRIBE, Plain));
        g.describe();
        assert!(!g.allow(SETUP, Basic));
        assert_eq!(g.refusal(), Some(AuthRefusal::Basic));
        assert!(!g.allow(PLAY, Plain));
    }

    #[test]
    fn nothing_else_is_guarded_after_the_description() {
        let mut g = GuardState::default();
        assert!(g.allow(OPTIONS, Plain));
        assert!(g.allow(DESCRIBE, Plain));
        g.describe();
        assert!(g.described());
        // A stale nonce on SETUP: rtspsrc signs again with a fresh one.
        for method in [SETUP, SETUP, PLAY, PLAY, TEARDOWN] {
            assert!(g.allow(method, Digest), "{}", method_name(method));
            assert!(g.allow(method, Plain), "{}", method_name(method));
        }
        assert_eq!(g.refusal(), None);
    }

    #[test]
    fn refusals_read_as_device_problems() {
        assert_eq!(
            AuthRefusal::Rejected.problem(),
            DeviceProblem::CredentialsRejected { tries_left: None }
        );
        assert_eq!(AuthRefusal::Basic.problem(), DeviceProblem::UnsupportedAuth);
        assert_eq!(
            AuthRefusal::Basic.detail(),
            "the device asks for a sign-in method this app doesn't support"
        );
    }

    /// A request as rtspsrc builds it (the Rust binding has no request constructor).
    fn request(method: u32, authorization: Option<&str>) -> RTSPMessage {
        let uri = std::ffi::CString::new("rtsp://127.0.0.1/x").unwrap();
        let mut ptr = std::ptr::null_mut();
        // SAFETY: gst_rtsp_message_new_request allocates a request into `ptr` from a valid
        // NUL-terminated URI; the wrapper takes ownership and frees it.
        let msg: RTSPMessage = unsafe {
            let res = rtsp_ffi::gst_rtsp_message_new_request(&mut ptr, method, uri.as_ptr());
            assert_eq!(res, rtsp_ffi::GST_RTSP_OK);
            glib::translate::from_glib_full(ptr)
        };
        if let Some(value) = authorization {
            msg.add_header(gstreamer_rtsp::RTSPHeaderField::Authorization, value);
        }
        msg
    }

    #[test]
    fn the_glue_reads_method_and_scheme() {
        gst::init().unwrap();
        assert_eq!(inspect(&request(OPTIONS, None)), Some((OPTIONS, Plain)));
        let digest = r#"Digest username="u", realm="r", nonce="n", uri="/x", response="0""#;
        assert_eq!(
            inspect(&request(DESCRIBE, Some(digest))),
            Some((DESCRIBE, Digest))
        );
        assert_eq!(
            inspect(&request(SETUP, Some("Basic dTpw"))),
            Some((SETUP, Basic))
        );
        // A response isn't a request: nothing to guard.
        let response = request(OPTIONS, None);
        response.init_response(gstreamer_rtsp::RTSPStatusCode::Ok, None);
        assert_eq!(inspect(&response), None);
    }
}
