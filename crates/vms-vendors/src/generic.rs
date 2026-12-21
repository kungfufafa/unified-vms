//! Generic RTSP fallback: live view from a user-entered path; no recording API.

use crate::*;
use chrono::Utc;

pub struct GenericRtspAdapter;

const NO_API: &str = "generic RTSP sources expose no recording API";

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
            live.main_answered(ctx, main, ctx.rtsp_session().describe(main)?);
            channel = ProbedChannel::new(1, &ctx.device.name).with_live_path(main);
            if let Some(sub) = sub {
                if sub != main {
                    ctx.rtsp_session().describe(sub)?;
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
        let mut result = ProbeResult::new(DeviceKind::Unknown, now).with_channel(channel);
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
