//! Hikvision ISAPI adapter (NVR/DVR/IP camera).
//!
//! Live: `/Streaming/Channels/{ch}01` (main) and `{ch}02` (sub).
//! Playback: `/Streaming/tracks/{ch}01?starttime=..&endtime=..` (UTC, `YYYYMMDDTHHMMSSZ`).
//! Search: `POST /ISAPI/ContentMgmt/search` (CMSearchDescription), paged, bounded.

use crate::xml::{elements, escape, text};
use crate::*;
use chrono::{DateTime, Duration as ChronoDuration, NaiveDateTime, Utc};

pub struct HikvisionAdapter;

const MAX_SEARCH_PAGES: usize = 20;
const PAGE_SIZE: usize = 100;

fn track(channel: u32, quality: StreamQuality) -> u32 {
    channel * 100 + if quality == StreamQuality::Main { 1 } else { 2 }
}

/// ISAPI times are UTC; the measured device clock offset is applied both ways.
fn fmt_isapi(t: DateTime<Utc>, offset_ms: i64) -> String {
    (t + ChronoDuration::milliseconds(offset_ms))
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string()
}

fn fmt_track_time(t: DateTime<Utc>, offset_ms: i64) -> String {
    (t + ChronoDuration::milliseconds(offset_ms))
        .format("%Y%m%dT%H%M%SZ")
        .to_string()
}

fn parse_isapi(s: &str, offset_ms: i64) -> Option<DateTime<Utc>> {
    let s = s.trim();
    let t = DateTime::parse_from_rfc3339(s)
        .map(|t| t.with_timezone(&Utc))
        .ok()
        .or_else(|| {
            NaiveDateTime::parse_from_str(s.trim_end_matches('Z'), "%Y-%m-%dT%H:%M:%S")
                .ok()
                .map(|n| n.and_utc())
        })?;
    Some(t - ChronoDuration::milliseconds(offset_ms))
}

fn record_kind(meta: &str) -> RecordingKind {
    let m = meta.to_ascii_uppercase();
    if m.ends_with("CMR") || m.contains("TIMING") || m.contains("CONTINUOUS") {
        RecordingKind::Continuous
    } else if m.contains("MOTION") || m.contains("VMD") {
        RecordingKind::Motion
    } else if m.contains("ALARM") {
        RecordingKind::Alarm
    } else if m.contains("MANUAL") {
        RecordingKind::Manual
    } else if m.contains("EVENT") || m.contains("SMART") {
        RecordingKind::Event
    } else {
        RecordingKind::Other
    }
}

pub(crate) fn search_body(
    search_id: &str,
    track_id: u32,
    range: TimeRange,
    offset_ms: i64,
    position: usize,
) -> String {
    format!(
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            "<CMSearchDescription><searchID>{}</searchID>",
            "<trackList><trackID>{}</trackID></trackList>",
            "<timeSpanList><timeSpan><startTime>{}</startTime><endTime>{}</endTime></timeSpan></timeSpanList>",
            "<maxResults>{}</maxResults><searchResultPostion>{}</searchResultPostion>",
            "<metadataList><metadataDescriptor>//recordType.meta.std-cgi.com</metadataDescriptor></metadataList>",
            "</CMSearchDescription>"
        ),
        escape(search_id),
        track_id,
        fmt_isapi(range.start, offset_ms),
        fmt_isapi(range.end, offset_ms),
        PAGE_SIZE,
        position
    )
}

/// Returns spans and whether the device reported more results.
pub(crate) fn parse_search(doc: &str, offset_ms: i64) -> VmsResult<(Vec<RecordingSpan>, bool)> {
    let status = text(doc, "responseStatusStrg")
        .unwrap_or_default()
        .to_ascii_uppercase();
    if status == "NO MATCHES" {
        return Ok((Vec::new(), false));
    }
    if !matches!(status.as_str(), "OK" | "MORE") {
        return Err(VmsError::Protocol(format!(
            "unexpected ISAPI search status '{status}'"
        )));
    }
    let mut spans = Vec::new();
    for item in elements(doc, "searchMatchItem") {
        let start = text(item, "startTime").and_then(|s| parse_isapi(&s, offset_ms));
        let end = text(item, "endTime").and_then(|s| parse_isapi(&s, offset_ms));
        let (Some(start), Some(end)) = (start, end) else {
            continue;
        };
        let Ok(range) = TimeRange::new(start, end) else {
            continue;
        };
        let kind = text(item, "metadataDescriptor")
            .map(|m| record_kind(&m))
            .unwrap_or(RecordingKind::Other);
        spans.push(RecordingSpan { range, kind });
    }
    Ok((spans, status == "MORE"))
}

pub(crate) fn device_kind(device_type: &str) -> DeviceKind {
    let t = device_type.to_ascii_uppercase();
    if t.contains("NVR") {
        DeviceKind::Nvr
    } else if t.contains("DVR") {
        DeviceKind::Dvr
    } else if t.contains("IPC") || t.contains("CAMERA") || t.contains("IPDOME") {
        DeviceKind::IpCamera
    } else {
        DeviceKind::Unknown
    }
}

pub(crate) fn parse_channels(doc: &str, element: &str) -> Vec<ProbedChannel> {
    elements(doc, element)
        .into_iter()
        .filter_map(|c| {
            let index = text(c, "id")?.parse::<u32>().ok().filter(|i| *i >= 1)?;
            let name = text(c, "name").unwrap_or_else(|| format!("Camera {index:02}"));
            Some(ProbedChannel { index, name })
        })
        .collect()
}

impl VendorAdapter for HikvisionAdapter {
    fn vendor(&self) -> Vendor {
        Vendor::Hikvision
    }

    fn probe(&self, ctx: &DeviceContext) -> VmsResult<ProbeResult> {
        let base = ctx.base_url();
        let info = ctx
            .http
            .get(&format!("{base}/ISAPI/System/deviceInfo"), ctx.credential)?
            .body;
        if !info.contains("DeviceInfo") {
            return Err(VmsError::Protocol(
                "response is not an ISAPI DeviceInfo document".into(),
            ));
        }
        let probed_at = Utc::now();
        let kind = device_kind(&text(&info, "deviceType").unwrap_or_default());
        let firmware = match (
            text(&info, "firmwareVersion"),
            text(&info, "firmwareReleasedDate"),
        ) {
            (Some(v), Some(b)) => Some(format!("{v} {b}")),
            (v, _) => v,
        };
        let channel_doc = if matches!(kind, DeviceKind::Nvr | DeviceKind::Dvr) {
            ctx.http
                .get(
                    &format!("{base}/ISAPI/ContentMgmt/InputProxy/channels"),
                    ctx.credential,
                )
                .map(|r| parse_channels(&r.body, "InputProxyChannel"))
        } else {
            ctx.http
                .get(
                    &format!("{base}/ISAPI/System/Video/inputs/channels"),
                    ctx.credential,
                )
                .map(|r| parse_channels(&r.body, "VideoInputChannel"))
        };
        let mut channels = channel_doc.unwrap_or_default();
        if channels.is_empty() {
            channels.push(ProbedChannel {
                index: 1,
                name: "Camera 01".into(),
            });
        }
        let device_time = ctx
            .http
            .get(&format!("{base}/ISAPI/System/time"), ctx.credential)
            .ok()
            .and_then(|r| text(&r.body, "localTime"))
            .and_then(|t| DateTime::parse_from_rfc3339(&t).ok())
            .map(|t| t.with_timezone(&Utc));

        let tracks = ctx.http.get(
            &format!("{base}/ISAPI/ContentMgmt/record/tracks"),
            ctx.credential,
        );
        let (rec_status, rec_evidence) = match &tracks {
            Ok(r) if r.body.contains("Track") => (
                CapabilityStatus::Supported,
                "ISAPI ContentMgmt/record/tracks present".to_string(),
            ),
            Ok(_) => (
                CapabilityStatus::Unknown,
                "record/tracks returned no tracks".to_string(),
            ),
            Err(e) => (
                CapabilityStatus::Unsupported,
                format!("record/tracks unavailable: {e}"),
            ),
        };
        let ptz = match ctx
            .http
            .get(&format!("{base}/ISAPI/PTZCtrl/channels"), ctx.credential)
        {
            Ok(_) => (
                CapabilityStatus::Partial,
                "ISAPI PTZCtrl present; untested".to_string(),
            ),
            Err(e) => (
                CapabilityStatus::Unsupported,
                format!("PTZCtrl unavailable: {e}"),
            ),
        };
        let statuses = [
            (
                CapabilityStatus::Supported,
                "ISAPI deviceInfo; RTSP /Streaming/Channels/{ch}01".into(),
            ),
            (
                CapabilityStatus::Partial,
                "RTSP /Streaming/Channels/{ch}02 by convention".into(),
            ),
            (rec_status, rec_evidence.clone()),
            (
                rec_status,
                format!("RTSP /Streaming/tracks; {rec_evidence}"),
            ),
            (
                rec_status,
                format!("re-mux of playback stream; {rec_evidence}"),
            ),
            ptz,
            (CapabilityStatus::Unknown, "not probed".to_string()),
            (CapabilityStatus::Unknown, "not probed".to_string()),
        ];
        let records = CapabilityKind::ALL
            .into_iter()
            .zip(statuses)
            .map(|(k, (s, e))| {
                let mut r = CapabilityRecord::new(k, s, e, probed_at);
                r.firmware = firmware.clone();
                r
            })
            .collect();
        Ok(ProbeResult {
            kind,
            model: text(&info, "model"),
            firmware,
            serial: text(&info, "serialNumber"),
            channels,
            capabilities: CapabilitySet::new(records),
            device_time,
            probed_at,
        })
    }

    fn live_stream(
        &self,
        ctx: &DeviceContext,
        channel: &Channel,
        quality: StreamQuality,
    ) -> VmsResult<StreamDescriptor> {
        let path = match require_channel_override(channel, quality) {
            Some(p) => p.to_string(),
            None => format!("/Streaming/Channels/{}", track(channel.index, quality)),
        };
        Ok(StreamDescriptor::new(
            format!("{}{path}", ctx.rtsp_base()),
            ctx.credential,
            quality,
        ))
    }

    fn search_recordings(
        &self,
        ctx: &DeviceContext,
        channel: &Channel,
        range: TimeRange,
    ) -> VmsResult<Vec<RecordingSpan>> {
        let offset = ctx.device.clock_offset_ms.unwrap_or(0);
        let url = format!("{}/ISAPI/ContentMgmt/search", ctx.base_url());
        let search_id = format!("{:032x}", rand::random::<u128>());
        let track_id = track(channel.index, StreamQuality::Main);
        let mut spans = Vec::new();
        for page in 0..MAX_SEARCH_PAGES {
            let body = search_body(&search_id, track_id, range, offset, page * PAGE_SIZE);
            let resp = ctx.http.post_xml(&url, &body, ctx.credential)?;
            let (mut found, more) = parse_search(&resp.body, offset)?;
            let n = found.len();
            spans.append(&mut found);
            if !more || n == 0 {
                return Ok(normalize_spans(spans, range));
            }
        }
        tracing::warn!(
            pages = MAX_SEARCH_PAGES,
            "ISAPI search truncated at page limit"
        );
        Ok(normalize_spans(spans, range))
    }

    fn playback_stream(
        &self,
        ctx: &DeviceContext,
        channel: &Channel,
        range: TimeRange,
    ) -> VmsResult<StreamDescriptor> {
        let offset = ctx.device.clock_offset_ms.unwrap_or(0);
        let uri = format!(
            "{}/Streaming/tracks/{}?starttime={}&endtime={}",
            ctx.rtsp_base(),
            track(channel.index, StreamQuality::Main),
            fmt_track_time(range.start, offset),
            fmt_track_time(range.end, offset)
        );
        let mut d = StreamDescriptor::new(uri, ctx.credential, StreamQuality::Main);
        d.range = Some(range);
        Ok(d)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn track_ids_and_time_format() {
        assert_eq!(track(1, StreamQuality::Main), 101);
        assert_eq!(track(12, StreamQuality::Sub), 1202);
        let t = Utc.with_ymd_and_hms(2026, 12, 5, 1, 2, 3).unwrap();
        assert_eq!(fmt_track_time(t, 0), "20261205T010203Z");
        assert_eq!(fmt_isapi(t, 2_000), "2026-12-05T01:02:05Z");
        assert_eq!(parse_isapi("2026-12-05T01:02:05Z", 2_000), Some(t));
    }

    #[test]
    fn parses_search_result_fixture() {
        let doc = r#"<CMSearchResult><responseStatusStrg>MORE</responseStatusStrg>
          <matchList><searchMatchItem><timeSpan><startTime>2026-12-05T01:00:00Z</startTime>
          <endTime>2026-12-05T01:30:00Z</endTime></timeSpan><metadataMatches>
          <metadataDescriptor>recordType.meta.hikvision.com/CMR</metadataDescriptor>
          </metadataMatches></searchMatchItem><searchMatchItem><timeSpan>
          <startTime>2026-12-05T02:00:00Z</startTime><endTime>2026-12-05T02:05:00Z</endTime>
          </timeSpan><metadataMatches><metadataDescriptor>recordType.meta.hikvision.com/MOTION
          </metadataDescriptor></metadataMatches></searchMatchItem></matchList></CMSearchResult>"#;
        let (spans, more) = parse_search(doc, 0).unwrap();
        assert!(more);
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].kind, RecordingKind::Continuous);
        assert_eq!(spans[1].kind, RecordingKind::Motion);
        let none =
            "<CMSearchResult><responseStatusStrg>NO MATCHES</responseStatusStrg></CMSearchResult>";
        assert!(parse_search(none, 0).unwrap().0.is_empty());
        assert!(parse_search("<x/>", 0).is_err());
    }

    #[test]
    fn parses_nvr_channels() {
        let doc = "<InputProxyChannelList><InputProxyChannel><id>1</id><name>Lobi</name>\
            </InputProxyChannel><InputProxyChannel><id>2</id></InputProxyChannel></InputProxyChannelList>";
        let ch = parse_channels(doc, "InputProxyChannel");
        assert_eq!(
            ch,
            vec![
                ProbedChannel {
                    index: 1,
                    name: "Lobi".into()
                },
                ProbedChannel {
                    index: 2,
                    name: "Camera 02".into()
                },
            ]
        );
        assert_eq!(device_kind("NVR"), DeviceKind::Nvr);
        assert_eq!(device_kind("IPCamera"), DeviceKind::IpCamera);
    }
}
