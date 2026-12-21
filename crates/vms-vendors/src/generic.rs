//! Generic RTSP fallback: live view from a user-entered path; no recording API.

use crate::*;
use chrono::Utc;
use vms_security::redact_text;

pub struct GenericRtspAdapter;

const NO_API: &str = "generic RTSP sources expose no recording API";

impl GenericRtspAdapter {
    pub fn probe_path(&self, ctx: &DeviceContext, path: &str) -> VmsResult<ProbeResult> {
        validate_rtsp_path(path)?;
        let mut probe = self.probe(ctx)?;
        let check = ctx.rtsp_session().describe(path)?;
        probe.channels = vec![ProbedChannel::new(1, "Channel 1").with_live_path(path)];
        if check.credentials_accepted {
            probe.rtsp = RtspStatus::Verified;
            probe.verified_stream = Some(path.to_owned());
        }
        probe.kind = DeviceKind::IpCamera;
        Ok(probe)
    }
}

impl VendorAdapter for GenericRtspAdapter {
    fn vendor(&self) -> Vendor {
        Vendor::GenericRtsp
    }

    fn probe(&self, ctx: &DeviceContext) -> VmsResult<ProbeResult> {
        let saved = ctx.known_channel(1);
        let main = saved.and_then(|channel| channel.live_path_override.as_deref());
        let sub = saved.and_then(|channel| channel.sub_path_override.as_deref());
        let mut channel = ProbedChannel::new(1, "Channel 1");
        let mut live = probe::LiveCheck::skipped();
        let checked = if let Some(main) = main {
            let check = ctx.rtsp_session().describe(main)?;
            require_video(main, &check)?;
            let main_accepted_credentials = check.credentials_accepted;
            live.main_answered(ctx, main, check);
            channel = ProbedChannel::new(1, &ctx.device.name).with_live_path(main);
            if let Some(sub) = sub {
                if sub != main {
                    let check = ctx.rtsp_session().describe(sub).map_err(|err| match err {
                        VmsError::AuthenticationFailed if main_accepted_credentials => {
                            VmsError::device(
                                DeviceProblem::StreamNotFound,
                                format!("no sub stream at {} for this account", redact_text(sub)),
                            )
                        }
                        err => err,
                    })?;
                    require_video(sub, &check)?;
                }
                live.sub_verified = true;
                channel = channel.with_sub_path(sub);
            }
            Some(live.capabilities(main, sub.unwrap_or(main)))
        } else {
            None
        };
        let now = Utc::now();
        let records = CapabilityKind::ALL
            .into_iter()
            .map(|k| {
                let (s, e) = match k {
                    CapabilityKind::LiveView => checked.as_ref().map_or(
                        (CapabilityStatus::Partial, "no main RTSP path configured"),
                        |[(status, evidence), _]| (*status, evidence.as_str()),
                    ),
                    CapabilityKind::SubStream => match (&checked, sub) {
                        (Some([_, (status, evidence)]), Some(_)) => (*status, evidence.as_str()),
                        (None, Some(_)) => {
                            (CapabilityStatus::Partial, "sub-stream path not checked")
                        }
                        (_, None) => (
                            CapabilityStatus::Unsupported,
                            "no sub-stream path configured",
                        ),
                    },
                    CapabilityKind::Audio => (CapabilityStatus::Unknown, "not probed"),
                    _ => (CapabilityStatus::Unsupported, NO_API),
                };
                CapabilityRecord::new(k, s, e, now)
            })
            .collect();
        let kind = if checked.is_some() {
            DeviceKind::IpCamera
        } else {
            DeviceKind::Unknown
        };
        let mut result = ProbeResult::new(kind, now).with_channel(channel);
        result.capabilities = CapabilitySet::new(records);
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
        let path = require_channel_override(channel, quality).ok_or_else(|| {
            VmsError::Validation(format!(
                "channel {} has no RTSP path configured",
                channel.index
            ))
        })?;
        validate_rtsp_path(path)?;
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
            NO_API,
        ))
    }

    fn playback_stream(
        &self,
        _ctx: &DeviceContext,
        _channel: &Channel,
        _range: TimeRange,
    ) -> VmsResult<StreamDescriptor> {
        Err(VmsError::unsupported(CapabilityKind::Replay, NO_API))
    }
}

fn require_video(path: &str, check: &rtsp::RtspCheck) -> VmsResult<()> {
    if check.has_video {
        Ok(())
    } else {
        Err(VmsError::device(
            DeviceProblem::StreamNotFound,
            format!("no video track at {}", redact_text(path)),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{FakeDevice, Reply, SDP, digest_challenge};

    fn probe_camera(
        port: u16,
        credential: Option<&DeviceCredential>,
        sub: Option<&str>,
    ) -> VmsResult<ProbeResult> {
        let mut device = Device::new(SiteId::new(), "Camera", Vendor::GenericRtsp, "127.0.0.1");
        device.rtsp_port = port;
        let mut channel = Channel::new(device.id.clone(), 1, "Camera").unwrap();
        channel.live_path_override = Some("/main".into());
        channel.sub_path_override = sub.map(str::to_owned);
        let http = HttpClient::new(Duration::from_secs(2));
        GenericRtspAdapter
            .probe(&DeviceContext::new(&device, credential, &http).with_channels(&[channel]))
    }

    #[test]
    fn a_refused_sub_path_does_not_reject_the_device_credentials() {
        let camera = FakeDevice::rtsp(|req| {
            if req.method == "OPTIONS" {
                Reply::ok("")
            } else if req.target.ends_with("/main") && req.authorization.is_some() {
                Reply::ok(SDP)
            } else {
                digest_challenge("")
            }
        });
        let credential = DeviceCredential::new("viewer", "camera-password");
        let err = probe_camera(camera.port, Some(&credential), Some("/sub")).unwrap_err();
        assert_eq!(err.device_problem(), DeviceProblem::StreamNotFound);
        assert!(
            err.to_string()
                .contains("no sub stream at /sub for this account")
        );
        assert_eq!(camera.credentialed(), 2);

        let main = probe_camera(camera.port, Some(&credential), None).unwrap();
        assert_eq!(main.rtsp, RtspStatus::Verified);
        assert!(main.verified_stream.unwrap().ends_with("/main"));
    }

    #[test]
    fn a_refused_protected_sub_path_after_anonymous_main_reports_authentication_failure() {
        let camera = FakeDevice::rtsp(|req| {
            if req.method == "OPTIONS" {
                Reply::ok("")
            } else if req.target.ends_with("/main") {
                Reply::ok(SDP)
            } else {
                digest_challenge("")
            }
        });
        let credential = DeviceCredential::new("viewer", "wrong-password");
        let err = probe_camera(camera.port, Some(&credential), Some("/private")).unwrap_err();
        assert_eq!(err, VmsError::AuthenticationFailed);
        assert_eq!(camera.credentialed(), 1);
    }

    #[test]
    fn an_audio_only_main_path_is_not_verified_as_video() {
        let camera = FakeDevice::rtsp(|req| {
            if req.method == "OPTIONS" {
                Reply::ok("")
            } else {
                Reply::ok("v=0\r\nm=audio 0 RTP/AVP 8\r\na=rtpmap:8 PCMA/8000\r\n")
            }
        });
        let err = probe_camera(camera.port, None, None).unwrap_err();
        assert_eq!(err.device_problem(), DeviceProblem::StreamNotFound);
        assert!(err.to_string().contains("no video track at /main"));
    }

    #[test]
    fn an_audio_only_sub_path_is_not_verified_as_video() {
        let camera = FakeDevice::rtsp(|req| {
            if req.method == "OPTIONS" {
                Reply::ok("")
            } else if req.target.ends_with("/audio") {
                Reply::ok("v=0\r\nm=audio 0 RTP/AVP 8\r\na=rtpmap:8 PCMA/8000\r\n")
            } else {
                Reply::ok(SDP)
            }
        });
        let err = probe_camera(camera.port, None, Some("/audio")).unwrap_err();
        assert_eq!(err.device_problem(), DeviceProblem::StreamNotFound);
        assert!(err.to_string().contains("no video track at /audio"));
    }
}
