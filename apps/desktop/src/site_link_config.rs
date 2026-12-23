//! The shops this desktop views over Site Link, kept across restarts. The hub address and
//! the shops go to a file in the data folder; the owner token goes to the secret store.

use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use vms_domain::{CredentialRef, VmsError, VmsResult};
use vms_security::{DeviceCredential, SecretStore};
use vms_sitelink::OwnerToken;

use crate::site_fleet::{Fleet, Shop};

pub const FILE: &str = "site_link.json";

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct SiteLinkConfig {
    pub hub: SocketAddr,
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

/// Saves `hub`, keeping the saved shops, and `owner` when given, so the next launch opens
/// the console. The token is saved first: one that does not parse saves nothing.
pub fn save_console(
    dir: &Path,
    store: &dyn SecretStore,
    hub: SocketAddr,
    owner: Option<&str>,
) -> VmsResult<()> {
    if let Some(token) = owner {
        save_owner(store, token)?;
    }
    let shops = SiteLinkConfig::load(dir).map_or_else(Vec::new, |saved| saved.shops);
    SiteLinkConfig { hub, shops }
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

/// The saved fleet, or `None` unless both the config and the owner token are saved.
/// Opens no connection: joining a shop waits on the network.
pub fn load_plan(dir: &Path, store: &dyn SecretStore) -> Option<FleetPlan> {
    let config = SiteLinkConfig::load(dir)?;
    let owner = load_owner(store)?;
    Some(FleetPlan {
        fleet: Arc::new(Fleet::new(config.hub, owner)),
        shops: config.shops,
    })
}

#[cfg(test)]
mod tests {
    use vms_domain::SiteId;
    use vms_security::MemorySecretStore;

    use super::*;

    #[test]
    fn config_round_trips_and_a_missing_or_corrupt_file_reads_as_none() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(SiteLinkConfig::load(dir.path()), None);

        let config = SiteLinkConfig {
            hub: "203.0.113.7:7443".parse().unwrap(),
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

        std::fs::write(dir.path().join(FILE), b"{\"hub\": 12").unwrap();
        assert_eq!(SiteLinkConfig::load(dir.path()), None);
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
            shops: Vec::new(),
        };

        assert!(load_plan(dir.path(), &store).is_none());
        config.save(dir.path()).unwrap();
        assert!(load_plan(dir.path(), &store).is_none());
        std::fs::remove_file(dir.path().join(FILE)).unwrap();
        save_owner(&store, "site-link-owner-token-1").unwrap();
        assert!(load_plan(dir.path(), &store).is_none());
        config.save(dir.path()).unwrap();
        assert!(load_plan(dir.path(), &store).is_some());
    }
}
