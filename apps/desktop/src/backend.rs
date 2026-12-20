use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use vms_application::{
    AlarmWatch, AppService, CredentialChange, DeviceCredential, ExportOptions, ExportResult,
    ImportOptions, ImportReport, OpenedSetup, ProbeResult, RememberedLogin, Session,
};
use vms_domain::*;
use vms_media::MediaSource;
use vms_storage::AuditEvent;

use crate::gateway::{Gateway, range_path};
use crate::tile::{Stream, Want};

#[derive(Clone)]
pub enum Backend {
    Local(Arc<AppService>),
    Remote(Arc<Gateway>),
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
            Self::Remote(_) => false,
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

    pub fn snapshot_taken(&self, id: &ChannelId, file: &str) -> VmsResult<()> {
        match self {
            Self::Local(app) => app.snapshot_taken(id, file),
            Self::Remote(gateway) => gateway.snapshot(id, file),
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
            Self::Remote(_) => Ok(Vec::new()),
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

    local_only! {
        fn bootstrap_admin(user: &str, display: &str, pass: &str) -> User;
        fn set_remembered_login(user: &str, pass: &str, auto_login: bool) -> ();
        fn set_auto_login(auto_login: bool) -> ();
        fn clear_remembered_login() -> ();
        fn reset_workstation() -> ();
        fn secrets_ok() -> ();
        fn audit_events(limit: usize) -> Vec<AuditEvent>;
        fn verify_audit_chain() -> usize;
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
        fn save_layout(layout: &SavedLayout) -> ();
        fn delete_layout(id: &LayoutId) -> ();
        fn export_setup(opts: ExportOptions, password: &str, passphrase: &str) -> ExportResult;
        fn open_setup(file: &[u8], passphrase: &str) -> OpenedSetup;
        fn import_setup(opened: &OpenedSetup, opts: &ImportOptions) -> ImportReport;
        fn discover_devices(wait: Duration) -> Vec<vms_vendors::discovery::Discovered>;
        fn add_device(site: Option<&Site>, device: &mut Device, credential: Option<&DeviceCredential>, probe: &ProbeResult) -> Vec<Channel>;
        fn update_device(device: &Device, credential: CredentialChange, probe: Option<&ProbeResult>) -> Vec<Channel>;
        fn test_device(device: &Device, credential: Option<&DeviceCredential>, existing: Option<&DeviceId>) -> ProbeResult;
        fn device_username(id: &DeviceId) -> Option<String>;
        fn probe_device(id: &DeviceId) -> ProbeResult;
        fn reboot_device(id: &DeviceId) -> ();
        fn set_device_clock(id: &DeviceId) -> ();
        fn delete_device(id: &DeviceId) -> ();
        fn export_recording(id: &ChannelId, range: TimeRange, dir: &Path, cancel: &AtomicBool) -> vms_storage::ExportJob;
        fn talk(id: &ChannelId, stop: &AtomicBool) -> ();
        fn watch_alarms(id: &DeviceId, stop: &AtomicBool, on: impl FnMut(AlarmWatch)) -> ();
    }
}
