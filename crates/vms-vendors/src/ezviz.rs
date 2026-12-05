//! EZVIZ adapter.
//!
//! EZVIZ consumer devices are cloud-first. Local live view works only when RTSP is enabled
//! on the device (EZVIZ app) and uses the device verification code as password. Recording
//! search, replay and export require the EZVIZ Open Platform integration, which is not
//! configured, so they return `UnsupportedCapability` (PRD §6.3).

use crate::*;
use chrono::Utc;

pub struct EzvizAdapter;

const CLOUD: &str = "requires EZVIZ Open Platform (cloud) integration, not configured";

impl VendorAdapter for EzvizAdapter {
    fn vendor(&self) -> Vendor {
        Vendor::Ezviz
    }

    fn probe(&self, _ctx: &DeviceContext) -> VmsResult<ProbeResult> {
        let now = Utc::now();
        let rec = |k, s, e: &str| CapabilityRecord::new(k, s, e, now);
        use CapabilityKind::*;
        use CapabilityStatus::*;
        let records = vec![
            rec(
                LiveView,
                Partial,
                "local RTSP /h264/ch1/main/av_stream if enabled on device",
            ),
            rec(
                SubStream,
                Partial,
                "local RTSP /h264/ch1/sub/av_stream if enabled on device",
            ),
            rec(RecordingSearch, RequiresIntegration, CLOUD),
            rec(Replay, RequiresIntegration, CLOUD),
            rec(Export, RequiresIntegration, CLOUD),
            rec(Ptz, RequiresIntegration, CLOUD),
            rec(Audio, Unknown, "not probed"),
            rec(Events, RequiresIntegration, CLOUD),
        ];
        Ok(ProbeResult {
            kind: DeviceKind::IpCamera,
            model: None,
            firmware: None,
            serial: None,
            channels: vec![ProbedChannel {
                index: 1,
                name: "Camera".into(),
            }],
            capabilities: CapabilitySet::new(records),
            device_time: None,
            probed_at: now,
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
