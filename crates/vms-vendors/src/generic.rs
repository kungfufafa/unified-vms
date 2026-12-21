//! Generic RTSP fallback: live view from a user-entered path; no recording API.

use crate::*;
use chrono::Utc;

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

    fn probe(&self, _ctx: &DeviceContext) -> VmsResult<ProbeResult> {
        let now = Utc::now();
        let records = CapabilityKind::ALL
            .into_iter()
            .map(|k| {
                let (s, e) = match k {
                    CapabilityKind::LiveView => (
                        CapabilityStatus::Partial,
                        "manual RTSP path; verified on first play",
                    ),
                    CapabilityKind::SubStream => (
                        CapabilityStatus::Partial,
                        "only if a sub-stream path is configured",
                    ),
                    CapabilityKind::Audio => (CapabilityStatus::Unknown, "not probed"),
                    _ => (CapabilityStatus::Unsupported, NO_API),
                };
                CapabilityRecord::new(k, s, e, now)
            })
            .collect();
        let mut result = ProbeResult::new(DeviceKind::Unknown, now)
            .with_channel(ProbedChannel::new(1, "Channel 1"));
        result.capabilities = CapabilitySet::new(records);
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
