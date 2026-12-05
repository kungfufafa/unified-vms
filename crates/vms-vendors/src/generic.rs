//! Generic RTSP fallback: live view from a user-entered path; no recording API.

use crate::*;
use chrono::Utc;

pub struct GenericRtspAdapter;

const NO_API: &str = "generic RTSP sources expose no recording API";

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
        Ok(ProbeResult {
            kind: DeviceKind::Unknown,
            model: None,
            firmware: None,
            serial: None,
            channels: vec![ProbedChannel {
                index: 1,
                name: "Channel 1".into(),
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
