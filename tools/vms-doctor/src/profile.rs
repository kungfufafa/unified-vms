//! Keeps the P2P service identity that Dahua or Imou issued to the owner of this computer in
//! its secret store, where the app and the gateway read it at start.
use vms_security::{DeviceCredential, SecretStore};

use crate::ui::{self, Asked, Ui};

/// Asks for the identity and keeps it. `false` when nothing was saved.
pub fn provision(ui: &mut dyn Ui, store: &dyn SecretStore) -> bool {
    match ask(ui, store) {
        Ok(saved) => saved,
        Err(ui::Ended) => {
            ui.say("Nothing was saved.");
            false
        }
    }
}

fn ask(ui: &mut dyn Ui, store: &dyn SecretStore) -> Asked<bool> {
    ui.say(
        "P2P by serial number needs a service identity. Go on only with one that Dahua or Imou \
         issued to you for Unified VMS. Do not use one copied from another program.",
    );
    if ui::text(ui, "Was it issued to you? Type yes to go on", Some("no"))? != "yes" {
        ui.say("Nothing was saved.");
        return Ok(false);
    }
    let username = ui::text(ui, "Service username", None)?;
    let key = ui::secret(ui, "Service key (hidden)")?;
    let info_key = ui::secret(ui, "Device information key, 32 characters (hidden)")?;
    let identity = DeviceCredential::new(username, key.expose());
    if vms_vendors::save_p2p_profile(store, &identity, &info_key).is_err() {
        ui.say(
            "Nothing was saved. The username may hold letters, digits, dashes, dots and \
             underscores, and the device information key has exactly 32 characters. If both are \
             right, the secret store of this computer refused the entry.",
        );
        return Ok(false);
    }
    ui.say(
        "Saved in this computer's secret store. Start the app or the gateway with \
         UVMS_ENABLE_LEGACY_P2P=1 to use it, then run the cases D2 and I1.",
    );
    Ok(true)
}

/// Removes the identity. `false` when the store refused.
pub fn remove(ui: &mut dyn Ui, store: &dyn SecretStore) -> bool {
    match vms_vendors::remove_p2p_profile(store) {
        Ok(()) => {
            ui.say("The P2P service identity is no longer on this computer.");
            true
        }
        Err(e) => {
            ui.say(&format!("The secret store refused: {e}"));
            false
        }
    }
}
