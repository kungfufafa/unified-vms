//! The shops this desktop views over Site Link, kept across restarts. The hub address, its
//! certificate's fingerprint, the address shops dial and the shops go to a file in the data
//! folder; the owner token goes to the secret store.

use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use vms_domain::{CredentialRef, VmsError, VmsResult};
use vms_security::{DeviceCredential, SecretStore};
use vms_sitelink::{CertPin, OwnerToken};

use crate::site_fleet::{Fleet, Shop};

pub const FILE: &str = "site_link.json";

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct SiteLinkConfig {
    pub hub: SocketAddr,
    /// The hub certificate's fingerprint in lowercase hex. A file saved before the console
    /// pinned its hub has none.
    #[serde(default)]
    pub fingerprint: Option<String>,
    /// The hub's agent address, which shops dial, for the invite a shop scans. It is
    /// optional, and a file saved before shops scanned an invite has none.
    #[serde(default)]
    pub agent: Option<SocketAddr>,
    pub shops: Vec<Shop>,
}

fn path(dir: &Path) -> PathBuf {
    dir.join(FILE)
}

impl SiteLinkConfig {
    /// The saved config, or `None` when there is none or it cannot be read.
    pub fn load(dir: &Path) -> Option<Self> {
        let bytes = std::fs::read(path(dir)).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    pub fn save(&self, dir: &Path) -> io::Result<()> {
        let bytes = serde_json::to_vec_pretty(self)?;
        crate::setup_transfer::write_atomically(&path(dir), &bytes)
    }
}

/// Joins `shop` into `fleet` and adds it to the shops saved in `dir`, so the next launch
/// reopens it. The saved list is read rather than the fleet's, which lacks the saved shops
/// still joining since launch. A shop that cannot be saved leaves the fleet again.
pub fn add_shop(fleet: &Fleet, shop: Shop, dir: &Path) -> VmsResult<()> {
    let mut shops = SiteLinkConfig::load(dir).map_or_else(Vec::new, |saved| saved.shops);
    shops.retain(|saved| saved.site != shop.site);
    shops.push(shop.clone());
    fleet.join(shop.clone())?;
    SiteLinkConfig {
        hub: fleet.hub(),
        fingerprint: fleet.fingerprint().map(str::to_owned),
        agent: fleet.agent(),
        shops,
    }
    .save(dir)
    .map_err(|error| {
        fleet.remove(&shop.site);
        VmsError::Storage(format!("Could not save the shop: {error}"))
    })
}

fn owner_key() -> CredentialRef {
    CredentialRef::from_raw(format!("{}site-link-owner", CredentialRef::AUTH_PREFIX))
}

pub fn save_owner(store: &dyn SecretStore, token: &str) -> VmsResult<()> {
    OwnerToken::parse(token).map_err(|error| VmsError::Validation(error.to_string()))?;
    store.put(
        &owner_key(),
        &DeviceCredential::new("site-link-owner", token),
    )
}

pub fn load_owner(store: &dyn SecretStore) -> Option<OwnerToken> {
    let credential = store.get(&owner_key()).ok().flatten()?;
    OwnerToken::parse(credential.password.expose()).ok()
}

pub fn clear_owner(store: &dyn SecretStore) -> VmsResult<()> {
    store.delete(&owner_key())
}

/// The pin a console on `hub` connects with. A hub off this computer needs its certificate's
/// `fingerprint`, or the owner token would cross the network in the clear. A hub on this
/// computer may go without one.
pub fn hub_pin(hub: SocketAddr, fingerprint: Option<&str>) -> VmsResult<Option<CertPin>> {
    let pin = fingerprint
        .map(CertPin::parse)
        .transpose()
        .map_err(|error| VmsError::Validation(error.to_string()))?;
    if pin.is_none() && !hub.ip().is_loopback() {
        return Err(VmsError::Validation(
            "A remote hub needs its fingerprint, shown when the hub starts. Without it the owner token would travel in the clear.".into(),
        ));
    }
    Ok(pin)
}

/// The hub's agent address that shops dial, `None` when `agent` is missing or empty. It needs
/// no pin of its own: the invite a shop scans carries the hub's fingerprint beside it.
pub fn agent_addr(agent: Option<&str>) -> VmsResult<Option<SocketAddr>> {
    match agent.map(str::trim).filter(|agent| !agent.is_empty()) {
        None => Ok(None),
        Some(agent) => agent.parse().map(Some).map_err(|_| {
            VmsError::Validation(
                "Enter the shop connection address as address:port, e.g. 203.0.113.7:7700".into(),
            )
        }),
    }
}

/// Saves `hub`, its `fingerprint` and the `agent` address shops dial, keeping the saved
/// shops, and `owner` when given, so the next launch opens the console. Nothing is saved
/// unless [`hub_pin`] accepts the hub, [`agent_addr`] the agent address, and the token
/// parses.
pub fn save_console(
    dir: &Path,
    store: &dyn SecretStore,
    hub: SocketAddr,
    fingerprint: Option<&str>,
    agent: Option<&str>,
    owner: Option<&str>,
) -> VmsResult<()> {
    let pin = hub_pin(hub, fingerprint)?;
    let agent = agent_addr(agent)?;
    if let Some(token) = owner {
        save_owner(store, token)?;
    }
    let shops = SiteLinkConfig::load(dir).map_or_else(Vec::new, |saved| saved.shops);
    SiteLinkConfig {
        hub,
        fingerprint: pin.as_ref().map(|pin| pin.as_str().to_owned()),
        agent,
        shops,
    }
    .save(dir)
    .map_err(|error| VmsError::Storage(format!("Could not save the hub: {error}")))
}

/// Forgets the hub, the shops and the owner token, so the next launch opens this
/// computer's own cameras.
pub fn leave_console(dir: &Path, store: &dyn SecretStore) -> VmsResult<()> {
    match std::fs::remove_file(path(dir)) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(VmsError::Storage(format!(
            "Could not remove the hub: {error}"
        ))),
        _ => clear_owner(store),
    }
}

/// A fleet for the saved hub, with no shop joined yet, and the shops to join into it.
pub struct FleetPlan {
    pub fleet: Arc<Fleet>,
    pub shops: Vec<Shop>,
}

/// The saved fleet, or `None` unless both the config and the owner token are saved and
/// [`hub_pin`] accepts the saved hub. Opens no connection: joining a shop waits on the
/// network.
pub fn load_plan(dir: &Path, store: &dyn SecretStore) -> Option<FleetPlan> {
    let config = SiteLinkConfig::load(dir)?;
    let pin = hub_pin(config.hub, config.fingerprint.as_deref()).ok()?;
    let owner = load_owner(store)?;
    Some(FleetPlan {
        fleet: Arc::new(Fleet::new(config.hub, owner, pin, config.agent)),
        shops: config.shops,
    })
}

#[cfg(test)]
mod tests {
    use vms_domain::SiteId;
    use vms_security::MemorySecretStore;

    use super::*;

    const REMOTE: &str = "203.0.113.7:7443";
    const PIN: &str = "3f1c9a0e3f1c9a0e3f1c9a0e3f1c9a0e3f1c9a0e3f1c9a0e3f1c9a0e3f1c9a0e";
    /// `PIN` as `openssl x509 -fingerprint -sha256` prints it.
    const PIN_AS_OPENSSL_PRINTS_IT: &str = "3F:1C:9A:0E:3F:1C:9A:0E:3F:1C:9A:0E:3F:1C:9A:0E:3F:1C:9A:0E:3F:1C:9A:0E:3F:1C:9A:0E:3F:1C:9A:0E";
    const TOKEN: &str = "site-link-owner-token-1";
    const AGENT: &str = "203.0.113.7:7700";

    #[test]
    fn config_round_trips_and_a_missing_or_corrupt_file_reads_as_none() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(SiteLinkConfig::load(dir.path()), None);

        for (fingerprint, agent) in [
            (Some(PIN), Some(AGENT)),
            (Some(PIN), Some("[2001:db8::1]:7700")),
            (Some(PIN), None),
            (None, None),
        ] {
            let config = SiteLinkConfig {
                hub: REMOTE.parse().unwrap(),
                fingerprint: fingerprint.map(str::to_owned),
                agent: agent.map(|agent| agent.parse().unwrap()),
                shops: vec![
                    Shop {
                        site: SiteId::new(),
                        name: "North".into(),
                    },
                    Shop {
                        site: SiteId::new(),
                        name: "South".into(),
                    },
                ],
            };
            config.save(dir.path()).unwrap();
            assert_eq!(SiteLinkConfig::load(dir.path()), Some(config));
        }

        std::fs::write(dir.path().join(FILE), b"{\"hub\": 12").unwrap();
        assert_eq!(SiteLinkConfig::load(dir.path()), None);
    }

    #[test]
    fn a_config_saved_before_the_hub_was_pinned_loads_without_a_fingerprint() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(FILE),
            format!("{{\"hub\": \"{REMOTE}\", \"shops\": []}}"),
        )
        .unwrap();

        assert_eq!(
            SiteLinkConfig::load(dir.path()),
            Some(SiteLinkConfig {
                hub: REMOTE.parse().unwrap(),
                fingerprint: None,
                agent: None,
                shops: Vec::new(),
            })
        );
    }

    #[test]
    fn a_config_saved_before_shops_scanned_an_invite_loads_without_an_agent_address() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(FILE),
            format!("{{\"hub\": \"{REMOTE}\", \"fingerprint\": \"{PIN}\", \"shops\": []}}"),
        )
        .unwrap();

        assert_eq!(
            SiteLinkConfig::load(dir.path()),
            Some(SiteLinkConfig {
                hub: REMOTE.parse().unwrap(),
                fingerprint: Some(PIN.into()),
                agent: None,
                shops: Vec::new(),
            })
        );
    }

    #[test]
    fn a_remote_hub_saves_only_with_a_fingerprint_and_keeps_it_canonical() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemorySecretStore::persistent_for_tests();
        let remote = REMOTE.parse().unwrap();

        for fingerprint in [None, Some("not-a-fingerprint"), Some(&PIN[1..])] {
            assert!(
                matches!(
                    save_console(dir.path(), &store, remote, fingerprint, None, Some(TOKEN)),
                    Err(VmsError::Validation(_))
                ),
                "{fingerprint:?}"
            );
            assert_eq!(SiteLinkConfig::load(dir.path()), None, "{fingerprint:?}");
            assert!(load_owner(&store).is_none(), "{fingerprint:?}");
        }

        let local = "127.0.0.1:7701".parse().unwrap();
        save_console(dir.path(), &store, local, None, None, Some(TOKEN)).unwrap();
        let saved = SiteLinkConfig::load(dir.path()).unwrap();
        assert_eq!((saved.hub, saved.fingerprint), (local, None));

        save_console(
            dir.path(),
            &store,
            remote,
            Some(PIN_AS_OPENSSL_PRINTS_IT),
            None,
            None,
        )
        .unwrap();
        let saved = SiteLinkConfig::load(dir.path()).unwrap();
        assert_eq!((saved.hub, saved.fingerprint), (remote, Some(PIN.into())));
    }

    #[test]
    fn a_console_saves_the_shop_connection_address_only_when_it_parses() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemorySecretStore::persistent_for_tests();
        let remote = REMOTE.parse().unwrap();

        for agent in ["not-an-address", "203.0.113.7", "hub.example:7700"] {
            assert!(
                matches!(
                    save_console(
                        dir.path(),
                        &store,
                        remote,
                        Some(PIN),
                        Some(agent),
                        Some(TOKEN)
                    ),
                    Err(VmsError::Validation(_))
                ),
                "{agent:?}"
            );
            assert_eq!(SiteLinkConfig::load(dir.path()), None, "{agent:?}");
            assert!(load_owner(&store).is_none(), "{agent:?}");
        }

        let save = |agent| {
            save_console(dir.path(), &store, remote, Some(PIN), agent, Some(TOKEN)).unwrap();
            SiteLinkConfig::load(dir.path()).unwrap().agent
        };
        assert_eq!(
            save(Some(" 203.0.113.7:7700 ")),
            Some(AGENT.parse().unwrap())
        );
        assert_eq!(save(Some("")), None);
        assert_eq!(save(Some(AGENT)), Some(AGENT.parse().unwrap()));
        assert_eq!(save(None), None);
    }

    #[test]
    fn a_saved_remote_hub_opens_pinned_and_never_without_its_fingerprint() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemorySecretStore::persistent_for_tests();
        save_owner(&store, TOKEN).unwrap();
        let saved = |fingerprint: Option<&str>| SiteLinkConfig {
            hub: REMOTE.parse().unwrap(),
            fingerprint: fingerprint.map(str::to_owned),
            agent: Some(AGENT.parse().unwrap()),
            shops: Vec::new(),
        };

        saved(Some(PIN)).save(dir.path()).unwrap();
        let plan = load_plan(dir.path(), &store).expect("a pinned hub opens");
        assert_eq!(plan.fleet.fingerprint(), Some(PIN));
        assert_eq!(plan.fleet.agent(), Some(AGENT.parse().unwrap()));

        for fingerprint in [None, Some("not-a-fingerprint")] {
            saved(fingerprint).save(dir.path()).unwrap();
            assert!(load_plan(dir.path(), &store).is_none(), "{fingerprint:?}");
        }
    }

    #[test]
    fn owner_token_is_kept_in_the_secret_store_until_cleared_or_reset() {
        let store = MemorySecretStore::persistent_for_tests();
        assert!(load_owner(&store).is_none());
        assert!(matches!(
            save_owner(&store, "too-short"),
            Err(VmsError::Validation(_))
        ));
        assert!(load_owner(&store).is_none());

        save_owner(&store, "site-link-owner-token-1").unwrap();
        assert!(load_owner(&store).is_some());
        clear_owner(&store).unwrap();
        assert!(load_owner(&store).is_none());

        save_owner(&store, "site-link-owner-token-1").unwrap();
        store.clear_app_credentials().unwrap();
        assert!(load_owner(&store).is_none());
    }

    #[test]
    fn no_plan_without_both_the_config_and_the_owner_token() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemorySecretStore::persistent_for_tests();
        let config = SiteLinkConfig {
            hub: "127.0.0.1:9".parse().unwrap(),
            fingerprint: None,
            agent: None,
            shops: Vec::new(),
        };

        assert!(load_plan(dir.path(), &store).is_none());
        config.save(dir.path()).unwrap();
        assert!(load_plan(dir.path(), &store).is_none());
        std::fs::remove_file(dir.path().join(FILE)).unwrap();
        save_owner(&store, TOKEN).unwrap();
        assert!(load_plan(dir.path(), &store).is_none());
        config.save(dir.path()).unwrap();
        assert!(load_plan(dir.path(), &store).is_some());
    }
}
