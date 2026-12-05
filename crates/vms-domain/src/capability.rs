use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fmt;

/// Support status, derived per device / firmware / access method — never per brand (PRD §3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityStatus {
    Supported,
    Partial,
    Unsupported,
    Unknown,
    RequiresIntegration,
}

impl CapabilityStatus {
    pub fn is_usable(self) -> bool {
        matches!(self, Self::Supported | Self::Partial)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Supported => "Supported",
            Self::Partial => "Partial",
            Self::Unsupported => "Unsupported",
            Self::Unknown => "Unknown",
            Self::RequiresIntegration => "Requires integration",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Supported => "supported",
            Self::Partial => "partial",
            Self::Unsupported => "unsupported",
            Self::Unknown => "unknown",
            Self::RequiresIntegration => "requires_integration",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "supported" => Self::Supported,
            "partial" => Self::Partial,
            "unsupported" => Self::Unsupported,
            "unknown" => Self::Unknown,
            "requires_integration" => Self::RequiresIntegration,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityKind {
    LiveView,
    SubStream,
    RecordingSearch,
    Replay,
    Export,
    Ptz,
    Audio,
    Events,
}

impl CapabilityKind {
    pub const ALL: [CapabilityKind; 8] = [
        Self::LiveView,
        Self::SubStream,
        Self::RecordingSearch,
        Self::Replay,
        Self::Export,
        Self::Ptz,
        Self::Audio,
        Self::Events,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::LiveView => "live_view",
            Self::SubStream => "sub_stream",
            Self::RecordingSearch => "recording_search",
            Self::Replay => "replay",
            Self::Export => "export",
            Self::Ptz => "ptz",
            Self::Audio => "audio",
            Self::Events => "events",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::LiveView => "Live view",
            Self::SubStream => "Sub stream",
            Self::RecordingSearch => "Recording search",
            Self::Replay => "Replay",
            Self::Export => "Export",
            Self::Ptz => "PTZ",
            Self::Audio => "Audio",
            Self::Events => "Events",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == s)
    }
}

impl fmt::Display for CapabilityKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One probe result with the evidence that produced it (PRD §4.4 implementation contract).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CapabilityRecord {
    pub kind: CapabilityKind,
    pub status: CapabilityStatus,
    /// Channel index when the capability is channel-specific; `None` for the whole device.
    pub channel_index: Option<u32>,
    /// Human-readable evidence: endpoint type, response summary, error. Never secrets.
    pub evidence: String,
    pub firmware: Option<String>,
    pub probed_at: DateTime<Utc>,
}

impl CapabilityRecord {
    pub fn new(
        kind: CapabilityKind,
        status: CapabilityStatus,
        evidence: impl Into<String>,
        probed_at: DateTime<Utc>,
    ) -> Self {
        Self {
            kind,
            status,
            channel_index: None,
            evidence: evidence.into(),
            firmware: None,
            probed_at,
        }
    }

    pub fn for_channel(mut self, channel_index: u32) -> Self {
        self.channel_index = Some(channel_index);
        self
    }
}

/// Resolved capability set: channel-specific records override device-wide ones.
#[derive(Debug, Clone, Default)]
pub struct CapabilitySet {
    records: Vec<CapabilityRecord>,
}

impl CapabilitySet {
    pub fn new(records: Vec<CapabilityRecord>) -> Self {
        Self { records }
    }

    pub fn status(&self, kind: CapabilityKind, channel_index: Option<u32>) -> CapabilityStatus {
        self.record(kind, channel_index)
            .map(|r| r.status)
            .unwrap_or(CapabilityStatus::Unknown)
    }

    pub fn record(
        &self,
        kind: CapabilityKind,
        channel_index: Option<u32>,
    ) -> Option<&CapabilityRecord> {
        let channel_specific = channel_index.and_then(|idx| {
            self.records
                .iter()
                .filter(|r| r.kind == kind && r.channel_index == Some(idx))
                .max_by_key(|r| r.probed_at)
        });
        channel_specific.or_else(|| {
            self.records
                .iter()
                .filter(|r| r.kind == kind && r.channel_index.is_none())
                .max_by_key(|r| r.probed_at)
        })
    }

    pub fn records(&self) -> &[CapabilityRecord] {
        &self.records
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn channel_record_overrides_device_record() {
        let t = Utc.with_ymd_and_hms(2026, 12, 5, 0, 0, 0).unwrap();
        let set = CapabilitySet::new(vec![
            CapabilityRecord::new(
                CapabilityKind::Replay,
                CapabilityStatus::Supported,
                "ISAPI",
                t,
            ),
            CapabilityRecord::new(
                CapabilityKind::Replay,
                CapabilityStatus::Unsupported,
                "no HDD for channel",
                t,
            )
            .for_channel(3),
        ]);
        assert_eq!(
            set.status(CapabilityKind::Replay, Some(1)),
            CapabilityStatus::Supported
        );
        assert_eq!(
            set.status(CapabilityKind::Replay, Some(3)),
            CapabilityStatus::Unsupported
        );
        assert_eq!(
            set.status(CapabilityKind::Ptz, Some(1)),
            CapabilityStatus::Unknown
        );
    }

    #[test]
    fn status_and_kind_roundtrip() {
        for s in [
            CapabilityStatus::Supported,
            CapabilityStatus::Partial,
            CapabilityStatus::Unsupported,
            CapabilityStatus::Unknown,
            CapabilityStatus::RequiresIntegration,
        ] {
            assert_eq!(CapabilityStatus::parse(s.as_str()), Some(s));
        }
        for k in CapabilityKind::ALL {
            assert_eq!(CapabilityKind::parse(k.as_str()), Some(k));
        }
    }
}
