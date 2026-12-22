//! Hikvision ISAPI adapter (NVR/DVR/IP camera).
//!
//! Live: `/Streaming/Channels/{ch}01` (main) and `{ch}02` (sub).
//! Playback: `/Streaming/tracks/{ch}01?starttime=..&endtime=..` (UTC, `YYYYMMDDTHHMMSSZ`).
//! Search: `POST /ISAPI/ContentMgmt/search` (CMSearchDescription), paged, bounded.
//!
//! The probe reads deviceInfo (required), then channels, clock and capabilities as optional
//! calls, then checks live video of the first channel over RTSP.

use crate::probe::{
    LiveCheck, OptionalCalls, check_live, clean_reported, midpoint_since, plausible_device_time,
};
use crate::xml::{elements, escape, text};
use crate::*;
use chrono::{DateTime, NaiveDateTime, TimeDelta, Utc};

pub struct HikvisionAdapter;

/// The probe's first request: an account that passed a connection check may make it.
const DEVICE_INFO: &str = "/ISAPI/System/deviceInfo";
const MAX_SEARCH_PAGES: usize = 20;
const PAGE_SIZE: usize = 100;
const SUB_OFF: &str = "The sub stream is off. Cameras use the main stream";
const HIDDEN_IP_CAMERAS: &str = "Some IP cameras on this recorder can't be shown yet";

/// Stream id of a channel: `{channel}01` for the main stream, `{channel}02` for the sub
/// stream. `None` when the channel number is too large to form one.
fn track(channel: u32, quality: StreamQuality) -> Option<u32> {
    let stream = if quality == StreamQuality::Main { 1 } else { 2 };
    channel.checked_mul(100)?.checked_add(stream)
}

fn track_or_err(channel: u32, quality: StreamQuality) -> VmsResult<u32> {
    track(channel, quality)
        .ok_or_else(|| VmsError::Validation(format!("channel {channel} is out of range")))
}

/// RTSP path of a channel's stream: the saved override, else the ISAPI default.
fn stream_path(index: u32, saved: Option<&Channel>, quality: StreamQuality) -> VmsResult<String> {
    match saved.and_then(|c| require_channel_override(c, quality)) {
        Some(p) => Ok(p.to_string()),
        None => Ok(format!(
            "/Streaming/Channels/{}",
            track_or_err(index, quality)?
        )),
    }
}

/// Whether a saved channel's sub stream path is the main stream standing in for a missing
/// sub stream, as a probe sets it: the ISAPI main stream path, with no main path of its own.
fn sub_stands_in(channel: &Channel) -> bool {
    channel.live_path_override.is_none()
        && track(channel.index, StreamQuality::Main).is_some_and(|main| {
            channel.sub_path_override.as_deref() == Some(&format!("/Streaming/Channels/{main}"))
        })
}

/// `t` on the device clock (`offset_ms` = device minus workstation), or `None` when out of
/// the representable range.
fn on_device_clock(t: DateTime<Utc>, offset_ms: i64) -> Option<DateTime<Utc>> {
    t.checked_add_signed(TimeDelta::try_milliseconds(offset_ms)?)
}

fn clock_error() -> VmsError {
    VmsError::Validation("the stored device clock offset is out of range".into())
}

/// ISAPI times are UTC; the measured device clock offset is applied both ways.
fn fmt_isapi(t: DateTime<Utc>, offset_ms: i64) -> VmsResult<String> {
    Ok(on_device_clock(t, offset_ms)
        .ok_or_else(clock_error)?
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string())
}

fn fmt_track_time(t: DateTime<Utc>, offset_ms: i64) -> VmsResult<String> {
    Ok(on_device_clock(t, offset_ms)
        .ok_or_else(clock_error)?
        .format("%Y%m%dT%H%M%SZ")
        .to_string())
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
    t.checked_sub_signed(TimeDelta::try_milliseconds(offset_ms)?)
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
) -> VmsResult<String> {
    Ok(format!(
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            "<CMSearchDescription><searchID>{}</searchID>",
            "<trackIDList><trackID>{}</trackID></trackIDList>",
            "<timeSpanList><timeSpan><startTime>{}</startTime><endTime>{}</endTime></timeSpan></timeSpanList>",
            "<maxResults>{}</maxResults><searchResultPostion>{}</searchResultPostion>",
            "<metadataList><metadataDescriptor>//recordType.meta.std-cgi.com</metadataDescriptor></metadataList>",
            "</CMSearchDescription>"
        ),
        escape(search_id),
        track_id,
        fmt_isapi(range.start, offset_ms)?,
        fmt_isapi(range.end, offset_ms)?,
        PAGE_SIZE,
        position
    ))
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
            "unexpected ISAPI search status '{}'",
            auth::token_for_detail(&status)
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

/// Channels of an ISAPI channel list, sorted by id. Ids outside 1..=512 and repeated ids
/// are skipped; names are cleaned, with "Camera NN" when the device has none.
pub(crate) fn parse_channels(doc: &str, element: &str) -> Vec<ProbedChannel> {
    let mut out: Vec<ProbedChannel> = Vec::new();
    for c in elements(doc, element) {
        let Some(index) = text(c, "id")
            .and_then(|id| id.parse::<u32>().ok())
            .filter(|i| (1..=MAX_CHANNEL_INDEX).contains(i))
        else {
            continue;
        };
        if out.iter().any(|known| known.index == index) {
            continue;
        }
        let name = text(c, "name")
            .and_then(|n| clean_reported(&n))
            .unwrap_or_else(|| format!("Camera {index:02}"));
        out.push(ProbedChannel::new(index, name));
    }
    out.sort_by_key(|c| c.index);
    out
}

/// A DVR's channels: every analog input, plus the IP channels numbered above the highest
/// analog one. The flag tells whether IP channels were left out because their numbers
/// collide with analog ones.
pub(crate) fn merge_dvr_channels(
    analog: Vec<ProbedChannel>,
    ip: Vec<ProbedChannel>,
) -> (Vec<ProbedChannel>, bool) {
    let highest = analog.iter().map(|c| c.index).max().unwrap_or(0);
    let (above, colliding): (Vec<_>, Vec<_>) = ip.into_iter().partition(|c| c.index > highest);
    let mut channels = analog;
    channels.extend(above);
    (channels, !colliding.is_empty())
}

/// The channels of an ISAPI channel list at `path`, or `None` when the device didn't
/// answer with that list.
fn channel_list(
    calls: &mut OptionalCalls,
    path: &str,
    element: &str,
) -> Option<Vec<ProbedChannel>> {
    let body = calls.get(path).ok()?;
    body.contains(&format!("{element}List"))
        .then(|| parse_channels(&body, element))
}

/// Channels by device kind: InputProxy for NVRs, analog inputs plus InputProxy for DVRs,
/// video inputs for everything else. A recorder that answered with empty lists has no
/// cameras yet; anything else gets one "Camera 01" when no channel could be read.
fn probe_channels(
    kind: DeviceKind,
    calls: &mut OptionalCalls,
    warnings: &mut Vec<String>,
) -> Vec<ProbedChannel> {
    let analog = |calls: &mut OptionalCalls| {
        channel_list(
            calls,
            "/ISAPI/System/Video/inputs/channels",
            "VideoInputChannel",
        )
    };
    let ip = |calls: &mut OptionalCalls| {
        channel_list(
            calls,
            "/ISAPI/ContentMgmt/InputProxy/channels",
            "InputProxyChannel",
        )
    };
    let (mut channels, listed) = match kind {
        DeviceKind::Nvr => {
            let ip = ip(calls);
            let listed = ip.is_some();
            (ip.unwrap_or_default(), listed)
        }
        DeviceKind::Dvr => {
            let analog = analog(calls);
            let ip = ip(calls);
            let listed = analog.is_some() || ip.is_some();
            let (merged, hidden) =
                merge_dvr_channels(analog.unwrap_or_default(), ip.unwrap_or_default());
            if hidden {
                warnings.push(HIDDEN_IP_CAMERAS.to_string());
            }
            (merged, listed)
        }
        _ => (analog(calls).unwrap_or_default(), false),
    };
    if channels.is_empty() && !listed {
        channels.push(ProbedChannel::new(1, "Camera 01"));
    }
    channels
}

/// Body of `PUT /ISAPI/System/time`: the clock set by hand to `local`, with the device's
/// own zone setting when it told one.
fn clock_body(local: &str, zone: Option<&str>) -> String {
    let zone = zone
        .map(|z| format!("<timeZone>{z}</timeZone>"))
        .unwrap_or_default();
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Time><timeMode>manual</timeMode><localTime>{local}</localTime>{zone}</Time>"
    )
}

/// Speed of a PTZ move, out of ISAPI's 100.
const PTZ_SPEED: i32 = 50;

/// Body of `PUT /ISAPI/PTZCtrl/channels/{n}/continuous`: a speed on each axis, all zero to
/// stop.
fn ptz_body(mv: vms_domain::PtzMove) -> String {
    let axis = |dir: i8| i32::from(dir) * PTZ_SPEED;
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><PTZData><pan>{}</pan><tilt>{}</tilt><zoom>{}</zoom></PTZData>",
        axis(mv.pan),
        axis(mv.tilt),
        axis(mv.zoom)
    )
}

impl VendorAdapter for HikvisionAdapter {
    fn vendor(&self) -> Vendor {
        Vendor::Hikvision
    }

    fn probe(&self, ctx: &DeviceContext) -> VmsResult<ProbeResult> {
        let info = ctx.get(DEVICE_INFO)?.body;
        if !info.contains("DeviceInfo") {
            return Err(VmsError::device(
                DeviceProblem::ApiUnavailable,
                "the web port answered, but not with Hikvision device information",
            ));
        }
        let kind = device_kind(&text(&info, "deviceType").unwrap_or_default());
        let firmware = match (
            text(&info, "firmwareVersion"),
            text(&info, "firmwareReleasedDate"),
        ) {
            (Some(v), Some(b)) => Some(format!("{v} {b}")),
            (v, _) => v,
        }
        .and_then(|f| clean_reported(&f));
        let mut calls = OptionalCalls::new(ctx);
        let mut warnings = Vec::new();
        let mut channels = probe_channels(kind, &mut calls, &mut warnings);

        let before = Utc::now();
        let time = calls.get("/ISAPI/System/time");
        let probed_at = midpoint_since(before);
        let device_time = time
            .ok()
            .and_then(|r| text(&r, "localTime"))
            .and_then(|t| DateTime::parse_from_rfc3339(&t).ok())
            .and_then(|t| plausible_device_time(t.with_timezone(&Utc), probed_at));

        let tracks = calls.get("/ISAPI/ContentMgmt/record/tracks");
        let (rec_status, rec_evidence) = match &tracks {
            Ok(r) if r.contains("Track") => (
                CapabilityStatus::Supported,
                "ISAPI ContentMgmt/record/tracks present".to_string(),
            ),
            Ok(_) => (
                CapabilityStatus::Unknown,
                "record/tracks returned no tracks".to_string(),
            ),
            Err(e) => (
                e.status,
                format!("record/tracks unavailable: {}", e.evidence),
            ),
        };
        let ptz = match calls.get("/ISAPI/PTZCtrl/channels") {
            Ok(_) => (
                CapabilityStatus::Partial,
                "ISAPI PTZCtrl present; untested".to_string(),
            ),
            Err(e) => (e.status, format!("PTZCtrl unavailable: {}", e.evidence)),
        };
        let rtsp_allowed = !calls.credentials_rejected();
        warnings.extend(calls.finish()?);

        // Live video of the first channel, unless the credentials were rejected above or a
        // recorder has no cameras. A saved sub stream path that stands in for a missing sub
        // stream is checked as the ISAPI sub stream again, so one turned on since is found.
        let first = channels.first().map_or(1, |c| c.index);
        let saved = ctx.known_channel(first);
        let main = stream_path(first, saved, StreamQuality::Main)?;
        let default_sub = stream_path(first, None, StreamQuality::Sub)?;
        let sub = match saved {
            Some(saved) if sub_stands_in(saved) => default_sub.clone(),
            _ => stream_path(first, saved, StreamQuality::Sub)?,
        };
        let live = if rtsp_allowed && !channels.is_empty() {
            check_live(ctx, &main, &sub, SUB_OFF)
        } else {
            LiveCheck::skipped()
        };
        if live.sub_off {
            // Only cameras not saved yet: saved ones keep their sub stream path.
            for channel in &mut channels {
                if ctx.known_channel(channel.index).is_none() {
                    channel.sub_path = Some(stream_path(channel.index, None, StreamQuality::Main)?);
                }
            }
        } else if live.sub_verified && sub == default_sub && sub != main {
            // The ISAPI sub stream answered: saved cameras get theirs back.
            for channel in &mut channels {
                if ctx.known_channel(channel.index).is_some_and(sub_stands_in) {
                    channel.sub_path = None;
                    channel.replaces_sub_path = true;
                }
            }
        }

        let [live_view, sub_stream] = live.capabilities(&main, &sub);
        let statuses = [
            live_view,
            sub_stream,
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
        warnings.extend(live.warnings);
        let mut result = ProbeResult::new(kind, probed_at);
        result.name = text(&info, "deviceName").and_then(|n| clean_reported(&n));
        result.model = text(&info, "model").and_then(|m| clean_reported(&m));
        result.firmware = firmware;
        result.serial = text(&info, "serialNumber").and_then(|s| clean_reported(&s));
        result.channels = channels;
        result.capabilities = CapabilitySet::new(records);
        result.device_time = device_time;
        result.warnings = warnings;
        result.rtsp = live.status;
        result.management_refused = !rtsp_allowed;
        result.verified_stream = live.proven;
        Ok(result)
    }

    fn live_stream(
        &self,
        ctx: &DeviceContext,
        channel: &Channel,
        quality: StreamQuality,
    ) -> VmsResult<StreamDescriptor> {
        let path = stream_path(channel.index, Some(channel), quality)?;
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
        let search_id = uuid::Uuid::new_v4().hyphenated().to_string();
        let track_id = track_or_err(channel.index, StreamQuality::Main)?;
        let mut spans = Vec::new();
        for page in 0..MAX_SEARCH_PAGES {
            let body = search_body(&search_id, track_id, range, offset, page * PAGE_SIZE)?;
            let resp = ctx.post_xml("/ISAPI/ContentMgmt/search", &body)?;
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

    fn set_clock(&self, ctx: &DeviceContext, now: DateTime<Utc>) -> VmsResult<()> {
        // The device tells its own offset and zone setting; the new time keeps both.
        let current = ctx.get("/ISAPI/System/time")?;
        let offset = text(&current.body, "localTime")
            .and_then(|t| DateTime::parse_from_rfc3339(&t).ok())
            .map(|t| *t.offset());
        let zone = text(&current.body, "timeZone");
        let local = match offset {
            Some(offset) => now
                .with_timezone(&offset)
                .format("%Y-%m-%dT%H:%M:%S%:z")
                .to_string(),
            None => crate::DeviceClock::new(ctx.clock().tz, 0)
                .to_device_local(now)
                .format("%Y-%m-%dT%H:%M:%S")
                .to_string(),
        };
        ctx.put_xml("/ISAPI/System/time", &clock_body(&local, zone.as_deref()))?;
        Ok(())
    }

    fn talk(&self, ctx: &DeviceContext, _channel: &Channel) -> VmsResult<crate::talk::TalkLine> {
        crate::talk::open_hikvision(ctx)
    }

    fn alarms(&self, ctx: &DeviceContext) -> VmsResult<crate::alarms::AlarmStream> {
        let reader = ctx.open_stream(crate::alarms::HIKVISION_PATH, crate::alarms::STREAM_TIME)?;
        Ok(crate::alarms::AlarmStream::new(
            reader,
            crate::alarms::Dialect::Hikvision,
        ))
    }

    fn reboot(&self, ctx: &DeviceContext) -> VmsResult<()> {
        ctx.put_xml("/ISAPI/System/reboot", "")?;
        Ok(())
    }

    fn ptz(
        &self,
        ctx: &DeviceContext,
        channel: &Channel,
        mv: vms_domain::PtzMove,
        start: bool,
    ) -> VmsResult<()> {
        let body = ptz_body(if start {
            mv
        } else {
            vms_domain::PtzMove::new(0, 0, 0)
        });
        ctx.put_xml(
            &format!("/ISAPI/PTZCtrl/channels/{}/continuous", channel.index),
            &body,
        )?;
        Ok(())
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
            track_or_err(channel.index, StreamQuality::Main)?,
            fmt_track_time(range.start, offset)?,
            fmt_track_time(range.end, offset)?
        );
        let mut d = StreamDescriptor::new(uri, ctx.credential, StreamQuality::Main);
        d.range = Some(range);
        Ok(d)
    }

    fn sign_in(&self, ctx: &DeviceContext) -> VmsResult<()> {
        ctx.get(DEVICE_INFO).map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::{DIGEST_ONLY, LIMITED_ACCOUNT, LIVE_PERMISSION, STOPPED_ANSWERING};
    use crate::test_support::{
        FakeDevice, Reply, SDP, closed_port, digest_challenge, digest_matches, rfc2069_matches,
    };
    use chrono::TimeZone;

    const PASSWORD: &str = "Passw0rd!";
    const CHALLENGE: &str =
        r#"Digest realm="DS-7608NI-K2", nonce="4e6f6e63653031", qop="auth", algorithm=MD5"#;
    const NVR_INFO: &str = "<DeviceInfo><deviceName>Gudang\u{202E} NVR</deviceName><model>DS-7608NI-K2</model>\
        <serialNumber>DS-7608NI-K20820201234</serialNumber><firmwareVersion>V4.30.085</firmwareVersion>\
        <firmwareReleasedDate>build 200916</firmwareReleasedDate><deviceType>NVR</deviceType></DeviceInfo>";
    const NVR_CHANNELS: &str = "<InputProxyChannelList><InputProxyChannel><id>1</id><name>Lobi</name>\
        </InputProxyChannel><InputProxyChannel><id>2</id><name>Parkir</name></InputProxyChannel></InputProxyChannelList>";
    const LOW_PRIVILEGE: &str = "<ResponseStatus><statusCode>4</statusCode><subStatusCode>lowPrivilege</subStatusCode></ResponseStatus>";
    const LOCKED: &str = "<userCheck><statusValue>401</statusValue><lockStatus>lock</lockStatus>\
        <unlockTime>600</unlockTime><retryLoginTime>0</retryLoginTime></userCheck>";

    fn device(http_port: u16, rtsp_port: u16) -> Device {
        let mut d = Device::new(SiteId::new(), "Gudang", Vendor::Hikvision, "127.0.0.1");
        d.http_port = http_port;
        d.rtsp_port = rtsp_port;
        d
    }

    fn challenge() -> Reply {
        Reply::status(401).header("WWW-Authenticate", CHALLENGE)
    }

    /// A web API; `routes` maps a path to the answer given to the right password.
    fn nvr(routes: fn(&str) -> Reply) -> FakeDevice {
        FakeDevice::http(move |req| {
            if digest_matches(req, PASSWORD) {
                routes(&req.target)
            } else {
                challenge()
            }
        })
    }

    fn healthy_routes(path: &str) -> Reply {
        match path {
            "/ISAPI/System/deviceInfo" => Reply::ok(NVR_INFO),
            "/ISAPI/ContentMgmt/InputProxy/channels" => Reply::ok(NVR_CHANNELS),
            "/ISAPI/System/time" => {
                Reply::ok("<Time><localTime>2026-12-05T08:00:00+07:00</localTime></Time>")
            }
            "/ISAPI/ContentMgmt/record/tracks" => {
                Reply::ok("<TrackList><Track><id>101</id></Track></TrackList>")
            }
            _ => Reply::status(404),
        }
    }

    /// The video port; `paths` are the streams it has.
    fn video(paths: &'static [&'static str]) -> FakeDevice {
        FakeDevice::rtsp(move |req| {
            if req.method == "OPTIONS" {
                Reply::ok("")
            } else if !rfc2069_matches(req, PASSWORD) {
                digest_challenge("")
            } else if paths.iter().any(|p| req.target.ends_with(p)) {
                Reply::ok(SDP)
            } else {
                Reply::status(404)
            }
        })
    }

    fn probe(http: &FakeDevice, rtsp_port: u16, password: &str) -> VmsResult<ProbeResult> {
        probe_saved(http, rtsp_port, password, &[])
    }

    /// [`probe`] of a device saved with the cameras `saved`.
    fn probe_saved(
        http: &FakeDevice,
        rtsp_port: u16,
        password: &str,
        saved: &[Channel],
    ) -> VmsResult<ProbeResult> {
        let device = device(http.port, rtsp_port);
        let cred = DeviceCredential::new("admin", password);
        let client = HttpClient::new(std::time::Duration::from_secs(5));
        let ctx = DeviceContext::new(&device, Some(&cred), &client).with_channels(saved);
        HikvisionAdapter.probe(&ctx)
    }

    /// Saved cameras 1 and 2, with sub stream paths as `sub` gives them.
    fn saved_cameras(sub: fn(u32) -> Option<String>) -> Vec<Channel> {
        let device = DeviceId::new();
        (1..=2)
            .map(|index| {
                let mut channel = Channel::new(device.clone(), index, "Kamera").unwrap();
                channel.sub_path_override = sub(index);
                channel
            })
            .collect()
    }

    /// Paths the video port was asked for with credentials, without host and port.
    fn described(rtsp: &FakeDevice) -> Vec<String> {
        rtsp.seen()
            .into_iter()
            .filter(|r| r.authorization.is_some())
            .map(|r| format!("/{}", r.target.splitn(4, '/').nth(3).unwrap_or_default()))
            .collect()
    }

    /// No endpoint or stream path got more than one credentialed request.
    fn assert_one_credentialed_try_per_path(device: &FakeDevice) {
        let mut paths: Vec<String> = device
            .seen()
            .into_iter()
            .filter(|r| r.authorization.is_some())
            .map(|r| r.target)
            .collect();
        let total = paths.len();
        paths.sort();
        paths.dedup();
        assert_eq!(paths.len(), total, "a path got credentials twice");
    }

    #[test]
    fn track_ids_and_time_format() {
        assert_eq!(track(1, StreamQuality::Main), Some(101));
        assert_eq!(track(12, StreamQuality::Sub), Some(1202));
        assert_eq!(
            track(u32::MAX / 100, StreamQuality::Sub),
            Some(4_294_967_202)
        );
        assert_eq!(track(u32::MAX / 100 + 1, StreamQuality::Main), None);
        assert_eq!(track(u32::MAX, StreamQuality::Main), None);
        let t = Utc.with_ymd_and_hms(2026, 12, 5, 1, 2, 3).unwrap();
        assert_eq!(fmt_track_time(t, 0).unwrap(), "20261205T010203Z");
        assert_eq!(fmt_isapi(t, 2_000).unwrap(), "2026-12-05T01:02:05Z");
        assert_eq!(parse_isapi("2026-12-05T01:02:05Z", 2_000), Some(t));
        assert!(fmt_isapi(t, i64::MAX).is_err());
        assert!(fmt_track_time(t, i64::MIN).is_err());
        assert_eq!(parse_isapi("2026-12-05T01:02:05Z", i64::MIN), None);
    }

    #[test]
    fn out_of_range_channel_is_an_error_not_a_panic() {
        let device = device(80, 554);
        let client = HttpClient::default();
        let ctx = DeviceContext::new(&device, None, &client);
        let mut channel = Channel::new(device.id.clone(), 1, "Lobi").unwrap();
        channel.index = u32::MAX;
        assert!(matches!(
            HikvisionAdapter.live_stream(&ctx, &channel, StreamQuality::Main),
            Err(VmsError::Validation(_))
        ));
        let range = TimeRange::new(Utc::now(), Utc::now() + TimeDelta::minutes(1)).unwrap();
        assert!(
            HikvisionAdapter
                .playback_stream(&ctx, &channel, range)
                .is_err()
        );
    }

    #[test]
    fn live_stream_prefers_saved_paths() {
        let device = device(80, 554);
        let client = HttpClient::default();
        let ctx = DeviceContext::new(&device, None, &client);
        let mut channel = Channel::new(device.id.clone(), 3, "Lobi").unwrap();
        let uri = |c: &Channel, q| HikvisionAdapter.live_stream(&ctx, c, q).unwrap().uri;
        assert_eq!(
            uri(&channel, StreamQuality::Main),
            "rtsp://127.0.0.1:554/Streaming/Channels/301"
        );
        assert_eq!(
            uri(&channel, StreamQuality::Sub),
            "rtsp://127.0.0.1:554/Streaming/Channels/302"
        );
        channel.live_path_override = Some("/Streaming/Channels/301".into());
        assert_eq!(
            uri(&channel, StreamQuality::Sub),
            "rtsp://127.0.0.1:554/Streaming/Channels/301"
        );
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
        let doc = "<InputProxyChannelList><InputProxyChannel><id>2</id></InputProxyChannel>\
            <InputProxyChannel><id>1</id><name> Lobi\u{200B} </name></InputProxyChannel>\
            <InputProxyChannel><id>1</id><name>Again</name></InputProxyChannel>\
            <InputProxyChannel><id>513</id></InputProxyChannel><InputProxyChannel><id>0</id>\
            </InputProxyChannel></InputProxyChannelList>";
        let ch = parse_channels(doc, "InputProxyChannel");
        assert_eq!(
            ch,
            vec![
                ProbedChannel::new(1, "Lobi"),
                ProbedChannel::new(2, "Camera 02")
            ]
        );
        assert_eq!(device_kind("NVR"), DeviceKind::Nvr);
        assert_eq!(device_kind("DVR"), DeviceKind::Dvr);
        assert_eq!(device_kind("IPCamera"), DeviceKind::IpCamera);
    }

    #[test]
    fn dvr_adds_only_ip_channels_above_the_analog_ones() {
        let analog = vec![ProbedChannel::new(1, "A1"), ProbedChannel::new(4, "A4")];
        let (merged, hidden) = merge_dvr_channels(
            analog.clone(),
            vec![ProbedChannel::new(5, "IP5"), ProbedChannel::new(6, "IP6")],
        );
        assert!(!hidden);
        let indexes: Vec<u32> = merged.iter().map(|c| c.index).collect();
        assert_eq!(indexes, [1, 4, 5, 6]);
        let (merged, hidden) = merge_dvr_channels(
            analog,
            vec![ProbedChannel::new(2, "IP2"), ProbedChannel::new(33, "IP33")],
        );
        assert!(hidden);
        assert_eq!(
            merged.iter().map(|c| c.index).collect::<Vec<_>>(),
            [1, 4, 33]
        );
        assert_eq!(merged[1].name, "A4");
        let (only_ip, hidden) = merge_dvr_channels(Vec::new(), vec![ProbedChannel::new(1, "IP1")]);
        assert!(!hidden);
        assert_eq!(only_ip.len(), 1);
    }

    #[test]
    fn dvr_probe_merges_analog_and_ip_channels() {
        let http = nvr(|path| match path {
            "/ISAPI/System/deviceInfo" => {
                Reply::ok("<DeviceInfo><deviceType>DVR</deviceType></DeviceInfo>")
            }
            "/ISAPI/System/Video/inputs/channels" => Reply::ok(
                "<VideoInputChannelList><VideoInputChannel><id>1</id><name>A1</name></VideoInputChannel>\
                 <VideoInputChannel><id>2</id><name>A2</name></VideoInputChannel></VideoInputChannelList>",
            ),
            "/ISAPI/ContentMgmt/InputProxy/channels" => Reply::ok(
                "<InputProxyChannelList><InputProxyChannel><id>2</id><name>IP2</name></InputProxyChannel>\
                 <InputProxyChannel><id>3</id><name>IP3</name></InputProxyChannel></InputProxyChannelList>",
            ),
            _ => Reply::status(404),
        });
        let rtsp = video(&["/Streaming/Channels/101", "/Streaming/Channels/102"]);
        let r = probe(&http, rtsp.port, PASSWORD).unwrap();
        assert_eq!(r.kind, DeviceKind::Dvr);
        let names: Vec<&str> = r.channels.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["A1", "A2", "IP3"]);
        assert_eq!(r.warnings, [HIDDEN_IP_CAMERAS]);
        assert_eq!(r.name, None);
        assert_one_credentialed_try_per_path(&http);
    }

    #[test]
    fn probe_reads_identity_channels_and_checks_live_video() {
        let http = nvr(healthy_routes);
        let rtsp = video(&["/Streaming/Channels/101", "/Streaming/Channels/102"]);
        let r = probe(&http, rtsp.port, PASSWORD).unwrap();
        assert_eq!(r.kind, DeviceKind::Nvr);
        assert_eq!(r.name.as_deref(), Some("Gudang NVR"));
        assert_eq!(r.model.as_deref(), Some("DS-7608NI-K2"));
        assert_eq!(r.serial.as_deref(), Some("DS-7608NI-K20820201234"));
        assert_eq!(r.firmware.as_deref(), Some("V4.30.085 build 200916"));
        assert_eq!(
            r.channels,
            [
                ProbedChannel::new(1, "Lobi"),
                ProbedChannel::new(2, "Parkir")
            ]
        );
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert_eq!(r.rtsp, RtspStatus::Verified);
        // The stream it signed in to, for video to re-prove the password on.
        assert_eq!(
            r.verified_stream,
            Some(format!(
                "rtsp://127.0.0.1:{}/Streaming/Channels/101",
                rtsp.port
            ))
        );
        assert_eq!(
            r.device_time,
            Some(Utc.with_ymd_and_hms(2026, 12, 5, 1, 0, 0).unwrap())
        );
        assert_one_credentialed_try_per_path(&http);
        assert_one_credentialed_try_per_path(&rtsp);
        assert_eq!(rtsp.credentialed(), 2);
        // The main and the sub stream are each asked on a connection of their own.
        assert_eq!(rtsp.connections(), 2);
        let live = r
            .capabilities
            .record(CapabilityKind::LiveView, None)
            .unwrap();
        assert!(live.evidence.contains("H264"), "{}", live.evidence);
        let sub = r
            .capabilities
            .record(CapabilityKind::SubStream, None)
            .unwrap();
        assert_eq!(sub.status, CapabilityStatus::Supported);
        let ptz = r.capabilities.record(CapabilityKind::Ptz, None).unwrap();
        assert_eq!(ptz.status, CapabilityStatus::Unsupported);
    }

    #[test]
    fn sign_in_reads_device_information_with_the_password_at_most_once() {
        let http = nvr(healthy_routes);
        let device = device(http.port, 554);
        let client = HttpClient::new(std::time::Duration::from_secs(5));
        for (password, problem) in [
            (PASSWORD, None),
            (
                "changed",
                Some(DeviceProblem::CredentialsRejected { tries_left: None }),
            ),
        ] {
            let before = http.credentialed();
            let cred = DeviceCredential::new("admin", password);
            let ctx = DeviceContext::new(&device, Some(&cred), &client);
            let result = HikvisionAdapter.sign_in(&ctx);
            assert_eq!(result.err().map(|e| e.device_problem()), problem);
            assert_eq!(http.credentialed(), before + 1, "{password}");
        }
        assert!(http.seen().iter().all(|r| r.target == DEVICE_INFO));
    }

    #[test]
    fn wrong_password_costs_one_attempt_and_skips_live_video() {
        let http = nvr(healthy_routes);
        let rtsp = video(&["/Streaming/Channels/101"]);
        let err = probe(&http, rtsp.port, "wrong").unwrap_err();
        assert_eq!(
            err.device_problem(),
            DeviceProblem::CredentialsRejected { tries_left: None }
        );
        assert_eq!(http.credentialed(), 1);
        assert_eq!(rtsp.connections(), 0);
    }

    #[test]
    fn secondary_rejection_warns_and_stops_every_credentialed_call() {
        let http = nvr(|path| match path {
            "/ISAPI/System/deviceInfo" => Reply::ok(NVR_INFO),
            _ => challenge(),
        });
        let rtsp = video(&["/Streaming/Channels/101"]);
        let r = probe(&http, rtsp.port, PASSWORD).unwrap();
        assert_eq!(r.warnings, [LIMITED_ACCOUNT]);
        assert_eq!(r.rtsp, RtspStatus::NotChecked);
        assert!(r.management_refused);
        assert_eq!(r.channels, [ProbedChannel::new(1, "Camera 01")]);
        // deviceInfo and the channel list, nothing after the rejection.
        assert_eq!(http.credentialed(), 2);
        assert_eq!(rtsp.connections(), 0);
        let records = r
            .capabilities
            .record(CapabilityKind::RecordingSearch, None)
            .unwrap();
        assert_eq!(records.status, CapabilityStatus::Unknown);
    }

    #[test]
    fn lockout_on_a_secondary_call_ends_the_probe() {
        let http = nvr(|path| match path {
            "/ISAPI/System/deviceInfo" => Reply::ok(NVR_INFO),
            _ => challenge().body(LOCKED),
        });
        let rtsp = video(&["/Streaming/Channels/101"]);
        let err = probe(&http, rtsp.port, PASSWORD).unwrap_err();
        assert_eq!(
            err.device_problem(),
            DeviceProblem::Locked {
                unlock_in_s: Some(600)
            }
        );
        assert_eq!(http.credentialed(), 2);
        assert_eq!(rtsp.connections(), 0);
    }

    #[test]
    fn low_privilege_warns_but_still_checks_live_video() {
        let http = nvr(|path| match path {
            "/ISAPI/System/deviceInfo" => Reply::ok(NVR_INFO),
            _ => Reply::status(403).body(LOW_PRIVILEGE),
        });
        let rtsp = video(&["/Streaming/Channels/101", "/Streaming/Channels/102"]);
        let r = probe(&http, rtsp.port, PASSWORD).unwrap();
        assert_eq!(r.warnings, [LIMITED_ACCOUNT]);
        assert_eq!(r.rtsp, RtspStatus::Verified);
        assert_eq!(http.credentialed(), 2);
    }

    #[test]
    fn a_device_that_stops_answering_keeps_what_was_read() {
        let http = nvr(|path| match path {
            "/ISAPI/System/deviceInfo" => Reply::ok(NVR_INFO),
            "/ISAPI/ContentMgmt/InputProxy/channels" => Reply::ok(NVR_CHANNELS),
            _ => Reply::Drip(
                b"HTTP/1.1 200 OK\r\n\r\n".to_vec(),
                std::time::Duration::from_secs(2),
            ),
        });
        let rtsp = video(&["/Streaming/Channels/101", "/Streaming/Channels/102"]);
        let device = device(http.port, rtsp.port);
        let cred = DeviceCredential::new("admin", PASSWORD);
        let client = HttpClient::new(std::time::Duration::from_millis(600));
        let r = HikvisionAdapter
            .probe(&DeviceContext::new(&device, Some(&cred), &client))
            .unwrap();
        assert_eq!(r.channels.len(), 2);
        assert_eq!(r.device_time, None);
        // The live video check shares the short time limit, so only the first warning is
        // certain.
        assert_eq!(
            r.warnings.first().map(String::as_str),
            Some(STOPPED_ANSWERING)
        );
        // Nothing was asked after the clock.
        assert!(http.seen().iter().all(|r| !r.target.contains("tracks")));
    }

    #[test]
    fn live_video_problems_become_warnings() {
        let http = nvr(healthy_routes);
        let port = closed_port();
        let r = probe(&http, port, PASSWORD).unwrap();
        assert_eq!(r.rtsp, RtspStatus::Unreachable);
        assert_eq!(
            r.warnings,
            [format!(
                "Video port {port} refused the connection. Live video won't work until the RTSP port is right"
            )]
        );

        let rejecting = FakeDevice::rtsp(|req| match req.method.as_str() {
            "OPTIONS" => Reply::ok(""),
            _ => digest_challenge(""),
        });
        let r = probe(&http, rejecting.port, PASSWORD).unwrap();
        assert_eq!(r.rtsp, RtspStatus::CredentialsRejected);
        assert_eq!(rejecting.credentialed(), 1);
        assert_eq!(r.warnings, [LIVE_PERMISSION]);
        assert_eq!(r.verified_stream, None);

        let basic_only = FakeDevice::rtsp(|req| match req.method.as_str() {
            "OPTIONS" => Reply::ok(""),
            _ => Reply::status(401).header("WWW-Authenticate", r#"Basic realm="cam""#),
        });
        let r = probe(&http, basic_only.port, PASSWORD).unwrap();
        assert_eq!(r.rtsp, RtspStatus::UnsupportedAuth);
        assert_eq!(r.warnings, [DIGEST_ONLY]);
        assert_eq!(basic_only.credentialed(), 0);
    }

    #[test]
    fn missing_sub_stream_uses_the_main_stream_everywhere() {
        let http = nvr(healthy_routes);
        let rtsp = video(&["/Streaming/Channels/101"]);
        let r = probe(&http, rtsp.port, PASSWORD).unwrap();
        assert_eq!(r.rtsp, RtspStatus::Verified);
        assert_eq!(r.warnings, [SUB_OFF]);
        let subs: Vec<Option<&str>> = r.channels.iter().map(|c| c.sub_path.as_deref()).collect();
        assert_eq!(
            subs,
            [
                Some("/Streaming/Channels/101"),
                Some("/Streaming/Channels/201")
            ]
        );
        assert_one_credentialed_try_per_path(&rtsp);

        // An empty first channel is no warning, and the sign-in still counts as checked, but
        // no stream was described.
        let empty = video(&[]);
        let r = probe(&http, empty.port, PASSWORD).unwrap();
        assert_eq!(r.rtsp, RtspStatus::Verified);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert_eq!(r.verified_stream, None);
        assert!(r.channels.iter().all(|c| c.sub_path.is_none()));

        // Saved cameras keep their sub stream path; only new ones get the main stream's.
        let saved = saved_cameras(|_| None);
        let r = probe_saved(&http, rtsp.port, PASSWORD, &saved[..1]).unwrap();
        assert_eq!(r.warnings, [SUB_OFF]);
        let subs: Vec<Option<&str>> = r.channels.iter().map(|c| c.sub_path.as_deref()).collect();
        assert_eq!(subs, [None, Some("/Streaming/Channels/201")]);
        assert!(r.channels.iter().all(|c| !c.replaces_sub_path));
    }

    #[test]
    fn a_sub_stream_turned_on_replaces_the_main_stream_standing_in_for_it() {
        let http = nvr(healthy_routes);
        let stand_in = saved_cameras(|index| Some(format!("/Streaming/Channels/{index}01")));

        // Still off: the sub stream is asked for again and the warning stays.
        let rtsp = video(&["/Streaming/Channels/101"]);
        let r = probe_saved(&http, rtsp.port, PASSWORD, &stand_in).unwrap();
        assert_eq!(r.rtsp, RtspStatus::Verified);
        assert_eq!(r.warnings, [SUB_OFF]);
        assert_eq!(
            described(&rtsp),
            ["/Streaming/Channels/101", "/Streaming/Channels/102"]
        );
        assert_eq!(
            r.capabilities.status(CapabilityKind::SubStream, None),
            CapabilityStatus::Unsupported
        );
        assert!(r.channels.iter().all(|c| !c.replaces_sub_path));

        // Turned on: every saved camera standing in gets the ISAPI sub stream back.
        let rtsp = video(&["/Streaming/Channels/101", "/Streaming/Channels/102"]);
        let r = probe_saved(&http, rtsp.port, PASSWORD, &stand_in).unwrap();
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert_eq!(
            r.capabilities.status(CapabilityKind::SubStream, None),
            CapabilityStatus::Supported
        );
        for channel in &r.channels {
            assert_eq!(channel.sub_path, None);
            assert!(channel.replaces_sub_path && !channel.replaces_live_path);
        }

        // A sub stream path chosen for a camera is no stand-in and stays.
        let custom = saved_cameras(|index| Some(format!("/custom/{index}")));
        let rtsp = video(&["/Streaming/Channels/101", "/custom/1"]);
        let r = probe_saved(&http, rtsp.port, PASSWORD, &custom).unwrap();
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert!(r.channels.iter().all(|c| !c.replaces_sub_path));
        assert_eq!(described(&rtsp), ["/Streaming/Channels/101", "/custom/1"]);
    }

    #[test]
    fn a_recorder_without_cameras_has_no_channels_and_no_video_check() {
        let nvr_routes = |path: &str| match path {
            "/ISAPI/System/deviceInfo" => Reply::ok(NVR_INFO),
            "/ISAPI/ContentMgmt/InputProxy/channels" => Reply::ok(
                r#"<InputProxyChannelList version="2.0" xmlns="http://www.isapi.org/ver20/XMLSchema"></InputProxyChannelList>"#,
            ),
            _ => Reply::status(404),
        };
        let rtsp = video(&["/Streaming/Channels/101", "/Streaming/Channels/102"]);
        let r = probe(&nvr(nvr_routes), rtsp.port, PASSWORD).unwrap();
        assert_eq!(r.kind, DeviceKind::Nvr);
        assert!(r.channels.is_empty(), "{:?}", r.channels);
        assert_eq!(r.rtsp, RtspStatus::NotChecked);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert_eq!(rtsp.connections(), 0);

        let dvr_routes = |path: &str| match path {
            "/ISAPI/System/deviceInfo" => {
                Reply::ok("<DeviceInfo><deviceType>DVR</deviceType></DeviceInfo>")
            }
            "/ISAPI/System/Video/inputs/channels" => Reply::ok("<VideoInputChannelList/>"),
            "/ISAPI/ContentMgmt/InputProxy/channels" => Reply::ok("<InputProxyChannelList/>"),
            _ => Reply::status(404),
        };
        let r = probe(&nvr(dvr_routes), rtsp.port, PASSWORD).unwrap();
        assert_eq!(r.kind, DeviceKind::Dvr);
        assert!(r.channels.is_empty(), "{:?}", r.channels);
        assert_eq!(rtsp.connections(), 0);

        // A camera always has its own video, and a list that can't be read isn't empty.
        let camera_routes = |path: &str| match path {
            "/ISAPI/System/deviceInfo" => {
                Reply::ok("<DeviceInfo><deviceType>IPCamera</deviceType></DeviceInfo>")
            }
            "/ISAPI/System/Video/inputs/channels" => Reply::ok("<VideoInputChannelList/>"),
            _ => Reply::status(404),
        };
        let r = probe(&nvr(camera_routes), rtsp.port, PASSWORD).unwrap();
        assert_eq!(r.channels, [ProbedChannel::new(1, "Camera 01")]);
        assert_eq!(r.rtsp, RtspStatus::Verified);
        let unreadable = |path: &str| match path {
            "/ISAPI/System/deviceInfo" => Reply::ok(NVR_INFO),
            "/ISAPI/ContentMgmt/InputProxy/channels" => Reply::ok("<html>busy</html>"),
            _ => Reply::status(404),
        };
        let r = probe(&nvr(unreadable), rtsp.port, PASSWORD).unwrap();
        assert_eq!(r.channels, [ProbedChannel::new(1, "Camera 01")]);
    }

    #[test]
    fn dahua_device_is_detected_before_credentials() {
        let http = FakeDevice::http(|_| {
            Reply::status(401).header(
                "WWW-Authenticate",
                r#"Digest realm="Login to 6J0A1B2PAZ12345", qop="auth", nonce="123", opaque="abc""#,
            )
        });
        let err = probe(&http, 554, PASSWORD).unwrap_err();
        assert_eq!(
            err.device_problem(),
            DeviceProblem::WrongBrand {
                detected: Some(Vendor::Dahua)
            }
        );
        assert_eq!(http.credentialed(), 0);
    }

    #[test]
    fn non_isapi_answer_is_api_unavailable() {
        let http = FakeDevice::http(|_| Reply::ok("<html>router</html>"));
        let err = probe(&http, 554, PASSWORD).unwrap_err();
        assert_eq!(err.device_problem(), DeviceProblem::ApiUnavailable);
    }

    #[test]
    fn ptz_body_carries_a_speed_per_axis_and_zeros_to_stop() {
        let body = ptz_body(vms_domain::PtzMove::new(-1, 0, 1));
        assert!(body.contains("<pan>-50</pan><tilt>0</tilt><zoom>50</zoom>"));
        let stop = ptz_body(vms_domain::PtzMove::new(0, 0, 0));
        assert!(stop.contains("<pan>0</pan><tilt>0</tilt><zoom>0</zoom>"));
    }

    #[test]
    fn clock_body_sets_manual_time_and_keeps_the_zone() {
        let body = clock_body("2026-12-08T14:00:00+07:00", Some("CST-7:00:00"));
        assert!(body.contains("<timeMode>manual</timeMode>"));
        assert!(body.contains("<localTime>2026-12-08T14:00:00+07:00</localTime>"));
        assert!(body.contains("<timeZone>CST-7:00:00</timeZone>"));
        assert!(!clock_body("2026-12-08T14:00:00", None).contains("timeZone"));
    }
}
