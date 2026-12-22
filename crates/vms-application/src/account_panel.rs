use crate::{
    AccountCapabilities, AccountImportOutcome, AccountImportRequest, AccountLogin, AccountSummary,
    AppService, LinkProgress, LinkPrompt, LinkRequest, SecretString,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use vms_domain::*;
use zeroize::Zeroize;

#[derive(Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum AccountAction {
    List,
    Begin {
        provider: AccountProvider,
        site: SiteId,
        region: Option<AccountRegion>,
        username: String,
        password: String,
    },
    Verify {
        link: AccountLinkId,
        code: String,
    },
    Cancel {
        link: AccountLinkId,
    },
    Open {
        account: VendorAccountId,
    },
    Sync {
        account: VendorAccountId,
    },
    Import {
        account: VendorAccountId,
        site: SiteId,
        cameras: Vec<String>,
        save_without_video_check: bool,
    },
    Unlink {
        account: VendorAccountId,
    },
    /// Turns the trial of a sign-in no real account has proven yet on or off.
    Trial {
        provider: AccountProvider,
        enabled: bool,
    },
}

impl Drop for AccountAction {
    fn drop(&mut self) {
        match self {
            Self::Begin {
                username, password, ..
            } => {
                username.zeroize();
                password.zeroize();
            }
            Self::Verify { code, .. } => code.zeroize(),
            _ => {}
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct AccountPanel {
    pub capabilities: Vec<AccountCapabilities>,
    pub accounts: Vec<AccountSummary>,
    pub selected: Option<VendorAccountId>,
    pub challenge: Option<CodeChallenge>,
    pub cameras: Vec<CameraChoice>,
    pub results: Vec<ImportResult>,
    pub sync_error: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CodeChallenge {
    pub link: AccountLinkId,
    pub prompt: LinkPrompt,
    /// The answer before this one was wrong.
    pub wrong: bool,
    pub expires_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CameraChoice {
    pub id: String,
    #[serde(default)]
    pub recorder_id: String,
    pub device_name: String,
    pub name: String,
    pub channel: u32,
    pub ownership: Ownership,
    pub access: CameraAccess,
    pub online: Option<bool>,
    pub missing: bool,
    pub importable: bool,
    pub added: bool,
    pub direct: Option<ImportRoute>,
    /// Once imported, its video comes through the account.
    #[serde(default)]
    pub relayed: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ImportResult {
    pub id: String,
    pub outcome: AccountImportOutcome,
}

fn choice_id(account: &VendorAccountId, key: &AccountCameraKey) -> String {
    let hash = Sha256::new()
        .chain_update(account.as_str())
        .chain_update(key.channel.to_be_bytes())
        .chain_update(key.device_key.as_bytes())
        .finalize();
    format!("{hash:x}")
}

impl CameraChoice {
    fn new(account: &VendorAccountId, camera: AccountCamera, active: bool) -> Self {
        let missing = camera.missing_since.is_some();
        let allowed = active && !missing && camera.access == CameraAccess::Allowed;
        let direct = camera
            .local_route
            .clone()
            .or_else(|| camera.route.clone())
            .filter(|route| allowed && !route.vendor.uses_serial());
        Self {
            id: choice_id(account, &camera.key),
            recorder_id: format!(
                "{:x}",
                Sha256::new()
                    .chain_update(b"recorder")
                    .chain_update(account.as_str())
                    .chain_update(camera.key.device_key.as_bytes())
                    .finalize()
            ),
            device_name: camera.device_name,
            name: camera.name,
            channel: camera.key.channel,
            ownership: camera.ownership,
            access: camera.access,
            online: camera.online,
            missing,
            importable: allowed && camera.route.is_some() && camera.channel_id.is_none(),
            added: camera.channel_id.is_some(),
            direct,
            relayed: camera.route.is_some_and(|r| r.vendor.uses_account()),
        }
    }
}

impl AppService {
    pub fn account_panel(&self, mut action: AccountAction) -> VmsResult<AccountPanel> {
        let login = self.current_login()?;
        self.authorize(Action::ManageDevice, &AccessTarget::global())?;
        let mut selected = None;
        let mut sync_error = None;
        let mut results = Vec::new();
        let mut challenge = None;
        let mut progress = None;
        match &mut action {
            AccountAction::List => {}
            AccountAction::Begin {
                provider,
                site,
                region,
                username,
                password,
            } => {
                if username.trim().is_empty()
                    || username.len() > 512
                    || username.chars().any(char::is_control)
                    || password.is_empty()
                    || password.len() > 4096
                {
                    return Err(VmsError::Validation(
                        "Enter the account login and password.".into(),
                    ));
                }
                progress = Some(self.begin_account_link(LinkRequest {
                    provider: *provider,
                    site: site.clone(),
                    region: region.take(),
                    login: AccountLogin {
                        username: SecretString::new(std::mem::take(username)),
                        password: SecretString::new(std::mem::take(password)),
                    },
                })?);
            }
            AccountAction::Verify { link, code } => {
                progress =
                    Some(self.resume_account_link(link, SecretString::new(std::mem::take(code)))?);
            }
            AccountAction::Cancel { link } => self.cancel_account_link(link),
            AccountAction::Open { account } => selected = Some(account.clone()),
            AccountAction::Sync { account } => selected = Some(account.clone()),
            AccountAction::Unlink { account } => self.unlink_vendor_account(account)?,
            AccountAction::Trial { provider, enabled } => {
                self.set_account_trial(*provider, *enabled)?
            }
            AccountAction::Import {
                account,
                site,
                cameras,
                save_without_video_check,
            } => {
                if cameras.is_empty() || cameras.len() > 4096 {
                    return Err(VmsError::Validation(
                        "Choose between 1 and 4096 cameras.".into(),
                    ));
                }
                let keys: HashMap<_, _> = self
                    .account_cameras(account)?
                    .into_iter()
                    .map(|c| (choice_id(account, &c.key), c.key))
                    .collect();
                let cameras = cameras
                    .iter()
                    .map(|id| {
                        keys.get(id).cloned().ok_or_else(|| {
                            VmsError::Validation(
                                "Camera list changed. Select cameras again.".into(),
                            )
                        })
                    })
                    .collect::<VmsResult<Vec<_>>>()?;
                let report = self.import_account_cameras(&AccountImportRequest {
                    account: account.clone(),
                    site: site.clone(),
                    cameras,
                    save_without_video_check: *save_without_video_check,
                })?;
                results = report
                    .items
                    .into_iter()
                    .map(|(key, outcome)| ImportResult {
                        id: choice_id(account, &key),
                        outcome,
                    })
                    .collect();
                selected = Some(account.clone());
            }
        }
        let mut sync = matches!(action, AccountAction::Sync { .. });
        match progress {
            Some(LinkProgress::Linked { account }) => {
                selected = Some(account.id);
                sync = true;
            }
            Some(LinkProgress::NeedsCode {
                link,
                prompt,
                wrong,
                expires_at,
            }) => {
                challenge = Some(CodeChallenge {
                    link,
                    prompt,
                    wrong,
                    expires_at,
                });
            }
            None => {}
        }
        if sync && let Some(account) = selected.as_ref() {
            self.check_login(&login)?;
            match self.sync_vendor_account(account) {
                Ok(_) => {}
                Err(VmsError::VendorAccount(problem)) => {
                    sync_error = Some(problem.message().to_owned())
                }
                Err(other) => return Err(other),
            }
        }
        self.authorize(Action::ManageDevice, &AccessTarget::global())?;
        let capabilities = self.account_capabilities()?;
        let accounts = self.vendor_accounts()?;
        let cameras = match &selected {
            None => Vec::new(),
            Some(id) => {
                let account = accounts
                    .iter()
                    .find(|a| a.id == *id)
                    .ok_or_else(|| VmsError::Validation("Select a linked account.".into()))?;
                let active = account.status == AccountStatus::Active
                    && capabilities
                        .iter()
                        .any(|c| c.provider == account.provider && c.availability.offers_sign_in());
                self.account_cameras(id)?
                    .into_iter()
                    .map(|camera| CameraChoice::new(id, camera, active))
                    .collect()
            }
        };
        self.check_login(&login)?;
        Ok(AccountPanel {
            capabilities,
            accounts,
            selected,
            challenge,
            cameras,
            results,
            sync_error,
        })
    }
}
