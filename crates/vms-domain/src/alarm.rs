//! Alarms a device reports while they happen, the same for every brand.

use chrono::{DateTime, Datelike, Timelike, Utc};
use serde::{Deserialize, Serialize};

use crate::{AlarmId, ChannelId, DeviceId, SiteId, UserId, VmsError, VmsResult};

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
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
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
    pub const ALL: [Self; 6] = [
        Self::Motion,
        Self::LineCrossing,
        Self::Intrusion,
        Self::AlarmInput,
        Self::Tamper,
        Self::VideoLoss,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Motion => "motion",
            Self::LineCrossing => "line_crossing",
            Self::Intrusion => "intrusion",
            Self::AlarmInput => "alarm_input",
            Self::Tamper => "tamper",
            Self::VideoLoss => "video_loss",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }

    pub fn severity(self) -> AlarmSeverity {
        match self {
            Self::Intrusion | Self::AlarmInput | Self::Tamper | Self::VideoLoss => {
                AlarmSeverity::High
            }
            Self::Motion | Self::LineCrossing => AlarmSeverity::Info,
        }
    }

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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlarmSeverity {
    Info,
    High,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlarmAcknowledgment {
    pub user_id: UserId,
    pub username: String,
    pub at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredAlarm {
    pub id: AlarmId,
    pub site_id: SiteId,
    pub device_id: DeviceId,
    pub channel_id: ChannelId,
    pub channel_number: u32,
    pub camera: String,
    pub device: String,
    pub kind: AlarmKind,
    pub severity: AlarmSeverity,
    pub first_at: DateTime<Utc>,
    pub last_at: DateTime<Utc>,
    pub payload: String,
    pub acknowledgment: Option<AlarmAcknowledgment>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AlarmFilter {
    /// Inclusive start and exclusive end, in UTC.
    pub from: Option<DateTime<Utc>>,
    pub to: Option<DateTime<Utc>>,
    pub site_id: Option<SiteId>,
    pub channel_id: Option<ChannelId>,
    pub kind: Option<AlarmKind>,
    pub acknowledged: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlarmCursor {
    pub first_at: DateTime<Utc>,
    pub id: AlarmId,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AlarmPage {
    pub events: Vec<StoredAlarm>,
    pub next: Option<AlarmCursor>,
    pub unacknowledged: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum NotificationTarget {
    Site(SiteId),
    Channel(ChannelId),
}

/// A weekly allow window in the site's local time, with Monday = 0.
/// An end before the start wraps into the following day; 1440 denotes midnight.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationWindow {
    pub weekday: u8,
    pub start_minute: u16,
    pub end_minute: u16,
}

impl NotificationWindow {
    pub fn contains(&self, local: DateTime<chrono_tz::Tz>) -> bool {
        let day = local.weekday().num_days_from_monday() as u8;
        let minute = (local.hour() * 60 + local.minute()) as u16;
        if self.start_minute < self.end_minute {
            day == self.weekday && (self.start_minute..self.end_minute).contains(&minute)
        } else {
            (day == self.weekday && minute >= self.start_minute)
                || (day == (self.weekday + 1) % 7 && minute < self.end_minute)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationMute {
    pub from: DateTime<Utc>,
    /// None means muted indefinitely from `from`.
    pub until: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotificationRules {
    pub schedule: Vec<NotificationWindow>,
    pub mutes: Vec<NotificationMute>,
}

impl NotificationRules {
    pub fn validate(&self) -> VmsResult<()> {
        if self.schedule.len() > 100 || self.mutes.len() > 100 {
            return Err(VmsError::Validation(
                "At most 100 windows and 100 mutes per target.".into(),
            ));
        }
        if self.schedule.iter().any(|w| {
            w.weekday >= 7
                || w.start_minute >= 1440
                || w.end_minute > 1440
                || w.start_minute == w.end_minute
        }) {
            return Err(VmsError::Validation(
                "Invalid weekly notification window.".into(),
            ));
        }
        if self
            .mutes
            .iter()
            .any(|m| m.until.is_some_and(|until| until <= m.from))
        {
            return Err(VmsError::Validation(
                "A mute must end after it starts.".into(),
            ));
        }
        Ok(())
    }

    pub fn permits(&self, at: DateTime<Utc>, timezone: chrono_tz::Tz) -> bool {
        !self
            .mutes
            .iter()
            .any(|m| at >= m.from && m.until.is_none_or(|until| at < until))
            && (self.schedule.is_empty()
                || self
                    .schedule
                    .iter()
                    .any(|w| w.contains(at.with_timezone(&timezone))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scheduled_overnight_in_site_time_with_a_half_open_mute() {
        let parse = |at: &str| at.parse::<DateTime<Utc>>().unwrap();
        let rules = NotificationRules {
            schedule: vec![NotificationWindow {
                weekday: 0,
                start_minute: 22 * 60,
                end_minute: 2 * 60,
            }],
            mutes: vec![NotificationMute {
                from: parse("2026-05-04T16:00:00Z"),
                until: Some(parse("2026-05-04T17:00:00Z")),
            }],
        };
        let timezone = chrono_tz::Asia::Jakarta;
        rules.validate().unwrap();
        assert!(!rules.permits(parse("2026-05-04T14:59:00Z"), timezone));
        assert!(rules.permits(parse("2026-05-04T15:00:00Z"), timezone));
        assert!(!rules.permits(parse("2026-05-04T16:00:00Z"), timezone));
        assert!(rules.permits(parse("2026-05-04T17:00:00Z"), timezone));
        assert!(!rules.permits(parse("2026-05-04T19:00:00Z"), timezone));
    }
}
