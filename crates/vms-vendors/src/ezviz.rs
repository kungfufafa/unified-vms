//! EZVIZ adapter.
//!
//! EZVIZ consumer devices are cloud-first. Local live view works only when RTSP is enabled
//! on the device (EZVIZ app) and uses the device verification code as password. Recording
//! search, replay and export require the EZVIZ Open Platform integration, which is not
//! configured, so they return `UnsupportedCapability` (PRD §6.3).
//!
//! The probe is the live video check itself: over one RTSP connection it looks for the
//! stream paths EZVIZ firmware uses, the saved ones first.

use crate::probe::{LiveCheck, clean_reported, stream_missing};
use crate::rtsp::{RtspCheck, RtspSession};
use crate::*;
use chrono::Utc;
use vms_security::redact_text;

pub struct EzvizAdapter;

const CLOUD: &str = "requires EZVIZ Open Platform (cloud) integration, not configured";
const SUB_OFF: &str = "The sub stream is off. The camera uses the main stream";
/// Main stream paths of EZVIZ firmware, newest first.
const MAIN_PATHS: [&str; 3] = [
    "/ch1/main",
    "/Streaming/Channels/101",
    "/h264/ch1/main/av_stream",
];
/// The sub stream paths that go with [`MAIN_PATHS`], in the same order.
const SUB_PATHS: [&str; 3] = [
    "/ch1/sub",
    "/Streaming/Channels/102",
    "/h264/ch1/sub/av_stream",
];

/// Paths to try, in order and each once: `first` ones, then `known`, leaving out `skip`.
fn candidates<'p>(first: &[Option<&'p str>], known: &[&'p str], skip: &[&str]) -> Vec<&'p str> {
    let mut out: Vec<&str> = Vec::new();
    for path in first.iter().flatten().copied().chain(known.iter().copied()) {
        if !skip.contains(&path) && !out.contains(&path) {
            out.push(path);
        }
    }
    out
}

/// The position in `paths` of the first one that describes a stream, moving on only when a
/// path doesn't exist. Any other failure ends the search at once; `StreamNotFound` means no
/// path exists.
fn first_stream(session: &mut RtspSession, paths: &[&str]) -> VmsResult<(usize, RtspCheck)> {
    for (at, path) in paths.iter().enumerate() {
        match session.describe(path) {
            Ok(check) => return Ok((at, check)),
            Err(e) if stream_missing(&e) => {}
            Err(e) => return Err(e),
        }
    }
    Err(VmsError::device(
        DeviceProblem::StreamNotFound,
        format!("no stream at {}", redact_text(&paths.join(", "))),
    ))
}

/// The video port is the only way to an EZVIZ camera: no connection in time means the
/// camera can't be reached at all.
fn device_error(e: VmsError, connected: bool, port: u16) -> VmsError {
    if e.device_problem() == DeviceProblem::RtspTimeout && !connected {
        return VmsError::device(
            DeviceProblem::Unreachable,
            format!("no answer on port {port} in time"),
        );
    }
    e
}

impl VendorAdapter for EzvizAdapter {
    fn vendor(&self) -> Vendor {
        Vendor::Ezviz
    }

    fn probe(&self, ctx: &DeviceContext) -> VmsResult<ProbeResult> {
        let probed_at = Utc::now();
        let saved = ctx.known_channel(1);
        let saved_main = saved.and_then(|c| c.live_path_override.as_deref());
        let saved_sub = saved.and_then(|c| c.sub_path_override.as_deref());
        let mut session = ctx.rtsp_session();

        let mains = candidates(&[saved_main], &MAIN_PATHS, &[]);
        let (at, check) = first_stream(&mut session, &mains)
            .map_err(|e| device_error(e, session.connected(), ctx.device.rtsp_port))?;
        // The paths described so far: missing ones, then the main stream.
        let tried = &mains[..=at];
        let main = tried[at].to_string();
        let mut live = LiveCheck::skipped();
        live.main_answered(ctx, &main, check);

        // A saved sub path that is one of those is the main stream standing in for a
        // missing sub stream, or a path just found missing: the sub stream is looked for
        // again either way.
        let paired = MAIN_PATHS
            .iter()
            .position(|p| *p == main)
            .and_then(|i| SUB_PATHS.get(i).copied());
        let subs = candidates(&[saved_sub, paired], &SUB_PATHS, tried);
        let found = first_stream(&mut session, &subs);
        let found_path = found.as_ref().ok().map(|(i, _)| subs[*i].to_string());
        live.sub_answered(found.map(|_| ()), SUB_OFF);
        let settled = found_path.is_some() || live.sub_off;
        let sub = match found_path {
            Some(path) => path,
            None if live.sub_off => main.clone(),
            // Unconfirmed (busy or slow): the saved sub path, else the one that goes with
            // the main stream, else the main stream itself.
            None => saved_sub
                .or(paired)
                .map_or_else(|| main.clone(), str::to_string),
        };
        // A saved path the check proved missing (or a stand-in it no longer needs) is
        // replaced by what the check found.
        let replaces_live = saved_main.is_some_and(|saved| saved != main);
        let replaces_sub = settled && saved_sub.is_some_and(|saved| saved != sub);

        let rec = |k, (s, e): (CapabilityStatus, String)| CapabilityRecord::new(k, s, e, probed_at);
        let cloud = || (CapabilityStatus::RequiresIntegration, CLOUD.to_string());
        let [live_view, sub_stream] = live.capabilities(&main, &sub);
        use CapabilityKind::*;
        let records = vec![
            rec(LiveView, live_view),
            rec(SubStream, sub_stream),
            rec(RecordingSearch, cloud()),
            rec(Replay, cloud()),
            rec(Export, cloud()),
            rec(Ptz, cloud()),
            rec(Audio, (CapabilityStatus::Unknown, "not probed".to_string())),
            rec(Events, cloud()),
        ];
        let name = clean_reported(&ctx.device.name).unwrap_or_else(|| "Camera".to_string());
        let mut result = ProbeResult::new(DeviceKind::IpCamera, probed_at).with_channel(
            ProbedChannel::new(1, name)
                .with_live_path(main)
                .with_sub_path(sub)
                .replacing_saved_paths(replaces_live, replaces_sub),
        );
        result.capabilities = CapabilitySet::new(records);
        result.warnings = live.warnings;
        result.rtsp = live.status;
        result.verified_stream = live.proven;
        Ok(result)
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
                "/h264/ch{}/{}/av_stream",
                channel.index,
                if quality == StreamQuality::Main {
                    "main"
                } else {
                    "sub"
                }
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
        _ctx: &DeviceContext,
        _channel: &Channel,
        _range: TimeRange,
    ) -> VmsResult<Vec<RecordingSpan>> {
        Err(VmsError::unsupported(
            CapabilityKind::RecordingSearch,
            CLOUD,
        ))
    }

    fn playback_stream(
        &self,
        _ctx: &DeviceContext,
        _channel: &Channel,
        _range: TimeRange,
    ) -> VmsResult<StreamDescriptor> {
        Err(VmsError::unsupported(CapabilityKind::Replay, CLOUD))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{
        FakeDevice, REALM, Reply, Request, SDP, closed_port, digest_challenge, rfc2069_matches,
    };

    const CODE: &str = "ABCDEF";

    /// A camera wanting rtspsrc's digest with the verification code; `has` decides which
    /// paths exist, `rejects` which ones answer 401 even to the right code.
    fn camera(
        has: impl Fn(&str) -> bool + Send + Sync + 'static,
        rejects: impl Fn(&str) -> bool + Send + Sync + 'static,
    ) -> FakeDevice {
        FakeDevice::rtsp(move |req: &Request| {
            let path = req.target.splitn(4, '/').nth(3).map_or("", |p| p);
            let path = format!("/{path}");
            if req.method == "OPTIONS" {
                Reply::ok("")
            } else if !rfc2069_matches(req, CODE) || rejects(&path) {
                digest_challenge("")
            } else if has(&path) {
                Reply::ok(SDP)
            } else {
                Reply::status(404)
            }
        })
    }

    fn probe_with(cam: &FakeDevice, code: &str, saved: &[Channel]) -> VmsResult<ProbeResult> {
        let mut device = Device::new(SiteId::new(), "Teras", Vendor::Ezviz, "127.0.0.1");
        device.rtsp_port = cam.port;
        let cred = DeviceCredential::new("admin", code);
        let client = HttpClient::new(std::time::Duration::from_secs(5));
        let ctx = DeviceContext::new(&device, Some(&cred), &client).with_channels(saved);
        EzvizAdapter.probe(&ctx)
    }

    /// Paths described, in order, with whether the request carried credentials.
    fn described(cam: &FakeDevice) -> Vec<(String, bool)> {
        cam.seen()
            .into_iter()
            .filter(|r| r.method == "DESCRIBE")
            .map(|r| {
                let path = r
                    .target
                    .splitn(4, '/')
                    .nth(3)
                    .unwrap_or_default()
                    .to_string();
                (format!("/{path}"), r.authorization.is_some())
            })
            .collect()
    }

    fn credentialed_paths(cam: &FakeDevice) -> Vec<String> {
        described(cam)
            .into_iter()
            .filter(|(_, credentialed)| *credentialed)
            .map(|(path, _)| path)
            .collect()
    }

    #[test]
    fn candidates_keep_order_and_skip_repeats() {
        assert_eq!(
            candidates(&[Some("/live"), None, Some("/ch1/main")], &MAIN_PATHS, &[]),
            [
                "/live",
                "/ch1/main",
                "/Streaming/Channels/101",
                "/h264/ch1/main/av_stream"
            ]
        );
        assert_eq!(
            candidates(&[Some("/ch1/main")], &SUB_PATHS, &["/ch1/main"]),
            SUB_PATHS
        );
        assert_eq!(
            candidates(&[Some("/ch1/sub")], &SUB_PATHS, &["/x", "/ch1/sub"]),
            ["/Streaming/Channels/102", "/h264/ch1/sub/av_stream"]
        );
    }

    #[test]
    fn finds_the_paths_the_camera_has_over_one_connection() {
        let cam = camera(|p| p.starts_with("/Streaming/Channels/"), |_| false);
        let r = probe_with(&cam, CODE, &[]).unwrap();
        assert_eq!(r.kind, DeviceKind::IpCamera);
        assert_eq!(r.rtsp, RtspStatus::Verified);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert_eq!(r.channels.len(), 1);
        let ch = &r.channels[0];
        assert_eq!(ch.name, "Teras");
        assert_eq!(ch.live_path.as_deref(), Some("/Streaming/Channels/101"));
        assert_eq!(
            r.verified_stream,
            Some(format!(
                "rtsp://127.0.0.1:{}/Streaming/Channels/101",
                cam.port
            ))
        );
        // The sub stream of the same family is tried first.
        assert_eq!(ch.sub_path.as_deref(), Some("/Streaming/Channels/102"));
        assert_eq!(
            credentialed_paths(&cam),
            [
                "/ch1/main",
                "/Streaming/Channels/101",
                "/Streaming/Channels/102"
            ]
        );
        assert_eq!(cam.connections(), 1);
        assert_eq!(r.model, None);
        assert_eq!(r.serial, None);
        let live = r
            .capabilities
            .record(CapabilityKind::LiveView, None)
            .unwrap();
        assert!(live.evidence.contains("H264"), "{}", live.evidence);
        assert_eq!(
            r.capabilities.status(CapabilityKind::Replay, None),
            CapabilityStatus::RequiresIntegration
        );
    }

    #[test]
    fn saved_paths_are_tried_first() {
        let cam = camera(|p| p == "/live/custom" || p == "/ch1/sub", |_| false);
        let mut device = Device::new(SiteId::new(), "Teras", Vendor::Ezviz, "127.0.0.1");
        device.rtsp_port = cam.port;
        let mut saved = Channel::new(device.id.clone(), 1, "Teras").unwrap();
        saved.live_path_override = Some("/live/custom".into());
        let r = probe_with(&cam, CODE, std::slice::from_ref(&saved)).unwrap();
        assert_eq!(r.channels[0].live_path.as_deref(), Some("/live/custom"));
        assert_eq!(r.channels[0].sub_path.as_deref(), Some("/ch1/sub"));
        assert!(!r.channels[0].replaces_live_path && !r.channels[0].replaces_sub_path);
        assert_eq!(credentialed_paths(&cam), ["/live/custom", "/ch1/sub"]);

        // A saved sub path equal to the main one stands in for a missing sub stream: it
        // isn't described twice, the sub stream is looked for again, and the warning stays.
        let cam = camera(|p| p == "/live/custom", |_| false);
        saved.sub_path_override = Some("/live/custom".into());
        let r = probe_with(&cam, CODE, std::slice::from_ref(&saved)).unwrap();
        assert_eq!(r.channels[0].sub_path.as_deref(), Some("/live/custom"));
        assert!(!r.channels[0].replaces_sub_path);
        assert_eq!(credentialed_paths(&cam)[0], "/live/custom");
        assert_eq!(credentialed_paths(&cam)[1..], SUB_PATHS);
        assert_eq!(r.warnings, [SUB_OFF]);
        assert_eq!(
            r.capabilities.status(CapabilityKind::SubStream, None),
            CapabilityStatus::Unsupported
        );
    }

    #[test]
    fn a_sub_stream_turned_on_replaces_the_main_stream_standing_in_for_it() {
        let cam = camera(|p| p == "/ch1/main" || p == "/ch1/sub", |_| false);
        let device = Device::new(SiteId::new(), "Teras", Vendor::Ezviz, "127.0.0.1");
        let mut saved = Channel::new(device.id.clone(), 1, "Teras").unwrap();
        saved.live_path_override = Some("/ch1/main".into());
        saved.sub_path_override = Some("/ch1/main".into());
        let r = probe_with(&cam, CODE, std::slice::from_ref(&saved)).unwrap();
        assert_eq!(r.rtsp, RtspStatus::Verified);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        let ch = &r.channels[0];
        assert_eq!(ch.live_path.as_deref(), Some("/ch1/main"));
        assert_eq!(ch.sub_path.as_deref(), Some("/ch1/sub"));
        assert!(!ch.replaces_live_path);
        assert!(ch.replaces_sub_path);
        assert_eq!(credentialed_paths(&cam), ["/ch1/main", "/ch1/sub"]);
    }

    #[test]
    fn saved_paths_the_camera_no_longer_has_are_replaced() {
        // After a firmware change the camera answers on the second family of paths.
        let cam = camera(|p| p.starts_with("/Streaming/Channels/"), |_| false);
        let device = Device::new(SiteId::new(), "Teras", Vendor::Ezviz, "127.0.0.1");
        let mut saved = Channel::new(device.id.clone(), 1, "Teras").unwrap();
        saved.live_path_override = Some("/ch1/main".into());
        saved.sub_path_override = Some("/ch1/sub".into());
        let r = probe_with(&cam, CODE, std::slice::from_ref(&saved)).unwrap();
        assert_eq!(r.rtsp, RtspStatus::Verified);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        let ch = &r.channels[0];
        assert_eq!(ch.live_path.as_deref(), Some("/Streaming/Channels/101"));
        assert_eq!(ch.sub_path.as_deref(), Some("/Streaming/Channels/102"));
        assert!(ch.replaces_live_path && ch.replaces_sub_path);
        assert_eq!(
            credentialed_paths(&cam),
            [
                "/ch1/main",
                "/Streaming/Channels/101",
                "/ch1/sub",
                "/Streaming/Channels/102"
            ]
        );

        // A saved main path standing in for the sub stream isn't asked again once it was
        // found missing.
        let cam = camera(|p| p.starts_with("/Streaming/Channels/"), |_| false);
        let mut stand_in = saved.clone();
        stand_in.sub_path_override = Some("/ch1/main".into());
        let r = probe_with(&cam, CODE, std::slice::from_ref(&stand_in)).unwrap();
        let ch = &r.channels[0];
        assert_eq!(ch.sub_path.as_deref(), Some("/Streaming/Channels/102"));
        assert!(ch.replaces_live_path && ch.replaces_sub_path);
        assert_eq!(
            credentialed_paths(&cam),
            [
                "/ch1/main",
                "/Streaming/Channels/101",
                "/Streaming/Channels/102"
            ]
        );

        // A saved sub path that is gone while no other sub stream answers: the main stream
        // stands in for it.
        let cam = camera(|p| p == "/ch1/main", |_| false);
        let r = probe_with(&cam, CODE, std::slice::from_ref(&saved)).unwrap();
        let ch = &r.channels[0];
        assert_eq!(ch.sub_path.as_deref(), Some("/ch1/main"));
        assert!(!ch.replaces_live_path && ch.replaces_sub_path);
        assert_eq!(r.warnings, [SUB_OFF]);
    }

    #[test]
    fn a_rejected_code_stops_at_once() {
        let cam = camera(|_| true, |_| false);
        let err = probe_with(&cam, "WRONG1", &[]).unwrap_err();
        assert_eq!(
            err.device_problem(),
            DeviceProblem::CredentialsRejected { tries_left: None }
        );
        assert_eq!(credentialed_paths(&cam), ["/ch1/main"]);
        assert_eq!(described(&cam).len(), 2);
    }

    #[test]
    fn an_unanswerable_sign_in_stops_at_once() {
        let cam = FakeDevice::rtsp(|req| match req.method.as_str() {
            "OPTIONS" => Reply::ok(""),
            _ => {
                Reply::status(401).header("WWW-Authenticate", &format!(r#"Basic realm="{REALM}""#))
            }
        });
        let err = probe_with(&cam, CODE, &[]).unwrap_err();
        assert_eq!(err.device_problem(), DeviceProblem::UnsupportedAuth);
        assert_eq!(cam.credentialed(), 0);
        assert_eq!(described(&cam).len(), 1);
    }

    #[test]
    fn not_found_everywhere_is_stream_not_found() {
        let cam = camera(|_| false, |_| false);
        let err = probe_with(&cam, CODE, &[]).unwrap_err();
        assert_eq!(err.device_problem(), DeviceProblem::StreamNotFound);
        assert_eq!(credentialed_paths(&cam), MAIN_PATHS);
        assert_eq!(cam.connections(), 1);
    }

    #[test]
    fn a_rejection_after_the_code_worked_counts_as_not_found() {
        // The main stream works; the camera answers 401 for a sub path it doesn't have.
        // The other sub paths are still asked, each once.
        let cam = camera(|p| p == "/ch1/main", |p| p == "/ch1/sub");
        let r = probe_with(&cam, CODE, &[]).unwrap();
        assert_eq!(r.rtsp, RtspStatus::Verified);
        assert_eq!(r.warnings, [SUB_OFF]);
        assert_eq!(r.channels[0].sub_path.as_deref(), Some("/ch1/main"));
        assert_eq!(credentialed_paths(&cam)[0], "/ch1/main");
        assert_eq!(credentialed_paths(&cam)[1..], SUB_PATHS);

        // A sub path after the refused one is found.
        let cam = camera(
            |p| p == "/ch1/main" || p == "/Streaming/Channels/102",
            |p| p == "/ch1/sub",
        );
        let r = probe_with(&cam, CODE, &[]).unwrap();
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert_eq!(
            r.channels[0].sub_path.as_deref(),
            Some("/Streaming/Channels/102")
        );

        // On the main stream search too: the code worked on /ch1/main (404), a later 401
        // is not found, and the path after it is still asked.
        let cam = camera(
            |p| p == "/h264/ch1/main/av_stream",
            |p| p == "/Streaming/Channels/101",
        );
        let r = probe_with(&cam, CODE, &[]).unwrap();
        assert_eq!(r.rtsp, RtspStatus::Verified);
        assert_eq!(
            r.channels[0].live_path.as_deref(),
            Some("/h264/ch1/main/av_stream")
        );
        assert_eq!(&credentialed_paths(&cam)[..3], MAIN_PATHS);

        // Not found only once every path answered.
        let cam = camera(|_| false, |p| p == "/Streaming/Channels/101");
        let err = probe_with(&cam, CODE, &[]).unwrap_err();
        assert_eq!(err.device_problem(), DeviceProblem::StreamNotFound);
        assert_eq!(credentialed_paths(&cam), MAIN_PATHS);
    }

    #[test]
    fn a_busy_sub_stream_keeps_the_matching_path() {
        let cam = FakeDevice::rtsp(|req| {
            if req.method == "OPTIONS" {
                Reply::ok("")
            } else if !rfc2069_matches(req, CODE) {
                digest_challenge("")
            } else if req.target.ends_with("/ch1/main") {
                Reply::ok(SDP)
            } else {
                Reply::status(503)
            }
        });
        let r = probe_with(&cam, CODE, &[]).unwrap();
        assert_eq!(r.rtsp, RtspStatus::Verified);
        assert_eq!(r.channels[0].sub_path.as_deref(), Some("/ch1/sub"));
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        // A busy answer ends the search: the other sub paths aren't tried.
        assert_eq!(credentialed_paths(&cam), ["/ch1/main", "/ch1/sub"]);
    }

    #[test]
    fn transport_failures_end_the_probe() {
        let port = closed_port();
        let mut device = Device::new(SiteId::new(), "Teras", Vendor::Ezviz, "127.0.0.1");
        device.rtsp_port = port;
        let cred = DeviceCredential::new("admin", CODE);
        let client = HttpClient::new(std::time::Duration::from_secs(5));
        let err = EzvizAdapter
            .probe(&DeviceContext::new(&device, Some(&cred), &client))
            .unwrap_err();
        assert_eq!(err.device_problem(), DeviceProblem::RtspUnavailable);

        let timeout = VmsError::device(DeviceProblem::RtspTimeout, "no answer");
        assert_eq!(
            device_error(timeout.clone(), false, 554).device_problem(),
            DeviceProblem::Unreachable
        );
        assert_eq!(device_error(timeout.clone(), true, 554), timeout);
    }

    #[test]
    fn live_stream_uses_saved_paths_else_the_legacy_default() {
        let device = Device::new(SiteId::new(), "Teras", Vendor::Ezviz, "127.0.0.1");
        let client = HttpClient::default();
        let ctx = DeviceContext::new(&device, None, &client);
        let mut channel = Channel::new(device.id.clone(), 1, "Teras").unwrap();
        let uri = |c: &Channel| {
            EzvizAdapter
                .live_stream(&ctx, c, StreamQuality::Sub)
                .unwrap()
                .uri
        };
        assert_eq!(uri(&channel), "rtsp://127.0.0.1:554/h264/ch1/sub/av_stream");
        channel.sub_path_override = Some("/ch1/sub".into());
        assert_eq!(uri(&channel), "rtsp://127.0.0.1:554/ch1/sub");
    }
}
