use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use vms_application::{
    AlarmWatch, AppService, CredentialChange, DeviceCredential, ExportOptions, ExportResult,
    ImportOptions, ImportReport, ProbeResult, RememberedLogin, Session, SetupPreview, SetupSummary,
};
use vms_domain::*;
use vms_media::MediaSource;
use vms_storage::AuditEvent;

use crate::gateway::{Gateway, SetupTicket, range_path};
use crate::tile::{Stream, Want};

#[derive(Clone)]
pub enum Backend {
    Local(Arc<AppService>),
    Remote(Arc<Gateway>),
}

pub enum OpenedSetup {
    Local(Box<vms_application::OpenedSetup>),
    Remote(Box<SetupTicket>),
}

impl OpenedSetup {
    pub fn summary(&self) -> &SetupSummary {
        match self {
            Self::Local(opened) => opened.summary(),
            Self::Remote(opened) => &opened.summary,
        }
    }

    pub fn preview(&self) -> &SetupPreview {
        match self {
            Self::Local(opened) => opened.preview(),
            Self::Remote(opened) => &opened.preview,
        }
    }
}

pub struct WorkspaceCatalog {
    pub sites: Vec<Site>,
    pub devices: Vec<Device>,
    pub channels: HashMap<DeviceId, Vec<Channel>>,
    pub capabilities: HashMap<DeviceId, CapabilitySet>,
}

impl From<Arc<AppService>> for Backend {
    fn from(app: Arc<AppService>) -> Self {
        Self::Local(app)
    }
}

macro_rules! local_only {
    ($(fn $method:ident($($arg:ident: $ty:ty),*) -> $result:ty;)*) => {
        $(
            pub fn $method(&self, $($arg: $ty),*) -> VmsResult<$result> {
                match self {
                    Self::Local(app) => app.$method($($arg),*),
                    Self::Remote(_) => Err(VmsError::Validation(
                        "This operation is not available in gateway mode.".into(),
                    )),
                }
            }
        )*
    };
}

impl Backend {
    pub fn remote(&self) -> Option<&Arc<Gateway>> {
        match self {
            Self::Local(_) => None,
            Self::Remote(gateway) => Some(gateway),
        }
    }

    pub fn needs_bootstrap(&self) -> VmsResult<bool> {
        match self {
            Self::Local(app) => app.needs_bootstrap(),
            Self::Remote(_) => Ok(false),
        }
    }

    pub fn login(&self, user: &str, password: &str) -> VmsResult<Session> {
        match self {
            Self::Local(app) => app.login(user, password),
            Self::Remote(gateway) => gateway.login(user, password),
        }
    }

    pub fn logout(&self) {
        match self {
            Self::Local(app) => app.logout(),
            Self::Remote(gateway) => gateway.logout(),
        }
    }

    pub fn current_user(&self) -> Option<User> {
        match self {
            Self::Local(app) => app.current_user(),
            Self::Remote(gateway) => gateway.current_user(),
        }
    }

    pub fn remembered_login(&self) -> Option<RememberedLogin> {
        match self {
            Self::Local(app) => app.remembered_login(),
            Self::Remote(_) => None,
        }
    }

    pub fn secret_backend(&self) -> &'static str {
        match self {
            Self::Local(app) => app.secret_backend(),
            Self::Remote(_) => "Gateway",
        }
    }

    pub fn can(&self, action: Action) -> bool {
        match self {
            Self::Local(app) => app.can(action),
            Self::Remote(gateway) => action == Action::ViewAudit && gateway.can(action),
        }
    }

    pub fn connection_options(
        &self,
        brand: Vendor,
    ) -> vms_application::easy_connect::ConnectionOptions {
        use vms_application::easy_connect::{Network, methods};
        let network = match self {
            Self::Local(_) => Network::Desktop,
            Self::Remote(gateway) => Network::Gateway {
                p2p_available: gateway.p2p_available(),
            },
        };
        methods(brand, network)
    }

    pub fn create_site(&self, site: Site) -> VmsResult<Site> {
        match self {
            Self::Local(app) => {
                app.save_site(&site)?;
                Ok(site)
            }
            Self::Remote(gateway) => gateway.create_site(&site),
        }
    }

    pub fn account_panel(
        &self,
        action: vms_application::account_panel::AccountAction,
    ) -> VmsResult<vms_application::account_panel::AccountPanel> {
        match self {
            Self::Local(app) => app.account_panel(action),
            Self::Remote(gateway) => gateway.account_panel(action),
        }
    }

    pub fn can_connect_devices(&self) -> bool {
        match self {
            Self::Local(app) => app.can(Action::ManageDevice),
            Self::Remote(gateway) => gateway.can(Action::ManageDevice),
        }
    }

    pub fn export_diagnostics(&self) -> VmsResult<Vec<u8>> {
        match self {
            Self::Local(app) => app.export_diagnostics(vms_diagnostics::Service::Desktop),
            Self::Remote(gateway) => gateway.export_diagnostics(),
        }
    }

    pub fn can_import_users(&self) -> bool {
        match self {
            Self::Local(app) => app.can(Action::ManageUsers),
            Self::Remote(gateway) => gateway.can(Action::ManageUsers),
        }
    }

    pub fn can_on_channel(&self, id: &ChannelId, action: Action) -> bool {
        match self {
            Self::Local(app) => app.can_on_channel(id, action),
            Self::Remote(gateway) => action != Action::Export && gateway.can_on_channel(id, action),
        }
    }

    pub fn catalog(&self) -> VmsResult<WorkspaceCatalog> {
        let mut channels = HashMap::new();
        let mut capabilities = HashMap::new();
        let (sites, devices) = match self {
            Self::Local(app) => {
                let sites = app.sites()?;
                let devices = app.devices(None)?;
                for device in &devices {
                    channels.insert(device.id.clone(), app.channels(&device.id)?);
                    capabilities.insert(device.id.clone(), app.capabilities(&device.id)?);
                }
                (sites, devices)
            }
            Self::Remote(gateway) => {
                let catalog = gateway.catalog()?;
                let devices = catalog
                    .devices
                    .into_iter()
                    .map(|entry| {
                        channels.insert(
                            entry.device.id.clone(),
                            entry.channels.into_iter().map(|ch| ch.channel).collect(),
                        );
                        capabilities.insert(
                            entry.device.id.clone(),
                            CapabilitySet::new(entry.capabilities),
                        );
                        entry.device
                    })
                    .collect();
                (catalog.sites, devices)
            }
        };
        Ok(WorkspaceCatalog {
            sites,
            devices,
            channels,
            capabilities,
        })
    }

    pub fn stream(&self, id: &ChannelId, want: Want) -> VmsResult<Stream> {
        let (action, quality, range, path) = match want {
            Want::Live(quality) => {
                let query = if quality == StreamQuality::Main {
                    "main"
                } else {
                    "sub"
                };
                (
                    Action::ViewLive,
                    quality,
                    None,
                    format!("/api/channels/{id}/stream.mjpeg?quality={query}"),
                )
            }
            Want::Play(range) | Want::Resume(range) => (
                Action::ViewRecording,
                StreamQuality::Main,
                Some(range),
                range_path(id, "playback.mjpeg", range),
            ),
        };
        match self {
            Self::Local(app) => match want {
                Want::Live(quality) => app.live_stream(id, quality).or_else(|error| {
                    if crate::tile::sub_falls_back(quality, &error) {
                        app.live_stream(id, StreamQuality::Main)
                    } else {
                        Err(error)
                    }
                }),
                Want::Play(range) | Want::Resume(range) => app.playback_stream(id, range),
            }
            .map(Stream::from),
            Self::Remote(gateway) => {
                if !gateway.can_on_channel(id, action) {
                    return Err(VmsError::PermissionDenied {
                        action,
                        target: id.to_string(),
                    });
                }
                Ok(Stream {
                    source: gateway.source(&path)?,
                    user: None,
                    range,
                    quality,
                })
            }
        }
    }

    pub fn preview_stream(&self, id: &ChannelId, range: TimeRange) -> VmsResult<MediaSource> {
        match self {
            Self::Local(app) => app.preview_stream(id, range).map(crate::tile::media_source),
            Self::Remote(gateway) => gateway.source(&range_path(id, "preview.mjpeg", range)),
        }
    }

    pub fn search_recordings_with_attempts(
        &self,
        id: &ChannelId,
        range: TimeRange,
    ) -> (VmsResult<Vec<RecordingSpan>>, u32) {
        match self {
            Self::Local(app) => app.search_recordings_with_attempts(id, range),
            Self::Remote(gateway) => (gateway.search(id, range), 0),
        }
    }

    pub fn ptz_nudge(&self, id: &ChannelId, mv: PtzMove, duration: Duration) -> VmsResult<()> {
        match self {
            Self::Local(app) => app.ptz_nudge(id, mv, duration),
            Self::Remote(gateway) => gateway.ptz(id, mv),
        }
    }

    pub fn groups(&self) -> VmsResult<Vec<CameraGroup>> {
        match self {
            Self::Local(app) => app.groups(),
            Self::Remote(_) => Ok(Vec::new()),
        }
    }

    pub fn layouts(&self) -> VmsResult<Vec<SavedLayout>> {
        match self {
            Self::Local(app) => app.layouts(),
            Self::Remote(gateway) => gateway.layouts(),
        }
    }

    pub fn save_layout(&self, layout: &SavedLayout, create: bool) -> VmsResult<()> {
        match self {
            Self::Local(app) => app.save_layout(layout),
            Self::Remote(gateway) => gateway.save_layout(layout, create),
        }
    }

    pub fn delete_layout(&self, id: &LayoutId) -> VmsResult<()> {
        match self {
            Self::Local(app) => app.delete_layout(id),
            Self::Remote(gateway) => gateway.delete_layout(id),
        }
    }

    pub fn audit_events(&self, limit: usize) -> VmsResult<Vec<AuditEvent>> {
        match self {
            Self::Local(app) => app.audit_events(limit),
            Self::Remote(gateway) => gateway.audit_events(limit),
        }
    }

    pub fn verify_audit_chain(&self) -> VmsResult<usize> {
        match self {
            Self::Local(app) => app.verify_audit_chain(),
            Self::Remote(gateway) => gateway.verify_audit_chain(),
        }
    }

    pub fn open_setup(&self, file: &[u8], passphrase: &str) -> VmsResult<OpenedSetup> {
        match self {
            Self::Local(app) => app
                .open_setup(file, passphrase)
                .map(Box::new)
                .map(OpenedSetup::Local),
            Self::Remote(gateway) => gateway
                .open_setup(file, passphrase)
                .map(Box::new)
                .map(OpenedSetup::Remote),
        }
    }

    pub fn import_setup(
        &self,
        opened: &OpenedSetup,
        options: &ImportOptions,
    ) -> VmsResult<ImportReport> {
        match (self, opened) {
            (Self::Local(app), OpenedSetup::Local(opened)) => app.import_setup(opened, options),
            (Self::Remote(gateway), OpenedSetup::Remote(opened)) => {
                gateway.import_setup(opened, options)
            }
            _ => Err(VmsError::Validation("Open the setup file again.".into())),
        }
    }

    pub fn secrets_ok(&self) -> VmsResult<()> {
        match self {
            Self::Local(app) => app.secrets_ok(),
            Self::Remote(gateway) => gateway.secrets_ok(),
        }
    }

    pub fn discover_devices(
        &self,
        wait: Duration,
    ) -> VmsResult<Vec<vms_vendors::discovery::Discovered>> {
        match self {
            Self::Local(app) => app.discover_devices(wait),
            Self::Remote(gateway) => gateway.discover_devices(),
        }
    }

    pub fn probe_device(&self, id: &DeviceId) -> VmsResult<ProbeResult> {
        match self {
            Self::Local(app) => app.probe_device(id),
            Self::Remote(gateway) => gateway.probe_device(id),
        }
    }

    pub fn test_device(
        &self,
        device: &Device,
        credential: Option<&DeviceCredential>,
        existing: Option<&DeviceId>,
        path: Option<&str>,
        stop: Arc<AtomicBool>,
    ) -> VmsResult<ProbeResult> {
        if stop.load(std::sync::atomic::Ordering::Acquire) {
            return Err(VmsError::Cancelled);
        }
        match self {
            Self::Local(app) => app.test_device_cancellable(
                device,
                credential,
                existing,
                path.map(|main| (main, None)),
                Some(stop),
            ),
            Self::Remote(gateway) if existing.is_none() => match path {
                Some(path) => gateway.test_rtsp_device(device, path, credential, &stop),
                None => gateway.test_device(device, credential, &stop),
            },
            Self::Remote(_) => Err(VmsError::Validation(
                "Editing connections is not available in desktop gateway mode.".into(),
            )),
        }
    }

    pub fn preview_device(
        &self,
        device: &Device,
        credential: Option<&DeviceCredential>,
        probe: &ProbeResult,
        index: u32,
        cancelled: &AtomicBool,
    ) -> VmsResult<vms_media::Frame> {
        match self {
            Self::Local(app) => app.preview_device(device, credential, probe, index, cancelled),
            Self::Remote(gateway) => gateway.preview_device(device, probe, index, cancelled),
        }
    }

    pub fn discard_test(&self, device: &Device) {
        if let Self::Remote(gateway) = self {
            gateway.discard_test(&device.id);
        } else if device.vendor.uses_p2p() {
            let device = device.clone();
            let _ =
                std::thread::Builder::new().spawn(move || vms_vendors::discard_p2p_draft(&device));
        }
    }

    pub fn add_device(
        &self,
        site: Option<&Site>,
        device: &mut Device,
        credential: Option<&DeviceCredential>,
        probe: &ProbeResult,
        inventory_only: bool,
    ) -> VmsResult<Vec<Channel>> {
        match self {
            Self::Local(app) => app.add_device(site, device, credential, probe),
            Self::Remote(gateway) => {
                gateway.add_device(site, device, credential, probe, inventory_only)
            }
        }
    }

    pub fn inspect_device_certificate(
        &self,
        draft: &Device,
        existing: Option<&DeviceId>,
    ) -> VmsResult<Option<String>> {
        match self {
            Self::Local(app) => app.inspect_device_certificate(draft, existing),
            Self::Remote(gateway) => gateway.inspect_device_certificate(draft, existing),
        }
    }

    pub fn trust_device_certificate(
        &self,
        draft: &Device,
        existing: Option<&DeviceId>,
        fingerprint: &str,
    ) -> VmsResult<()> {
        match self {
            Self::Local(app) => app.trust_device_certificate(draft, existing, fingerprint),
            Self::Remote(gateway) => {
                gateway.change_device_certificate(draft, existing, Some(fingerprint))
            }
        }
    }

    pub fn reset_device_certificate(
        &self,
        draft: &Device,
        existing: Option<&DeviceId>,
    ) -> VmsResult<()> {
        match self {
            Self::Local(app) => app.reset_device_certificate(draft, existing),
            Self::Remote(gateway) => gateway.change_device_certificate(draft, existing, None),
        }
    }

    pub fn last_view(&self) -> VmsResult<Option<SavedLayout>> {
        match self {
            Self::Local(app) => app.last_view(),
            Self::Remote(_) => Ok(None),
        }
    }

    pub fn save_last_view(&self, grid: GridSize, slots: &[Option<ChannelId>]) -> VmsResult<()> {
        match self {
            Self::Local(app) => app.save_last_view(grid, slots),
            Self::Remote(_) => Ok(()),
        }
    }

    pub fn alarm_history(
        &self,
        filter: &AlarmFilter,
        cursor: Option<&AlarmCursor>,
        limit: usize,
    ) -> VmsResult<AlarmPage> {
        match self {
            Self::Local(app) => app.alarm_history(filter, cursor, limit),
            Self::Remote(app) => app.alarm_history(filter, cursor, limit),
        }
    }

    pub fn acknowledge_alarm(&self, id: &AlarmId) -> VmsResult<StoredAlarm> {
        match self {
            Self::Local(app) => app.acknowledge_alarm(id),
            Self::Remote(app) => app.acknowledge_alarm(id),
        }
    }

    pub fn notification_rules(&self, target: &NotificationTarget) -> VmsResult<NotificationRules> {
        match self {
            Self::Local(app) => app.notification_rules(target),
            Self::Remote(app) => app.notification_rules(target),
        }
    }

    pub fn set_notification_rules(
        &self,
        target: &NotificationTarget,
        rules: &NotificationRules,
    ) -> VmsResult<()> {
        match self {
            Self::Local(app) => app.set_notification_rules(target, rules),
            Self::Remote(app) => app.set_notification_rules(target, rules),
        }
    }

    local_only! {
        fn bootstrap_admin(user: &str, display: &str, pass: &str) -> User;
        fn set_remembered_login(user: &str, pass: &str, auto_login: bool) -> ();
        fn set_auto_login(auto_login: bool) -> ();
        fn clear_remembered_login() -> ();
        fn reset_workstation() -> ();
        fn users() -> Vec<User>;
        fn user_grants(id: &UserId) -> Vec<Grant>;
        fn create_user(user: &User, password: &str, grants: &[Grant]) -> ();
        fn update_user_access(user: &User, grants: &[Grant]) -> ();
        fn reset_user_password(id: &UserId, pass: &str) -> ();
        fn save_site(site: &Site) -> ();
        fn delete_site(id: &SiteId) -> ();
        fn save_channel(channel: &Channel) -> ();
        fn save_group(group: &CameraGroup) -> ();
        fn delete_group(id: &GroupId) -> ();
        fn export_setup(opts: ExportOptions, password: &str, passphrase: &str) -> ExportResult;
        fn update_device(device: &Device, credential: CredentialChange, probe: Option<&ProbeResult>) -> Vec<Channel>;
        fn device_username(id: &DeviceId) -> Option<String>;
        fn reboot_device(id: &DeviceId) -> ();
        fn set_device_clock(id: &DeviceId) -> ();
        fn delete_device(id: &DeviceId) -> ();
        fn export_recording(id: &ChannelId, range: TimeRange, dir: &Path, cancel: &AtomicBool) -> vms_storage::ExportJob;
        fn talk(id: &ChannelId, stop: &AtomicBool) -> ();
        fn watch_alarms(id: &DeviceId, stop: &AtomicBool, on: impl FnMut(AlarmWatch)) -> ();
        fn snapshot_taken(id: &ChannelId, file: &str) -> ();
    }
}
