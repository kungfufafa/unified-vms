//! Dahua and Imou devices reached by serial number, username and password over Dahua P2P,
//! like in SmartPSS and DMSS.
//!
//! [`crate::p2p`] carries the device's video and web port to this computer; the Dahua adapter
//! then talks to it as to a device on the local network. A camera without a web API (most
//! Imou cameras) is probed over video alone: it offers live view, and is moved and talked
//! to without that API ([`crate::dhip`], [`crate::backchannel`]).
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
        ctx.http.check_active()?;
        let tunnel = p2p::tunnel(ctx.device)?;
        if ctx.device.credential_ref.is_some() {
            tunnel
                .saved
                .store(true, std::sync::atomic::Ordering::Release);
        }
        let cancel = ctx.http.cancelled.as_deref();
        if check {
            tunnel.check(credential, cancel)?;
        } else {
            tunnel.connect(credential, cancel)?;
        }
        ctx.http.check_active()?;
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

/// Whether a camera without a web API pans or tilts, as its remote calls tell.
fn remote_ptz(ctx: &DeviceContext) -> (CapabilityStatus, String) {
    match crate::dhip::pans_or_tilts(ctx, 1) {
        Ok(Some(true)) => (
            CapabilityStatus::Supported,
            "The camera reports pan or tilt".to_string(),
        ),
        Ok(Some(false)) => (
            CapabilityStatus::Unsupported,
            "The camera doesn't pan or tilt".to_string(),
        ),
        Ok(None) => (
            CapabilityStatus::Partial,
            "The camera has PTZ controls but doesn't tell what it moves".to_string(),
        ),
        Err(e) => {
            tracing::debug!(
                problem = e.device_problem().code(),
                "no remote calls over P2P"
            );
            (CapabilityStatus::Unsupported, NO_WEB_API.to_string())
        }
    }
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
    ctx.http.check_active()?;
    let records = vec![
        rec(LiveView, live_view),
        rec(SubStream, sub_stream),
        rec(RecordingSearch, none()),
        rec(Replay, none()),
        rec(Export, none()),
        rec(Ptz, remote_ptz(ctx)),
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
            ctx.http.check_active()?;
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
            // An Imou camera has no ptz.cgi: it is moved by remote call.
            if self.0 == Vendor::Imou {
                match crate::dhip::ptz(local, channel, mv, start) {
                    Err(e) if e.device_problem() == DeviceProblem::ApiUnavailable => {}
                    done => return done,
                }
            }
            DahuaAdapter.ptz(local, channel, mv, start)
        })
    }

    fn talk(&self, ctx: &DeviceContext, channel: &Channel) -> VmsResult<crate::talk::TalkLine> {
        if self.0 != Vendor::Imou {
            return Err(VmsError::device(
                DeviceProblem::ApiUnavailable,
                "devices of this brand can't be talked to from here",
            ));
        }
        self.through(ctx, false, |local, _| {
            crate::talk::open_backchannel(local, channel)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Moves a real Imou camera a little right and back, then opens its speaker and sends a
    /// second of silence: `VMS_P2P_SERIAL=.. VMS_P2P_PASSWORD=.. cargo test -p vms-vendors
    /// live_imou -- --ignored --nocapture`. With `VMS_P2P_SAVED=<credential ref>` instead of
    /// the password, the one this app saved is read from the platform password store.
    #[test]
    #[ignore = "needs the internet, an Imou camera and its password"]
    fn live_imou_is_moved_and_talked_to() {
        crate::p2p::require_live_profile();
        let _ = tracing_subscriber::fmt()
            .with_env_filter("vms_vendors::backchannel=debug,vms_vendors::dhip=debug")
            .with_writer(std::io::stderr)
            .try_init();
        let serial = std::env::var("VMS_P2P_SERIAL").unwrap();
        let credential = match std::env::var("VMS_P2P_SAVED") {
            Ok(saved) => vms_security::platform_store(&vms_security::default_data_dir())
                .get(&CredentialRef::from_raw(saved))
                .unwrap()
                .expect("no saved password under that ref"),
            Err(_) => DeviceCredential::new("admin", std::env::var("VMS_P2P_PASSWORD").unwrap()),
        };
        let device = Device::new(SiteId::new(), "Imou", Vendor::Imou, serial);
        let http = HttpClient::new(Duration::from_secs(15));
        let ctx = DeviceContext::new(&device, Some(&credential), &http);
        let adapter = DahuaP2pAdapter(Vendor::Imou);
        let probed = adapter.probe(&ctx).unwrap();
        for kind in [CapabilityKind::Ptz, CapabilityKind::Audio] {
            let record = probed
                .capabilities
                .records()
                .iter()
                .find(|r| r.kind == kind)
                .unwrap();
            eprintln!("{kind:?}: {:?} ({})", record.status, record.evidence);
        }
        let channel = Channel::new(DeviceId::new(), 1, "Camera 1").unwrap();
        for mv in [vms_domain::PtzMove::RIGHT, vms_domain::PtzMove::LEFT] {
            let started = adapter.ptz(&ctx, &channel, mv, true);
            std::thread::sleep(Duration::from_millis(400));
            let stopped = adapter.ptz(&ctx, &channel, mv, false);
            eprintln!("{}: start {started:?}, stop {stopped:?}", mv.label());
        }
        match adapter.talk(&ctx, &channel) {
            Ok(mut line) => {
                eprintln!("talk opened: {:?}", line.codec);
                let silence = match line.codec {
                    TalkCodec::G711A => 0xd5,
                    TalkCodec::G711U => 0xff,
                };
                let mut sent = Ok(());
                for _ in 0..25 {
                    sent = sent.and(line.send(&[silence; 320]));
                    std::thread::sleep(Duration::from_millis(40));
                }
                eprintln!("sound sent: {sent:?}, closed: {:?}", line.close(&ctx));
            }
            Err(e) => eprintln!("talk: {e:?}"),
        }
    }
}
