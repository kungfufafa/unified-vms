//! Probe steps shared by the brands: optional HTTP calls that stop at the first sign of a
//! limited or rejected account, the live video (RTSP) check, and cleaning of what the
//! device reports about itself.

use crate::rtsp::RtspCheck;
use crate::{DeviceContext, RtspStatus};
use chrono::{DateTime, TimeDelta, Utc};
use vms_domain::{CapabilityStatus, DeviceProblem, VmsError, VmsResult, validate_name};

/// Warning when a secondary endpoint refused the account.
pub(crate) const LIMITED_ACCOUNT: &str =
    "This account can't see everything on the device. Use an admin account for full access";
/// Warning when the device stopped answering between the first call and the rest.
pub(crate) const STOPPED_ANSWERING: &str =
    "The device stopped answering during the check. Some details may be missing";
pub(crate) const LIVE_PERMISSION: &str = "This account can't watch live video. Give it live view permission on the device, or use an admin account";
pub(crate) const DIGEST_ONLY: &str = "Set RTSP authentication to digest on the device";
pub(crate) const BUSY: &str =
    "The device is busy. It may have reached its limit of video connections";
/// Longest device-reported text kept, the same limit `validate_name` applies.
const MAX_REPORTED_CHARS: usize = 120;
/// Characters of device-reported text looked at; the rest is ignored.
const MAX_SCANNED_CHARS: usize = 4096;
/// A device clock further than this from the computer's is treated as unset.
const MAX_CLOCK_OFFSET: TimeDelta = TimeDelta::days(36_525);

/// Optional HTTP calls of a probe, made after the device accepted the credentials.
///
/// The first call refused for the account (401 or 403) adds a warning and stops every
/// later optional call; after a 401 the credentials must not go anywhere else either,
/// live video included. A lockout ends the probe ([`OptionalCalls::finish`] returns it).
/// A device that stops answering stops the calls too.
pub(crate) struct OptionalCalls<'c, 'a> {
    ctx: &'c DeviceContext<'a>,
    state: CallState,
    warnings: Vec<String>,
    locked: Option<VmsError>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CallState {
    Open,
    Stopped,
    CredentialsRejected,
}

/// Why an optional call brought no answer, as capability evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NoAnswer {
    /// `Unsupported` when the device said it lacks the endpoint, else `Unknown`.
    pub status: CapabilityStatus,
    pub evidence: String,
}

impl<'c, 'a> OptionalCalls<'c, 'a> {
    pub(crate) fn new(ctx: &'c DeviceContext<'a>) -> Self {
        Self {
            ctx,
            state: CallState::Open,
            warnings: Vec::new(),
            locked: None,
        }
    }

    /// GET an optional endpoint: the body, or why there is none.
    pub(crate) fn get(&mut self, path: &str) -> Result<String, NoAnswer> {
        if self.state != CallState::Open {
            return Err(NoAnswer {
                status: CapabilityStatus::Unknown,
                evidence: "not checked".into(),
            });
        }
        self.ctx.get(path).map(|r| r.body).map_err(|e| {
            let problem = e.device_problem();
            match problem {
                DeviceProblem::Locked { .. } => {
                    self.state = CallState::CredentialsRejected;
                    self.locked = Some(e.clone());
                }
                DeviceProblem::CredentialsRejected { .. } => {
                    self.stop(CallState::CredentialsRejected, LIMITED_ACCOUNT);
                }
                DeviceProblem::AccessDenied => self.stop(CallState::Stopped, LIMITED_ACCOUNT),
                DeviceProblem::Unreachable
                | DeviceProblem::NameNotFound
                | DeviceProblem::Refused
                | DeviceProblem::Tls => self.stop(CallState::Stopped, STOPPED_ANSWERING),
                _ => {}
            }
            let status = if problem == DeviceProblem::ApiUnavailable {
                CapabilityStatus::Unsupported
            } else {
                CapabilityStatus::Unknown
            };
            NoAnswer {
                status,
                evidence: e.to_string(),
            }
        })
    }

    /// Whether the device rejected the credentials on an optional call, so nothing else
    /// may be sent with them.
    pub(crate) fn credentials_rejected(&self) -> bool {
        self.state == CallState::CredentialsRejected
    }

    /// The warnings to show, or the lockout an optional call ran into.
    pub(crate) fn finish(self) -> VmsResult<Vec<String>> {
        match self.locked {
            Some(locked) => Err(locked),
            None => Ok(self.warnings),
        }
    }

    fn stop(&mut self, state: CallState, warning: &str) {
        self.state = state;
        self.warnings.push(warning.to_string());
    }
}

/// Outcome of the live video check of one channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LiveCheck {
    pub status: RtspStatus,
    pub warnings: Vec<String>,
    /// The main stream answered and the sub stream doesn't exist (or may not be watched):
    /// use the main stream for both.
    pub sub_off: bool,
    /// The sub stream answered too.
    pub sub_verified: bool,
    /// Codecs of the main stream, when it answered.
    pub codecs: Vec<String>,
    /// The URI (no credentials) of the main stream, when the device asked for the credentials
    /// and described it to them.
    pub proven: Option<String>,
}

impl LiveCheck {
    /// Nothing checked: the credentials were rejected elsewhere, or a recorder has no
    /// cameras to check.
    pub(crate) fn skipped() -> Self {
        Self {
            status: RtspStatus::NotChecked,
            warnings: Vec::new(),
            sub_off: false,
            sub_verified: false,
            codecs: Vec::new(),
            proven: None,
        }
    }

    /// The main stream at `path` answered `check`: live video works with these credentials.
    pub(crate) fn main_answered(&mut self, ctx: &DeviceContext, path: &str, check: RtspCheck) {
        self.status = RtspStatus::Verified;
        self.codecs = check.codecs;
        if check.credentials_accepted {
            self.proven = Some(format!("{}{path}", ctx.rtsp_base()));
        }
    }

    /// Capability status and evidence for live view and the sub stream.
    pub(crate) fn capabilities(
        &self,
        main_path: &str,
        sub_path: &str,
    ) -> [(CapabilityStatus, String); 2] {
        let live = match self.status {
            RtspStatus::Verified if self.codecs.is_empty() => format!("RTSP {main_path} answered"),
            RtspStatus::Verified => {
                format!("RTSP {main_path} answered ({})", self.codecs.join(", "))
            }
            RtspStatus::NotChecked => format!("RTSP {main_path} by convention; not checked"),
            RtspStatus::CredentialsRejected => format!("RTSP {main_path}: account rejected"),
            RtspStatus::UnsupportedAuth => format!("RTSP {main_path}: sign-in method unsupported"),
            RtspStatus::Unreachable => format!("RTSP {main_path}: video port unreachable"),
        };
        let sub = if self.sub_off {
            (
                CapabilityStatus::Unsupported,
                format!("RTSP {sub_path} not available; main stream used"),
            )
        } else if self.sub_verified {
            (
                CapabilityStatus::Supported,
                format!("RTSP {sub_path} answered"),
            )
        } else {
            (
                CapabilityStatus::Partial,
                format!("RTSP {sub_path} by convention"),
            )
        };
        [(CapabilityStatus::Supported, live), sub]
    }

    /// What the sub stream's answer means once the main stream answered.
    pub(crate) fn sub_answered(&mut self, result: VmsResult<()>, warning: &str) {
        let Err(e) = result else {
            self.sub_verified = true;
            return;
        };
        if stream_missing(&e) || e.device_problem() == DeviceProblem::AccessDenied {
            self.sub_off = true;
            self.warnings.push(warning.to_string());
            return;
        }
        match e.device_problem() {
            DeviceProblem::CredentialsRejected { .. } | DeviceProblem::Locked { .. } => {
                self.status = RtspStatus::CredentialsRejected;
                self.warnings.push(LIVE_PERMISSION.to_string());
            }
            DeviceProblem::UnsupportedAuth => {
                self.status = RtspStatus::UnsupportedAuth;
                self.warnings.push(DIGEST_ONLY.to_string());
            }
            // Busy, slow or odd answers for the sub stream don't change what works.
            _ => {}
        }
    }
}

/// DESCRIBE the sub stream once the main stream answered, on a connection of its own: some
/// recorders describe one stream per connection and answer 400 for a second one (seen on a
/// Dahua XVR), which would look like a sub stream that is off.
pub(crate) fn describe_sub(ctx: &DeviceContext, sub: &str) -> VmsResult<()> {
    match ctx.rtsp_session().describe(sub) {
        Ok(_) => Ok(()),
        // The main stream just took these credentials: a refusal here is about the path.
        Err(VmsError::AuthenticationFailed) => Err(VmsError::device(
            DeviceProblem::StreamNotFound,
            "the device refused the sub stream to the account its main stream accepted",
        )),
        Err(e) => Err(e),
    }
}

/// DESCRIBE the main and the sub stream of one channel, each on its own RTSP connection.
/// `sub_off_warning` explains a missing sub stream in the brand's terms.
pub(crate) fn check_live(
    ctx: &DeviceContext,
    main: &str,
    sub: &str,
    sub_off_warning: &str,
) -> LiveCheck {
    let port = ctx.device.rtsp_port;
    let mut session = ctx.rtsp_session();
    let mut live = LiveCheck::skipped();
    match session.describe(main) {
        Ok(check) => {
            live.main_answered(ctx, main, check);
            if sub == main {
                live.sub_verified = true;
            } else {
                let result = describe_sub(ctx, sub);
                live.sub_answered(result, sub_off_warning);
            }
        }
        Err(e) => {
            let accepted = if session.credentials_accepted() {
                RtspStatus::Verified
            } else {
                RtspStatus::NotChecked
            };
            let (status, warning) = match e.device_problem() {
                DeviceProblem::RtspUnavailable => (
                    RtspStatus::Unreachable,
                    Some(format!(
                        "Video port {port} refused the connection. Live video won't work until the RTSP port is right"
                    )),
                ),
                DeviceProblem::RtspTimeout
                | DeviceProblem::Unreachable
                | DeviceProblem::NameNotFound => (
                    RtspStatus::Unreachable,
                    Some(format!(
                        "Video port {port} didn't answer. If the device is reached through a router, forward that port too"
                    )),
                ),
                DeviceProblem::CredentialsRejected { .. }
                | DeviceProblem::Locked { .. }
                | DeviceProblem::AccessDenied => (
                    RtspStatus::CredentialsRejected,
                    Some(LIVE_PERMISSION.to_string()),
                ),
                DeviceProblem::UnsupportedAuth => {
                    (RtspStatus::UnsupportedAuth, Some(DIGEST_ONLY.to_string()))
                }
                // An empty recorder channel: nothing to watch there, nothing to warn about.
                DeviceProblem::StreamNotFound => (accepted, None),
                DeviceProblem::DeviceBusy => (accepted, Some(BUSY.to_string())),
                _ => (
                    RtspStatus::NotChecked,
                    Some(format!("Live video couldn't be checked: {e}")),
                ),
            };
            live.status = status;
            live.warnings.extend(warning);
        }
    }
    live
}

/// A stream path the device doesn't have. A path refused although the device accepted the
/// same credentials for another one counts, since [`crate::rtsp::RtspSession::describe`]
/// reports that as not found.
pub(crate) fn stream_missing(e: &VmsError) -> bool {
    e.device_problem() == DeviceProblem::StreamNotFound
}

/// Device-reported text (names, model, firmware, serial) made safe to show and store:
/// line breaks and tabs become spaces, other invisible or control characters are dropped,
/// surrounding space is trimmed and at most 120 characters are kept. `None` when nothing
/// is left.
pub(crate) fn clean_reported(text: &str) -> Option<String> {
    let mut kept = String::new();
    let mut count = 0;
    for c in text.chars().take(MAX_SCANNED_CHARS) {
        let c = if c.is_whitespace() { ' ' } else { c };
        if (count == 0 && c == ' ') || !visible(c) {
            continue;
        }
        kept.push(c);
        count += 1;
        if count == MAX_REPORTED_CHARS {
            break;
        }
    }
    let kept = kept.trim_end();
    (!kept.is_empty()).then(|| kept.to_string())
}

/// Whether `validate_name` accepts the character (it refuses control, bidi and zero-width
/// characters).
fn visible(c: char) -> bool {
    // Prefixed so a lone space doesn't read as a blank name.
    let mut probe = String::from("x");
    probe.push(c);
    validate_name(&probe).is_ok()
}

/// The device's clock reading, unless it is more than about a century away from the
/// computer's (an unset or broken clock, which would make recording times meaningless).
pub(crate) fn plausible_device_time(
    device_time: DateTime<Utc>,
    probed_at: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    ((device_time - probed_at).abs() <= MAX_CLOCK_OFFSET).then_some(device_time)
}

/// The middle of a request that started at `before` and ended now: the best estimate of
/// when the device read its clock.
pub(crate) fn midpoint_since(before: DateTime<Utc>) -> DateTime<Utc> {
    before + (Utc::now() - before) / 2
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn cleans_reported_text() {
        assert_eq!(
            clean_reported("  Lobby\u{202E}cam \u{200B}"),
            Some("Lobbycam".into())
        );
        assert_eq!(
            clean_reported("Front\r\nDoor\t1"),
            Some("Front  Door 1".into())
        );
        assert_eq!(
            clean_reported("Gerbang Utara"),
            Some("Gerbang Utara".into())
        );
        assert_eq!(clean_reported("\u{3164}\u{FEFF} Lobi"), Some("Lobi".into()));
        assert_eq!(clean_reported(" \u{0}\u{7} "), None);
        assert_eq!(clean_reported(""), None);
        let long = clean_reported(&"Kamera ".repeat(40)).unwrap();
        assert!(long.chars().count() <= MAX_REPORTED_CHARS);
        assert!(!long.ends_with(' '));
        // Huge answers are only looked at up to a bound.
        let huge = format!("{}tail", "\u{200B}".repeat(MAX_SCANNED_CHARS));
        assert_eq!(clean_reported(&huge), None);
        let mixed = "ab\u{2066}c".repeat(60);
        for text in ["Lobby", "  x  ", mixed.as_str(), "\u{2028}x\u{2029}"] {
            if let Some(clean) = clean_reported(text) {
                validate_name(&clean).unwrap();
            }
        }
    }

    #[test]
    fn implausible_device_clocks_are_dropped() {
        let now = Utc.with_ymd_and_hms(2026, 12, 6, 8, 0, 0).unwrap();
        let reset = Utc.with_ymd_and_hms(2000, 1, 1, 0, 0, 0).unwrap();
        assert_eq!(plausible_device_time(reset, now), Some(reset));
        let far = Utc.with_ymd_and_hms(9999, 1, 1, 0, 0, 0).unwrap();
        assert_eq!(plausible_device_time(far, now), None);
        let early = Utc.with_ymd_and_hms(1800, 1, 1, 0, 0, 0).unwrap();
        assert_eq!(plausible_device_time(early, now), None);
        let before = Utc::now();
        let mid = midpoint_since(before);
        assert!(mid >= before && mid <= Utc::now());
    }
}
