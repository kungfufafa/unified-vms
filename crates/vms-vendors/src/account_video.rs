//! Cameras of a linked EZVIZ or Hik-Connect account: their channels come from the account's
//! camera list, their video over the vendor's relay ([`crate::relay`]).
//!
//! The adapter never sees the vendor session. The application lends it an [`AccountSource`],
//! which checks that the account is still linked and still lists the camera.
use crate::*;

/// The linked account that lists a device, as the application offers it for one call.
pub trait AccountSource {
    /// The device's channels in the account's camera list.
    fn channels(&self) -> VmsResult<Vec<ProbedChannel>>;

    /// An RTSP address on this computer with the channel's live video.
    fn video(&self, channel: u32, quality: StreamQuality) -> VmsResult<String>;
}

pub(crate) struct AccountAdapter(pub Vendor);

const LIVE_ONLY: &str = "A camera of a vendor account offers live video only";

fn source<'a>(ctx: &DeviceContext<'a>) -> VmsResult<&'a dyn AccountSource> {
    ctx.account
        .ok_or(VmsError::VendorAccount(AccountProblem::SignInRequired))
}

impl VendorAdapter for AccountAdapter {
    fn vendor(&self) -> Vendor {
        self.0
    }

    fn probe(&self, ctx: &DeviceContext) -> VmsResult<ProbeResult> {
        let channels = source(ctx)?.channels()?;
        let now = Utc::now();
        let kind = if channels.len() > 1 {
            DeviceKind::Nvr
        } else {
            DeviceKind::IpCamera
        };
        let mut result = ProbeResult::new(kind, now);
        result.serial = Some(ctx.device.host.trim().to_string());
        result.channels = channels;
        result.capabilities = CapabilitySet::new(
            CapabilityKind::ALL
                .into_iter()
                .map(|kind| {
                    let (status, detail) = match kind {
                        CapabilityKind::LiveView | CapabilityKind::SubStream => (
                            CapabilityStatus::Unknown,
                            "Listed by the account. Video is checked when the camera opens",
                        ),
                        _ => (CapabilityStatus::Unsupported, LIVE_ONLY),
                    };
                    CapabilityRecord::new(kind, status, detail, now)
                })
                .collect(),
        );
        Ok(result)
    }

    fn live_stream(
        &self,
        ctx: &DeviceContext,
        channel: &Channel,
        quality: StreamQuality,
    ) -> VmsResult<StreamDescriptor> {
        let uri = source(ctx)?.video(channel.index, quality)?;
        Ok(StreamDescriptor::new(uri, None, quality))
    }

    fn search_recordings(
        &self,
        _: &DeviceContext,
        _: &Channel,
        _: TimeRange,
    ) -> VmsResult<Vec<RecordingSpan>> {
        Err(VmsError::unsupported(
            CapabilityKind::RecordingSearch,
            LIVE_ONLY,
        ))
    }

    fn playback_stream(
        &self,
        _: &DeviceContext,
        _: &Channel,
        _: TimeRange,
    ) -> VmsResult<StreamDescriptor> {
        Err(VmsError::unsupported(CapabilityKind::Replay, LIVE_ONLY))
    }
}
