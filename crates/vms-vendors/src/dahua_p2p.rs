//! Dahua and Imou devices reached by serial number, username and password over Dahua P2P,
//! like in SmartPSS and DMSS.
//!
//! [`crate::p2p`] carries the device's video and web port to this computer; the Dahua adapter
//! then talks to it as to a device on the local network. A camera without a web API (most
//! Imou cameras) is probed over video alone and offers live view only.
use crate::dahua::{EXTRA_STREAM_OFF, stream_path};
use crate::p2p::{self, Tunnel};
use crate::probe::{LiveCheck, clean_reported, describe_sub};
use crate::*;

pub(crate) struct DahuaP2pAdapter(pub Vendor);

const NO_WEB_API: &str = "The device offers no web API over P2P";

impl DahuaP2pAdapter {
    /// Runs `f` against the device's loopback ports once the P2P session is up.
    fn through<T>(
        &self,
        ctx: &DeviceContext,
        check: bool,
        f: impl FnOnce(&DeviceContext, &Tunnel) -> VmsResult<T>,
    ) -> VmsResult<T> {
        vms_domain::validate_device_serial(&ctx.device.host)?;
        let credential = ctx.credential.ok_or_else(|| {
            VmsError::device(
                DeviceProblem::PasswordMissing,
                "Enter the device's username and password",
            )
        })?;
        let tunnel = p2p::tunnel(&ctx.device.host)?;
        if check {
            tunnel.check(credential)?;
        } else {
            tunnel.connect(credential)?;
        }
        let mut local = ctx.device.clone();
        local.vendor = Vendor::Dahua;
        local.host = "127.0.0.1".into();
        local.rtsp_port = tunnel.rtsp_port;
        local.http_port = tunnel.http_port;
        local.https = false;
        let local_ctx =
            DeviceContext::new(&local, ctx.credential, ctx.http).with_channels(ctx.channels);
        f(&local_ctx, &tunnel)
    }
}

/// Whether the device itself turned the sign-in down: the answer to report as it is.
fn sign_in_refused(e: &VmsError) -> bool {
    matches!(
        e.device_problem(),
        DeviceProblem::CredentialsRejected { .. }
            | DeviceProblem::Locked { .. }
            | DeviceProblem::UnsupportedAuth
    )
}

/// Probes a camera that has no web API: its first channel's streams over video.
fn video_only_probe(ctx: &DeviceContext, name: &str) -> VmsResult<ProbeResult> {
    let probed_at = Utc::now();
    let saved = ctx.known_channel(1);
    let main = stream_path(1, saved, StreamQuality::Main);
    let sub = stream_path(1, saved, StreamQuality::Sub);
    let mut session = ctx.rtsp_session();
    let check = session.describe(&main)?;
    let mut live = LiveCheck::skipped();
    live.main_answered(ctx, &main, check);
    if sub == main {
        live.sub_verified = true;
    } else {
        live.sub_answered(describe_sub(ctx, &sub), EXTRA_STREAM_OFF);
    }

    let rec = |k, (s, e): (CapabilityStatus, String)| CapabilityRecord::new(k, s, e, probed_at);
    let none = || (CapabilityStatus::Unsupported, NO_WEB_API.to_string());
    let [live_view, sub_stream] = live.capabilities(&main, &sub);
    use CapabilityKind::*;
    let records = vec![
        rec(LiveView, live_view),
        rec(SubStream, sub_stream),
        rec(RecordingSearch, none()),
        rec(Replay, none()),
        rec(Export, none()),
        rec(Ptz, none()),
        rec(Audio, (CapabilityStatus::Unknown, "not probed".to_string())),
        rec(Events, none()),
    ];
    let mut channel = ProbedChannel::new(
        1,
        clean_reported(name).unwrap_or_else(|| "Camera 1".to_string()),
    );
    if live.sub_off && saved.is_none() {
        channel = channel.with_sub_path(main.clone());
    }
    let mut result = ProbeResult::new(DeviceKind::IpCamera, probed_at).with_channel(channel);
    result.capabilities = CapabilitySet::new(records);
    result.warnings = live.warnings;
    result.rtsp = live.status;
    result.verified_stream = live.proven;
    Ok(result)
}

impl VendorAdapter for DahuaP2pAdapter {
    fn vendor(&self) -> Vendor {
        self.0
    }

    fn probe(&self, ctx: &DeviceContext) -> VmsResult<ProbeResult> {
        let serial = ctx.device.host.trim().to_ascii_uppercase();
        let mut result = self.through(ctx, true, |local, tunnel| {
            if tunnel.has_web_port() {
                match DahuaAdapter.probe(local) {
                    Ok(result) => return Ok(result),
                    Err(e) if sign_in_refused(&e) => return Err(e),
                    Err(e) => {
                        tracing::debug!(problem = e.device_problem().code(), "no web API over P2P")
                    }
                }
            }
            video_only_probe(local, &ctx.device.name)
        })?;
        // The serial the device was found with is the one that reaches it again.
        result.serial = Some(serial);
        Ok(result)
    }

    fn live_stream(
        &self,
        ctx: &DeviceContext,
        channel: &Channel,
        quality: StreamQuality,
    ) -> VmsResult<StreamDescriptor> {
        self.through(ctx, false, |local, _| {
            DahuaAdapter.live_stream(local, channel, quality)
        })
    }

    fn search_recordings(
        &self,
        ctx: &DeviceContext,
        channel: &Channel,
        range: TimeRange,
    ) -> VmsResult<Vec<RecordingSpan>> {
        self.through(ctx, false, |local, _| {
            DahuaAdapter.search_recordings(local, channel, range)
        })
    }

    fn playback_stream(
        &self,
        ctx: &DeviceContext,
        channel: &Channel,
        range: TimeRange,
    ) -> VmsResult<StreamDescriptor> {
        self.through(ctx, false, |local, _| {
            DahuaAdapter.playback_stream(local, channel, range)
        })
    }

    fn sign_in(&self, ctx: &DeviceContext) -> VmsResult<()> {
        self.through(ctx, false, |local, _| DahuaAdapter.sign_in(local))
    }

    fn set_clock(&self, ctx: &DeviceContext, now: chrono::DateTime<chrono::Utc>) -> VmsResult<()> {
        self.through(ctx, false, |local, _| DahuaAdapter.set_clock(local, now))
    }

    fn reboot(&self, ctx: &DeviceContext) -> VmsResult<()> {
        self.through(ctx, false, |local, _| DahuaAdapter.reboot(local))
    }

    fn ptz(
        &self,
        ctx: &DeviceContext,
        channel: &Channel,
        mv: vms_domain::PtzMove,
        start: bool,
    ) -> VmsResult<()> {
        self.through(ctx, false, |local, _| {
            DahuaAdapter.ptz(local, channel, mv, start)
        })
    }
}
