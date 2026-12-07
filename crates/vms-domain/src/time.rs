use crate::{VmsError, VmsResult};
use chrono::{DateTime, Duration, LocalResult, NaiveDateTime, TimeZone, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};

pub fn parse_timezone(name: &str) -> VmsResult<Tz> {
    name.parse::<Tz>()
        .map_err(|_| VmsError::Validation(format!("unknown timezone '{name}'")))
}

/// Indonesian time zone abbreviations people type instead of IANA names.
const TIMEZONE_ALIASES: [(&str, &str); 3] = [
    ("WIB", "Asia/Jakarta"),
    ("WITA", "Asia/Makassar"),
    ("WIT", "Asia/Jayapura"),
];

/// The canonical IANA name for a time zone a person typed, or `None` when it isn't one.
///
/// Trims the input, matches IANA names in any letter case (`asia/jakarta` gives
/// `Asia/Jakarta`) and accepts WIB, WITA and WIT for Asia/Jakarta, Asia/Makassar and
/// Asia/Jayapura.
pub fn normalize_timezone(input: &str) -> Option<String> {
    let input = input.trim();
    TIMEZONE_ALIASES
        .iter()
        .find(|(alias, _)| alias.eq_ignore_ascii_case(input))
        .map(|(_, name)| *name)
        .or_else(|| {
            chrono_tz::TZ_VARIANTS
                .iter()
                .map(|tz| tz.name())
                .find(|name| name.eq_ignore_ascii_case(input))
        })
        .map(str::to_string)
}

/// Half-open UTC interval `[start, end)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TimeRange {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
}

impl TimeRange {
    pub fn new(start: DateTime<Utc>, end: DateTime<Utc>) -> VmsResult<Self> {
        if end <= start {
            return Err(VmsError::Validation(
                "time range end must be after start".into(),
            ));
        }
        Ok(Self { start, end })
    }

    pub fn duration(&self) -> Duration {
        self.end - self.start
    }

    pub fn contains(&self, t: DateTime<Utc>) -> bool {
        self.start <= t && t < self.end
    }

    pub fn overlaps(&self, other: &TimeRange) -> bool {
        self.start < other.end && other.start < self.end
    }

    pub fn intersect(&self, other: &TimeRange) -> Option<TimeRange> {
        let start = self.start.max(other.start);
        let end = self.end.min(other.end);
        (start < end).then_some(TimeRange { start, end })
    }

    /// Whole local calendar day in `tz` containing `t`, as UTC.
    pub fn local_day(t: DateTime<Utc>, tz: Tz) -> TimeRange {
        let local_date = t.with_timezone(&tz).date_naive();
        let start = local_to_utc(tz, local_date.and_hms_opt(0, 0, 0).unwrap_or_default());
        let next = local_date.succ_opt().unwrap_or(local_date);
        let end = local_to_utc(tz, next.and_hms_opt(0, 0, 0).unwrap_or_default());
        TimeRange {
            start,
            end: end.max(start + Duration::hours(1)),
        }
    }
}

/// Resolve a wall-clock time in `tz` to UTC, picking the earlier instant on DST overlaps
/// and skipping forward over DST gaps.
pub fn local_to_utc(tz: Tz, local: NaiveDateTime) -> DateTime<Utc> {
    match tz.from_local_datetime(&local) {
        LocalResult::Single(t) => t.with_timezone(&Utc),
        LocalResult::Ambiguous(a, _) => a.with_timezone(&Utc),
        LocalResult::None => local_to_utc(tz, local + Duration::hours(1)),
    }
}

/// Device clock model: devices speak local wall time in their own timezone and their clock
/// may drift from the workstation's. All conversions go through here (PRD §3.2.7).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DeviceClock {
    pub tz: Tz,
    /// Device clock minus workstation clock.
    pub offset_ms: i64,
}

impl DeviceClock {
    pub fn new(tz: Tz, offset_ms: i64) -> Self {
        Self { tz, offset_ms }
    }

    /// Workstation UTC instant -> device-local wall time the device uses for the same moment.
    pub fn to_device_local(&self, t: DateTime<Utc>) -> NaiveDateTime {
        (t + Duration::milliseconds(self.offset_ms))
            .with_timezone(&self.tz)
            .naive_local()
    }

    /// Device-local wall time -> workstation UTC instant.
    pub fn from_device_local(&self, local: NaiveDateTime) -> DateTime<Utc> {
        local_to_utc(self.tz, local) - Duration::milliseconds(self.offset_ms)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordingKind {
    Continuous,
    Event,
    Motion,
    Alarm,
    Manual,
    Other,
}

impl RecordingKind {
    pub fn is_event(self) -> bool {
        matches!(self, Self::Event | Self::Motion | Self::Alarm)
    }
}

/// A recorded interval reported by the recording source (never inferred).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordingSpan {
    pub range: TimeRange,
    pub kind: RecordingKind,
}

/// Clickable timeline segments: `slices` equal steps across `range`, additionally split at
/// every recording boundary so no segment straddles a recording edge or a gap.
pub fn timeline_segments(range: TimeRange, spans: &[RecordingSpan], slices: u32) -> Vec<TimeRange> {
    let total = range.duration().num_milliseconds();
    let slices = i64::from(slices.max(1));
    let mut points: Vec<DateTime<Utc>> = (0..=slices)
        .map(|i| range.start + Duration::milliseconds(total * i / slices))
        .chain(spans.iter().flat_map(|s| [s.range.start, s.range.end]))
        .filter(|t| *t >= range.start && *t <= range.end)
        .collect();
    points.sort();
    points.dedup();
    points
        .windows(2)
        .filter_map(|w| TimeRange::new(w[0], w[1]).ok())
        .collect()
}

/// Playback range for a timeline position: from `at` to the end of the recording that
/// contains it, or the whole next recording when `at` falls in a gap. `spans` must be
/// sorted by start, as returned by recording search.
pub fn seek_range(spans: &[RecordingSpan], at: DateTime<Utc>) -> Option<TimeRange> {
    spans
        .iter()
        .find(|s| s.range.end > at)
        .and_then(|s| TimeRange::new(at.max(s.range.start), s.range.end).ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn utc(h: u32, m: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 5, h, m, 0).unwrap()
    }

    #[test]
    fn normalize_timezone_accepts_iana_names_and_indonesian_abbreviations() {
        for (input, expected) in [
            ("WIB", "Asia/Jakarta"),
            ("wita", "Asia/Makassar"),
            (" Wit ", "Asia/Jayapura"),
            ("Asia/Jakarta", "Asia/Jakarta"),
            ("asia/jakarta", "Asia/Jakarta"),
            ("  ASIA/MAKASSAR\t", "Asia/Makassar"),
            (
                "america/argentina/buenos_aires",
                "America/Argentina/Buenos_Aires",
            ),
            ("utc", "UTC"),
            ("etc/gmt-7", "Etc/GMT-7"),
        ] {
            let name = normalize_timezone(input);
            assert_eq!(name.as_deref(), Some(expected), "{input:?}");
            parse_timezone(expected).unwrap();
        }
    }

    #[test]
    fn normalize_timezone_rejects_garbage() {
        for input in [
            "",
            "   ",
            "Mars/Olympus",
            "Asia/Jakarta/Selatan",
            "Asia / Jakarta",
            "Jakarta",
            "WIBB",
            "GMT+7",
            "Asia/Jakarta\u{0}",
        ] {
            assert_eq!(normalize_timezone(input), None, "{input:?}");
        }
    }

    #[test]
    fn range_rejects_inverted() {
        assert!(TimeRange::new(utc(2, 0), utc(1, 0)).is_err());
        assert!(TimeRange::new(utc(1, 0), utc(1, 0)).is_err());
    }

    #[test]
    fn half_open_semantics() {
        let r = TimeRange::new(utc(1, 0), utc(2, 0)).unwrap();
        assert!(r.contains(utc(1, 0)));
        assert!(!r.contains(utc(2, 0)));
        let s = TimeRange::new(utc(2, 0), utc(3, 0)).unwrap();
        assert!(!r.overlaps(&s));
        assert_eq!(r.intersect(&s), None);
    }

    #[test]
    fn jakarta_device_clock_with_drift() {
        let clock = DeviceClock::new(parse_timezone("Asia/Jakarta").unwrap(), 90_000);
        let t = utc(7, 30); // 14:30 WIB
        let local = clock.to_device_local(t);
        let expected = NaiveDate::from_ymd_opt(2026, 12, 5)
            .unwrap()
            .and_hms_opt(14, 31, 30)
            .unwrap();
        assert_eq!(local, expected);
        assert_eq!(clock.from_device_local(local), t);
    }

    #[test]
    fn local_day_in_jakarta() {
        let tz = parse_timezone("Asia/Jakarta").unwrap();
        let day = TimeRange::local_day(utc(20, 0), tz); // 03:00 WIB on Dec 6
        assert_eq!(
            day.start,
            Utc.with_ymd_and_hms(2026, 12, 5, 17, 0, 0).unwrap()
        );
        assert_eq!(day.duration(), Duration::hours(24));
    }

    #[test]
    fn seek_range_inside_gap_and_after() {
        let t = |m: u32| Utc.with_ymd_and_hms(2026, 12, 5, 1, m, 0).unwrap();
        let span = |a, b| RecordingSpan {
            range: TimeRange::new(t(a), t(b)).unwrap(),
            kind: RecordingKind::Continuous,
        };
        let spans = [span(0, 10), span(20, 30)];
        assert_eq!(seek_range(&spans, t(5)), TimeRange::new(t(5), t(10)).ok());
        assert_eq!(seek_range(&spans, t(15)), TimeRange::new(t(20), t(30)).ok());
        assert_eq!(seek_range(&spans, t(30)), None);
    }

    #[test]
    fn timeline_segments_split_at_recording_edges() {
        let t = |m: u32| Utc.with_ymd_and_hms(2026, 12, 5, 1, m, 0).unwrap();
        let range = TimeRange::new(t(0), t(30)).unwrap();
        let spans = [RecordingSpan {
            range: TimeRange::new(t(7), t(13)).unwrap(),
            kind: RecordingKind::Continuous,
        }];
        let segs = timeline_segments(range, &spans, 3);
        let starts: Vec<_> = segs.iter().map(|s| s.start).collect();
        assert_eq!(starts, vec![t(0), t(7), t(10), t(13), t(20)]);
        assert_eq!(segs.last().map(|s| s.end), Some(t(30)));
        // A click in the gap after the recording never replays it.
        assert_eq!(seek_range(&spans, t(13)), None);
    }
}
