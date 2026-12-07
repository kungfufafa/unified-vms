use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Why a stream is not playing. Distinguishes transport, auth, codec and device limits
/// so diagnostics can point at the right layer (PRD §4.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    Transport,
    Authentication,
    /// The device knows the account but won't let it open this stream (RTSP 403).
    AccessDenied,
    NotFound,
    Codec,
    DeviceLimit,
    ResourceLimit,
    Stalled,
    EndOfStream,
    Unknown,
}

impl FailureKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Transport => "Network / transport",
            Self::Authentication => "Authentication failed",
            Self::AccessDenied => "Access denied",
            Self::NotFound => "Stream not found",
            Self::Codec => "Unsupported codec",
            Self::DeviceLimit => "Device session limit",
            Self::ResourceLimit => "Local decoder limit",
            Self::Stalled => "No frames",
            Self::EndOfStream => "End of stream",
            Self::Unknown => "Error",
        }
    }

    /// Retrying does not help without user action.
    pub fn is_permanent(self) -> bool {
        matches!(
            self,
            Self::Authentication
                | Self::AccessDenied
                | Self::NotFound
                | Self::Codec
                | Self::ResourceLimit
        )
    }
}

/// `Connecting -> Playing -> Stalled -> Reconnecting -> Offline` (PRD §4.5).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SessionState {
    Idle,
    Connecting,
    Playing,
    Paused,
    Stalled,
    Reconnecting {
        attempt: u32,
        retry_in_ms: u64,
        last_failure: FailureKind,
    },
    Offline {
        failure: FailureKind,
        detail: String,
    },
    Ended,
}

impl SessionState {
    pub fn label(&self) -> String {
        match self {
            Self::Idle => "Idle".into(),
            Self::Connecting => "Connecting".into(),
            Self::Playing => "Playing".into(),
            Self::Paused => "Paused".into(),
            Self::Stalled => "Stalled".into(),
            Self::Reconnecting {
                attempt,
                retry_in_ms,
                last_failure,
            } => format!(
                "Reconnecting #{attempt} in {:.0}s ({})",
                *retry_in_ms as f64 / 1000.0,
                last_failure.label()
            ),
            Self::Offline { failure, .. } => format!("Offline: {}", failure.label()),
            Self::Ended => "Ended".into(),
        }
    }

    pub fn is_healthy(&self) -> bool {
        matches!(self, Self::Playing | Self::Paused)
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Offline { .. } | Self::Ended)
    }
}

/// Bounded exponential backoff with jitter.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ReconnectPolicy {
    pub initial_ms: u64,
    pub max_ms: u64,
    pub multiplier: f64,
    /// Fraction of the delay randomized in both directions, 0.0..=1.0.
    pub jitter: f64,
    /// Attempts before giving up and going `Offline`; manual reconnect resets.
    pub max_attempts: u32,
}

impl Default for ReconnectPolicy {
    fn default() -> Self {
        Self {
            initial_ms: 1_000,
            max_ms: 15_000,
            multiplier: 2.0,
            jitter: 0.2,
            max_attempts: 12,
        }
    }
}

impl ReconnectPolicy {
    /// Delay before attempt `attempt` (1-based). `unit` is a uniform sample in `[0, 1)`.
    pub fn delay(&self, attempt: u32, unit: f64) -> Duration {
        let exp = self
            .multiplier
            .powi(attempt.saturating_sub(1).min(30) as i32);
        let base = (self.initial_ms as f64 * exp).min(self.max_ms as f64);
        let jitter = self.jitter.clamp(0.0, 1.0);
        let factor = 1.0 + jitter * (unit.clamp(0.0, 1.0) * 2.0 - 1.0);
        Duration::from_millis((base * factor).max(0.0) as u64)
    }

    pub fn exhausted(&self, attempt: u32) -> bool {
        attempt > self.max_attempts
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_grows_and_is_capped() {
        let p = ReconnectPolicy {
            jitter: 0.0,
            ..Default::default()
        };
        assert_eq!(p.delay(1, 0.5), Duration::from_millis(1_000));
        assert_eq!(p.delay(2, 0.5), Duration::from_millis(2_000));
        assert_eq!(p.delay(3, 0.5), Duration::from_millis(4_000));
        assert_eq!(p.delay(10, 0.5), Duration::from_millis(15_000));
        assert_eq!(p.delay(u32::MAX, 0.5), Duration::from_millis(15_000));
    }

    #[test]
    fn jitter_stays_in_bounds() {
        let p = ReconnectPolicy::default();
        assert_eq!(p.delay(2, 0.0).as_millis(), 1_600);
        assert!((2_399..=2_400).contains(&p.delay(2, 0.999_999).as_millis()));
    }

    #[test]
    fn attempts_are_bounded() {
        let p = ReconnectPolicy {
            max_attempts: 3,
            ..Default::default()
        };
        assert!(!p.exhausted(3));
        assert!(p.exhausted(4));
    }
}
