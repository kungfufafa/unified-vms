//! Live video of cameras imported from a linked account, over the vendor's relay.
//!
//! Whoever may watch the camera may start its video; only the application uses the vendor
//! session for it, and nothing of the session reaches them. A relay ends as soon as its
//! account is unlinked, turned off, signed out by the vendor or stops listing the camera.
use std::collections::{HashMap, HashSet};

use parking_lot::Mutex;
use vms_vendors::{AccountSource, RelayKey, close_relays, open_relay, running_relay};

use super::*;

/// First wait before a camera whose video failed is asked for again; doubles with every
/// failure in a row up to `HOLD_MAX`.
const HOLD: Duration = Duration::from_secs(5);
const HOLD_MAX: Duration = Duration::from_secs(60);

type HeldCamera = (VendorAccountId, DeviceId, u32);

struct Hold {
    at: Instant,
    /// Failures in a row.
    streak: u32,
    /// The verification code that was tried.
    code: Option<SecretString>,
    error: VmsError,
}

/// Cameras whose video just failed. Every player retries every few seconds; without this
/// each retry of each viewer would be another request to the vendor.
#[derive(Default)]
pub(crate) struct VideoHolds(Mutex<HashMap<HeldCamera, Hold>>);

impl VideoHolds {
    /// The last failure while it still holds. Another verification code ends the hold.
    fn check(
        &self,
        camera: &HeldCamera,
        code: Option<&SecretString>,
        now: Instant,
    ) -> VmsResult<()> {
        match self.0.lock().get(camera) {
            Some(hold)
                if hold.code.as_ref() == code
                    && now.saturating_duration_since(hold.at)
                        < HOLD
                            .saturating_mul(1 << (hold.streak - 1).min(8))
                            .min(HOLD_MAX) =>
            {
                Err(hold.error.clone())
            }
            _ => Ok(()),
        }
    }

    fn note(
        &self,
        camera: HeldCamera,
        code: Option<&SecretString>,
        now: Instant,
        result: &VmsResult<String>,
    ) {
        let mut holds = self.0.lock();
        let streak = holds.remove(&camera).map_or(0, |hold| hold.streak);
        holds.retain(|_, hold| now.saturating_duration_since(hold.at) < 2 * HOLD_MAX);
        match result {
            // An account that needs a sign-in answers from its saved status already.
            Ok(_)
            | Err(
                VmsError::Cancelled
                | VmsError::VendorAccount(
                    AccountProblem::SignInRequired
                    | AccountProblem::AccessRevoked
                    | AccountProblem::NotAvailable,
                ),
            ) => {}
            Err(error) => {
                let hold = Hold {
                    at: now,
                    streak: streak + 1,
                    code: code.cloned(),
                    error: error.clone(),
                };
                holds.insert(camera, hold);
            }
        }
    }
}

/// The linked accounts behind one saved device, lent to its adapter for one call.
pub(crate) struct LinkedSource<'a> {
    pub(crate) app: &'a AppService,
    pub(crate) device: &'a Device,
    /// The camera's verification code, which opens encrypted video.
    pub(crate) code: Option<&'a SecretString>,
}

impl LinkedSource<'_> {
    /// Accounts that list `channel` of the device now, those that are signed in first.
    fn accounts(&self, channel: Option<u32>) -> VmsResult<Vec<(VendorAccount, AccountCamera)>> {
        let Some(provider) = AccountProvider::of_relay_vendor(self.device.vendor) else {
            return Ok(Vec::new());
        };
        let db = self.app.db.lock();
        let saved = db.channels(&self.device.id)?;
        let mut found = Vec::new();
        for channel in saved
            .iter()
            .filter(|c| channel.is_none_or(|index| c.index == index))
        {
            for id in db.accounts_listing_channel(&channel.id)? {
                let account = db.vendor_account(&id)?;
                if account.provider != provider {
                    continue;
                }
                let listed = db.account_cameras(&id)?.into_iter().find(|c| {
                    c.channel_id.as_ref() == Some(&channel.id)
                        && c.missing_since.is_none()
                        && c.access == CameraAccess::Allowed
                        && c.key.device_key == self.device.host
                });
                found.extend(listed.map(|camera| (account, camera)));
            }
        }
        found.sort_by_key(|(account, _)| account.status != AccountStatus::Active);
        Ok(found)
    }

    fn open(
        &self,
        account: &VendorAccount,
        camera: &AccountCamera,
        quality: StreamQuality,
    ) -> VmsResult<String> {
        let app = self.app;
        let connector = app.account_connector(account.provider)?;
        let key = RelayKey {
            account: account.id.clone(),
            device: self.device.id.clone(),
            channel: camera.key.channel,
            quality,
        };
        let user = app.current_user();
        let session = app.account_session(user.as_ref(), account)?;
        if let Some(address) = running_relay(&key) {
            return Ok(address);
        }
        let camera_key = (key.account.clone(), key.device.clone(), key.channel);
        let holds = &app.account_video_holds;
        holds.check(&camera_key, self.code, Instant::now())?;
        let result = self.start(account, camera, key, connector.as_ref(), session);
        holds.note(camera_key, self.code, Instant::now(), &result);
        result
    }

    /// Asks the vendor for the camera's stream and starts its relay.
    fn start(
        &self,
        account: &VendorAccount,
        camera: &AccountCamera,
        key: RelayKey,
        connector: &dyn AccountConnector,
        session: SecretString,
    ) -> VmsResult<String> {
        let app = self.app;
        let user = app.current_user();
        let ask = |session: &SecretString| {
            connector.video(
                &account.region,
                session,
                &camera.key.device_key,
                camera.key.channel,
            )
        };
        let expired = VmsError::VendorAccount(AccountProblem::SignInRequired);
        let mut used = session;
        let mut ticket = ask(&used);
        if ticket.as_ref().is_err_and(|e| *e == expired) {
            let renewed = app.renew_session(account, connector, &used);
            used = renewed
                .map_err(|problem| app.account_failed(user.as_ref(), account, &used, problem))?;
            ticket = ask(&used);
        }
        let ticket = ticket.map_err(|e| match e {
            VmsError::VendorAccount(problem) => {
                app.account_failed(user.as_ref(), account, &used, problem)
            }
            e => e,
        })?;
        let address = open_relay(key.clone(), ticket, self.code, None)?;
        // Unlinking, turning the vendor off or a sync that lost the camera meanwhile found no
        // relay to end.
        let still = app
            .account_connector(account.provider)
            .and_then(|_| self.accounts(None));
        let lists = |(a, c): &(VendorAccount, AccountCamera)| {
            a.id == account.id && a.status == AccountStatus::Active && c.key == camera.key
        };
        if !still.is_ok_and(|found| found.iter().any(lists)) {
            close_relays(|k| *k == key);
            return Err(expired);
        }
        Ok(address)
    }
}

impl AccountSource for LinkedSource<'_> {
    fn channels(&self) -> VmsResult<Vec<ProbedChannel>> {
        let found = self.accounts(None)?;
        let (account, _) = found.first().ok_or_else(not_listed)?;
        self.app
            .account_connector(account.provider)
            .and_then(|_| signed_in(account))?;
        let mut channels: Vec<ProbedChannel> = Vec::new();
        for camera in self.app.db.lock().account_cameras(&account.id)? {
            if camera.key.device_key == self.device.host
                && camera.missing_since.is_none()
                && camera.access == CameraAccess::Allowed
            {
                channels.push(ProbedChannel::new(camera.key.channel, camera.name));
            }
        }
        Ok(channels)
    }

    fn video(&self, channel: u32, quality: StreamQuality) -> VmsResult<String> {
        let mut failed = not_listed();
        for (account, camera) in self.accounts(Some(channel))? {
            match self.open(&account, &camera, quality) {
                Ok(address) => return Ok(address),
                Err(e) => failed = e,
            }
            // Only an account that can't be used leaves the camera to another one.
            if !matches!(failed, VmsError::VendorAccount(_)) {
                break;
            }
        }
        Err(failed)
    }
}

fn not_listed() -> VmsError {
    VmsError::device(
        DeviceProblem::AccessDenied,
        "no linked account lists this camera now; sync its account or link it again",
    )
}

pub(super) fn signed_in(account: &VendorAccount) -> VmsResult<()> {
    let problem = match account.status {
        AccountStatus::Active => return Ok(()),
        AccountStatus::NeedsSignIn => AccountProblem::SignInRequired,
        AccountStatus::AccessRevoked => AccountProblem::AccessRevoked,
    };
    Err(VmsError::VendorAccount(problem))
}

impl AppService {
    /// Ends the video of cameras the account no longer lists or may no longer show.
    pub(super) fn close_unlisted_video(&self, account: &VendorAccountId) {
        let allowed: VmsResult<HashSet<(DeviceId, u32)>> = {
            let db = self.db.lock();
            db.account_cameras(account).map(|cameras| {
                cameras
                    .into_iter()
                    .filter(|c| c.missing_since.is_none() && c.access == CameraAccess::Allowed)
                    .filter_map(|c| {
                        let channel = db.channel(c.channel_id.as_ref()?).ok()?;
                        Some((channel.device_id, c.key.channel))
                    })
                    .collect()
            })
        };
        let allowed = allowed.unwrap_or_default();
        close_relays(|k| {
            k.account == *account && !allowed.contains(&(k.device.clone(), k.channel))
        });
    }

    /// Ends the video of every camera that comes through one of `provider`'s accounts.
    pub(super) fn close_provider_video(&self, provider: AccountProvider) {
        let accounts = self.db.lock().vendor_accounts().unwrap_or_default();
        let ids: HashSet<VendorAccountId> = accounts
            .into_iter()
            .filter(|a| a.provider == provider)
            .map(|a| a.id)
            .collect();
        close_relays(|k| ids.contains(&k.account));
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_camera_waits_longer_each_time_and_a_new_code_ends_the_wait() {
        let holds = VideoHolds::default();
        let camera = (VendorAccountId::new(), DeviceId::new(), 1);
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let missing: VmsResult<String> =
            Err(VmsError::device(DeviceProblem::PasswordMissing, "code"));
        let held =
            |code: Option<&SecretString>, secs| holds.check(&camera, code, at(secs)).is_err();

        assert!(!held(None, 0));
        holds.note(camera.clone(), None, at(0), &missing);
        assert!(held(None, 4) && !held(None, 5));
        holds.note(camera.clone(), None, at(5), &missing);
        assert!(held(None, 14) && !held(None, 15));
        for _ in 0..40 {
            holds.note(camera.clone(), None, at(15), &missing);
        }
        assert!(held(None, 74) && !held(None, 75));

        let code = SecretString::new("ABCDEF");
        assert!(!held(Some(&code), 16), "a new code is tried at once");
        holds.note(camera.clone(), Some(&code), at(16), &Ok("rtsp://".into()));
        assert!(!held(None, 17), "a success forgets the failures");

        // These come from the account's saved status, which a new sign-in changes at once.
        let ended = Err(VmsError::VendorAccount(AccountProblem::SignInRequired));
        holds.note(camera.clone(), None, at(18), &ended);
        assert!(!held(None, 18));
    }
}
