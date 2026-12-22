//! Dahua HTTP CGI adapter (NVR/XVR/IP camera).
//!
//! Live: `/cam/realmonitor?channel=N&subtype=0|1`.
//! Playback: `/cam/playback?channel=N&subtype=0&starttime=YYYY_MM_DD_HH_MM_SS&endtime=..`
//! (device-local wall time). Search: `mediaFileFind.cgi` create/findFile/findNextFile/
//! close/destroy, paged and bounded; the finder is always destroyed.
//!
//! The probe reads the device type (required), then identity, channels, clock and
//! capabilities as optional calls, then checks live video of the first named channel over
//! RTSP.

use crate::probe::{
    LiveCheck, OptionalCalls, check_live, clean_reported, midpoint_since, plausible_device_time,
};
use crate::*;
use chrono::{NaiveDateTime, Utc};

pub struct DahuaAdapter;

/// The probe's first request: an account that passed a connection check may make it.
const DEVICE_TYPE: &str = "/cgi-bin/magicBox.cgi?action=getDeviceType";
const MAX_SEARCH_PAGES: usize = 50;
const PAGE_SIZE: usize = 100;
pub(crate) const EXTRA_STREAM_OFF: &str =
    "The sub stream is off. Cameras use the main stream. Turn on Extra stream 1 on the device";
const FINDER: &str = "/cgi-bin/mediaFileFind.cgi";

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

/// The device class of a `getDeviceClass` answer: `class=`, or `type=` on older firmware.
pub(crate) fn device_class(body: &str) -> Option<&str> {
    kv_get(body, "class").or_else(|| kv_get(body, "type"))
}

/// Channels of a `ChannelTitle` config, sorted by index, and the first channel the device
/// gave a title (empty slots of a recorder have none). Indexes outside 1..=512 and
/// repeated ones are skipped; untitled channels are called "Channel N".
pub(crate) fn parse_channel_titles(body: &str) -> (Vec<ProbedChannel>, Option<u32>) {
    let mut out: Vec<(ProbedChannel, bool)> = Vec::new();
    for (key, value) in kv(body) {
        let Some(index) = key
            .strip_prefix("table.ChannelTitle[")
            .and_then(|rest| rest.strip_suffix("].Name"))
            .and_then(|i| i.parse::<u32>().ok())
            .and_then(|i| i.checked_add(1))
            .filter(|i| (1..=MAX_CHANNEL_INDEX).contains(i))
        else {
            continue;
        };
        if out.iter().any(|(c, _)| c.index == index) {
            continue;
        }
        let title = clean_reported(value);
        let titled = title.is_some();
        let name = title.unwrap_or_else(|| format!("Channel {index}"));
        out.push((ProbedChannel::new(index, name), titled));
    }
    out.sort_by_key(|(c, _)| c.index);
    let first_titled = out.iter().find(|(_, titled)| *titled).map(|(c, _)| c.index);
    (out.into_iter().map(|(c, _)| c).collect(), first_titled)
}

/// RTSP path of a channel's stream: the saved override, else the CGI default.
pub(crate) fn stream_path(index: u32, saved: Option<&Channel>, quality: StreamQuality) -> String {
    match saved.and_then(|c| require_channel_override(c, quality)) {
        Some(p) => p.to_string(),
        None => format!(
            "/cam/realmonitor?channel={index}&subtype={}",
            if quality == StreamQuality::Main { 0 } else { 1 }
        ),
    }
}

/// Whether a saved channel's sub stream path is the main stream standing in for a missing
/// sub stream, as a probe sets it: the CGI main stream path, with no main path of its own.
fn sub_stands_in(channel: &Channel) -> bool {
    channel.live_path_override.is_none()
        && channel.sub_path_override.as_deref()
            == Some(stream_path(channel.index, None, StreamQuality::Main).as_str())
}

/// The finder object id of a `factory.create` answer. Only plain ids are accepted, since
/// the id goes back into request URLs.
fn finder_id(body: &str) -> Option<&str> {
    kv_get(body, "result")
        .filter(|id| id.len() <= 32 && id.chars().all(|c| c.is_ascii_alphanumeric()))
}

/// Speed of a PTZ move, out of ptz.cgi's 8.
const PTZ_SPEED: u8 = 4;

/// The code of the move `mv` with its vertical and horizontal speed, the same for
/// `ptz.cgi` and the remote call `ptz.start`. Zoom wins over pan and tilt. `None` for a
/// move that goes nowhere.
pub(crate) fn ptz_code(mv: vms_domain::PtzMove) -> Option<(&'static str, u8, u8)> {
    Some(match (mv.zoom, mv.pan, mv.tilt) {
        (1, _, _) => ("ZoomTele", 0, PTZ_SPEED),
        (-1, _, _) => ("ZoomWide", 0, PTZ_SPEED),
        (_, -1, 0) => ("Left", 0, PTZ_SPEED),
        (_, 1, 0) => ("Right", 0, PTZ_SPEED),
        (_, 0, 1) => ("Up", 0, PTZ_SPEED),
        (_, 0, -1) => ("Down", 0, PTZ_SPEED),
        (_, -1, 1) => ("LeftUp", PTZ_SPEED, PTZ_SPEED),
        (_, 1, 1) => ("RightUp", PTZ_SPEED, PTZ_SPEED),
        (_, -1, -1) => ("LeftDown", PTZ_SPEED, PTZ_SPEED),
        (_, 1, -1) => ("RightDown", PTZ_SPEED, PTZ_SPEED),
        _ => return None,
    })
}

/// Query of `ptz.cgi` that starts or stops `mv` on `channel`; a stop names the same code
/// as its start. `None` for a move that goes nowhere.
pub(crate) fn ptz_query(channel: u32, mv: vms_domain::PtzMove, start: bool) -> Option<String> {
    let (code, vertical, horizontal) = ptz_code(mv)?;
    let action = if start { "start" } else { "stop" };
    Some(format!(
        "action={action}&channel={channel}&code={code}&arg1={vertical}&arg2={horizontal}&arg3=0"
    ))
}

impl VendorAdapter for DahuaAdapter {
    fn vendor(&self) -> Vendor {
        Vendor::Dahua
    }

    fn probe(&self, ctx: &DeviceContext) -> VmsResult<ProbeResult> {
        let type_body = ctx.get(DEVICE_TYPE)?.body;
        let Some(model) = kv_get(&type_body, "type").and_then(clean_reported) else {
            return Err(VmsError::device(
                DeviceProblem::ApiUnavailable,
                "the web port answered, but not with Dahua device information",
            ));
        };
        let mut calls = OptionalCalls::new(ctx);
        let mut field = |path: &str, key: &str| {
            calls
                .get(path)
                .ok()
                .and_then(|body| kv_get(&body, key).and_then(clean_reported))
        };
        let firmware = field("/cgi-bin/magicBox.cgi?action=getSoftwareVersion", "version");
        let serial = field("/cgi-bin/magicBox.cgi?action=getSerialNo", "sn");
        let name = field("/cgi-bin/magicBox.cgi?action=getMachineName", "name");
        let class = calls
            .get("/cgi-bin/magicBox.cgi?action=getDeviceClass")
            .ok()
            .and_then(|body| device_class(&body).map(str::to_string));
        let kind = device_kind(class.as_deref().unwrap_or(&model));
        let titles = calls
            .get("/cgi-bin/configManager.cgi?action=getConfig&name=ChannelTitle")
            .ok();
        // An empty config, or one with channel titles, lists the channels; an error text
        // doesn't.
        let listed = titles
            .as_deref()
            .is_some_and(|body| body.trim().is_empty() || body.contains("table.ChannelTitle["));
        let (mut channels, titled) = titles
            .map(|body| parse_channel_titles(&body))
            .unwrap_or_default();
        // A recorder that answered without channels has no cameras yet; anything else gets
        // one channel when none could be read.
        let recorder = matches!(kind, DeviceKind::Nvr | DeviceKind::Dvr);
        if channels.is_empty() && !(recorder && listed) {
            channels.push(ProbedChannel::new(1, "Channel 1"));
        }

        // Measure against the raw device clock, not one already corrected by a stored offset.
        let clock = DeviceClock::new(ctx.clock().tz, 0);
        let before = Utc::now();
        let time = calls.get("/cgi-bin/global.cgi?action=getCurrentTime");
        let probed_at = midpoint_since(before);
        let device_time = time
            .ok()
            .and_then(|body| kv_get(&body, "result").and_then(|t| parse_local(&clock, t)))
            .and_then(|t| plausible_device_time(t, probed_at));

        let (rec_status, rec_evidence) = match calls.get(&format!("{FINDER}?action=factory.create"))
        {
            Ok(body) => match finder_id(&body) {
                Some(id) => {
                    // Only frees the finder again; its answer doesn't matter.
                    let _ = calls.get(&format!("{FINDER}?action=destroy&object={id}"));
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
                e.status,
                format!("mediaFileFind unavailable: {}", e.evidence),
            ),
        };
        let ptz = match calls.get("/cgi-bin/ptz.cgi?action=getCurrentProtocolCaps&channel=1") {
            Ok(_) => (
                CapabilityStatus::Partial,
                "ptz.cgi caps present; untested".to_string(),
            ),
            Err(e) => (e.status, format!("ptz.cgi unavailable: {}", e.evidence)),
        };
        let rtsp_allowed = !calls.credentials_rejected();
        let mut warnings = calls.finish()?;

        // Live video of the first named channel (empty recorder slots have no name), unless
        // a recorder has no cameras. A saved sub stream path that stands in for a missing sub
        // stream is checked as the CGI sub stream again, so one turned on since is found.
        let first = titled
            .or_else(|| channels.first().map(|c| c.index))
            .unwrap_or(1);
        let saved = ctx.known_channel(first);
        let main = stream_path(first, saved, StreamQuality::Main);
        let default_sub = stream_path(first, None, StreamQuality::Sub);
        let sub = match saved {
            Some(saved) if sub_stands_in(saved) => default_sub.clone(),
            _ => stream_path(first, saved, StreamQuality::Sub),
        };
        let live = if rtsp_allowed && !channels.is_empty() {
            check_live(ctx, &main, &sub, EXTRA_STREAM_OFF)
        } else {
            LiveCheck::skipped()
        };
        if live.sub_off {
            // Only cameras not saved yet: saved ones keep their sub stream path.
            for channel in &mut channels {
                if ctx.known_channel(channel.index).is_none() {
                    channel.sub_path = Some(stream_path(channel.index, None, StreamQuality::Main));
                }
            }
        } else if live.sub_verified && sub == default_sub && sub != main {
            // The CGI sub stream answered: saved cameras get theirs back.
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
        warnings.extend(live.warnings);
        let mut result = ProbeResult::new(kind, probed_at);
        result.name = name;
        result.model = Some(model);
        result.firmware = firmware;
        result.serial = serial;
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
        let path = stream_path(channel.index, Some(channel), quality);
        Ok(StreamDescriptor::new(
            format!("{}{path}", ctx.rtsp_base()),
            ctx.credential,
            quality,
        ))
    }

    fn set_clock(&self, ctx: &DeviceContext, now: chrono::DateTime<Utc>) -> VmsResult<()> {
        let clock = DeviceClock::new(ctx.clock().tz, 0);
        let resp = ctx.get(&format!(
            "/cgi-bin/global.cgi?action=setCurrentTime&time={}",
            fmt_cgi_time(&clock, now)
        ))?;
        if resp.body.trim().eq_ignore_ascii_case("OK") {
            Ok(())
        } else {
            Err(VmsError::Protocol(
                "the device didn't accept the time".into(),
            ))
        }
    }

    fn talk(&self, ctx: &DeviceContext, channel: &Channel) -> VmsResult<crate::talk::TalkLine> {
        crate::talk::open_dahua(ctx, channel)
    }

    fn alarms(&self, ctx: &DeviceContext) -> VmsResult<crate::alarms::AlarmStream> {
        let reader = ctx.open_stream(crate::alarms::DAHUA_PATH, crate::alarms::STREAM_TIME)?;
        Ok(crate::alarms::AlarmStream::new(
            reader,
            crate::alarms::Dialect::Dahua,
        ))
    }

    fn reboot(&self, ctx: &DeviceContext) -> VmsResult<()> {
        ctx.get("/cgi-bin/magicBox.cgi?action=reboot")?;
        Ok(())
    }

    fn ptz(
        &self,
        ctx: &DeviceContext,
        channel: &Channel,
        mv: vms_domain::PtzMove,
        start: bool,
    ) -> VmsResult<()> {
        let query = ptz_query(channel.index, mv, start)
            .ok_or_else(|| VmsError::Validation("a PTZ move needs a direction".into()))?;
        let resp = ctx.get(&format!("/cgi-bin/ptz.cgi?{query}"))?;
        if resp.body.trim().eq_ignore_ascii_case("OK") {
            Ok(())
        } else {
            Err(VmsError::Protocol(
                "the device didn't accept the PTZ move".into(),
            ))
        }
    }

    fn search_recordings(
        &self,
        ctx: &DeviceContext,
        channel: &Channel,
        range: TimeRange,
    ) -> VmsResult<Vec<RecordingSpan>> {
        let get = |q: String| ctx.get(&format!("{FINDER}?{q}"));
        let created = get("action=factory.create".into())?;
        let id = finder_id(&created.body)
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
        if result.as_ref().err().is_none_or(|e| !skip_cleanup(e))
            && get(format!("action=close&object={id}"))
                .err()
                .is_none_or(|e| !skip_cleanup(&e))
        {
            let _ = get(format!("action=destroy&object={id}"));
        }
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

    fn sign_in(&self, ctx: &DeviceContext) -> VmsResult<()> {
        ctx.get(DEVICE_TYPE).map(drop)
    }
}

fn skip_cleanup(e: &VmsError) -> bool {
    matches!(
        e.device_problem(),
        DeviceProblem::CredentialsRejected { .. }
            | DeviceProblem::Locked { .. }
            | DeviceProblem::UnsupportedAuth
            | DeviceProblem::Unreachable
            | DeviceProblem::Refused
            | DeviceProblem::Tls
            | DeviceProblem::NameNotFound
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::{LIMITED_ACCOUNT, LIVE_PERMISSION};
    use crate::test_support::{
        FakeDevice, Reply, SDP, digest_challenge, digest_matches, rfc2069_matches,
    };
    use chrono::TimeZone;

    const PASSWORD: &str = "Passw0rd!";
    const CHALLENGE: &str =
        r#"Digest realm="Login to 6J0A1B2PAZ12345", qop="auth", nonce="1234567", opaque="abc""#;
    const TITLES: &str = "table.ChannelTitle[0].Name=\r\ntable.ChannelTitle[1].Name=Gudang\r\n\
        table.ChannelTitle[2].Name=Gerbang\u{202E}\r\ntable.ChannelTitle[3].Name=\r\n";

    fn jakarta() -> DeviceClock {
        DeviceClock::new(parse_timezone("Asia/Jakarta").unwrap(), 0)
    }

    fn challenge() -> Reply {
        Reply::status(401).header("WWW-Authenticate", CHALLENGE)
    }

    /// A Dahua web API; `routes` maps path and query to the answer for the right password.
    fn recorder(routes: fn(&str) -> Reply) -> FakeDevice {
        FakeDevice::http(move |req| {
            if digest_matches(req, PASSWORD) {
                routes(&req.target)
            } else {
                challenge()
            }
        })
    }

    fn healthy_routes(target: &str) -> Reply {
        let action = target.split_once('?').map_or("", |(_, q)| q);
        match action {
            "action=getDeviceType" => Reply::ok("type=DHI-NVR4104HS-4KS2\r\n"),
            "action=getSoftwareVersion" => {
                Reply::ok("version=4.001.0000000.3,build:2022-03-10\r\n")
            }
            "action=getSerialNo" => Reply::ok("sn=6J0A1B2PAZ12345\r\n"),
            "action=getMachineName" => Reply::ok("name=Gudang Timur\r\n"),
            "action=getDeviceClass" => Reply::ok("class=NVR\r\n"),
            "action=getConfig&name=ChannelTitle" => Reply::ok(TITLES),
            "action=getCurrentTime" => Reply::ok("result=2026-12-05 08:00:00\r\n"),
            "action=factory.create" => Reply::ok("result=08137\r\n"),
            "action=destroy&object=08137" => Reply::ok("OK\r\n"),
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
                Reply::status(400)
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
        let mut device = Device::new(SiteId::new(), "Gudang", Vendor::Dahua, "127.0.0.1");
        device.http_port = http.port;
        device.rtsp_port = rtsp_port;
        device.timezone = Some("Asia/Jakarta".into());
        let cred = DeviceCredential::new("admin", password);
        let client = HttpClient::new(std::time::Duration::from_secs(5));
        let ctx = DeviceContext::new(&device, Some(&cred), &client).with_channels(saved);
        DahuaAdapter.probe(&ctx)
    }

    #[test]
    fn sign_in_reads_the_device_type_with_the_password_at_most_once() {
        let http = recorder(healthy_routes);
        let mut device = Device::new(SiteId::new(), "Gudang", Vendor::Dahua, "127.0.0.1");
        device.http_port = http.port;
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
            let result = DahuaAdapter.sign_in(&ctx);
            assert_eq!(result.err().map(|e| e.device_problem()), problem);
            assert_eq!(http.credentialed(), before + 1, "{password}");
        }
        assert!(http.seen().iter().all(|r| r.target == DEVICE_TYPE));
    }

    /// No request target got more than one credentialed request.
    fn assert_one_credentialed_try_per_target(device: &FakeDevice) {
        let mut targets: Vec<String> = device
            .seen()
            .into_iter()
            .filter(|r| r.authorization.is_some())
            .map(|r| r.target)
            .collect();
        let total = targets.len();
        targets.sort();
        targets.dedup();
        assert_eq!(targets.len(), total, "a target got credentials twice");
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
        let (channels, titled) = parse_channel_titles(TITLES);
        assert_eq!(
            channels,
            [
                ProbedChannel::new(1, "Channel 1"),
                ProbedChannel::new(2, "Gudang"),
                ProbedChannel::new(3, "Gerbang"),
                ProbedChannel::new(4, "Channel 4"),
            ]
        );
        assert_eq!(titled, Some(2));
        let odd = "table.ChannelTitle[4294967295].Name=Overflow\r\ntable.ChannelTitle[512].Name=Too far\r\n\
            table.ChannelTitle[x].Name=Bad\r\ntable.ChannelTitle[0].Name=Lobi\r\n\
            table.ChannelTitle[0].Name=Again\r\ntable.ChannelTitle[1].Other=1\r\n";
        let (channels, titled) = parse_channel_titles(odd);
        assert_eq!(channels, [ProbedChannel::new(1, "Lobi")]);
        assert_eq!(titled, Some(1));
        assert_eq!(parse_channel_titles(""), (Vec::new(), None));
    }

    #[test]
    fn device_class_decides_the_kind() {
        assert_eq!(device_class("class=HDVR\r\n"), Some("HDVR"));
        assert_eq!(device_class("type=IPC\r\n"), Some("IPC"));
        assert_eq!(device_class("type=IPC\r\nclass=NVR\r\n"), Some("NVR"));
        assert_eq!(device_class("class=\r\n"), None);
        assert_eq!(device_kind("HDVR"), DeviceKind::Dvr);
        assert_eq!(device_kind("NVR"), DeviceKind::Nvr);
        assert_eq!(device_kind("XVR"), DeviceKind::Dvr);
        assert_eq!(device_kind("IPC"), DeviceKind::IpCamera);
        assert_eq!(device_kind("VTO"), DeviceKind::Unknown);
    }

    #[test]
    fn finder_ids_must_be_plain() {
        assert_eq!(finder_id("result=08137\r\n"), Some("08137"));
        assert_eq!(finder_id("result=1&action=x\r\n"), None);
        assert_eq!(finder_id("result=\r\n"), None);
    }

    #[test]
    fn live_stream_uses_saved_paths_first() {
        let device = Device::new(SiteId::new(), "Gudang", Vendor::Dahua, "127.0.0.1");
        let client = HttpClient::default();
        let ctx = DeviceContext::new(&device, None, &client);
        let mut channel = Channel::new(device.id.clone(), 2, "Gudang").unwrap();
        let uri = |c: &Channel, q| DahuaAdapter.live_stream(&ctx, c, q).unwrap().uri;
        assert_eq!(
            uri(&channel, StreamQuality::Sub),
            "rtsp://127.0.0.1:554/cam/realmonitor?channel=2&subtype=1"
        );
        channel.sub_path_override = Some("/cam/realmonitor?channel=2&subtype=0".into());
        assert_eq!(
            uri(&channel, StreamQuality::Sub),
            "rtsp://127.0.0.1:554/cam/realmonitor?channel=2&subtype=0"
        );
    }

    #[test]
    fn probe_reads_identity_and_checks_the_first_named_channel() {
        let http = recorder(healthy_routes);
        let rtsp = video(&[
            "/cam/realmonitor?channel=2&subtype=0",
            "/cam/realmonitor?channel=2&subtype=1",
        ]);
        let r = probe(&http, rtsp.port, PASSWORD).unwrap();
        assert_eq!(r.kind, DeviceKind::Nvr);
        assert_eq!(r.name.as_deref(), Some("Gudang Timur"));
        assert_eq!(r.model.as_deref(), Some("DHI-NVR4104HS-4KS2"));
        assert_eq!(r.serial.as_deref(), Some("6J0A1B2PAZ12345"));
        assert_eq!(r.channels.len(), 4);
        assert_eq!(r.channels[1].name, "Gudang");
        assert_eq!(r.rtsp, RtspStatus::Verified);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert_eq!(
            r.device_time,
            Some(Utc.with_ymd_and_hms(2026, 12, 5, 1, 0, 0).unwrap())
        );
        let search = r
            .capabilities
            .record(CapabilityKind::RecordingSearch, None)
            .unwrap();
        assert_eq!(search.status, CapabilityStatus::Supported);
        assert_one_credentialed_try_per_target(&http);
        assert_one_credentialed_try_per_target(&rtsp);
        // The main and the sub stream are each asked on a connection of their own.
        assert_eq!(rtsp.connections(), 2);
        assert!(
            http.seen()
                .iter()
                .any(|r| r.target.ends_with("destroy&object=08137"))
        );
    }

    #[test]
    fn extra_stream_off_uses_the_main_stream() {
        let http = recorder(healthy_routes);
        let rtsp = video(&["/cam/realmonitor?channel=2&subtype=0"]);
        let r = probe(&http, rtsp.port, PASSWORD).unwrap();
        assert_eq!(r.rtsp, RtspStatus::Verified);
        assert_eq!(r.warnings, [EXTRA_STREAM_OFF]);
        assert_eq!(
            r.channels[3].sub_path.as_deref(),
            Some("/cam/realmonitor?channel=4&subtype=0")
        );
    }

    #[test]
    fn extra_stream_turned_on_replaces_the_main_stream_standing_in_for_it() {
        let http = recorder(healthy_routes);
        let device = DeviceId::new();
        let saved: Vec<Channel> = (1..=4)
            .map(|index| {
                let mut channel = Channel::new(device.clone(), index, "Kamera").unwrap();
                channel.sub_path_override =
                    Some(format!("/cam/realmonitor?channel={index}&subtype=0"));
                channel
            })
            .collect();

        // Still off: the sub stream of the checked channel is asked for again.
        let rtsp = video(&["/cam/realmonitor?channel=2&subtype=0"]);
        let r = probe_saved(&http, rtsp.port, PASSWORD, &saved).unwrap();
        assert_eq!(r.warnings, [EXTRA_STREAM_OFF]);
        assert!(r.channels.iter().all(|c| !c.replaces_sub_path));
        assert!(
            r.channels.iter().all(|c| c.sub_path.is_none()),
            "saved ones"
        );
        assert_eq!(rtsp.credentialed(), 2);

        let rtsp = video(&[
            "/cam/realmonitor?channel=2&subtype=0",
            "/cam/realmonitor?channel=2&subtype=1",
        ]);
        let r = probe_saved(&http, rtsp.port, PASSWORD, &saved).unwrap();
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert_eq!(r.channels.len(), 4);
        for channel in &r.channels {
            assert_eq!(channel.sub_path, None);
            assert!(channel.replaces_sub_path);
        }
    }

    #[test]
    fn a_recorder_without_channels_has_none_and_no_video_check() {
        let empty_nvr = recorder(|target| {
            if target.ends_with("action=getConfig&name=ChannelTitle") {
                Reply::ok("")
            } else {
                healthy_routes(target)
            }
        });
        let rtsp = video(&["/cam/realmonitor?channel=1&subtype=0"]);
        let r = probe(&empty_nvr, rtsp.port, PASSWORD).unwrap();
        assert_eq!(r.kind, DeviceKind::Nvr);
        assert!(r.channels.is_empty(), "{:?}", r.channels);
        assert_eq!(r.rtsp, RtspStatus::NotChecked);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert_eq!(rtsp.connections(), 0);

        // An error text instead of the titles lists nothing: the recorder's first channel
        // is checked, as before.
        let erring = recorder(|target| {
            if target.ends_with("action=getConfig&name=ChannelTitle") {
                Reply::ok("Error\r\nBad Request!\r\n")
            } else {
                healthy_routes(target)
            }
        });
        let rtsp = video(&[
            "/cam/realmonitor?channel=1&subtype=0",
            "/cam/realmonitor?channel=1&subtype=1",
        ]);
        let r = probe(&erring, rtsp.port, PASSWORD).unwrap();
        assert_eq!(r.kind, DeviceKind::Nvr);
        assert_eq!(r.channels, [ProbedChannel::new(1, "Channel 1")]);
        assert_eq!(r.rtsp, RtspStatus::Verified);

        // A camera has its own video even when it lists no titles.
        let camera = recorder(
            |target| match target.split_once('?').map_or("", |(_, q)| q) {
                "action=getDeviceType" => Reply::ok("type=IPC-HDW2431T-AS\r\n"),
                "action=getConfig&name=ChannelTitle" => Reply::ok(""),
                _ => Reply::status(404),
            },
        );
        let rtsp = video(&[
            "/cam/realmonitor?channel=1&subtype=0",
            "/cam/realmonitor?channel=1&subtype=1",
        ]);
        let r = probe(&camera, rtsp.port, PASSWORD).unwrap();
        assert_eq!(r.kind, DeviceKind::IpCamera);
        assert_eq!(r.channels, [ProbedChannel::new(1, "Channel 1")]);
        assert_eq!(r.rtsp, RtspStatus::Verified);
    }

    #[test]
    fn wrong_password_costs_one_attempt() {
        let http = recorder(healthy_routes);
        let rtsp = video(&[]);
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
        let http = recorder(|target| {
            if target.ends_with("action=getDeviceType") {
                Reply::ok("type=IPC-HDW2431T-AS\r\n")
            } else {
                challenge()
            }
        });
        let rtsp = video(&[]);
        let r = probe(&http, rtsp.port, PASSWORD).unwrap();
        assert_eq!(r.kind, DeviceKind::IpCamera);
        assert_eq!(r.warnings, [LIMITED_ACCOUNT]);
        assert_eq!(r.rtsp, RtspStatus::NotChecked);
        assert!(r.management_refused);
        assert_eq!(r.channels, [ProbedChannel::new(1, "Channel 1")]);
        assert_eq!(http.credentialed(), 2);
        assert_eq!(rtsp.connections(), 0);
    }

    #[test]
    fn live_video_rejection_is_a_warning() {
        let http = recorder(healthy_routes);
        let rtsp = FakeDevice::rtsp(|req| match req.method.as_str() {
            "OPTIONS" => Reply::ok(""),
            _ => digest_challenge(""),
        });
        let r = probe(&http, rtsp.port, PASSWORD).unwrap();
        assert_eq!(r.rtsp, RtspStatus::CredentialsRejected);
        assert_eq!(r.warnings, [LIVE_PERMISSION]);
        assert_eq!(rtsp.credentialed(), 1);
    }

    #[test]
    fn a_web_page_without_cgi_is_api_unavailable() {
        let http = FakeDevice::http(|_| Reply::ok("<html>router</html>"));
        let err = probe(&http, 554, PASSWORD).unwrap_err();
        assert_eq!(err.device_problem(), DeviceProblem::ApiUnavailable);
        let http = FakeDevice::http(|_| Reply::status(404));
        let err = probe(&http, 554, PASSWORD).unwrap_err();
        assert_eq!(err.device_problem(), DeviceProblem::ApiUnavailable);
    }

    #[test]
    fn search_skips_close_and_destroy_when_find_file_refuses_password() {
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let log = seen.clone();
        let http = FakeDevice::http(move |req| {
            log.lock().unwrap().push(req.target.clone());
            if req.authorization.is_none() {
                return digest_challenge(CHALLENGE);
            }
            if req.target.contains("action=factory.create") {
                Reply::ok("result=1\r\n")
            } else {
                digest_challenge(CHALLENGE)
            }
        });
        let client = HttpClient::new(Duration::from_secs(2));
        let mut device = Device::new(SiteId::new(), "Dahua", Vendor::Dahua, "127.0.0.1");
        device.http_port = http.port;
        let cred = DeviceCredential::new("admin", PASSWORD);
        let ctx = DeviceContext::new(&device, Some(&cred), &client);
        let ch = Channel::new(device.id.clone(), 1, "Cam 1").unwrap();
        let end = Utc::now();
        let range = TimeRange::new(end - chrono::TimeDelta::minutes(10), end).unwrap();
        let err = DahuaAdapter
            .search_recordings(&ctx, &ch, range)
            .unwrap_err();
        assert_eq!(
            err.device_problem(),
            DeviceProblem::CredentialsRejected { tries_left: None }
        );
        assert_eq!(http.credentialed(), 2, "factory.create and findFile only");
        let targets = seen.lock().unwrap();
        assert!(
            !targets.iter().any(|t| t.contains("action=close")),
            "{targets:?}"
        );
        assert!(
            !targets.iter().any(|t| t.contains("action=destroy")),
            "{targets:?}"
        );
    }

    #[test]
    fn ptz_queries_name_the_code_for_start_and_stop() {
        use vms_domain::PtzMove;
        assert_eq!(
            ptz_query(3, PtzMove::LEFT, true).unwrap(),
            "action=start&channel=3&code=Left&arg1=0&arg2=4&arg3=0"
        );
        assert_eq!(
            ptz_query(3, PtzMove::LEFT, false).unwrap(),
            "action=stop&channel=3&code=Left&arg1=0&arg2=4&arg3=0"
        );
        assert!(
            ptz_query(1, PtzMove::new(1, 1, 0), true)
                .unwrap()
                .contains("code=RightUp&arg1=4&arg2=4")
        );
        assert!(
            ptz_query(1, PtzMove::ZOOM_IN, true)
                .unwrap()
                .contains("code=ZoomTele")
        );
        assert!(ptz_query(1, PtzMove::new(0, 0, 0), true).is_none());
    }
}
