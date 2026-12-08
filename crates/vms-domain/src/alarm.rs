//! Alarms a device reports while they happen, the same for every brand.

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
