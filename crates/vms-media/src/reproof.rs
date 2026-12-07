//! A re-proof of a saved password: one guarded sign-in to a stream that worked with it, to
//! tell a password the device no longer takes from a stream this account may not open (see
//! the breaker module). It signs in like a video session, through the Basic pre-check and the
//! per-connection guard, so the password goes out at most once and never in clear text, and
//! it stops as soon as the stream description arrives: nothing is played.

use std::time::{Duration, Instant};

use gstreamer as gst;
use gstreamer::prelude::*;
use vms_domain::FailureKind;

use crate::breaker::Proof;
use crate::preflight::{Preflight, preflight};
use crate::{AuthRefusal, RtspGuard, classify_error, configure_rtspsrc};

/// How often the re-proof looks at the guard and the bus.
const POLL: Duration = Duration::from_millis(20);

/// Sets the pipeline to NULL however the re-proof ends.
struct Teardown(gst::Pipeline);

impl Drop for Teardown {
    fn drop(&mut self) {
        let _ = self.0.set_state(gst::State::Null);
    }
}

/// Signs in to the stream at `uri` as `user` with `password` (over TCP when `tcp`), within
/// `timeout` and while `stop` is false, and says whether the device described the stream.
/// Blocks: call it on a worker thread.
pub(crate) fn reprove(
    uri: &str,
    user: &str,
    password: &str,
    tcp: bool,
    timeout: Duration,
    stop: &dyn Fn() -> bool,
) -> Proof {
    if stop() {
        return Proof::Unknown;
    }
    let deadline = Instant::now() + timeout;
    let guard = RtspGuard::new();
    match preflight(uri, timeout, stop) {
        Preflight::Proceed {
            closes_after_challenge,
        } => {
            if closes_after_challenge {
                guard.expect_reconnects();
            }
        }
        Preflight::Basic => return Proof::Refused(AuthRefusal::Basic),
        Preflight::Unreachable { .. } | Preflight::Stopped => return Proof::Unknown,
    }
    let Ok(src) = gst::ElementFactory::make("rtspsrc")
        .property("location", uri)
        .build()
    else {
        return Proof::Unknown;
    };
    configure_rtspsrc(&src, Some(user), Some(password), tcp, 0, &guard);
    let pipeline = gst::Pipeline::new();
    if pipeline.add(&src).is_err() {
        return Proof::Unknown;
    }
    let pipeline = Teardown(pipeline);
    // Paused, rtspsrc signs in and describes the stream, but nothing plays.
    if pipeline.0.set_state(gst::State::Paused).is_err() {
        return Proof::Unknown;
    }
    let Some(bus) = pipeline.0.bus() else {
        return Proof::Unknown;
    };
    loop {
        // The guard decides first: what it saw happened before any error rtspsrc reports.
        if guard.described() {
            return Proof::Works;
        }
        if let Some(refusal) = guard.refusal() {
            return Proof::Refused(refusal);
        }
        if stop() || Instant::now() >= deadline {
            return Proof::Unknown;
        }
        let Some(msg) = bus.timed_pop_filtered(
            gst::ClockTime::from_mseconds(POLL.as_millis() as u64),
            &[gst::MessageType::Error],
        ) else {
            continue;
        };
        if let gst::MessageView::Error(err) = msg.view() {
            if guard.described() {
                return Proof::Works;
            }
            if let Some(refusal) = guard.refusal() {
                return Proof::Refused(refusal);
            }
            let text = format!(
                "{} ({})",
                err.error(),
                err.debug().map(|d| d.to_string()).unwrap_or_default()
            );
            return match classify_error(&text) {
                FailureKind::Authentication => Proof::Refused(AuthRefusal::Rejected),
                _ => Proof::Unknown,
            };
        }
    }
}
