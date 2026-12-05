//! Dahua HTTP CGI adapter (NVR/XVR/IP camera).
//!
//! Live: `/cam/realmonitor?channel=N&subtype=0|1`.
//! Playback: `/cam/playback?channel=N&subtype=0&starttime=YYYY_MM_DD_HH_MM_SS&endtime=..`
//! (device-local wall time). Search: `mediaFileFind.cgi` create/findFile/findNextFile/
//! close/destroy, paged and bounded; the finder is always destroyed.

use crate::*;
use chrono::{NaiveDateTime, Utc};

pub struct DahuaAdapter;

const MAX_SEARCH_PAGES: usize = 50;
const PAGE_SIZE: usize = 100;

/// Parse `key=value` lines as returned by Dahua CGI.
pub(crate) fn kv(body: &str) -> Vec<(&str, &str)> {
    body.lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim(), v.trim()))
        .collect()
}

fn kv_get<'a>(body: &'a str, key: &str) -> Option<&'a str> {
    kv(body)
        .into_iter()
        .find(|(k, _)| *k == key)
        .map(|(_, v)| v)
        .filter(|v| !v.is_empty())
}

fn fmt_cgi_time(clock: &DeviceClock, t: chrono::DateTime<Utc>) -> String {
    clock
        .to_device_local(t)
        .format("%Y-%m-%d%%20%H:%M:%S")
        .to_string()
}

fn fmt_playback_time(clock: &DeviceClock, t: chrono::DateTime<Utc>) -> String {
    clock
        .to_device_local(t)
        .format("%Y_%m_%d_%H_%M_%S")
        .to_string()
}

fn parse_local(clock: &DeviceClock, s: &str) -> Option<chrono::DateTime<Utc>> {
    NaiveDateTime::parse_from_str(s.trim(), "%Y-%m-%d %H:%M:%S")
        .ok()
        .map(|n| clock.from_device_local(n))
}

fn record_kind(flags: &[&str]) -> RecordingKind {
    let has = |f: &str| flags.iter().any(|x| x.eq_ignore_ascii_case(f));
    if has("Motion") || has("VideoMotion") {
        RecordingKind::Motion
    } else if has("Alarm") || has("AlarmLocal") {
        RecordingKind::Alarm
    } else if has("Manual") {
        RecordingKind::Manual
    } else if has("Event") {
        RecordingKind::Event
    } else if has("Timing") || flags.is_empty() {
        RecordingKind::Continuous
    } else {
        RecordingKind::Other
    }
}

/// Parse one `findNextFile` page into spans plus the reported `found` count.
pub(crate) fn parse_find_page(clock: &DeviceClock, body: &str) -> (usize, Vec<RecordingSpan>) {
    let pairs = kv(body);
    let found = pairs
        .iter()
        .find(|(k, _)| *k == "found")
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0);
    let mut spans = Vec::new();
    // Never trust the recorder's count beyond the page we asked for.
    for i in 0..found.min(PAGE_SIZE) {
        let prefix = format!("items[{i}].");
        let field = |name: &str| {
            let key = format!("{prefix}{name}");
            pairs.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
        };
        let flag_prefix = format!("{prefix}Flags[");
        let flags: Vec<&str> = pairs
            .iter()
            .filter(|(k, _)| k.starts_with(&flag_prefix))
            .map(|(_, v)| *v)
            .collect();
        let start = field("StartTime").and_then(|s| parse_local(clock, s));
        let end = field("EndTime").and_then(|s| parse_local(clock, s));
        if let (Some(start), Some(end)) = (start, end)
            && let Ok(range) = TimeRange::new(start, end)
        {
            spans.push(RecordingSpan {
                range,
                kind: record_kind(&flags),
            });
        }
    }
    (found, spans)
}

pub(crate) fn device_kind(class: &str) -> DeviceKind {
    let c = class.to_ascii_uppercase();
    if c.contains("NVR") {
        DeviceKind::Nvr
    } else if c.contains("DVR") || c.contains("XVR") || c.contains("HCVR") {
        DeviceKind::Dvr
    } else if c.contains("IPC") || c.contains("SD") {
        DeviceKind::IpCamera
    } else {
        DeviceKind::Unknown
    }
}

pub(crate) fn parse_channel_titles(body: &str) -> Vec<ProbedChannel> {
    let mut out: Vec<ProbedChannel> = kv(body)
        .into_iter()
        .filter_map(|(k, v)| {
            let rest = k.strip_prefix("table.ChannelTitle[")?;
            let (idx, field) = rest.split_once(']')?;
            (field == ".Name").then_some(())?;
            let index = idx.parse::<u32>().ok()? + 1;
            let name = if v.is_empty() {
                format!("Channel {index}")
            } else {
                v.to_string()
            };
            Some(ProbedChannel { index, name })
        })
        .collect();
    out.sort_by_key(|c| c.index);
    out
}

impl VendorAdapter for DahuaAdapter {
    fn vendor(&self) -> Vendor {
        Vendor::Dahua
    }

    fn probe(&self, ctx: &DeviceContext) -> VmsResult<ProbeResult> {
        let base = ctx.base_url();
        let get = |path: &str| ctx.http.get(&format!("{base}{path}"), ctx.credential);
        let model_body = get("/cgi-bin/magicBox.cgi?action=getDeviceType")?.body;
        let model = kv_get(&model_body, "type").map(str::to_string);
        if model.is_none() {
            return Err(VmsError::Protocol(
                "magicBox getDeviceType returned no type".into(),
            ));
        }
        let probed_at = Utc::now();
        let firmware = get("/cgi-bin/magicBox.cgi?action=getSoftwareVersion")
            .ok()
            .and_then(|r| kv_get(&r.body, "version").map(str::to_string));
        let serial = get("/cgi-bin/magicBox.cgi?action=getSerialNo")
            .ok()
            .and_then(|r| kv_get(&r.body, "sn").map(str::to_string));
        let class = get("/cgi-bin/magicBox.cgi?action=getDeviceClass")
            .ok()
            .and_then(|r| kv_get(&r.body, "type").map(str::to_string))
            .unwrap_or_else(|| model.clone().unwrap_or_default());
        let mut channels = get("/cgi-bin/configManager.cgi?action=getConfig&name=ChannelTitle")
            .map(|r| parse_channel_titles(&r.body))
            .unwrap_or_default();
        if channels.is_empty() {
            channels.push(ProbedChannel {
                index: 1,
                name: "Channel 1".into(),
            });
        }
        // Measure against the raw device clock, not one already corrected by a stored offset.
        let clock = DeviceClock::new(ctx.clock().tz, 0);
        let device_time = get("/cgi-bin/global.cgi?action=getCurrentTime")
            .ok()
            .and_then(|r| kv_get(&r.body, "result").and_then(|t| parse_local(&clock, t)));

        let finder = get("/cgi-bin/mediaFileFind.cgi?action=factory.create");
        let (rec_status, rec_evidence) = match finder {
            Ok(r) => match kv_get(&r.body, "result") {
                Some(id) => {
                    let _ = get(&format!(
                        "/cgi-bin/mediaFileFind.cgi?action=destroy&object={id}"
                    ));
                    (
                        CapabilityStatus::Supported,
                        "mediaFileFind factory.create ok".to_string(),
                    )
                }
                None => (
                    CapabilityStatus::Unknown,
                    "mediaFileFind returned no object".to_string(),
                ),
            },
            Err(e) => (
                CapabilityStatus::Unsupported,
                format!("mediaFileFind unavailable: {e}"),
            ),
        };
        let ptz = match get("/cgi-bin/ptz.cgi?action=getCurrentProtocolCaps&channel=1") {
            Ok(_) => (
                CapabilityStatus::Partial,
                "ptz.cgi caps present; untested".to_string(),
            ),
            Err(e) => (
                CapabilityStatus::Unsupported,
                format!("ptz.cgi unavailable: {e}"),
            ),
        };
        let statuses = [
            (
                CapabilityStatus::Supported,
                "magicBox ok; RTSP /cam/realmonitor subtype=0".into(),
            ),
            (
                CapabilityStatus::Partial,
                "RTSP /cam/realmonitor subtype=1 by convention".into(),
            ),
            (rec_status, rec_evidence.clone()),
            (rec_status, format!("RTSP /cam/playback; {rec_evidence}")),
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
            kind: device_kind(&class),
            model,
            firmware,
            serial,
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
            None => format!(
                "/cam/realmonitor?channel={}&subtype={}",
                channel.index,
                if quality == StreamQuality::Main { 0 } else { 1 }
            ),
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
        let base = format!("{}/cgi-bin/mediaFileFind.cgi", ctx.base_url());
        let get = |q: String| ctx.http.get(&format!("{base}?{q}"), ctx.credential);
        let created = get("action=factory.create".into())?;
        let id = kv_get(&created.body, "result")
            .ok_or_else(|| VmsError::Protocol("mediaFileFind returned no object".into()))?
            .to_string();
        let clock = ctx.clock();
        let result = (|| {
            let start = fmt_cgi_time(&clock, range.start);
            let end = fmt_cgi_time(&clock, range.end);
            let find = get(format!(
                "action=findFile&object={id}&condition.Channel={}&condition.StartTime={start}\
                 &condition.EndTime={end}&condition.Types[0]=dav",
                channel.index
            ))?;
            if !find.body.trim().eq_ignore_ascii_case("OK") {
                return Ok(Vec::new());
            }
            let mut spans = Vec::new();
            for _ in 0..MAX_SEARCH_PAGES {
                let page = get(format!("action=findNextFile&object={id}&count={PAGE_SIZE}"))?;
                let (found, mut s) = parse_find_page(&clock, &page.body);
                spans.append(&mut s);
                if found < PAGE_SIZE {
                    return Ok(spans);
                }
            }
            tracing::warn!(
                pages = MAX_SEARCH_PAGES,
                "Dahua search truncated at page limit"
            );
            Ok(spans)
        })();
        let _ = get(format!("action=close&object={id}"));
        let _ = get(format!("action=destroy&object={id}"));
        result.map(|spans| normalize_spans(spans, range))
    }

    fn playback_stream(
        &self,
        ctx: &DeviceContext,
        channel: &Channel,
        range: TimeRange,
    ) -> VmsResult<StreamDescriptor> {
        let clock = ctx.clock();
        let uri = format!(
            "{}/cam/playback?channel={}&subtype=0&starttime={}&endtime={}",
            ctx.rtsp_base(),
            channel.index,
            fmt_playback_time(&clock, range.start),
            fmt_playback_time(&clock, range.end)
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

    fn jakarta() -> DeviceClock {
        DeviceClock::new(parse_timezone("Asia/Jakarta").unwrap(), 0)
    }

    #[test]
    fn times_are_device_local() {
        let t = Utc.with_ymd_and_hms(2026, 12, 5, 1, 0, 0).unwrap();
        assert_eq!(fmt_playback_time(&jakarta(), t), "2026_12_05_08_00_00");
        assert_eq!(fmt_cgi_time(&jakarta(), t), "2026-12-05%2008:00:00");
        assert_eq!(parse_local(&jakarta(), "2026-12-05 08:00:00"), Some(t));
    }

    #[test]
    fn parses_find_page_fixture() {
        let body = "found=2\r\nitems[0].Channel=0\r\nitems[0].StartTime=2026-12-05 08:00:00\r\n\
            items[0].EndTime=2026-12-05 08:59:59\r\nitems[0].Flags[0]=Timing\r\n\
            items[1].StartTime=2026-12-05 09:10:00\r\nitems[1].EndTime=2026-12-05 09:12:00\r\n\
            items[1].Flags[0]=Event\r\nitems[1].Flags[1]=Motion\r\n";
        let (found, spans) = parse_find_page(&jakarta(), body);
        assert_eq!(found, 2);
        assert_eq!(spans[0].kind, RecordingKind::Continuous);
        assert_eq!(spans[1].kind, RecordingKind::Motion);
        assert_eq!(
            spans[0].range.start,
            Utc.with_ymd_and_hms(2026, 12, 5, 1, 0, 0).unwrap()
        );
    }

    #[test]
    fn parses_channel_titles() {
        let body = "table.ChannelTitle[1].Name=Gudang\r\ntable.ChannelTitle[0].Name=Gerbang\r\n";
        let ch = parse_channel_titles(body);
        assert_eq!(
            ch[0],
            ProbedChannel {
                index: 1,
                name: "Gerbang".into()
            }
        );
        assert_eq!(ch[1].index, 2);
        assert_eq!(device_kind("NVR"), DeviceKind::Nvr);
        assert_eq!(device_kind("XVR"), DeviceKind::Dvr);
    }
}
