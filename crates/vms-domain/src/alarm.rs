//! Alarms a device reports while they happen, the same for every brand.

use serde::{Deserialize, Serialize};

use crate::{VmsError, VmsResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceHealthSettings {
    pub enabled: bool,
    pub offline_after_seconds: u32,
    pub check_interval_seconds: u32,
    pub cooldown_seconds: u32,
}

impl Default for DeviceHealthSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            offline_after_seconds: 300,
            check_interval_seconds: 30,
            cooldown_seconds: 300,
        }
    }
}

impl DeviceHealthSettings {
    pub fn validate(self) -> VmsResult<()> {
        if !(1..=86_400).contains(&self.offline_after_seconds) {
            return Err(VmsError::Validation(
                "Offline threshold must be 1–86400 seconds.".into(),
            ));
        }
        if !(1..=self.offline_after_seconds.min(3600)).contains(&self.check_interval_seconds) {
            return Err(VmsError::Validation(
                "Check interval must be 1–3600 seconds and not exceed the offline threshold."
                    .into(),
            ));
        }
        if self.cooldown_seconds > 86_400 {
            return Err(VmsError::Validation(
                "Cooldown must be 0–86400 seconds.".into(),
            ));
        }
        Ok(())
    }
}

/// What set an alarm off.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AlarmKind {
    Motion,
    LineCrossing,
    Intrusion,
    /// A sensor wired to the device's alarm input.
    AlarmInput,
    /// The lens is covered or the camera was moved.
    Tamper,
    VideoLoss,
}

impl AlarmKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Motion => "Motion",
            Self::LineCrossing => "Line crossing",
            Self::Intrusion => "Intrusion",
            Self::AlarmInput => "Alarm input",
            Self::Tamper => "Camera covered",
            Self::VideoLoss => "Video lost",
        }
    }
}

/// An alarm that just started on a device: the camera's channel number there (from 1)
/// and what set it off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AlarmEvent {
    pub channel: u32,
    pub kind: AlarmKind,
}
