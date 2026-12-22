use crate::{AppService, DeviceCredential, ProbeResult, RtspStatus, devices, media_source};
use serde::Serialize;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use vms_domain::*;
use vms_media::{Frame, LiveConfig, LiveSession};
use vms_storage::AuditOutcome;
use vms_vendors::discovery::Discovered;
use vms_vendors::{DeviceContext, adapter_for};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct ConnectionOptions {
    pub brand: Vendor,
    pub account: &'static str,
    pub account_reason: &'static str,
    pub local: Option<Vendor>,
    pub compatibility: &'static [Vendor],
    pub p2p: Option<Vendor>,
}

pub const BRANDS: [Vendor; 4] = [
    Vendor::Hikvision,
    Vendor::Dahua,
    Vendor::Ezviz,
    Vendor::Imou,
];

pub fn connection_options(brand: Vendor) -> ConnectionOptions {
    methods(brand, Network::Desktop)
}

#[derive(Clone, Copy)]
pub enum Network {
    Desktop,
    Gateway { p2p_available: bool },
}

pub fn methods(brand: Vendor, network: Network) -> ConnectionOptions {
    let service = match network {
        Network::Desktop => vms_vendors::p2p_available(),
        Network::Gateway { p2p_available } => p2p_available,
    };
    let (brand, account, account_reason, local, p2p) = match brand {
        Vendor::Hikvision | Vendor::HikConnect | Vendor::HikConnectAccount => (
            Vendor::Hikvision,
            "Hik-Connect",
            "Signing in with a Hik-Connect account is experimental and off until an administrator turns its trial on. You can also find the recorder on its network or use a gateway at the site.",
            Some(Vendor::Hikvision),
            None,
        ),
        Vendor::Dahua | Vendor::DahuaEasy4ip => (
            Vendor::Dahua,
            "DMSS",
            "DMSS account import is unavailable. Use the device password on the local network or a gateway at the site.",
            Some(Vendor::Dahua),
            service.then_some(Vendor::DahuaEasy4ip),
        ),
        Vendor::Ezviz | Vendor::EzvizCloud | Vendor::EzvizAccount => (
            Vendor::Ezviz,
            "EZVIZ",
            "Signing in with an EZVIZ account is experimental and off until an administrator turns its trial on. You can also enable local RTSP on a supported camera and connect on its network or through a gateway there.",
            Some(Vendor::Ezviz),
            None,
        ),
        Vendor::Imou => (
            Vendor::Imou,
            "Imou Life",
            if service {
                "Account import is unverified. Use the serial number for P2P or choose ONVIF or RTSP if enabled on this camera."
            } else {
                "Account import is unverified. Use ONVIF or RTSP if enabled on this camera, directly or via a gateway at the site."
            },
            None,
            service.then_some(Vendor::Imou),
        ),
        Vendor::GenericRtsp | Vendor::Onvif => (
            brand,
            "",
            "This protocol connects directly to a device.",
            Some(brand),
            None,
        ),
    };
    ConnectionOptions {
        brand,
        account,
        account_reason,
        local,
        compatibility: match brand {
            Vendor::Ezviz => &[Vendor::GenericRtsp],
            Vendor::GenericRtsp | Vendor::Onvif => &[],
            _ => &[Vendor::Onvif, Vendor::GenericRtsp],
        },
        p2p,
    }
}

pub fn matches_serial(device: &Discovered, brand: Vendor, serial: &str) -> bool {
    let serial = serial.trim();
    vms_domain::validate_device_serial(serial).is_ok()
        && device
            .vendor
            .is_none_or(|found| connection_options(found).brand == connection_options(brand).brand)
        && device
            .serial
            .as_deref()
            .is_some_and(|candidate| candidate.eq_ignore_ascii_case(serial))
}

/// A successful device probe. Only the operator's label and destination may change
/// before import. The transport and credentials always come from the same test.
pub struct CheckedDevice {
    device: Device,
    credential: Option<DeviceCredential>,
    probe: ProbeResult,
    owner: UserId,
    checked: Instant,
}

impl Drop for CheckedDevice {
    fn drop(&mut self) {
        vms_vendors::discard_p2p_draft(&self.device);
    }
}

impl CheckedDevice {
    pub fn expired(&self) -> bool {
        self.checked.elapsed() >= Duration::from_secs(300)
    }

    pub fn probe(&self) -> &ProbeResult {
        &self.probe
    }

    fn authorize(&self, app: &AppService) -> VmsResult<()> {
        let user = app.authorize(Action::ManageDevice, &AccessTarget::global())?;
        if self.expired() || user.id != self.owner {
            return Err(VmsError::Validation(
                "Test the device again. The connection check expired.".into(),
            ));
        }
        Ok(())
    }

    pub fn duplicate(&self, app: &AppService) -> VmsResult<Option<String>> {
        self.authorize(app)?;
        AppService::added_as(
            &app.db.lock(),
            &self.device,
            self.probe.serial.as_deref(),
            None,
        )
    }

    pub fn preview(&self, app: &AppService, index: u32, cancel: &AtomicBool) -> VmsResult<Frame> {
        self.authorize(app)?;
        let frame = app.preview_device(
            &self.device,
            self.credential.as_ref(),
            &self.probe,
            index,
            cancel,
        )?;
        self.authorize(app)?;
        Ok(frame)
    }

    pub fn save(
        &self,
        app: &AppService,
        site: Option<SiteId>,
        name: Option<String>,
        new_site: Option<&Site>,
    ) -> VmsResult<(Device, Vec<Channel>)> {
        self.authorize(app)?;
        let mut device = self.device.clone();
        if let Some(site) = site {
            device.site_id = site;
        }
        if let Some(name) = name {
            device.name = name;
        }
        let channels =
            app.add_device(new_site, &mut device, self.credential.as_ref(), &self.probe)?;
        device.credential_ref = None;
        Ok((device, channels))
    }
}

impl AppService {
    pub fn check_connection(
        &self,
        mut device: Device,
        credential: Option<DeviceCredential>,
        paths: Option<(&str, Option<&str>)>,
        cancelled: Arc<AtomicBool>,
    ) -> VmsResult<CheckedDevice> {
        let owner = self
            .authorize(Action::ManageDevice, &AccessTarget::global())?
            .id;
        let choices = connection_options(device.vendor);
        if ![choices.local, choices.p2p].contains(&Some(device.vendor)) {
            if device.vendor.uses_p2p() {
                return Err(VmsError::Validation(
                    "P2P is unavailable on this host. Choose a device on its local network or use a site gateway.".into(),
                ));
            }
            return Err(VmsError::Validation(choices.account_reason.into()));
        }
        devices::normalize_ports(&mut device);
        let probe = self.test_device_cancellable(
            &device,
            credential.as_ref(),
            None,
            paths,
            Some(cancelled),
        )?;
        let checked = CheckedDevice {
            device,
            credential,
            probe,
            owner,
            checked: Instant::now(),
        };
        checked.authorize(self)?;
        Ok(checked)
    }

    pub fn preview_device(
        &self,
        draft: &Device,
        credential: Option<&DeviceCredential>,
        probe: &ProbeResult,
        index: u32,
        cancelled: &AtomicBool,
    ) -> VmsResult<Frame> {
        let user = self.authorize(Action::ManageDevice, &AccessTarget::global())?;
        let active = || !cancelled.load(Ordering::Acquire);
        let result = (|| {
            if !active() {
                return Err(VmsError::Cancelled);
            }
            draft.validate()?;
            let found = probe
                .channels
                .iter()
                .find(|ch| ch.index == index)
                .ok_or_else(|| {
                    VmsError::Validation("Choose a channel found by this test.".into())
                })?;
            if probe.management_refused {
                return Err(VmsError::device(
                    DeviceProblem::AccessDenied,
                    "The recorder refused a management request. Check the device account before trying video.",
                ));
            }
            match probe.rtsp {
                RtspStatus::CredentialsRejected => return Err(VmsError::AuthenticationFailed),
                RtspStatus::UnsupportedAuth => {
                    return Err(VmsError::device(
                        DeviceProblem::UnsupportedAuth,
                        "Unsupported video sign-in method.",
                    ));
                }
                _ => {}
            }
            let mut device = draft.clone();
            device.kind = probe.kind;
            device.clock_offset_ms = probe.clock_offset_ms();
            let channel = devices::new_channel(&device.id, found)?;
            let ctx = DeviceContext::new(&device, credential, &self.http)
                .with_channels(std::slice::from_ref(&channel));
            let stream =
                adapter_for(device.vendor).live_stream(&ctx, &channel, StreamQuality::Sub)?;
            if !active() {
                return Err(VmsError::Cancelled);
            }
            let timeout = Duration::from_secs(if device.vendor.uses_p2p() { 15 } else { 10 });
            let session = LiveSession::start(
                media_source(stream),
                LiveConfig {
                    max_width: 640,
                    max_height: 360,
                    max_fps: Some(5),
                    connect_timeout: timeout,
                    policy: ReconnectPolicy {
                        max_attempts: 0,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            );
            let deadline = Instant::now() + timeout;
            while active() && Instant::now() < deadline {
                if let Some(frame) = session.latest_frame() {
                    if !self.can(Action::ManageDevice)
                        || self.current_user().is_none_or(|u| u.id != user.id)
                    {
                        return Err(VmsError::Unauthenticated);
                    }
                    return Ok(frame);
                }
                if let SessionState::Offline { failure, .. } = session.state() {
                    return Err(preview_error(failure));
                }
                std::thread::sleep(Duration::from_millis(40));
            }
            Err(if active() {
                VmsError::device(
                    DeviceProblem::RtspTimeout,
                    "No video frame arrived. Check the video service or try another channel.",
                )
            } else {
                VmsError::Cancelled
            })
        })();
        self.audit(
            Some(&user),
            "device.preview",
            draft.id.as_str(),
            if result.is_ok() {
                AuditOutcome::Success
            } else {
                AuditOutcome::Failed
            },
            &format!("channel={index}"),
        );
        result
    }
}

fn preview_error(failure: FailureKind) -> VmsError {
    match failure {
        FailureKind::Authentication => VmsError::AuthenticationFailed,
        FailureKind::AccessDenied => VmsError::device(
            DeviceProblem::AccessDenied,
            "This account cannot watch this channel.",
        ),
        FailureKind::NotFound => VmsError::device(
            DeviceProblem::StreamNotFound,
            "Video stream unavailable. Try another channel or check the stream path.",
        ),
        FailureKind::Transport | FailureKind::Stalled => VmsError::device(
            DeviceProblem::RtspUnavailable,
            "Check that RTSP is enabled and the video port is reachable.",
        ),
        FailureKind::DeviceLimit | FailureKind::ResourceLimit => VmsError::device(
            DeviceProblem::DeviceBusy,
            "Close an unused stream and try again.",
        ),
        _ => VmsError::Media(
            "No frame could be decoded. Check the camera codec and stream settings.".into(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::service;

    #[test]
    fn expired_or_unowned_checks_never_open_media_or_persist_a_device() {
        let app = service();
        let site = Site::new("Test", "UTC").unwrap();
        app.save_site(&site).unwrap();
        let mut checked = CheckedDevice {
            device: Device::new(site.id, "Camera", Vendor::Hikvision, "127.0.0.1"),
            credential: None,
            probe: ProbeResult::new(DeviceKind::Nvr, chrono::Utc::now()),
            owner: UserId::new(),
            checked: Instant::now(),
        };
        let stop = AtomicBool::new(false);
        assert!(checked.save(&app, None, None, None).is_err());
        checked.owner = app.current_user().unwrap().id;
        checked.checked -= Duration::from_secs(301);
        assert!(checked.preview(&app, 1, &stop).is_err());
        assert!(checked.save(&app, None, None, None).is_err());
        assert!(app.devices(None).unwrap().is_empty());
        checked.checked = Instant::now();
        checked
            .probe
            .channels
            .push(crate::ProbedChannel::new(1, "Camera"));
        checked.probe.management_refused = true;
        assert_eq!(
            checked
                .preview(&app, 1, &stop)
                .unwrap_err()
                .device_problem(),
            DeviceProblem::AccessDenied
        );
        checked.probe.management_refused = false;
        checked.probe.rtsp = RtspStatus::CredentialsRejected;
        assert_eq!(
            checked.preview(&app, 1, &stop).unwrap_err(),
            VmsError::AuthenticationFailed
        );
        app.logout();
        assert!(matches!(
            checked.save(&app, None, None, None),
            Err(VmsError::Unauthenticated)
        ));
    }

    #[test]
    fn labels_never_select_token_adapters_or_promote_a_partial_serial() {
        for (vendor, local, p2p) in [
            (Vendor::Hikvision, Some(Vendor::Hikvision), None),
            (Vendor::Ezviz, Some(Vendor::Ezviz), None),
            (
                Vendor::Dahua,
                Some(Vendor::Dahua),
                Some(Vendor::DahuaEasy4ip),
            ),
            (Vendor::Imou, None, Some(Vendor::Imou)),
        ] {
            let lan = methods(
                vendor,
                Network::Gateway {
                    p2p_available: false,
                },
            );
            assert_eq!(lan.p2p, None);
            assert!(!lan.account_reason.contains("serial number"));
            assert_eq!(lan.local, local);
            assert_eq!(
                lan.compatibility.contains(&Vendor::Onvif),
                vendor != Vendor::Ezviz
            );
            assert!(lan.compatibility.contains(&Vendor::GenericRtsp));
            assert!(lan.compatibility.iter().all(|v| !v.uses_serial()));
            assert_eq!(lan.local, connection_options(vendor).local);
            let options = methods(
                vendor,
                Network::Gateway {
                    p2p_available: true,
                },
            );
            assert_eq!((options.local, options.p2p), (local, p2p));
            if vendor == Vendor::Imou {
                assert!(options.account_reason.contains("P2P"));
            }
            assert!(!options.account_reason.is_empty());
            let mut found = Discovered {
                address: "192.0.2.4".into(),
                model: None,
                vendor: Some(vendor),
                serial: None,
            };
            assert!(!matches_serial(&found, vendor, "A12345678"));
            found.serial = Some("A12345678".into());
            assert!(matches_serial(&found, vendor, "a12345678"));
            assert!(!matches_serial(&found, vendor, "12345678"));
            assert!(!matches_serial(&found, Vendor::Onvif, "A12345678"));
        }
    }
}
