//! Many shops viewed as one (docs/SITE_LINK.md). Each shop's gateway is reached through
//! its own Site Link forward at the center and viewed as the read-only owner.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use vms_domain::{ChannelId, SiteId, VmsError, VmsResult};
use vms_sitelink::{
    CertPin, Code, Invite, LinkError, LinkState, OwnerToken, SiteForward, forward_site,
    request_code, site_status,
};

use crate::gateway::{Catalog, Gateway};

/// A shop the center views: the site its agent is paired with at the hub, and its name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shop {
    pub site: SiteId,
    pub name: String,
}

/// The shops behind one hub. Nothing here holds the lock across a network call, so a
/// shop can be joined or refreshed on its own thread while the others are viewed.
pub struct Fleet {
    hub: SocketAddr,
    /// `None` only for a plaintext hub, which a saved console allows only on loopback.
    pin: Option<CertPin>,
    /// The hub's agent address, which shops dial, when the owner saved one.
    agent: Option<SocketAddr>,
    owner: OwnerToken,
    roster: RwLock<Roster>,
}

#[derive(Default)]
struct Roster {
    members: Vec<Member>,
    /// The gateway that serves each channel, rebuilt whenever a member changes.
    routes: HashMap<ChannelId, Arc<Gateway>>,
}

struct Member {
    shop: Shop,
    /// The shop's origin at the center. It stays open while the shop is offline, so the
    /// origin, and every video source that points at it, outlives a reconnect.
    forward: SiteForward,
    /// `None` while the shop does not answer.
    gateway: Option<Arc<Gateway>>,
}

impl Fleet {
    /// Every shop is reached through the hub's center listener at `hub`, presenting `owner`.
    /// With `pin`, each connection to the hub is TLS that trusts only the certificate the pin
    /// names, and the owner token is sent only after the handshake. With `pin` and `agent`,
    /// the hub's agent address, a new shop gets an [`Invite`].
    pub fn new(
        hub: SocketAddr,
        owner: OwnerToken,
        pin: Option<CertPin>,
        agent: Option<SocketAddr>,
    ) -> Self {
        Self {
            hub,
            pin,
            agent,
            owner,
            roster: RwLock::default(),
        }
    }

    /// Adds `shop`, replacing any member for its site, and views it. A shop that does not
    /// answer joins offline. Fails only when no loopback port can be opened for it.
    pub fn join(&self, shop: Shop) -> VmsResult<()> {
        let forward = forward_site(
            self.hub,
            self.pin.clone(),
            self.owner.clone(),
            shop.site.clone(),
        )
        .map_err(|error| VmsError::Network(format!("Could not open a local port: {error}")))?;
        let gateway = view(forward.local_addr());
        let mut roster = self.write();
        roster
            .members
            .retain(|member| member.shop.site != shop.site);
        roster.members.push(Member {
            shop,
            forward,
            gateway,
        });
        roster.reroute();
        Ok(())
    }

    /// The hub's center address, saved with the shops.
    pub fn hub(&self) -> SocketAddr {
        self.hub
    }

    /// The fingerprint of the hub certificate this fleet pins, saved with the shops.
    pub fn fingerprint(&self) -> Option<&str> {
        self.pin.as_ref().map(CertPin::as_str)
    }

    /// The hub's agent address, which shops dial, saved with the shops.
    pub fn agent(&self) -> Option<SocketAddr> {
        self.agent
    }

    /// What a shop scans to pair with `code` over TLS: the hub's agent address, its pin and
    /// the code. `None` unless the fleet has both the pin and the agent address.
    pub fn invite(&self, code: &Code) -> Option<Invite> {
        Some(Invite {
            hub_agent: self.agent?,
            pin: self.pin.clone()?,
            code: code.clone(),
        })
    }

    /// A new site and a one-time code that pairs the next shop presenting it within `ttl`.
    pub fn mint(&self, ttl: Duration) -> VmsResult<(SiteId, Code)> {
        let site = SiteId::new();
        let code = request_code(self.hub, self.pin.as_ref(), &self.owner, &site, ttl)
            .map_err(unreachable_hub)?;
        Ok((site, code))
    }

    /// Whether `site`'s shop is paired with the hub right now.
    pub fn status(&self, site: &SiteId) -> VmsResult<LinkState> {
        site_status(self.hub, self.pin.as_ref(), &self.owner, site).map_err(unreachable_hub)
    }

    pub fn remove(&self, site: &SiteId) {
        let mut roster = self.write();
        roster.members.retain(|member| &member.shop.site != site);
        roster.reroute();
    }

    /// Views `site` again: re-reads its catalog while it answers, and reconnects it through
    /// the same origin once it does not.
    pub fn refresh(&self, site: &SiteId) {
        let Some((origin, gateway)) = self
            .read()
            .members
            .iter()
            .find(|member| &member.shop.site == site)
            .map(|member| (member.forward.local_addr(), member.gateway.clone()))
        else {
            return;
        };
        let gateway = match gateway {
            Some(gateway) if gateway.refresh().is_ok() => Some(gateway),
            _ => view(origin),
        };
        let mut roster = self.write();
        if let Some(member) = roster
            .members
            .iter_mut()
            .find(|member| &member.shop.site == site && member.forward.local_addr() == origin)
        {
            member.gateway = gateway;
        }
        roster.reroute();
    }

    /// Each shop in the order it joined, Online while it answers and Offline otherwise.
    pub fn shops(&self) -> Vec<(Shop, LinkState)> {
        self.read()
            .members
            .iter()
            .map(|member| {
                let state = match member.gateway {
                    Some(_) => LinkState::Online,
                    None => LinkState::Offline,
                };
                (member.shop.clone(), state)
            })
            .collect()
    }

    /// The catalog of every shop that answers.
    pub fn catalogs(&self) -> Vec<Catalog> {
        self.read()
            .members
            .iter()
            .filter_map(|member| member.gateway.as_ref()?.catalog().ok())
            .collect()
    }

    /// The gateway of the shop that serves channel `id`.
    pub fn route(&self, id: &ChannelId) -> VmsResult<Arc<Gateway>> {
        self.read()
            .routes
            .get(id)
            .cloned()
            .ok_or_else(|| VmsError::NotFound {
                entity: "channel",
                id: id.to_string(),
            })
    }

    fn read(&self) -> RwLockReadGuard<'_, Roster> {
        self.roster.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> RwLockWriteGuard<'_, Roster> {
        self.roster.write().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Roster {
    fn reroute(&mut self) {
        let mut routes = HashMap::new();
        for gateway in self
            .members
            .iter()
            .filter_map(|member| member.gateway.as_ref())
        {
            for device in gateway.catalog().map_or_else(|_| Vec::new(), |c| c.devices) {
                for entry in device.channels {
                    routes.insert(entry.channel.id, Arc::clone(gateway));
                }
            }
        }
        self.routes = routes;
    }
}

fn unreachable_hub(error: LinkError) -> VmsError {
    VmsError::Network(format!("Could not reach the Site Link hub: {error}"))
}

/// The shop at the forward `origin`, viewed as the read-only owner, or `None` while it does
/// not answer.
fn view(origin: SocketAddr) -> Option<Arc<Gateway>> {
    Gateway::connect_read_only(&format!("http://{origin}"))
        .ok()
        .map(Arc::new)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::net::SocketAddr;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread::{self, JoinHandle};
    use std::time::{Duration, Instant};

    use tiny_http::Server;
    use vms_application::{AppService, DeviceCredential};
    use vms_domain::*;
    use vms_media::{LiveConfig, LiveSession};
    use vms_security::MemorySecretStore;
    use vms_simulator::isapi::{IsapiConfig, IsapiServer};
    use vms_simulator::{SimConfig, SimServer};
    use vms_sitelink::{
        Agent, CertPin, Code, Hub, HubIdentity, IdentityPem, Invite, LinkState, OwnerToken,
        proxy_to,
    };
    use vms_storage::Database;

    use super::{Fleet, Shop};
    use crate::backend::{Backend, WorkspaceCatalog};
    use crate::site_link_config::{self, SiteLinkConfig};
    use crate::tile::Want;

    const ADMIN: &str = "Admin-password1!";
    const CAMERA: &str = "Camera-password3!";

    /// One shop: a recorder with one camera, sending `width` x `height` video, behind a real
    /// gateway with its Site Link listener on.
    pub(crate) struct ShopLab {
        shop: Shop,
        site: Site,
        pub(crate) device: DeviceId,
        channel: ChannelId,
        listener: SocketAddr,
        stop: Arc<AtomicBool>,
        serving: JoinHandle<std::io::Result<()>>,
        _app: AppService,
        _recorder: (SimServer, IsapiServer),
        _dir: tempfile::TempDir,
    }

    impl ShopLab {
        pub(crate) fn open(name: &str, width: u32, height: u32) -> Self {
            let rtsp = SimServer::start(&SimConfig {
                port: 0,
                cameras: 1,
                width,
                height,
                credentials: Some(("camera".into(), CAMERA.into())),
                ..Default::default()
            })
            .unwrap();
            let isapi = IsapiServer::start(IsapiConfig {
                port: 0,
                cameras: 1,
                username: "camera".into(),
                password: CAMERA.into(),
            })
            .unwrap();
            let dir = tempfile::tempdir().unwrap();
            let app = AppService::new(
                Database::open(dir.path().join("shop.sqlite3")).unwrap(),
                Arc::new(MemorySecretStore::default()),
            );
            app.bootstrap_admin("admin", "Admin", ADMIN).unwrap();
            app.login("admin", ADMIN).unwrap();
            let site = Site::new(name, "UTC").unwrap();
            app.save_site(&site).unwrap();
            let mut device = Device::new(
                site.id.clone(),
                format!("{name} recorder"),
                Vendor::Hikvision,
                "127.0.0.1",
            );
            device.http_port = isapi.port;
            device.rtsp_port = rtsp.port;
            let credential = DeviceCredential::new("camera", CAMERA);
            let probe = app.test_device(&device, Some(&credential), None).unwrap();
            let channel = app
                .add_device(None, &mut device, Some(&credential), &probe)
                .unwrap()
                .remove(0);

            let server = Server::http("127.0.0.1:0").unwrap();
            let site_link = unified_vms_gateway::SiteLinkListener::bind("127.0.0.1:0").unwrap();
            let listener = site_link.server_addr().to_ip().unwrap();
            let gateway = unified_vms_gateway::Gateway::new(
                app.isolated_session(),
                false,
                dir.path(),
                &MemorySecretStore::default(),
            );
            let stop = Arc::new(AtomicBool::new(false));
            let stopping = stop.clone();
            let serving =
                thread::spawn(move || gateway.serve_until(server, Some(site_link), &stopping));
            Self {
                shop: Shop {
                    site: SiteId::new(),
                    name: name.into(),
                },
                site,
                device: device.id,
                channel: channel.id,
                listener,
                stop,
                serving,
                _app: app,
                _recorder: (rtsp, isapi),
                _dir: dir,
            }
        }

        /// Runs the shop's agent, paired with its site at `hub`.
        fn pair(&self, hub: &Hub) -> Agent {
            self.pair_with_code(
                hub,
                &hub.pair(self.shop.site.clone(), Duration::from_secs(600)),
            )
        }

        /// Runs the shop's agent, paired at `hub` with the code the console was given.
        pub(crate) fn pair_with_code(&self, hub: &Hub, code: &Code) -> Agent {
            Agent::connect(hub.agent_addr(), None, code, proxy_to(self.listener)).unwrap()
        }

        /// Runs the shop's agent, paired over TLS with only what `invite` carries.
        pub(crate) fn pair_with_invite(&self, invite: &Invite) -> Agent {
            Agent::connect(
                invite.hub_agent,
                Some(&invite.pin),
                &invite.code,
                proxy_to(self.listener),
            )
            .unwrap()
        }

        pub(crate) fn close(self) {
            self.stop.store(true, Ordering::Release);
            self.serving.join().unwrap().unwrap();
        }
    }

    #[test]
    fn fleet_views_every_linked_shop_as_one_read_only_catalog() {
        vms_media::init().unwrap();
        let owner = OwnerToken::parse("fleet-test-owner-token").unwrap();
        let hub = Hub::bind("127.0.0.1:0", "127.0.0.1:0", owner.clone()).unwrap();
        let north = ShopLab::open("North", 320, 240);
        let south = ShopLab::open("South", 480, 360);
        let _south_agent = south.pair(&hub);
        let fleet = Arc::new(Fleet::new(hub.center_addr(), owner, None, None));
        let desktop = Backend::Fleet(fleet.clone());

        fleet.join(north.shop.clone()).unwrap();
        fleet.join(south.shop.clone()).unwrap();

        assert_eq!(
            fleet.shops(),
            [
                (north.shop.clone(), LinkState::Offline),
                (south.shop.clone(), LinkState::Online),
            ]
        );
        let catalog = desktop.catalog().unwrap();
        assert_eq!(catalog.sites, std::slice::from_ref(&south.site));
        assert_eq!(device_ids(&catalog), [&south.device]);
        assert!(matches!(
            desktop.stream(&north.channel, Want::Live(StreamQuality::Main)),
            Err(VmsError::NotFound { .. })
        ));
        assert_eq!(frame_size(&desktop, &south.channel), (480, 360));

        let _north_agent = north.pair(&hub);
        fleet.refresh(&north.shop.site);

        assert_eq!(
            fleet.shops(),
            [
                (north.shop.clone(), LinkState::Online),
                (south.shop.clone(), LinkState::Online),
            ]
        );
        let catalog = desktop.catalog().unwrap();
        assert_eq!(catalog.sites, [north.site.clone(), south.site.clone()]);
        assert_eq!(device_ids(&catalog), [&north.device, &south.device]);
        assert_eq!(channel_ids(&catalog, &north.device), [&north.channel]);
        assert_eq!(channel_ids(&catalog, &south.device), [&south.channel]);
        assert!(catalog.capabilities.contains_key(&north.device));
        assert!(catalog.capabilities.contains_key(&south.device));
        assert_eq!(frame_size(&desktop, &north.channel), (320, 240));
        assert_eq!(frame_size(&desktop, &south.channel), (480, 360));
        assert!(matches!(
            desktop.stream(&ChannelId::new(), Want::Live(StreamQuality::Main)),
            Err(VmsError::NotFound { .. })
        ));

        let user = desktop.current_user().unwrap();
        assert_eq!(user.username, vms_application::READ_ONLY_OWNER);
        for channel in [&north.channel, &south.channel] {
            for action in [Action::ViewLive, Action::ViewRecording, Action::Snapshot] {
                assert!(desktop.can_on_channel(channel, action), "{action:?}");
            }
            assert!(!desktop.can_on_channel(channel, Action::Ptz));
            assert!(!desktop.can_on_channel(channel, Action::Export));
        }
        assert!(desktop.can(Action::ViewLive));
        assert!(!desktop.can(Action::ManageDevice));
        assert!(!desktop.can(Action::ViewAudit));
        assert!(!desktop.can_connect_devices());
        assert!(matches!(
            desktop.create_site(Site::new("Other", "UTC").unwrap()),
            Err(VmsError::Validation(_))
        ));
        assert!(matches!(
            desktop.login("admin", ADMIN),
            Err(VmsError::Validation(_))
        ));
        assert!(matches!(
            desktop.ptz_nudge(&south.channel, PtzMove::UP, Duration::from_millis(200)),
            Err(VmsError::PermissionDenied {
                action: Action::Ptz,
                ..
            })
        ));

        fleet.remove(&north.shop.site);
        assert_eq!(device_ids(&desktop.catalog().unwrap()), [&south.device]);
        assert!(!desktop.can_on_channel(&north.channel, Action::ViewLive));
        north.close();
        south.close();
    }

    #[test]
    fn a_saved_link_reopens_a_fleet_that_views_its_shops() {
        vms_media::init().unwrap();
        let token = "fleet-saved-owner-token";
        let hub = Hub::bind(
            "127.0.0.1:0",
            "127.0.0.1:0",
            OwnerToken::parse(token).unwrap(),
        )
        .unwrap();
        let north = ShopLab::open("North", 320, 240);
        let _north_agent = north.pair(&hub);
        let south = Shop {
            site: SiteId::new(),
            name: "South".into(),
        };
        let dir = tempfile::tempdir().unwrap();
        let store = MemorySecretStore::persistent_for_tests();
        SiteLinkConfig {
            hub: hub.center_addr(),
            fingerprint: None,
            agent: None,
            shops: vec![north.shop.clone(), south.clone()],
        }
        .save(dir.path())
        .unwrap();
        site_link_config::save_owner(&store, token).unwrap();

        let plan = site_link_config::load_plan(dir.path(), &store).unwrap();
        for shop in plan.shops {
            plan.fleet.join(shop).unwrap();
        }

        assert_eq!(
            plan.fleet.shops(),
            [
                (north.shop.clone(), LinkState::Online),
                (south, LinkState::Offline),
            ]
        );
        let desktop = Backend::Fleet(plan.fleet);
        assert_eq!(device_ids(&desktop.catalog().unwrap()), [&north.device]);
        north.close();
    }

    #[test]
    fn a_shop_paired_with_a_minted_code_joins_the_fleet_and_stays_saved() {
        vms_media::init().unwrap();
        let owner = OwnerToken::parse("fleet-mint-owner-token").unwrap();
        let hub = Hub::bind("127.0.0.1:0", "127.0.0.1:0", owner.clone()).unwrap();
        let north = ShopLab::open("North", 320, 240);
        let fleet = Arc::new(Fleet::new(hub.center_addr(), owner, None, None));
        let desktop = Backend::Fleet(fleet.clone());
        let dir = tempfile::tempdir().unwrap();
        let joining = Shop {
            site: SiteId::new(),
            name: "South".into(),
        };
        SiteLinkConfig {
            hub: hub.center_addr(),
            fingerprint: None,
            agent: None,
            shops: vec![joining.clone()],
        }
        .save(dir.path())
        .unwrap();

        let (site, code) = fleet.mint(Duration::from_secs(600)).unwrap();
        assert_eq!(fleet.status(&site).unwrap(), LinkState::Pending);
        let _agent = north.pair_with_code(&hub, &code);
        wait_until_online(&fleet, &site);
        let added = Shop {
            site,
            name: "North".into(),
        };
        site_link_config::add_shop(&fleet, added.clone(), dir.path()).unwrap();

        assert_eq!(fleet.shops(), [(added.clone(), LinkState::Online)]);
        assert_eq!(device_ids(&desktop.catalog().unwrap()), [&north.device]);
        assert_eq!(frame_size(&desktop, &north.channel), (320, 240));
        assert_eq!(
            SiteLinkConfig::load(dir.path()),
            Some(SiteLinkConfig {
                hub: hub.center_addr(),
                fingerprint: None,
                agent: None,
                shops: vec![joining, added],
            })
        );
        north.close();
    }

    #[test]
    fn a_fleet_pinned_to_a_tls_hub_pairs_a_shop_by_its_invite_views_and_saves_it() {
        vms_media::init().unwrap();
        let owner = OwnerToken::parse("fleet-tls-owner-token").unwrap();
        let identity = HubIdentity::from_pem(&IdentityPem::generate().unwrap()).unwrap();
        let pin = identity.fingerprint();
        let hub = Hub::bind_tls("127.0.0.1:0", "127.0.0.1:0", owner.clone(), &identity).unwrap();
        let north = ShopLab::open("North", 320, 240);
        let fleet = Arc::new(Fleet::new(
            hub.center_addr(),
            owner,
            Some(pin.clone()),
            Some(hub.agent_addr()),
        ));
        let desktop = Backend::Fleet(fleet.clone());
        let dir = tempfile::tempdir().unwrap();

        let (site, code) = fleet.mint(Duration::from_secs(600)).unwrap();
        assert_eq!(fleet.status(&site).unwrap(), LinkState::Pending);
        let _agent = north.pair_with_invite(&fleet.invite(&code).unwrap());
        wait_until_online(&fleet, &site);
        let added = Shop {
            site,
            name: "North".into(),
        };
        site_link_config::add_shop(&fleet, added.clone(), dir.path()).unwrap();

        assert_eq!(fleet.shops(), [(added.clone(), LinkState::Online)]);
        assert_eq!(device_ids(&desktop.catalog().unwrap()), [&north.device]);
        assert_eq!(frame_size(&desktop, &north.channel), (320, 240));
        assert_eq!(
            SiteLinkConfig::load(dir.path()),
            Some(SiteLinkConfig {
                hub: hub.center_addr(),
                fingerprint: Some(pin.as_str().to_owned()),
                agent: Some(hub.agent_addr()),
                shops: vec![added],
            })
        );
        north.close();
    }

    #[test]
    fn a_fleet_invites_a_shop_only_with_both_the_hub_pin_and_its_agent_address() {
        let owner = OwnerToken::parse("fleet-invite-owner-token").unwrap();
        let pin = CertPin::parse(&"3f".repeat(32)).unwrap();
        let agent: SocketAddr = "203.0.113.7:7700".parse().unwrap();
        let code = Code::parse("K7Q2M9XD").unwrap();
        let fleet = |pin: Option<&CertPin>, agent| {
            Fleet::new(
                "203.0.113.7:7701".parse().unwrap(),
                owner.clone(),
                pin.cloned(),
                agent,
            )
        };

        assert_eq!(
            fleet(Some(&pin), Some(agent)).invite(&code),
            Some(Invite {
                hub_agent: agent,
                pin: pin.clone(),
                code: code.clone(),
            })
        );
        assert_eq!(fleet(Some(&pin), None).invite(&code), None);
        assert_eq!(fleet(None, Some(agent)).invite(&code), None);
        assert_eq!(fleet(None, None).invite(&code), None);
    }

    fn wait_until_online(fleet: &Fleet, site: &SiteId) {
        let deadline = Instant::now() + Duration::from_secs(16);
        while fleet.status(site).unwrap() != LinkState::Online {
            assert!(Instant::now() < deadline, "the shop never paired");
            thread::sleep(Duration::from_millis(40));
        }
    }

    fn device_ids(catalog: &WorkspaceCatalog) -> Vec<&DeviceId> {
        catalog.devices.iter().map(|device| &device.id).collect()
    }

    fn channel_ids<'a>(catalog: &'a WorkspaceCatalog, device: &DeviceId) -> Vec<&'a ChannelId> {
        catalog.channels[device]
            .iter()
            .map(|channel| &channel.id)
            .collect()
    }

    /// The size of the first frame of channel `id`'s main live video.
    fn frame_size(desktop: &Backend, id: &ChannelId) -> (u32, u32) {
        let stream = desktop.stream(id, Want::Live(StreamQuality::Main)).unwrap();
        let session = LiveSession::start(stream.source, LiveConfig::default());
        let deadline = Instant::now() + Duration::from_secs(16);
        loop {
            if let Some(frame) = session.latest_frame() {
                return (frame.width, frame.height);
            }
            assert!(Instant::now() < deadline, "{:?}", session.stats());
            thread::sleep(Duration::from_millis(40));
        }
    }
}
