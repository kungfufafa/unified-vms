//! Alarms as they happen: the device keeps one HTTP answer open and writes an entry into
//! it for every alarm (Hikvision `alertStream`, Dahua `eventManager.cgi?action=attach`).
//!
//! Only alarms that start are reported. A device repeats a lasting alarm every second or
//! so; telling those apart is up to the reader of the stream.

use std::collections::VecDeque;
use std::io::Read;
use vms_domain::{AlarmEvent, AlarmKind, Vendor};

use crate::xml;

/// Bytes kept while an entry is incomplete. Entries are small; some devices attach
/// pictures, which are dropped.
const MAX_PENDING: usize = 256 * 1024;

/// Path of the Hikvision alarm stream.
pub(crate) const HIKVISION_PATH: &str = "/ISAPI/Event/notification/alertStream";
/// Path of the Dahua alarm stream, with a sign of life every 5 seconds.
pub(crate) const DAHUA_PATH: &str = "/cgi-bin/eventManager.cgi?action=attach&codes=%5BVideoMotion,SmartMotionHuman,SmartMotionVehicle,CrossLineDetection,CrossRegionDetection,AlarmLocal,VideoBlind,VideoLoss%5D&heartbeat=5";

/// How long one stream is read before it is opened anew.
pub(crate) const STREAM_TIME: std::time::Duration = std::time::Duration::from_secs(600);

/// Whether alarms of this brand can be watched here.
pub fn alarms_supported(vendor: Vendor) -> bool {
    matches!(vendor, Vendor::Hikvision | Vendor::Dahua | Vendor::Onvif)
}

/// How a brand writes its alarm stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Dialect {
    Hikvision,
    Dahua,
}

/// What reading an [`AlarmStream`] once came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlarmTick {
    Alarm(AlarmEvent),
    /// The device sent something that is no new alarm, such as a sign of life.
    Idle,
    /// The stream is over: the device closed it, the connection broke or its time ran
    /// out. Open a new one to go on.
    Ended,
}

/// An open alarm stream of one device.
pub struct AlarmStream {
    source: Source,
    ready: VecDeque<AlarmEvent>,
    ended: bool,
}

enum Source {
    Reader(Box<dyn Read + Send>, Parser),
    Pull(Box<dyn FnMut() -> crate::VmsResult<Vec<AlarmEvent>> + Send>),
}

impl AlarmStream {
    pub(crate) fn new(reader: Box<dyn Read + Send>, dialect: Dialect) -> Self {
        Self {
            source: Source::Reader(reader, Parser::new(dialect)),
            ready: VecDeque::new(),
            ended: false,
        }
    }

    pub(crate) fn pull(
        poll: impl FnMut() -> crate::VmsResult<Vec<AlarmEvent>> + Send + 'static,
    ) -> Self {
        Self {
            source: Source::Pull(Box::new(poll)),
            ready: VecDeque::new(),
            ended: false,
        }
    }

    /// Waits for the device to send something and says what it was. Blocks until then;
    /// devices send a sign of life every few seconds.
    pub fn next_tick(&mut self) -> AlarmTick {
        if let Some(event) = self.ready.pop_front() {
            return AlarmTick::Alarm(event);
        }
        if self.ended {
            return AlarmTick::Ended;
        }
        let mut chunk = [0u8; 8192];
        let events = match &mut self.source {
            Source::Reader(reader, parser) => match reader.read(&mut chunk) {
                Ok(n) if n != 0 => Some(parser.feed(&chunk[..n])),
                _ => None,
            },
            Source::Pull(poll) => poll().ok(),
        };
        if let Some(events) = events {
            self.ready.extend(events);
            self.ready
                .pop_front()
                .map_or(AlarmTick::Idle, AlarmTick::Alarm)
        } else {
            self.ended = true;
            AlarmTick::Ended
        }
    }
}

/// Turns the bytes of an alarm stream into alarms, however they are cut into reads.
pub(crate) struct Parser {
    dialect: Dialect,
    pending: Vec<u8>,
}

impl Parser {
    pub(crate) fn new(dialect: Dialect) -> Self {
        Self {
            dialect,
            pending: Vec::new(),
        }
    }

    pub(crate) fn feed(&mut self, bytes: &[u8]) -> Vec<AlarmEvent> {
        self.pending.extend_from_slice(bytes);
        let end_mark: &[u8] = match self.dialect {
            Dialect::Hikvision => b"</EventNotificationAlert>",
            Dialect::Dahua => b"\n",
        };
        let mut out = Vec::new();
        let mut from = 0;
        while let Some(at) = find(&self.pending[from..], end_mark) {
            let end = from + at + end_mark.len();
            let entry = String::from_utf8_lossy(&self.pending[from..end]);
            let event = match self.dialect {
                Dialect::Hikvision => hikvision_alarm(&entry),
                Dialect::Dahua => dahua_alarm(entry.trim()),
            };
            out.extend(event);
            from = end;
        }
        self.pending.drain(..from);
        if self.pending.len() > MAX_PENDING {
            // Keep the tail: an end mark may be cut in half there.
            let cut = self.pending.len() - end_mark.len();
            self.pending.drain(..cut);
        }
        out
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// The alarm of one `EventNotificationAlert`, when it says one started. The sign of life
/// is a `videoloss` that is `inactive`.
fn hikvision_alarm(entry: &str) -> Option<AlarmEvent> {
    let start = entry.rfind("<EventNotificationAlert")?;
    let entry = &entry[start..];
    if !xml::text(entry, "eventState")?.eq_ignore_ascii_case("active") {
        return None;
    }
    let kind = match xml::text(entry, "eventType")?.to_ascii_lowercase().as_str() {
        "vmd" => AlarmKind::Motion,
        "linedetection" => AlarmKind::LineCrossing,
        "fielddetection" => AlarmKind::Intrusion,
        "io" => AlarmKind::AlarmInput,
        "shelteralarm" | "tamperdetection" => AlarmKind::Tamper,
        "videoloss" => AlarmKind::VideoLoss,
        _ => return None,
    };
    // A recorder names its IP cameras in `dynChannelID`.
    let channel = ["channelID", "dynChannelID"]
        .iter()
        .find_map(|tag| xml::text(entry, tag)?.parse::<u32>().ok())
        .filter(|n| *n > 0)?;
    Some(AlarmEvent { channel, kind })
}

/// The alarm of one line such as `Code=VideoMotion;action=Start;index=0`. Channels count
/// from 0 there.
fn dahua_alarm(line: &str) -> Option<AlarmEvent> {
    let mut code = None;
    let mut action = None;
    let mut index = None;
    for part in line.split(';') {
        match part.split_once('=') {
            Some(("Code", v)) => code = Some(v),
            Some(("action", v)) => action = Some(v),
            Some(("index", v)) => index = v.trim().parse::<u32>().ok(),
            _ => {}
        }
    }
    if !matches!(action?, "Start" | "Pulse") {
        return None;
    }
    let kind = match code? {
        "VideoMotion" | "SmartMotionHuman" | "SmartMotionVehicle" => AlarmKind::Motion,
        "CrossLineDetection" => AlarmKind::LineCrossing,
        "CrossRegionDetection" => AlarmKind::Intrusion,
        "AlarmLocal" => AlarmKind::AlarmInput,
        "VideoBlind" => AlarmKind::Tamper,
        "VideoLoss" => AlarmKind::VideoLoss,
        _ => return None,
    };
    Some(AlarmEvent {
        channel: index?.checked_add(1)?,
        kind,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HIK_MOTION: &str = "--boundary\r\nContent-Type: application/xml; charset=\"UTF-8\"\r\nContent-Length: 478\r\n\r\n<EventNotificationAlert version=\"2.0\" xmlns=\"http://www.hikvision.com/ver20/XMLSchema\">\r\n<ipAddress>192.168.1.64</ipAddress>\r\n<channelID>3</channelID>\r\n<dateTime>2026-12-08T10:00:00+07:00</dateTime>\r\n<eventType>VMD</eventType>\r\n<eventState>active</eventState>\r\n<eventDescription>Motion alarm</eventDescription>\r\n</EventNotificationAlert>\r\n";
    const HIK_HEARTBEAT: &str = "--boundary\r\nContent-Type: application/xml\r\n\r\n<EventNotificationAlert version=\"2.0\">\r\n<channelID>1</channelID>\r\n<eventType>videoloss</eventType>\r\n<eventState>inactive</eventState>\r\n</EventNotificationAlert>\r\n";

    #[test]
    fn hikvision_reports_alarms_that_start_and_skips_the_sign_of_life() {
        let mut p = Parser::new(Dialect::Hikvision);
        let all = format!("{HIK_HEARTBEAT}{HIK_MOTION}{HIK_HEARTBEAT}");
        assert_eq!(
            p.feed(all.as_bytes()),
            vec![AlarmEvent {
                channel: 3,
                kind: AlarmKind::Motion
            }]
        );
    }

    #[test]
    fn an_entry_cut_across_reads_is_still_found_once() {
        let mut p = Parser::new(Dialect::Hikvision);
        let bytes = HIK_MOTION.as_bytes();
        let mut found = Vec::new();
        for chunk in bytes.chunks(7) {
            found.extend(p.feed(chunk));
        }
        assert_eq!(found.len(), 1);
        assert!(p.pending.len() < 8);
    }

    #[test]
    fn hikvision_recorder_channel_and_unknown_types() {
        let dynamic = "<EventNotificationAlert><dynChannelID>12</dynChannelID><eventType>linedetection</eventType><eventState>active</eventState></EventNotificationAlert>";
        assert_eq!(
            hikvision_alarm(dynamic),
            Some(AlarmEvent {
                channel: 12,
                kind: AlarmKind::LineCrossing
            })
        );
        let other = "<EventNotificationAlert><channelID>1</channelID><eventType>diskfull</eventType><eventState>active</eventState></EventNotificationAlert>";
        assert_eq!(hikvision_alarm(other), None);
    }

    #[test]
    fn dahua_lines() {
        let mut p = Parser::new(Dialect::Dahua);
        let body = "--myboundary\r\nContent-Type: text/plain\r\nContent-Length:39\r\n\r\nCode=VideoMotion;action=Start;index=0\r\n\r\n--myboundary\r\nContent-Type: text/plain\r\nContent-Length:9\r\n\r\nHeartbeat\r\n--myboundary\r\n\r\nCode=VideoMotion;action=Stop;index=0\r\n\r\nCode=CrossRegionDetection;action=Start;index=4;data={\r\n   \"Class\" : \"Normal\"\r\n}\r\n\r\nCode=NTPAdjustTime;action=Pulse;index=0\r\n";
        assert_eq!(
            p.feed(body.as_bytes()),
            vec![
                AlarmEvent {
                    channel: 1,
                    kind: AlarmKind::Motion
                },
                AlarmEvent {
                    channel: 5,
                    kind: AlarmKind::Intrusion
                },
            ]
        );
    }

    #[test]
    fn a_picture_in_the_stream_does_not_grow_the_buffer_forever() {
        let mut p = Parser::new(Dialect::Hikvision);
        for _ in 0..80 {
            assert!(p.feed(&[0xFFu8; 8192]).is_empty());
        }
        assert!(p.pending.len() <= MAX_PENDING);
        assert_eq!(p.feed(HIK_MOTION.as_bytes()).len(), 1);
    }

    #[test]
    fn a_stream_ends_when_the_device_closes_it() {
        let data = HIK_MOTION.as_bytes().to_vec();
        let mut s = AlarmStream::new(Box::new(std::io::Cursor::new(data)), Dialect::Hikvision);
        assert!(matches!(s.next_tick(), AlarmTick::Alarm(_)));
        assert_eq!(s.next_tick(), AlarmTick::Ended);
        assert_eq!(s.next_tick(), AlarmTick::Ended);
    }
}
