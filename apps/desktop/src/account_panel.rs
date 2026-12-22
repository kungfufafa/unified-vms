//! The account part of Add device (Easy Connect plan 4.1): link an existing Hik-Connect, DMSS,
//! EZVIZ or Imou Life account, enter its one-time code, pick cameras from its list and import
//! them into a site; sync, sign in again or unlink a linked account.
//!
//! Every [`AccountAction`] answers with the whole [`AccountPanel`]; [`Flow`] keeps the last
//! answer and the choices around it, without GPUI. One call runs at a time on the background
//! executor under a [`Root::next_gen`] number, and its answer counts only while the panel still
//! waits for that number in the same session. A code challenge in an answer nobody waits for
//! is cancelled. A sign-in is offered only for a vendor whose availability says so: its
//! sign-in is proven, or an administrator turned on its trial here. The wizard shows what
//! works for the others. Nothing here is saved, nothing of the account goes to a device, and
//! no camera is called live: a camera on the local network is checked directly, with the
//! device's own password, through [`Root::check_account_camera`].
use base64::Engine;
use chrono::{DateTime, Utc};
use gpui::prelude::FluentBuilder;
use gpui::*;
use vms_application::account_panel::{
    AccountAction, AccountPanel, CameraChoice, CodeChallenge, ImportResult,
};
use vms_application::{AccountCapabilities, AccountImportOutcome, AccountSummary, LinkPrompt};
use vms_domain::{
    AccountAvailability, AccountLinkId, AccountProvider, AccountRegion, AccountStatus,
    CameraAccess, Ownership, RegionRule, SiteId, UnavailableReason, VendorAccountId, VmsError,
    VmsResult,
};

use crate::root::{Root, input};
use crate::text_input::{Edited, TextInput};
use crate::theme::*;

// --- State, without GPUI ---------------------------------------------------------------------

/// A backend call the panel waits for.
#[derive(Clone, Debug, PartialEq)]
enum Call {
    Load,
    Open,
    Sync,
    SignIn,
    Verify,
    /// Drops the code challenge; `restart` goes back to the sign-in form.
    Cancel {
        restart: bool,
    },
    Import {
        site: SiteId,
    },
    Unlink,
    /// Turns the trial of a vendor's sign-in on or off.
    Trial(AccountProvider),
}

impl Call {
    /// Whether the panel may stop waiting for it. An import or unlink always shows its
    /// answer, and a code goes to the vendor once.
    fn stoppable(&self) -> bool {
        matches!(self, Self::Open | Self::Sync | Self::SignIn)
    }

    fn writes(&self) -> bool {
        matches!(self, Self::Import { .. } | Self::Unlink)
    }

    fn failure_title(&self) -> &'static str {
        match self {
            Self::Load => "Couldn't read linked accounts",
            Self::Open => "Couldn't open the account",
            Self::Sync => "Couldn't sync the camera list",
            Self::SignIn => "Couldn't sign in",
            Self::Verify => "Couldn't verify the code",
            Self::Cancel { .. } => "Couldn't cancel the sign-in",
            Self::Import { .. } => "Couldn't import the cameras",
            Self::Unlink => "Couldn't unlink the account",
            Self::Trial(_) => "Couldn't change the trial",
        }
    }
}

#[derive(Debug)]
struct Running {
    generation: u64,
    call: Call,
}

/// What shows under the linked accounts.
#[derive(Clone, Debug, Default, PartialEq)]
enum Form {
    /// The selected account and its cameras.
    #[default]
    Cameras,
    SignIn(SignIn),
    /// "Unlink this account?"
    Unlink(VendorAccountId),
}

/// The sign-in form's choices. The username, password and code stay in their inputs.
#[derive(Clone, Debug, PartialEq)]
struct SignIn {
    provider: AccountProvider,
    region: Option<AccountRegion>,
    /// `None` until chosen: the last site used, or the only one, is suggested.
    site: Option<SiteId>,
}

/// A field that can show an error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    User,
    Pass,
    Code,
    Region,
    Site,
}

#[derive(Clone, Debug, PartialEq)]
struct Failure {
    title: &'static str,
    text: String,
}

/// What the root does after an answer.
#[derive(Debug, Default, PartialEq)]
struct Finished {
    /// A code challenge nobody will answer.
    cancel: Option<AccountLinkId>,
    /// Cameras were saved into this site: the catalog changed.
    saved: Option<SiteId>,
    /// Inputs to empty.
    forget: Vec<Field>,
    focus: Option<Field>,
    /// The view changed: focus goes to its first field.
    refocus: bool,
    /// Read this account's state again.
    refresh: Option<VendorAccountId>,
}

/// What the panel shows.
enum View<'a> {
    /// The first answer hasn't come.
    Loading,
    /// The first answer failed.
    LoadFailed,
    /// No vendor is offered, none can be tried and no account is linked: the wizard's cards
    /// say what works.
    Hidden,
    Code(&'a CodeChallenge),
    SignIn(&'a SignIn),
    Accounts,
}

#[derive(Default)]
struct Flow {
    panel: Option<AccountPanel>,
    query: String,
    running: Option<Running>,
    form: Form,
    /// Cameras ticked for import.
    picks: Vec<String>,
    /// The site chosen for import; `None` suggests the account's.
    import_site: Option<SiteId>,
    /// The person agreed to save cameras whose video isn't checked.
    confirmed: bool,
    errors: Vec<(Field, &'static str)>,
    failure: Option<Failure>,
}

impl Flow {
    fn view(&self) -> View<'_> {
        let Some(panel) = &self.panel else {
            return if self.failure.is_some() && self.running.is_none() {
                View::LoadFailed
            } else {
                View::Loading
            };
        };
        if let Some(challenge) = &panel.challenge {
            return View::Code(challenge);
        }
        if let Form::SignIn(sign_in) = &self.form {
            return View::SignIn(sign_in);
        }
        if panel.accounts.is_empty() && self.offered().is_empty() && self.trials().is_empty() {
            return View::Hidden;
        }
        View::Accounts
    }

    fn running(&self, call: &Call) -> bool {
        self.running.as_ref().is_some_and(|r| r.call == *call)
    }

    fn idle(&self) -> bool {
        self.running.is_none()
    }

    /// An import or unlink runs.
    fn busy(&self) -> bool {
        self.running.as_ref().is_some_and(|r| r.call.writes())
    }

    fn importing(&self) -> bool {
        self.running
            .as_ref()
            .is_some_and(|r| matches!(r.call, Call::Import { .. }))
    }

    /// Vendors whose sign-in is offered here.
    fn offered(&self) -> Vec<AccountProvider> {
        self.panel.as_ref().map_or_else(Vec::new, |p| {
            p.capabilities
                .iter()
                .filter(|c| c.availability.offers_sign_in())
                .map(|c| c.provider)
                .collect()
        })
    }

    /// Vendors whose sign-in no real account has proven yet, and whether it is tried here.
    fn trials(&self) -> Vec<(AccountProvider, bool)> {
        self.panel.as_ref().map_or_else(Vec::new, |p| {
            p.capabilities
                .iter()
                .filter_map(|c| match c.availability {
                    AccountAvailability::Trial => Some((c.provider, true)),
                    AccountAvailability::Unavailable {
                        reason: UnavailableReason::TrialOff,
                        ..
                    } => Some((c.provider, false)),
                    _ => None,
                })
                .collect()
        })
    }

    /// Whether the sign-in of `provider` runs as a trial here.
    fn on_trial(&self, provider: AccountProvider) -> bool {
        self.trials().contains(&(provider, true))
    }

    /// Whether the list of accounts shows with none of them open: there is room to say what
    /// works for the vendors without a sign-in.
    fn lists_accounts(&self) -> bool {
        matches!(self.view(), View::Accounts) && self.selected().is_none()
    }

    fn capability(&self, provider: AccountProvider) -> Option<&AccountCapabilities> {
        self.panel
            .as_ref()?
            .capabilities
            .iter()
            .find(|c| c.provider == provider)
    }

    fn is_offered(&self, provider: AccountProvider) -> bool {
        self.capability(provider)
            .is_some_and(|c| c.availability.offers_sign_in())
    }

    fn selected(&self) -> Option<&AccountSummary> {
        let panel = self.panel.as_ref()?;
        let id = panel.selected.as_ref()?;
        panel.accounts.iter().find(|a| &a.id == id)
    }

    /// Whether the vendor may be contacted with the account: it is offered here and its
    /// session is active.
    fn may_contact(&self, account: &AccountSummary) -> bool {
        account.status == AccountStatus::Active && self.is_offered(account.provider)
    }

    fn cameras(&self) -> &[CameraChoice] {
        self.panel.as_ref().map_or(&[], |p| &p.cameras)
    }

    fn results(&self) -> &[ImportResult] {
        self.panel.as_ref().map_or(&[], |p| &p.results)
    }

    fn failed(&self) -> Vec<String> {
        self.results()
            .iter()
            .filter(|r| r.outcome == AccountImportOutcome::Failed)
            .map(|r| r.id.clone())
            .collect()
    }

    fn error(&self, field: Field) -> Option<&'static str> {
        self.errors
            .iter()
            .find(|(f, _)| *f == field)
            .map(|(_, e)| *e)
    }

    fn sign_in_site(&self, sites: &[SiteId], last: Option<&SiteId>) -> Option<SiteId> {
        let Form::SignIn(sign_in) = &self.form else {
            return None;
        };
        chosen_site(sign_in.site.as_ref(), sites).or_else(|| default_site(sites, &[last]))
    }

    fn import_site(&self, sites: &[SiteId], last: Option<&SiteId>) -> Option<SiteId> {
        let account = self.selected().map(|a| &a.site_id);
        chosen_site(self.import_site.as_ref(), sites)
            .or_else(|| default_site(sites, &[account, last]))
    }

    /// Starts `call` unless one runs, and returns what to send.
    fn send(
        &mut self,
        generation: u64,
        call: Call,
        action: AccountAction,
    ) -> Option<AccountAction> {
        if self.running.is_some() {
            return None;
        }
        self.running = Some(Running { generation, call });
        self.failure = None;
        self.errors.clear();
        Some(action)
    }

    /// Reads the accounts and what each vendor offers; the selected account stays open. Not
    /// while a code is awaited.
    fn load(&mut self, generation: u64) -> Option<AccountAction> {
        let panel = self.panel.as_ref();
        if panel.is_some_and(|p| p.challenge.is_some()) {
            return None;
        }
        let action = match panel.and_then(|p| p.selected.clone()) {
            Some(account) => AccountAction::Open { account },
            None => AccountAction::List,
        };
        self.send(generation, Call::Load, action)
    }

    fn open(&mut self, generation: u64, account: VendorAccountId) -> Option<AccountAction> {
        if self.running.is_some() || self.panel.is_none() {
            return None;
        }
        self.form = Form::Cameras;
        if self.selected().is_some_and(|a| a.id == account) {
            return None;
        }
        self.send(generation, Call::Open, AccountAction::Open { account })
    }

    /// Opens the account again after a failure, keeping the failure on screen.
    fn reopen(&mut self, generation: u64, account: VendorAccountId) -> Option<AccountAction> {
        let failure = self.failure.take();
        let action = self.send(generation, Call::Open, AccountAction::Open { account });
        self.failure = failure;
        action
    }

    fn sync(&mut self, generation: u64) -> Option<AccountAction> {
        let account = self.selected().filter(|a| self.may_contact(a))?.id.clone();
        self.send(generation, Call::Sync, AccountAction::Sync { account })
    }

    fn set_trial(
        &mut self,
        generation: u64,
        provider: AccountProvider,
        enabled: bool,
    ) -> Option<AccountAction> {
        if !self.trials().contains(&(provider, !enabled)) {
            return None;
        }
        self.send(
            generation,
            Call::Trial(provider),
            AccountAction::Trial { provider, enabled },
        )
    }

    /// The sign-in form for `provider`. False when it isn't offered or a call runs.
    fn add_account(&mut self, provider: AccountProvider) -> bool {
        if self.running.is_some() || !self.is_offered(provider) {
            return false;
        }
        let region = match self.capability(provider).and_then(|c| c.regions.as_ref()) {
            Some(RegionRule::Choose(regions)) if regions.len() == 1 => regions.first().cloned(),
            _ => None,
        };
        self.form = Form::SignIn(SignIn {
            provider,
            region,
            site: None,
        });
        self.errors.clear();
        self.failure = None;
        true
    }

    /// The sign-in form for the selected account, with its region and site.
    fn sign_in_again(&mut self) -> bool {
        let Some(account) = self.selected().cloned() else {
            return false;
        };
        if !self.add_account(account.provider) {
            return false;
        }
        if let Form::SignIn(sign_in) = &mut self.form {
            sign_in.site = Some(account.site_id);
            if sign_in.region.is_none() {
                sign_in.region = Some(account.region);
            }
        }
        true
    }

    /// Leaves the sign-in form, and stops waiting for its sign-in.
    fn close_sign_in(&mut self) {
        if self.running(&Call::SignIn) {
            self.stop();
        }
        if self.running.is_none() && matches!(self.form, Form::SignIn(_)) {
            self.form = Form::Cameras;
            self.errors.clear();
            self.failure = None;
        }
    }

    fn pick_region(&mut self, region: AccountRegion) {
        if let Form::SignIn(sign_in) = &mut self.form
            && self.running.is_none()
        {
            sign_in.region = Some(region);
            self.errors.retain(|(f, _)| *f != Field::Region);
        }
    }

    fn pick_sign_in_site(&mut self, site: SiteId) {
        if let Form::SignIn(sign_in) = &mut self.form
            && self.running.is_none()
        {
            sign_in.site = Some(site);
            self.errors.retain(|(f, _)| *f != Field::Site);
        }
    }

    fn begin(
        &mut self,
        generation: u64,
        username: &str,
        password: &str,
        site: Option<SiteId>,
    ) -> Option<AccountAction> {
        let Form::SignIn(sign_in) = &self.form else {
            return None;
        };
        if self.running.is_some() || !self.is_offered(sign_in.provider) {
            return None;
        }
        let provider = sign_in.provider;
        let mut errors = Vec::new();
        let region = match self.capability(provider).and_then(|c| c.regions.as_ref()) {
            Some(RegionRule::Choose(regions)) => {
                let chosen = sign_in.region.clone().filter(|r| regions.contains(r));
                if chosen.is_none() {
                    errors.push((Field::Region, "Choose the account's region"));
                }
                chosen
            }
            _ => None,
        };
        if site.is_none() {
            errors.push((Field::Site, "Choose a site"));
        }
        let username = username.trim();
        if username.is_empty() {
            errors.push((
                Field::User,
                "Enter the account's email, phone number or username",
            ));
        }
        if password.is_empty() {
            errors.push((Field::Pass, "Enter the account's password"));
        }
        let Some(site) = site.filter(|_| errors.is_empty()) else {
            self.errors = errors;
            return None;
        };
        let action = AccountAction::Begin {
            provider,
            site,
            region,
            username: username.to_string(),
            password: password.to_string(),
        };
        self.send(generation, Call::SignIn, action)
    }

    fn verify(&mut self, generation: u64, code: &str, now: DateTime<Utc>) -> Option<AccountAction> {
        let challenge = self.panel.as_ref()?.challenge.as_ref()?;
        if self.running.is_some() {
            return None;
        }
        if now >= challenge.expires_at {
            self.failure = Some(Failure {
                title: "This code expired",
                text: "Start again to get a new one.".into(),
            });
            return None;
        }
        match check_code(code, &challenge.prompt) {
            Ok(code) => {
                let link = challenge.link.clone();
                self.send(
                    generation,
                    Call::Verify,
                    AccountAction::Verify { link, code },
                )
            }
            Err(why) => {
                self.errors = vec![(Field::Code, why)];
                None
            }
        }
    }

    fn cancel_challenge(&mut self, generation: u64, restart: bool) -> Option<AccountAction> {
        let link = self.panel.as_ref()?.challenge.as_ref()?.link.clone();
        let restart = restart && matches!(self.form, Form::SignIn(_));
        self.send(
            generation,
            Call::Cancel { restart },
            AccountAction::Cancel { link },
        )
    }

    fn toggle_pick(&mut self, id: &str) {
        if self.running.is_some() {
            return;
        }
        if let Some(at) = self.picks.iter().position(|p| p == id) {
            self.picks.remove(at);
        } else if self.cameras().iter().any(|c| c.id == id && selectable(c)) {
            self.picks.push(id.to_string());
        }
    }

    fn matches(&self, camera: &CameraChoice) -> bool {
        self.query.is_empty()
            || camera.name.to_lowercase().contains(&self.query)
            || camera.device_name.to_lowercase().contains(&self.query)
            || camera.channel.to_string() == self.query
    }

    fn toggle_all(&mut self) {
        if self.running.is_some() {
            return;
        }
        let mut visible: std::collections::HashSet<String> = self
            .cameras()
            .iter()
            .filter(|c| self.matches(c) && selectable(c))
            .map(|c| c.id.clone())
            .collect();
        if self.all_picked() {
            self.picks.retain(|id| !visible.contains(id));
        } else {
            for id in &self.picks {
                visible.remove(id);
            }
            if let Some(panel) = &self.panel {
                self.picks.extend(
                    panel
                        .cameras
                        .iter()
                        .filter(|c| visible.contains(&c.id))
                        .map(|c| c.id.clone()),
                );
            }
        }
    }

    fn all_picked(&self) -> bool {
        let mut ticks = self
            .cameras()
            .iter()
            .filter(|c| self.matches(c) && selectable(c))
            .peekable();
        let picked: std::collections::HashSet<_> = self.picks.iter().collect();
        ticks.peek().is_some() && ticks.all(|c| picked.contains(&c.id))
    }

    fn pick_import_site(&mut self, site: SiteId) {
        if self.running.is_none() {
            self.import_site = Some(site);
        }
    }

    fn toggle_confirmed(&mut self) {
        if self.running.is_none() {
            self.confirmed = !self.confirmed;
        }
    }

    /// Why Import can't run yet, `None` when it can.
    fn import_blocked(&self, site: Option<&SiteId>) -> Option<&'static str> {
        if self.picks.is_empty() {
            Some("Tick the cameras to import.")
        } else if site.is_none() {
            Some("Choose the site to save them in.")
        } else if !self.confirmed {
            Some("Confirm saving them without a video check.")
        } else {
            None
        }
    }

    fn import(&mut self, generation: u64, site: Option<SiteId>) -> Option<AccountAction> {
        if self.import_blocked(site.as_ref()).is_some() {
            return None;
        }
        let cameras: Vec<String> = self
            .cameras()
            .iter()
            .filter(|c| self.picks.contains(&c.id))
            .map(|c| c.id.clone())
            .collect();
        self.import_cameras(generation, site?, cameras)
    }

    /// Imports again the cameras whose import failed, and only those.
    fn retry_failed(&mut self, generation: u64, site: Option<SiteId>) -> Option<AccountAction> {
        if !self.confirmed {
            return None;
        }
        let failed = self.failed();
        self.import_cameras(generation, site?, failed)
    }

    fn import_cameras(
        &mut self,
        generation: u64,
        site: SiteId,
        cameras: Vec<String>,
    ) -> Option<AccountAction> {
        let account = self.selected().filter(|a| self.may_contact(a))?.id.clone();
        if cameras.is_empty() {
            return None;
        }
        let action = AccountAction::Import {
            account,
            site: site.clone(),
            cameras,
            save_without_video_check: true,
        };
        self.send(generation, Call::Import { site }, action)
    }

    fn ask_unlink(&mut self) {
        let account = self.selected().map(|a| a.id.clone());
        if let Some(account) = account.filter(|_| self.running.is_none()) {
            self.form = Form::Unlink(account);
        }
    }

    fn keep_account(&mut self) {
        if matches!(self.form, Form::Unlink(_)) && self.running.is_none() {
            self.form = Form::Cameras;
        }
    }

    fn unlink(&mut self, generation: u64) -> Option<AccountAction> {
        let Form::Unlink(account) = &self.form else {
            return None;
        };
        let account = account.clone();
        self.send(generation, Call::Unlink, AccountAction::Unlink { account })
    }

    /// Stops waiting for an open, sync or sign-in; its answer is dropped.
    fn stop(&mut self) {
        if self.running.as_ref().is_some_and(|r| r.call.stoppable()) {
            self.running = None;
        }
    }

    /// Stops waiting for everything and gives up the code challenge, before the panel goes.
    fn release(&mut self) -> Option<AccountLinkId> {
        self.running = None;
        Some(self.panel.as_mut()?.challenge.take()?.link)
    }

    /// Takes the answer of call `generation`. An answer nobody waits for changes nothing, and
    /// its code challenge is to be cancelled.
    fn finish(&mut self, generation: u64, result: VmsResult<AccountPanel>) -> Finished {
        let call = match self.running.take() {
            Some(running) if running.generation == generation => running.call,
            other => {
                self.running = other;
                let shown = self
                    .panel
                    .as_ref()
                    .and_then(|p| p.challenge.as_ref())
                    .map(|c| &c.link);
                return Finished {
                    cancel: unanswered(&result).filter(|link| Some(link) != shown),
                    ..Finished::default()
                };
            }
        };
        match result {
            Ok(panel) => self.apply(call, panel),
            Err(e) => self.fail(call, &e),
        }
    }

    fn apply(&mut self, call: Call, mut panel: AccountPanel) -> Finished {
        let mut done = Finished::default();
        let before = self.panel.as_ref().and_then(|p| p.selected.clone());
        let pending = self.panel.as_mut().and_then(|p| p.challenge.take());
        if panel.selected != before {
            self.query.clear();
            self.picks.clear();
            self.confirmed = false;
            self.import_site = None;
        } else {
            self.picks
                .retain(|id| panel.cameras.iter().any(|c| &c.id == id && selectable(c)));
        }
        match call {
            Call::SignIn | Call::Verify => {
                done.refocus = true;
                if panel.challenge.is_some() {
                    done.forget = vec![Field::Pass, Field::Code];
                } else {
                    self.form = Form::Cameras;
                    done.forget = vec![Field::User, Field::Pass, Field::Code];
                }
            }
            Call::Cancel { restart } => {
                done.refocus = true;
                done.forget = vec![Field::Code];
                if !restart {
                    self.form = Form::Cameras;
                    done.forget.extend([Field::User, Field::Pass]);
                }
            }
            Call::Import { site } => {
                self.picks.clear();
                let saved = panel
                    .results
                    .iter()
                    .any(|r| matches!(r.outcome, AccountImportOutcome::Saved { .. }));
                done.saved = saved.then_some(site);
            }
            Call::Unlink => {
                done.refocus = true;
                self.form = Form::Cameras;
            }
            Call::Load | Call::Open | Call::Sync | Call::Trial(_) => {
                if panel.challenge.is_none() {
                    panel.challenge = pending;
                }
            }
        }
        if let Form::Unlink(id) = &self.form
            && panel.selected.as_ref() != Some(id)
        {
            self.form = Form::Cameras;
        }
        self.panel = Some(panel);
        done
    }

    fn fail(&mut self, call: Call, error: &VmsError) -> Finished {
        let mut done = Finished::default();
        self.failure = Some(Failure {
            title: call.failure_title(),
            text: crate::problem_text::message(error),
        });
        let drop_challenge = |flow: &mut Self| {
            if let Some(panel) = flow.panel.as_mut() {
                panel.challenge = None;
            }
        };
        match call {
            // Only a code that never reached the vendor can be tried again.
            Call::Verify if matches!(error, VmsError::Validation(_)) => {
                done.focus = Some(Field::Code);
            }
            Call::Verify => {
                drop_challenge(self);
                done.forget = vec![Field::Code];
                done.focus = Some(Field::Pass);
            }
            Call::Cancel { restart } => {
                drop_challenge(self);
                done.refocus = true;
                done.forget = vec![Field::Code];
                if !restart {
                    self.form = Form::Cameras;
                    done.forget.extend([Field::User, Field::Pass]);
                }
            }
            Call::Import { .. } | Call::Unlink => {
                done.refresh = self.panel.as_ref().and_then(|p| p.selected.clone());
            }
            Call::Load | Call::Open | Call::Sync | Call::SignIn | Call::Trial(_) => {}
        }
        done
    }
}

/// The code challenge in an answer.
fn unanswered(result: &VmsResult<AccountPanel>) -> Option<AccountLinkId> {
    Some(result.as_ref().ok()?.challenge.as_ref()?.link.clone())
}

/// Whether a camera can be ticked for import.
fn selectable(camera: &CameraChoice) -> bool {
    camera.importable && !camera.added && !camera.missing
}

/// The code as sent, or why it can't be.
fn check_code(code: &str, prompt: &LinkPrompt) -> Result<String, &'static str> {
    let code = code.trim();
    if code.is_empty() {
        Err(match prompt {
            LinkPrompt::Sent { .. } => "Enter the code the vendor sent",
            LinkPrompt::Image { .. } => "Enter the characters in the picture",
        })
    } else if code.len() > 32 || code.chars().any(char::is_control) {
        Err("This isn't a code the vendor sends")
    } else {
        Ok(code.to_string())
    }
}

/// The picture of a challenge, from its `data:` URL.
fn picture(prompt: &LinkPrompt) -> Option<Image> {
    let LinkPrompt::Image { url } = prompt else {
        return None;
    };
    let (mime, data) = url.strip_prefix("data:")?.split_once(";base64,")?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .ok()?;
    Some(Image::from_bytes(ImageFormat::from_mime_type(mime)?, bytes))
}

fn chosen_site(chosen: Option<&SiteId>, sites: &[SiteId]) -> Option<SiteId> {
    chosen.filter(|s| sites.contains(s)).cloned()
}

/// The first of `preferred` that still exists, or the only site.
fn default_site(sites: &[SiteId], preferred: &[Option<&SiteId>]) -> Option<SiteId> {
    preferred
        .iter()
        .flatten()
        .find(|s| sites.contains(s))
        .map(|s| (*s).clone())
        .or_else(|| match sites {
            [only] => Some(only.clone()),
            _ => None,
        })
}

/// The cameras of each device, in the order the account lists them.
fn by_device(
    cameras: &[CameraChoice],
    show: impl Fn(&CameraChoice) -> bool,
) -> Vec<(&str, Vec<(usize, &CameraChoice)>)> {
    let mut groups: Vec<(&str, Vec<(usize, &CameraChoice)>)> = Vec::new();
    let mut positions = std::collections::HashMap::new();
    for (at, camera) in cameras.iter().enumerate() {
        if !show(camera) {
            continue;
        }
        let key = if camera.recorder_id.is_empty() {
            &camera.id
        } else {
            &camera.recorder_id
        };
        let index = positions.entry(key).or_insert_with(|| {
            groups.push((&camera.device_name, Vec::new()));
            groups.len() - 1
        });
        groups[*index].1.push((at, camera));
    }
    groups
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tone {
    Good,
    Warn,
    Bad,
    Quiet,
}

/// The wording of each import outcome for one camera and for several, in summary order.
const OUTCOME_WORDS: [(&str, &str); 7] = [
    ("saved", "saved"),
    ("already added", "already added"),
    ("needs permission", "need permission"),
    ("needs local access", "need local access"),
    ("needs a check by hand", "need a check by hand"),
    ("no longer listed", "no longer listed"),
    ("failed", "failed"),
];

/// The outcome's place in [`OUTCOME_WORDS`].
fn outcome_kind(outcome: &AccountImportOutcome) -> usize {
    match outcome {
        AccountImportOutcome::Saved { .. } => 0,
        AccountImportOutcome::AlreadyAdded { .. } => 1,
        AccountImportOutcome::NeedsPermission => 2,
        AccountImportOutcome::NeedsCameraAccess => 3,
        AccountImportOutcome::NeedsReview => 4,
        AccountImportOutcome::NotListed => 5,
        AccountImportOutcome::Failed => 6,
    }
}

/// "12 selected: 9 saved, 2 already added, 1 needs permission".
fn import_summary(results: &[ImportResult]) -> String {
    let mut counts = [0usize; OUTCOME_WORDS.len()];
    for result in results {
        counts[outcome_kind(&result.outcome)] += 1;
    }
    let parts: Vec<String> = counts
        .into_iter()
        .zip(OUTCOME_WORDS)
        .filter(|(n, _)| *n > 0)
        .map(|(n, (one, many))| format!("{n} {}", if n == 1 { one } else { many }))
        .collect();
    format!("{} selected: {}", results.len(), parts.join(", "))
}

fn outcome_mark(outcome: &AccountImportOutcome) -> (&'static str, Tone) {
    match outcome {
        AccountImportOutcome::Saved { .. } => ("Saved", Tone::Good),
        AccountImportOutcome::AlreadyAdded { .. } => ("Already added", Tone::Good),
        AccountImportOutcome::NeedsPermission => ("Needs permission", Tone::Warn),
        AccountImportOutcome::NeedsCameraAccess => ("Needs local access", Tone::Warn),
        AccountImportOutcome::NeedsReview => ("Check by hand", Tone::Warn),
        AccountImportOutcome::NotListed => ("No longer listed", Tone::Quiet),
        AccountImportOutcome::Failed => ("Failed", Tone::Bad),
    }
}

/// The badges of a camera row: its import result or whether it is added, then what the
/// vendor says about it. None of them claims video.
fn camera_marks(
    camera: &CameraChoice,
    result: Option<&AccountImportOutcome>,
) -> Vec<(&'static str, Tone)> {
    let mut marks = Vec::new();
    match result {
        Some(outcome) => marks.push(outcome_mark(outcome)),
        None if camera.added => marks.push(("Already added", Tone::Good)),
        None => {}
    }
    if camera.missing {
        marks.push(("No longer listed", Tone::Quiet));
    } else {
        match camera.online {
            Some(true) => marks.push(("Online", Tone::Good)),
            Some(false) => marks.push(("Offline", Tone::Quiet)),
            None => {}
        }
        if camera.access == CameraAccess::NeedsPermission {
            marks.push(("Needs permission", Tone::Warn));
        } else if camera.relayed {
            marks.push(("Through the account", Tone::Quiet));
        } else if camera.direct.is_none() {
            marks.push(("Needs local access", Tone::Warn));
        }
    }
    if camera.ownership == Ownership::Shared {
        marks.push(("Shared", Tone::Quiet));
    }
    marks
}

fn status_mark(status: AccountStatus) -> (&'static str, Tone) {
    match status {
        AccountStatus::Active => ("Signed in", Tone::Good),
        AccountStatus::NeedsSignIn => ("Sign-in needed", Tone::Warn),
        AccountStatus::AccessRevoked => ("Access withdrawn", Tone::Bad),
    }
}

fn local_time(at: DateTime<Utc>, format: &str) -> String {
    at.with_timezone(&chrono::Local).format(format).to_string()
}

// --- GPUI ------------------------------------------------------------------------------------

/// The account panel of Add device. The wizard owns it and drops it with the dialog, after
/// [`Root::release_accounts`].
pub struct AccountFlow {
    flow: Flow,
    user: Entity<TextInput>,
    pass: Entity<TextInput>,
    code: Entity<TextInput>,
    search: Entity<TextInput>,
    /// The picture the open challenge asks to read.
    picture: Option<std::sync::Arc<Image>>,
    _edits: [Subscription; 4],
}

impl AccountFlow {
    pub fn new(cx: &mut Context<Root>) -> Self {
        let user = input(cx, "Email, phone number or username", false, "");
        let pass = input(cx, "Account password", true, "");
        let code = input(cx, "Verification code", false, "");
        let search = input(cx, "Recorder, camera or channel number", false, "");
        let edits = [
            cx.subscribe(&search, |root, input, _: &Edited, cx| {
                if let Some(f) = root.accounts_state() {
                    f.query = input.read(cx).text().trim().to_lowercase();
                    cx.notify();
                }
            }),
            watch(cx, &user, Field::User),
            watch(cx, &pass, Field::Pass),
            watch(cx, &code, Field::Code),
        ];
        Self {
            flow: Flow::default(),
            user,
            pass,
            code,
            search,
            picture: None,
            _edits: edits,
        }
    }

    /// The fields of what the panel shows, in Tab order.
    pub fn focus_order(&self, cx: &App) -> Vec<FocusHandle> {
        match self.flow.view() {
            View::SignIn(_) => vec![self.user.focus_handle(cx), self.pass.focus_handle(cx)],
            View::Code(_) => vec![self.code.focus_handle(cx)],
            View::Accounts if !self.flow.cameras().is_empty() => vec![self.search.focus_handle(cx)],
            _ => Vec::new(),
        }
    }

    /// Whether the panel only lists accounts, so the wizard may show below it what works for
    /// the vendors without a sign-in.
    pub fn lists_accounts(&self) -> bool {
        self.flow.lists_accounts()
    }

    /// Whether `provider` has a sign-in here, used or not.
    pub fn covers(&self, provider: AccountProvider) -> bool {
        self.flow.is_offered(provider) || self.flow.trials().iter().any(|(p, _)| *p == provider)
    }

    /// An import or unlink runs: the dialog stays until it answers.
    pub fn busy(&self) -> bool {
        self.flow.busy()
    }

    /// Empties the account's username, password and code.
    pub fn forget_secrets(&self, cx: &mut App) {
        for field in [Field::User, Field::Pass, Field::Code] {
            self.forget(field, cx);
        }
    }

    fn input(&self, field: Field) -> Option<&Entity<TextInput>> {
        match field {
            Field::User => Some(&self.user),
            Field::Pass => Some(&self.pass),
            Field::Code => Some(&self.code),
            Field::Region | Field::Site => None,
        }
    }

    fn forget(&self, field: Field, cx: &mut App) {
        if let Some(input) = self.input(field) {
            input.update(cx, |t, cx| t.set_text("", cx));
        }
    }
}

fn watch(cx: &mut Context<Root>, input: &Entity<TextInput>, field: Field) -> Subscription {
    cx.subscribe(input, move |root, _, _: &Edited, cx| {
        root.account_edited(field, cx)
    })
}

fn tone_color(tone: Tone) -> u32 {
    let c = colors();
    match tone {
        Tone::Good => c.ok,
        Tone::Warn => c.warn,
        Tone::Bad => c.danger,
        Tone::Quiet => c.muted,
    }
}

fn mark(text: &'static str, tone: Tone) -> Div {
    status_pill(text, tone_color(tone), false)
}

fn failure_notice(failure: &Failure) -> Div {
    notice(NoticeKind::Error, failure.title, failure.text.clone())
}

fn imou_permission() -> Div {
    notice_lines(
        NoticeKind::Info,
        "Allow access in Imou Life",
        vec![
            notice_text(
                "In Imou Life on a phone or PC, open Me → Settings → Account and Security → \
                 Third-Party Client Authorization.",
            )
            .into_any_element(),
            notice_text("Turn on the cameras you chose, then come back and sync again.")
                .into_any_element(),
        ],
    )
}

/// A secondary action that can't run while another call runs.
fn quiet_button(id: impl Into<ElementId>, text: &'static str, idle: bool) -> Stateful<Div> {
    button(id, text).when(!idle, |b| b.opacity(0.5).cursor_default())
}

impl Root {
    fn accounts_state(&mut self) -> Option<&mut Flow> {
        self.account_flow_mut().map(|f| &mut f.flow)
    }

    fn site_ids(&self) -> Vec<SiteId> {
        self.sites.iter().map(|s| s.id.clone()).collect()
    }

    fn account_site_name(&self, id: &SiteId) -> String {
        self.sites
            .iter()
            .find(|s| &s.id == id)
            .map_or_else(|| "another site".to_string(), |s| s.name.clone())
    }

    /// Reads the linked accounts and what each vendor offers; the selected account stays
    /// open. Call it when the account step shows.
    pub fn load_accounts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let generation = self.next_gen();
        let action = self.accounts_state().and_then(|f| f.load(generation));
        self.send_account(generation, action, window, cx);
    }

    /// Enter on the account step: signs in, or sends the code.
    pub fn confirm_accounts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (sign_in, code) = self.accounts_state().map_or((false, false), |f| {
            let view = f.view();
            (
                matches!(view, View::SignIn(_)),
                matches!(view, View::Code(_)),
            )
        });
        if sign_in {
            self.begin_account(window, cx);
        } else if code {
            self.verify_account_code(window, cx);
        }
    }

    /// Gives up a code challenge that waits, and every answer still to come. Call it before
    /// the dialog drops the panel.
    pub fn release_accounts(&mut self, cx: &mut Context<Self>) {
        let link = self.accounts_state().and_then(Flow::release);
        if let Some(link) = link {
            self.cancel_account_link(link, cx);
        }
    }

    fn cancel_account_link(&self, link: AccountLinkId, cx: &mut Context<Self>) {
        let app = self.app.clone();
        cx.background_executor()
            .spawn(async move {
                let _ = app.account_panel(AccountAction::Cancel { link });
            })
            .detach();
    }

    fn send_account(
        &mut self,
        generation: u64,
        action: Option<AccountAction>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(action) = action {
            let app = self.app.clone();
            let session = self.session_gen;
            cx.spawn_in(window, async move |this, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move { app.account_panel(action) })
                    .await;
                let _ = this.update_in(cx, |root, window, cx| {
                    root.finish_account(session, generation, result, window, cx)
                });
            })
            .detach();
        }
        cx.notify();
    }

    fn finish_account(
        &mut self,
        session: u64,
        generation: u64,
        result: VmsResult<AccountPanel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Signing out dropped every code challenge of the session.
        if session != self.session_gen {
            return;
        }
        let Some(flow) = self.account_flow_mut() else {
            if let Some(link) = unanswered(&result) {
                self.cancel_account_link(link, cx);
            }
            return;
        };
        let before = flow.flow.selected().map(|a| a.id.clone());
        let done = flow.flow.finish(generation, result);
        flow.picture = (flow.flow.panel.as_ref())
            .and_then(|p| picture(&p.challenge.as_ref()?.prompt))
            .map(std::sync::Arc::new);
        if flow.flow.selected().map(|a| &a.id) != before.as_ref() {
            flow.search.update(cx, |t, cx| t.set_text("", cx));
        }
        for field in &done.forget {
            flow.forget(*field, cx);
        }
        let focus = done
            .focus
            .and_then(|field| flow.input(field))
            .map(|input| input.focus_handle(cx));
        if let Some(link) = done.cancel {
            self.cancel_account_link(link, cx);
        }
        if let Some(site) = done.saved {
            self.last_site = Some(site);
            self.reload();
        }
        if let Some(account) = done.refresh {
            let generation = self.next_gen();
            let action = self
                .accounts_state()
                .and_then(|f| f.reopen(generation, account));
            self.send_account(generation, action, window, cx);
        }
        match focus {
            Some(focus) => window.focus(&focus),
            None if done.refocus => self.refocus_dialog(window, cx),
            None => {}
        }
        cx.notify();
    }

    fn account_edited(&mut self, field: Field, cx: &mut Context<Self>) {
        if let Some(flow) = self.accounts_state() {
            flow.errors.retain(|(f, _)| *f != field);
            cx.notify();
        }
    }

    /// Runs `change` on the panel's state and redraws, moving focus when the view changed.
    fn change_accounts(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Flow) -> bool,
    ) {
        let Some(flow) = self.accounts_state() else {
            return;
        };
        if change(flow) {
            self.refocus_dialog(window, cx);
        }
        cx.notify();
    }

    fn open_account(
        &mut self,
        account: VendorAccountId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let generation = self.next_gen();
        let action = self
            .accounts_state()
            .and_then(|f| f.open(generation, account));
        self.send_account(generation, action, window, cx);
    }

    fn sync_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let generation = self.next_gen();
        let action = self.accounts_state().and_then(|f| f.sync(generation));
        self.send_account(generation, action, window, cx);
    }

    fn set_account_trial(
        &mut self,
        provider: AccountProvider,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let generation = self.next_gen();
        let action = self
            .accounts_state()
            .and_then(|f| f.set_trial(generation, provider, enabled));
        self.send_account(generation, action, window, cx);
    }

    fn begin_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let generation = self.next_gen();
        let sites = self.site_ids();
        let last = self.last_site.clone();
        let Some(flow) = self.account_flow_mut() else {
            return;
        };
        let username = flow.user.read(cx).text();
        let password = flow.pass.read(cx).text();
        let site = flow.flow.sign_in_site(&sites, last.as_ref());
        let action = flow.flow.begin(generation, &username, &password, site);
        let wrong = [Field::User, Field::Pass]
            .into_iter()
            .find(|f| flow.flow.error(*f).is_some())
            .and_then(|f| flow.input(f))
            .map(|input| input.focus_handle(cx));
        if let Some(focus) = wrong {
            window.focus(&focus);
        }
        self.send_account(generation, action, window, cx);
    }

    fn verify_account_code(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let generation = self.next_gen();
        let Some(flow) = self.account_flow_mut() else {
            return;
        };
        let code = flow.code.read(cx).text();
        let action = flow.flow.verify(generation, &code, Utc::now());
        self.send_account(generation, action, window, cx);
    }

    fn cancel_account_code(&mut self, restart: bool, window: &mut Window, cx: &mut Context<Self>) {
        let generation = self.next_gen();
        let action = self
            .accounts_state()
            .and_then(|f| f.cancel_challenge(generation, restart));
        self.send_account(generation, action, window, cx);
    }

    fn import_account(&mut self, retry: bool, window: &mut Window, cx: &mut Context<Self>) {
        let generation = self.next_gen();
        let sites = self.site_ids();
        let last = self.last_site.clone();
        let action = self.accounts_state().and_then(|f| {
            let site = f.import_site(&sites, last.as_ref());
            if retry {
                f.retry_failed(generation, site)
            } else {
                f.import(generation, site)
            }
        });
        self.send_account(generation, action, window, cx);
    }

    fn unlink_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let generation = self.next_gen();
        let action = self.accounts_state().and_then(|f| f.unlink(generation));
        self.send_account(generation, action, window, cx);
    }

    pub(crate) fn close_account_sign_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(flow) = self.account_flow_mut() {
            flow.flow.close_sign_in();
            if !matches!(flow.flow.form, Form::SignIn(_)) {
                flow.forget(Field::User, cx);
                flow.forget(Field::Pass, cx);
            }
        }
        self.refocus_dialog(window, cx);
        cx.notify();
    }

    // --- Views -----------------------------------------------------------------------------

    /// The account panel for the account step, `None` while no vendor is offered and no
    /// account is linked.
    pub fn account_panel(&self, flow: &AccountFlow, cx: &mut Context<Self>) -> Option<AnyElement> {
        let f = &flow.flow;
        let body = match f.view() {
            View::Hidden => return None,
            View::Loading => hint("Checking linked accounts…").into_any_element(),
            View::LoadFailed => self.accounts_failed(f, cx),
            View::Code(challenge) => self.code_view(flow, challenge, cx),
            View::SignIn(sign_in) => self.sign_in_view(flow, sign_in, cx),
            View::Accounts => self.accounts_view(flow, cx),
        };
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .child(body)
                .into_any_element(),
        )
    }

    fn accounts_failed(&self, f: &Flow, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .when_some(f.failure.as_ref(), |d, failure| {
                d.child(failure_notice(failure))
            })
            .child(
                div().child(
                    button("account-load", "Try again").on_click(
                        cx.listener(|this, _, window, cx| this.load_accounts(window, cx)),
                    ),
                ),
            )
            .into_any_element()
    }

    fn accounts_view(&self, flow: &AccountFlow, cx: &mut Context<Self>) -> AnyElement {
        let f = &flow.flow;
        let Some(panel) = &f.panel else {
            return div().into_any_element();
        };
        let idle = f.idle();
        let offered = f.offered();
        let rows = panel.accounts.iter().map(|account| {
            let on = panel.selected.as_ref() == Some(&account.id);
            let id = account.id.clone();
            let key = format!("account-{}", account.id);
            let (status, tone) = status_mark(account.status);
            let synced = account.last_sync_at.map_or_else(
                || "not synced yet".to_string(),
                |at| format!("synced {}", local_time(at, "%d %b %H:%M")),
            );
            div()
                .id(SharedString::from(key.clone()))
                .debug_selector(move || key.clone())
                .w_full()
                .px(px(12.))
                .py(px(8.))
                .flex()
                .items_center()
                .gap(px(10.))
                .border_1()
                .border_color(if on {
                    rgb(colors().accent_ink)
                } else {
                    hairline()
                })
                .bg(rgb(if on {
                    colors().selected
                } else {
                    colors().raised
                }))
                .when(idle && !on, |d| {
                    d.cursor_pointer()
                        .hover(|s| s.bg(rgb(colors().hover)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_account(id.clone(), window, cx)
                        }))
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(heading(format!(
                            "{} · {}",
                            account.provider.label(),
                            account.label
                        )))
                        .child(hint(format!(
                            "{} · {} cameras · {} imported · {synced}",
                            self.account_site_name(&account.site_id),
                            account.cameras,
                            account.imported,
                        ))),
                )
                .child(mark(status, tone))
        });
        let add = offered.iter().map(|provider| {
            let provider = *provider;
            let text = if panel.accounts.is_empty() {
                format!("Sign in to {}", provider.label())
            } else {
                format!("Add a {} account", provider.label())
            };
            let key = format!("account-add-{}", provider.as_str());
            button(SharedString::from(key.clone()), text)
                .debug_selector(move || key.clone())
                .when(!idle, |b| b.opacity(0.5).cursor_default())
                .when(idle, |b| {
                    b.on_click(cx.listener(move |this, _, window, cx| {
                        this.change_accounts(window, cx, |f| f.add_account(provider));
                        if this.sites.is_empty() {
                            this.start_account_site(window, cx);
                        }
                    }))
                })
        });
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .when(panel.accounts.is_empty() && !offered.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(heading("Import cameras from your account"))
                        .child(hint(
                            "Sign in to read the account's camera list and choose what to \
                             import. Video may still need the camera's local network, the \
                             owner's permission or the device password.",
                        )),
                )
            })
            .when(!panel.accounts.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(label("Linked accounts"))
                        .children(rows),
                )
            })
            .when(!offered.is_empty(), |d| {
                d.child(div().flex().flex_wrap().gap(px(6.)).children(add).when(
                    idle && !self.sites.is_empty(),
                    |row| {
                        row.child(
                            button("account-new-site", "Add site")
                                .debug_selector(|| "account-new-site".into())
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.start_account_site(window, cx)
                                })),
                        )
                    },
                ))
            })
            .when_some(f.selected(), |d, account| {
                d.child(self.account_detail(flow, account, cx))
            })
            .when_some(
                f.failure.as_ref().filter(|_| f.selected().is_none()),
                |d, failure| d.child(failure_notice(failure)),
            )
            .children(self.account_trials(f, cx))
            .into_any_element()
    }

    /// The vendors whose sign-in no real account has proven yet, each with its switch.
    fn account_trials(&self, f: &Flow, cx: &mut Context<Self>) -> Option<Div> {
        let trials = f.trials();
        if trials.is_empty() {
            return None;
        }
        let idle = f.idle();
        let rows = trials.into_iter().map(|(provider, on)| {
            let key = format!("account-trial-{}", provider.as_str());
            let name = provider.label();
            let text = match (f.running(&Call::Trial(provider)), on) {
                (true, _) => "Saving…".to_string(),
                (_, true) => format!("Turn off the {name} trial"),
                (_, false) => format!("Try {name} sign-in"),
            };
            div()
                .w_full()
                .px(px(12.))
                .py(px(8.))
                .flex()
                .items_center()
                .gap(px(10.))
                .border_1()
                .border_color(hairline())
                .bg(rgb(colors().raised))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(heading(name))
                        .child(hint(if on {
                            "Trial on. Turning it off stops its sync and the video of cameras \
                             imported through it."
                        } else {
                            "Trial off. Nothing is sent to the vendor until you turn it on and \
                             sign in."
                        })),
                )
                .child(
                    button(SharedString::from(key.clone()), text)
                        .debug_selector(move || key.clone())
                        .when(!idle, |b| b.opacity(0.5).cursor_default())
                        .when(idle, |b| {
                            b.on_click(cx.listener(move |this, _, window, cx| {
                                this.set_account_trial(provider, !on, window, cx)
                            }))
                        }),
                )
        });
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(label("Experimental sign-in"))
                .child(hint(
                    "Built from public documentation and open-source projects, and tested only \
                     against a simulator. No real account has confirmed it yet, and the vendor \
                     can change or refuse it. Check the vendor's terms before you turn it on, \
                     and use only accounts you may use.",
                ))
                .children(rows),
        )
    }

    fn account_detail(
        &self,
        flow: &AccountFlow,
        account: &AccountSummary,
        cx: &mut Context<Self>,
    ) -> Div {
        let f = &flow.flow;
        let idle = f.idle();
        let offered = f.is_offered(account.provider);
        let contact = f.may_contact(account);
        let provider = account.provider.label();
        let unlinking = matches!(&f.form, Form::Unlink(id) if *id == account.id);
        let sync_error = f.panel.as_ref().and_then(|p| p.sync_error.clone());
        let actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .when(contact, |d| {
                d.child(
                    quiet_button("account-sync", "Sync now", idle).when(idle, |b| {
                        b.on_click(cx.listener(|this, _, window, cx| this.sync_account(window, cx)))
                    }),
                )
            })
            .when(offered, |d| {
                let again = if account.status == AccountStatus::Active {
                    quiet_button("account-relogin", "Sign in again", idle)
                } else if idle {
                    primary("account-relogin", "Sign in again")
                } else {
                    primary_disabled("account-relogin", "Sign in again")
                };
                d.child(again.when(idle, |b| {
                    b.on_click(cx.listener(|this, _, window, cx| {
                        this.change_accounts(window, cx, Flow::sign_in_again)
                    }))
                }))
            })
            .when(!unlinking, |d| {
                d.child(
                    quiet_button("account-unlink", "Unlink", idle).when(idle, |b| {
                        b.on_click(cx.listener(|this, _, window, cx| {
                            this.change_accounts(window, cx, |f| {
                                f.ask_unlink();
                                false
                            })
                        }))
                    }),
                )
            });
        let waiting = [
            (Call::Open, "Opening the account…"),
            (Call::Sync, "Syncing the camera list…"),
        ]
        .into_iter()
        .find(|(call, _)| f.running(call))
        .map(|(_, text)| {
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(hint(text))
                .child(
                    text_button("account-stop", "Stop waiting").on_click(cx.listener(
                        |this, _, window, cx| {
                            this.change_accounts(window, cx, |f| {
                                f.stop();
                                false
                            })
                        },
                    )),
                )
        });
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .pt(px(4.))
            .border_t_1()
            .border_color(hairline())
            .child(
                div()
                    .pt(px(8.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(heading(format!("{provider} · {}", account.label)))
                    .child(hint(format!(
                        "Linked for {}",
                        self.account_site_name(&account.site_id)
                    ))),
            )
            .child(actions)
            .when(unlinking, |d| d.child(self.unlink_confirm(f, account, cx)))
            .children(waiting)
            .when_some(f.failure.as_ref(), |d, failure| {
                d.child(failure_notice(failure))
            })
            .when(!offered, |d| {
                d.child(notice(
                    NoticeKind::Info,
                    format!("{provider} accounts can't be used here now"),
                    if account.provider.relays_video() {
                        "Its camera list stays as last synced. Cameras imported through it show \
                         no video until its sign-in is on again. You can still unlink it."
                    } else {
                        "Its camera list stays as last synced and cameras already imported keep \
                         working. You can still unlink it."
                    },
                ))
            })
            .when(
                offered && account.status == AccountStatus::NeedsSignIn,
                |d| {
                    d.child(notice(
                        NoticeKind::Warn,
                        format!("Sign in to {provider} again"),
                        "The vendor ended this account's session. Nothing is synced or imported \
                     until you sign in again.",
                    ))
                },
            )
            .when(account.status == AccountStatus::AccessRevoked, |d| {
                d.child(notice(
                    NoticeKind::Warn,
                    "The account owner turned off access for this app",
                    "Sign in again once the owner allows access.",
                ))
                .when(account.provider == AccountProvider::ImouLife, |d| {
                    d.child(imou_permission())
                })
            })
            .when_some(sync_error, |d, error| {
                d.child(notice(
                    NoticeKind::Warn,
                    "Couldn't sync the camera list",
                    format!(
                        "{}. The list below is from the last sync.",
                        crate::problem_text::sentence(error.trim().trim_end_matches('.'))
                    ),
                ))
            })
            .child(self.account_cameras(flow, account, cx))
    }

    fn unlink_confirm(&self, f: &Flow, account: &AccountSummary, cx: &mut Context<Self>) -> Div {
        let unlinking = f.running(&Call::Unlink);
        notice_lines(
            NoticeKind::Warn,
            format!("Unlink {}?", account.label),
            vec![
                notice_text(format!(
                    "Unified VMS signs out of this {} account and deletes its saved session \
                     and camera list here. {}",
                    account.provider.label(),
                    if account.provider.relays_video() {
                        "Imported cameras stay in the list, but those watched through the \
                         account show no video until it is linked again. Devices added directly \
                         keep working."
                    } else {
                        "Cameras already imported and devices added directly stay."
                    }
                ))
                .into_any_element(),
                div()
                    .pt(px(4.))
                    .flex()
                    .gap(px(8.))
                    .child(
                        quiet_button("account-keep", "Keep account", !unlinking).when(
                            !unlinking,
                            |b| {
                                b.on_click(cx.listener(|this, _, window, cx| {
                                    this.change_accounts(window, cx, |f| {
                                        f.keep_account();
                                        false
                                    })
                                }))
                            },
                        ),
                    )
                    .child(if unlinking {
                        danger_busy("account-unlink-confirm", "Unlinking…")
                    } else {
                        danger("account-unlink-confirm", "Unlink").on_click(
                            cx.listener(|this, _, window, cx| this.unlink_account(window, cx)),
                        )
                    })
                    .into_any_element(),
            ],
        )
    }

    fn account_cameras(
        &self,
        flow: &AccountFlow,
        account: &AccountSummary,
        cx: &mut Context<Self>,
    ) -> Div {
        let f = &flow.flow;
        let idle = f.idle();
        let contact = f.may_contact(account);
        let cameras = f.cameras();
        let results = f.results();
        if cameras.is_empty() {
            return div().child(hint(if account.last_sync_at.is_some() {
                "This account lists no cameras."
            } else {
                "The camera list hasn't been read yet. Sync to read it."
            }));
        }
        let can_tick = contact && idle;
        let any_selectable = cameras.iter().any(selectable);
        let needs_permission = cameras
            .iter()
            .any(|c| f.matches(c) && !c.missing && c.access == CameraAccess::NeedsPermission);
        let matched = cameras.iter().filter(|c| f.matches(c)).count();
        let has_eligible_match = cameras.iter().any(|c| f.matches(c) && selectable(c));
        let groups = by_device(cameras, |c| f.matches(c))
            .into_iter()
            .map(|(device, rows)| {
                let rows = rows.into_iter().map(|(at, camera)| {
                    let id = camera.id.clone();
                    let ticked = f.picks.contains(&camera.id);
                    let tickable = can_tick && selectable(camera);
                    let result = results
                        .iter()
                        .find(|r| r.id == camera.id)
                        .map(|r| &r.outcome);
                    let marks = camera_marks(camera, result);
                    let check = camera.direct.clone().filter(|_| {
                        idle && !camera.missing && camera.access == CameraAccess::Allowed
                    });
                    let name = camera.name.clone();
                    let channel = camera.channel;
                    div()
                        .w_full()
                        .min_h(px(32.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            checkbox(
                                SharedString::from(format!("account-camera-{at}")),
                                "",
                                ticked,
                            )
                            .when(!tickable, |c| c.opacity(0.4).cursor_default())
                            .when(tickable, |c| {
                                c.on_click(cx.listener(move |this, _, window, cx| {
                                    let id = id.clone();
                                    this.change_accounts(window, cx, move |f| {
                                        f.toggle_pick(&id);
                                        false
                                    })
                                }))
                            }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(one_line(camera.name.clone()).text_size(px(13.)))
                                .child(hint(format!("Channel {}", camera.channel))),
                        )
                        .children(marks.into_iter().map(|(text, tone)| mark(text, tone)))
                        .when_some(check, |d, route| {
                            d.child(
                                text_button(
                                    SharedString::from(format!("account-check-{at}")),
                                    "Check video",
                                )
                                .tooltip(tooltip(
                                    "Test it directly, with the device's own password",
                                ))
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.check_account_camera(
                                            route.clone(),
                                            name.clone(),
                                            channel,
                                            window,
                                            cx,
                                        )
                                    },
                                )),
                            )
                        })
                });
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(label(device.to_string()))
                    .children(rows)
            });
        let list = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(field("Search cameras", flow.search.clone()))
            .when(matched == 0, |d| {
                d.child(hint(
                    "No matching cameras. Clear the search to see all cameras.",
                ))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(heading(format!("Cameras ({matched}/{})", cameras.len())))
                    .when(can_tick && has_eligible_match, |d| {
                        d.child(
                            checkbox(
                                "account-all",
                                if f.query.is_empty() {
                                    "Select all that can be imported"
                                } else {
                                    "Select importable matches"
                                },
                                f.all_picked(),
                            )
                            .debug_selector(|| "account-all".into())
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.change_accounts(window, cx, |f| {
                                        f.toggle_all();
                                        false
                                    })
                                },
                            )),
                        )
                    }),
            )
            .children(groups);
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(list)
            .when(needs_permission, |d| {
                if account.provider == AccountProvider::ImouLife {
                    d.child(imou_permission())
                } else {
                    d.child(notice(
                        NoticeKind::Info,
                        "Some cameras need the owner's permission",
                        "Ask the owner to share them with this account, then sync again.",
                    ))
                }
            })
            .when(!results.is_empty(), |d| d.child(self.import_results(f, cx)))
            .when(contact && (any_selectable || !f.picks.is_empty()), |d| {
                d.child(self.import_controls(f, account, cx))
            })
    }

    fn import_results(&self, f: &Flow, cx: &mut Context<Self>) -> Div {
        let failed = f.failed().len();
        let mut lines = vec![
            notice_text(import_summary(f.results())).into_any_element(),
            notice_text(
                "Their video isn't checked yet. A camera shows as live only once a picture \
                 appears.",
            )
            .into_any_element(),
        ];
        if failed > 0 {
            let text = match failed {
                1 => "Try the failed camera again".to_string(),
                n => format!("Try the {n} failed cameras again"),
            };
            let retry = if f.importing() {
                primary_busy("account-retry", "Importing…")
            } else if f.idle() && f.confirmed {
                primary("account-retry", text).on_click(
                    cx.listener(|this, _, window, cx| this.import_account(true, window, cx)),
                )
            } else {
                primary_disabled("account-retry", text)
            };
            lines.push(div().pt(px(4.)).child(retry).into_any_element());
        }
        let kind = if failed > 0 {
            NoticeKind::Warn
        } else {
            NoticeKind::Info
        };
        notice_lines(kind, "Import finished", lines)
    }

    fn import_controls(&self, f: &Flow, account: &AccountSummary, cx: &mut Context<Self>) -> Div {
        let idle = f.idle();
        let sites = self.site_ids();
        let site = f.import_site(&sites, self.last_site.as_ref());
        let blocked = f.import_blocked(site.as_ref());
        let importing = f.importing();
        let text = match f.picks.len() {
            0 => "Import cameras".to_string(),
            1 => "Import 1 camera".to_string(),
            n => format!("Import {n} cameras"),
        };
        let action = if importing {
            primary_busy("account-import", "Importing…")
        } else if idle && blocked.is_none() {
            primary("account-import", text)
                .debug_selector(|| "account-import".into())
                .on_click(cx.listener(|this, _, window, cx| this.import_account(false, window, cx)))
        } else {
            primary_disabled("account-import", text)
        };
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .pt(px(10.))
            .border_t_1()
            .border_color(hairline())
            .child(self.account_site_chips(
                "Save to site",
                "account-import-site",
                site.as_ref(),
                idle,
                cx,
                |f, site| f.pick_import_site(site),
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        checkbox(
                            "account-confirm",
                            "Save without checking video",
                            f.confirmed,
                        )
                        .debug_selector(|| "account-confirm".into())
                        .when(!idle, |c| c.opacity(0.5).cursor_default())
                        .when(idle, |c| {
                            c.on_click(cx.listener(|this, _, window, cx| {
                                this.change_accounts(window, cx, |f| {
                                    f.toggle_confirmed();
                                    false
                                })
                            }))
                        }),
                    )
                    .child(hint(if account.provider.relays_video() {
                        "Their video comes through the account. A camera with encrypted video \
                         also needs the verification code on its label, added later under Edit \
                         connection. No camera shows as live until a picture appears."
                    } else {
                        "Only the camera list is imported, with no password. Video may still \
                         need the camera's local network, the owner's permission or the device \
                         password, and no camera shows as live until a picture appears."
                    })),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(action)
                    .when_some(blocked.filter(|_| !importing), |d, why| d.child(hint(why))),
            )
    }

    /// Site chips: `pick` takes the chosen one.
    fn account_site_chips(
        &self,
        title: &'static str,
        id: &'static str,
        on: Option<&SiteId>,
        idle: bool,
        cx: &mut Context<Self>,
        pick: fn(&mut Flow, SiteId),
    ) -> Div {
        let chips = self.sites.iter().map(|site| {
            let choice = site.id.clone();
            chip(
                SharedString::from(format!("{id}-{}", site.id)),
                site.name.clone(),
                on == Some(&site.id),
            )
            .when(idle, |c| {
                c.on_click(cx.listener(move |this, _, window, cx| {
                    let choice = choice.clone();
                    this.change_accounts(window, cx, move |f| {
                        pick(f, choice);
                        matches!(f.form, Form::SignIn(_))
                    })
                }))
            })
        });
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(label(title))
            .when(self.sites.is_empty(), |d| {
                d.child(hint(
                    "No site is available. Go back to the account list and add a site.",
                ))
            })
            .child(div().flex().flex_wrap().gap(px(6.)).children(chips))
    }

    fn sign_in_view(
        &self,
        flow: &AccountFlow,
        sign_in: &SignIn,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let f = &flow.flow;
        let idle = f.idle();
        let signing_in = f.running(&Call::SignIn);
        let provider = sign_in.provider.label();
        let capability = f.capability(sign_in.provider);
        let regions = match capability.and_then(|c| c.regions.as_ref()) {
            Some(RegionRule::Choose(regions)) => regions.clone(),
            _ => Vec::new(),
        };
        let persistent = capability.is_none_or(|c| c.persistent_sessions);
        let sites = self.site_ids();
        let site = f.sign_in_site(&sites, self.last_site.as_ref());
        let error_of = |field| f.error(field).map(field_error);
        let region_chips = regions.iter().map(|region| {
            let choice = region.clone();
            let key = format!("account-region-{region}");
            chip(
                SharedString::from(key.clone()),
                region.as_str().to_string(),
                sign_in.region.as_ref() == Some(region),
            )
            .debug_selector(move || key.clone())
            .when(idle, |c| {
                c.on_click(cx.listener(move |this, _, window, cx| {
                    let choice = choice.clone();
                    this.change_accounts(window, cx, move |f| {
                        f.pick_region(choice);
                        true
                    })
                }))
            })
        });
        let submit = if signing_in {
            primary_busy("account-sign-in", "Signing in…")
        } else if idle {
            primary("account-sign-in", "Sign in")
                .on_click(cx.listener(|this, _, window, cx| this.begin_account(window, cx)))
        } else {
            primary_disabled("account-sign-in", "Sign in")
        };
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(heading(format!("Sign in to {provider}")))
                    .child(hint(format!(
                        "Unified VMS reads this account's camera list. Your password goes only \
                         to {provider} and isn't saved."
                    ))),
            )
            .when(f.on_trial(sign_in.provider), |d| {
                d.child(notice(
                    NoticeKind::Warn,
                    "This sign-in is experimental",
                    format!(
                        "No real account has confirmed it yet. It uses the {provider} account's \
                         own username and password, not Google, Facebook or Apple sign-in, and \
                         takes one of the account's device slots."
                    ),
                ))
            })
            .when(!persistent, |d| {
                d.child(notice(
                    NoticeKind::Info,
                    "The sign-in lasts until Unified VMS closes",
                    "This computer's password store keeps nothing on disk, so the account \
                     needs a new sign-in after a restart.",
                ))
            })
            .when(!regions.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(label("Account region"))
                        .child(div().flex().flex_wrap().gap(px(6.)).children(region_chips))
                        .children(error_of(Field::Region)),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(self.account_site_chips(
                        "Link for site",
                        "account-site",
                        site.as_ref(),
                        idle,
                        cx,
                        |f, site| f.pick_sign_in_site(site),
                    ))
                    .children(error_of(Field::Site)),
            )
            .child(
                field("Email, phone number or username", flow.user.clone())
                    .children(error_of(Field::User)),
            )
            .child(field("Password", flow.pass.clone()).children(error_of(Field::Pass)))
            .when_some(f.failure.as_ref(), |d, failure| {
                d.child(failure_notice(failure))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(8.))
                    .child(button("account-sign-in-cancel", "Cancel").on_click(
                        cx.listener(|this, _, window, cx| this.close_account_sign_in(window, cx)),
                    ))
                    .child(submit),
            )
            .into_any_element()
    }

    fn code_view(
        &self,
        flow: &AccountFlow,
        challenge: &CodeChallenge,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let f = &flow.flow;
        let idle = f.idle();
        let verifying = f.running(&Call::Verify);
        let provider = match &f.form {
            Form::SignIn(sign_in) => sign_in.provider.label(),
            _ => "The vendor",
        };
        let expires = local_time(challenge.expires_at, "%H:%M");
        let expired = Utc::now() >= challenge.expires_at;
        let picture = flow.picture.clone();
        let (title, asked, name) = match &challenge.prompt {
            LinkPrompt::Sent { to: Some(to) } => (
                "Enter the verification code",
                format!("{provider} sent a code to {to}. It works until {expires}."),
                "Code",
            ),
            LinkPrompt::Sent { to: None } => (
                "Enter the verification code",
                format!("{provider} sent a verification code. It works until {expires}."),
                "Code",
            ),
            LinkPrompt::Image { .. } => (
                "Enter the characters in the picture",
                format!("{provider} asks this to make sure a person signs in."),
                "Characters",
            ),
        };
        let verify = if verifying {
            primary_busy("account-verify", "Checking…")
        } else if idle && !expired {
            primary("account-verify", "Verify")
                .debug_selector(|| "account-verify".into())
                .on_click(cx.listener(|this, _, window, cx| this.verify_account_code(window, cx)))
        } else {
            primary_disabled("account-verify", "Verify")
        };
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(heading(title))
                    .child(hint(asked)),
            )
            .when(matches!(challenge.prompt, LinkPrompt::Image { .. }), |d| {
                d.child(match picture {
                    Some(picture) => div()
                        .debug_selector(|| "account-picture".into())
                        .p(px(8.))
                        .bg(rgb(0xffffff))
                        .border_1()
                        .border_color(hairline())
                        .child(
                            img(ImageSource::Image(picture))
                                .h(px(64.))
                                .object_fit(ObjectFit::Contain),
                        ),
                    None => notice(
                        NoticeKind::Warn,
                        "The picture can't be shown",
                        "Start again to get another one.",
                    ),
                })
            })
            .when(challenge.wrong && !verifying, |d| {
                d.child(notice(
                    NoticeKind::Error,
                    "That wasn't right",
                    "Check it and enter it again. Too many wrong tries block the account for a \
                     while.",
                ))
            })
            .when(expired, |d| {
                d.child(notice(
                    NoticeKind::Warn,
                    "This code expired",
                    "Start again to get a new one.",
                ))
            })
            .child(field(name, flow.code.clone()).children(f.error(Field::Code).map(field_error)))
            .when_some(f.failure.as_ref().filter(|_| !expired), |d, failure| {
                d.child(failure_notice(failure))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        quiet_button("account-code-cancel", "Cancel sign-in", idle).when(
                            idle,
                            |b| {
                                b.on_click(cx.listener(|this, _, window, cx| {
                                    this.cancel_account_code(false, window, cx)
                                }))
                            },
                        ),
                    )
                    .child(
                        quiet_button("account-code-restart", "Start again", idle).when(idle, |b| {
                            b.on_click(cx.listener(|this, _, window, cx| {
                                this.cancel_account_code(true, window, cx)
                            }))
                        }),
                    )
                    .child(verify),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;
    use std::prelude::v1::test;
    use vms_domain::{ChannelId, ConnectorEvidence, ImportRoute, Vendor};

    fn caps(provider: AccountProvider, regions: Option<RegionRule>) -> AccountCapabilities {
        let availability = match regions {
            Some(_) => AccountAvailability::ImportCameraList,
            None => AccountAvailability::Unavailable {
                reason: UnavailableReason::NoVerifiedMethod,
                alternative: provider.alternative(),
            },
        };
        AccountCapabilities {
            provider,
            availability,
            evidence: ConnectorEvidence::NONE,
            regions,
            persistent_sessions: true,
        }
    }

    /// Hik-Connect offered with `regions`, the other vendors not offered.
    fn offering(regions: RegionRule) -> Vec<AccountCapabilities> {
        AccountProvider::ALL
            .into_iter()
            .map(|p| {
                caps(
                    p,
                    (p == AccountProvider::HikConnect).then(|| regions.clone()),
                )
            })
            .collect()
    }

    fn account(provider: AccountProvider, status: AccountStatus, site: &SiteId) -> AccountSummary {
        AccountSummary {
            id: VendorAccountId::new(),
            provider,
            region: AccountRegion::new("ID").unwrap(),
            label: "an***@example.com".into(),
            site_id: site.clone(),
            status,
            linked_at: Utc::now(),
            last_sync_at: Some(Utc::now()),
            cameras: 2,
            imported: 0,
        }
    }

    fn camera(id: &str, device: &str) -> CameraChoice {
        CameraChoice {
            id: id.into(),
            recorder_id: device.into(),
            device_name: device.into(),
            name: format!("Camera {id}"),
            channel: 1,
            ownership: Ownership::Own,
            access: CameraAccess::Allowed,
            online: Some(true),
            missing: false,
            importable: true,
            added: false,
            direct: Some(ImportRoute {
                vendor: Vendor::Hikvision,
                host: "192.168.1.64".into(),
            }),
            relayed: false,
        }
    }

    fn panel(
        capabilities: Vec<AccountCapabilities>,
        accounts: Vec<AccountSummary>,
        selected: Option<VendorAccountId>,
        cameras: Vec<CameraChoice>,
    ) -> AccountPanel {
        AccountPanel {
            capabilities,
            accounts,
            selected,
            challenge: None,
            cameras,
            results: Vec::new(),
            sync_error: None,
        }
    }

    fn challenge(expires_in: Duration) -> CodeChallenge {
        CodeChallenge {
            link: AccountLinkId::new(),
            prompt: LinkPrompt::Sent {
                to: Some("an***@example.com".into()),
            },
            wrong: false,
            expires_at: Utc::now() + expires_in,
        }
    }

    /// A flow showing `answer`, as the first load left it.
    fn loaded(answer: AccountPanel) -> Flow {
        let mut flow = Flow::default();
        assert!(matches!(flow.load(1), Some(AccountAction::List)));
        flow.finish(1, Ok(answer));
        flow
    }

    /// A flow with one active Hik-Connect account open, listing `cameras`.
    fn opened(cameras: Vec<CameraChoice>) -> (Flow, AccountSummary, SiteId) {
        let site = SiteId::new();
        let linked = account(AccountProvider::HikConnect, AccountStatus::Active, &site);
        let flow = loaded(panel(
            offering(RegionRule::Detected),
            vec![linked.clone()],
            Some(linked.id.clone()),
            cameras,
        ));
        (flow, linked, site)
    }

    #[test]
    fn sign_in_is_offered_only_where_the_camera_list_is_proven() {
        let mut flow = loaded(panel(
            AccountProvider::ALL.map(|p| caps(p, None)).to_vec(),
            Vec::new(),
            None,
            Vec::new(),
        ));
        assert!(matches!(flow.view(), View::Hidden));
        assert!(!flow.add_account(AccountProvider::Ezviz));

        let mut flow = loaded(panel(
            offering(RegionRule::Detected),
            Vec::new(),
            None,
            Vec::new(),
        ));
        assert!(matches!(flow.view(), View::Accounts));
        assert_eq!(flow.offered(), vec![AccountProvider::HikConnect]);
        assert!(!flow.add_account(AccountProvider::ImouLife));
        assert!(flow.add_account(AccountProvider::HikConnect));
        assert!(
            matches!(flow.view(), View::SignIn(s) if s.provider == AccountProvider::HikConnect)
        );
    }

    #[test]
    fn an_unproven_sign_in_is_offered_only_while_its_trial_is_on() {
        let answer = |availability| {
            let mut capabilities = AccountProvider::ALL.map(|p| caps(p, None)).to_vec();
            for c in &mut capabilities {
                if c.provider == AccountProvider::Ezviz {
                    c.availability = availability;
                    c.regions = Some(RegionRule::Detected);
                }
            }
            panel(capabilities, Vec::new(), None, Vec::new())
        };
        let off = AccountAvailability::Unavailable {
            reason: UnavailableReason::TrialOff,
            alternative: AccountProvider::Ezviz.alternative(),
        };
        let mut flow = loaded(answer(off));
        assert!(matches!(flow.view(), View::Accounts));
        assert!(flow.offered().is_empty() && flow.lists_accounts());
        assert!(!flow.add_account(AccountProvider::Ezviz));
        // DMSS has no sign-in to try, and a trial that is off can't be turned off.
        assert!(flow.set_trial(2, AccountProvider::Dmss, true).is_none());
        assert!(flow.set_trial(2, AccountProvider::Ezviz, false).is_none());
        assert!(matches!(
            flow.set_trial(2, AccountProvider::Ezviz, true),
            Some(AccountAction::Trial {
                provider: AccountProvider::Ezviz,
                enabled: true
            })
        ));
        flow.finish(2, Ok(answer(AccountAvailability::Trial)));
        assert!(flow.on_trial(AccountProvider::Ezviz));
        assert!(flow.add_account(AccountProvider::Ezviz));
    }

    #[test]
    fn a_wrong_answer_can_be_tried_again_and_a_picture_can_come_before_a_code() {
        let mut flow = loaded(panel(
            offering(RegionRule::Detected),
            Vec::new(),
            None,
            Vec::new(),
        ));
        flow.add_account(AccountProvider::HikConnect);
        flow.begin(2, "andi", "pw", Some(SiteId::new()));
        let asked = |prompt, wrong| {
            let mut asked = panel(offering(RegionRule::Detected), Vec::new(), None, Vec::new());
            asked.challenge = Some(CodeChallenge {
                prompt,
                wrong,
                ..challenge(Duration::minutes(5))
            });
            asked
        };
        let image = LinkPrompt::Image {
            url: "data:image/png;base64,iVBORw0KGgo=".into(),
        };
        let shown = picture(&image).unwrap();
        assert_eq!(shown.format, ImageFormat::Png);
        assert_eq!(shown.bytes, b"\x89PNG\r\n\x1a\n");
        flow.finish(2, Ok(asked(image.clone(), false)));
        assert!(flow.verify(3, "", Utc::now()).is_none());
        assert_eq!(
            flow.error(Field::Code),
            Some("Enter the characters in the picture")
        );
        flow.verify(3, "7KQ2", Utc::now());
        let done = flow.finish(3, Ok(asked(image, true)));
        assert_eq!(done.forget, vec![Field::Pass, Field::Code]);
        assert!(matches!(flow.view(), View::Code(c) if c.wrong));
        flow.verify(4, "7KQ2", Utc::now());
        flow.finish(4, Ok(asked(LinkPrompt::Sent { to: None }, false)));
        assert!(matches!(flow.view(), View::Code(c) if !c.wrong));
        for bad in ["https://vendor.example/a.png", "data:text/html;base64,PGI+"] {
            assert!(
                picture(&LinkPrompt::Image { url: bad.into() }).is_none(),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_linked_account_shows_even_when_its_vendor_is_no_longer_offered() {
        let site = SiteId::new();
        let linked = account(AccountProvider::Dmss, AccountStatus::Active, &site);
        let mut flow = loaded(panel(
            AccountProvider::ALL.map(|p| caps(p, None)).to_vec(),
            vec![linked.clone()],
            Some(linked.id.clone()),
            vec![camera("a", "NVR")],
        ));
        assert!(matches!(flow.view(), View::Accounts));
        assert!(flow.sync(2).is_none());
        assert!(!flow.sign_in_again());
        flow.toggle_pick("a");
        flow.toggle_confirmed();
        assert!(flow.import(3, Some(site)).is_none());
        flow.ask_unlink();
        assert!(
            matches!(flow.unlink(4), Some(AccountAction::Unlink { ref account }) if account == &linked.id)
        );
    }

    #[test]
    fn sign_in_sends_the_typed_account_once() {
        let id = AccountRegion::new("ID").unwrap();
        let sg = AccountRegion::new("SG").unwrap();
        let mut flow = loaded(panel(
            offering(RegionRule::Choose(vec![id.clone(), sg.clone()])),
            Vec::new(),
            None,
            Vec::new(),
        ));
        assert!(flow.add_account(AccountProvider::HikConnect));
        let site = SiteId::new();

        assert!(flow.begin(2, "  ", "", None).is_none());
        for field in [Field::Region, Field::Site, Field::User, Field::Pass] {
            assert!(flow.error(field).is_some(), "{field:?}");
        }
        assert!(flow.idle());

        flow.pick_region(sg.clone());
        let Some(AccountAction::Begin {
            provider,
            site: sent_site,
            region,
            username,
            password,
        }) = &flow.begin(3, " andi@example.com ", "pw 1", Some(site.clone()))
        else {
            panic!("no sign-in sent");
        };
        assert_eq!(provider, &AccountProvider::HikConnect);
        assert_eq!(sent_site, &site);
        assert_eq!(region, &Some(sg));
        assert_eq!(username, "andi@example.com");
        assert_eq!(password, "pw 1");
        // A second click while it runs sends nothing.
        assert!(
            flow.begin(4, "andi@example.com", "pw 1", Some(site))
                .is_none()
        );
    }

    #[test]
    fn a_detected_region_isnt_sent() {
        let mut flow = loaded(panel(
            offering(RegionRule::Detected),
            Vec::new(),
            None,
            Vec::new(),
        ));
        flow.add_account(AccountProvider::HikConnect);
        let action = flow.begin(2, "andi", "pw", Some(SiteId::new()));
        assert!(matches!(
            action,
            Some(AccountAction::Begin { region: None, .. })
        ));
    }

    #[test]
    fn a_code_challenge_is_answered_once_and_then_the_account_opens() {
        let mut flow = loaded(panel(
            offering(RegionRule::Detected),
            Vec::new(),
            None,
            Vec::new(),
        ));
        flow.add_account(AccountProvider::HikConnect);
        let site = SiteId::new();
        flow.begin(2, "andi", "pw", Some(site.clone()));
        let mut asked = panel(offering(RegionRule::Detected), Vec::new(), None, Vec::new());
        let code = challenge(Duration::minutes(5));
        asked.challenge = Some(code.clone());
        let done = flow.finish(2, Ok(asked));
        assert_eq!(done.forget, vec![Field::Pass, Field::Code]);
        assert!(matches!(flow.view(), View::Code(c) if c.link == code.link));
        // Reading the accounts again keeps the challenge.
        assert!(flow.load(3).is_none());

        assert!(flow.verify(3, "  ", Utc::now()).is_none());
        assert!(flow.error(Field::Code).is_some());
        let Some(AccountAction::Verify { link, code: sent }) =
            &flow.verify(4, " 123456 ", Utc::now())
        else {
            panic!("no code sent");
        };
        assert_eq!(link, &code.link);
        assert_eq!(sent, "123456");
        assert!(flow.verify(5, "123456", Utc::now()).is_none());

        let linked = account(AccountProvider::HikConnect, AccountStatus::Active, &site);
        let mut answer = panel(
            offering(RegionRule::Detected),
            vec![linked.clone()],
            Some(linked.id.clone()),
            vec![camera("a", "NVR")],
        );
        answer.sync_error = Some("the vendor service can't be reached right now".into());
        let done = flow.finish(4, Ok(answer));
        assert_eq!(done.forget, vec![Field::User, Field::Pass, Field::Code]);
        assert!(matches!(flow.view(), View::Accounts));
        assert_eq!(flow.selected().map(|a| &a.id), Some(&linked.id));
        assert_eq!(flow.cameras().len(), 1);
    }

    #[test]
    fn a_refused_code_ends_the_challenge_but_a_malformed_one_doesnt() {
        let mut flow = loaded(panel(
            offering(RegionRule::Detected),
            Vec::new(),
            None,
            Vec::new(),
        ));
        flow.add_account(AccountProvider::HikConnect);
        flow.begin(2, "andi", "pw", Some(SiteId::new()));
        let mut asked = panel(offering(RegionRule::Detected), Vec::new(), None, Vec::new());
        asked.challenge = Some(challenge(Duration::minutes(5)));
        flow.finish(2, Ok(asked));

        flow.verify(3, "12", Utc::now());
        flow.finish(3, Err(VmsError::Validation("enter the code".into())));
        assert!(matches!(flow.view(), View::Code(_)));

        flow.verify(4, "123456", Utc::now());
        let done = flow.finish(
            4,
            Err(VmsError::VendorAccount(
                vms_domain::AccountProblem::CodeRejected,
            )),
        );
        assert_eq!(done.forget, vec![Field::Code]);
        assert!(
            matches!(flow.view(), View::SignIn(s) if s.provider == AccountProvider::HikConnect)
        );
        assert!(flow.failure.is_some());
    }

    #[test]
    fn an_expired_code_isnt_sent() {
        let mut flow = loaded(panel(
            offering(RegionRule::Detected),
            Vec::new(),
            None,
            Vec::new(),
        ));
        flow.add_account(AccountProvider::HikConnect);
        flow.begin(2, "andi", "pw", Some(SiteId::new()));
        let mut asked = panel(offering(RegionRule::Detected), Vec::new(), None, Vec::new());
        let code = challenge(Duration::minutes(1));
        asked.challenge = Some(code.clone());
        flow.finish(2, Ok(asked));
        assert!(flow.verify(3, "123456", code.expires_at).is_none());
        assert!(flow.failure.is_some());
        assert!(flow.idle());

        let Some(AccountAction::Cancel { link }) = &flow.cancel_challenge(4, true) else {
            panic!("no cancel sent");
        };
        assert_eq!(link, &code.link);
        let done = flow.finish(
            4,
            Ok(panel(
                offering(RegionRule::Detected),
                Vec::new(),
                None,
                Vec::new(),
            )),
        );
        assert_eq!(done.forget, vec![Field::Code]);
        assert!(matches!(flow.view(), View::SignIn(_)));
    }

    #[test]
    fn cancelling_the_code_goes_back_to_the_accounts() {
        let mut flow = loaded(panel(
            offering(RegionRule::Detected),
            Vec::new(),
            None,
            Vec::new(),
        ));
        flow.add_account(AccountProvider::HikConnect);
        flow.begin(2, "andi", "pw", Some(SiteId::new()));
        let mut asked = panel(offering(RegionRule::Detected), Vec::new(), None, Vec::new());
        asked.challenge = Some(challenge(Duration::minutes(5)));
        flow.finish(2, Ok(asked));
        assert!(flow.cancel_challenge(3, false).is_some());
        let done = flow.finish(
            3,
            Ok(panel(
                offering(RegionRule::Detected),
                Vec::new(),
                None,
                Vec::new(),
            )),
        );
        assert_eq!(done.forget, vec![Field::Code, Field::User, Field::Pass]);
        assert!(matches!(flow.view(), View::Accounts));
    }

    #[test]
    fn a_late_answer_changes_nothing_and_its_challenge_is_cancelled() {
        let mut flow = loaded(panel(
            offering(RegionRule::Detected),
            Vec::new(),
            None,
            Vec::new(),
        ));
        flow.add_account(AccountProvider::HikConnect);
        flow.begin(2, "andi", "pw", Some(SiteId::new()));
        flow.close_sign_in();
        assert!(flow.idle());
        assert!(matches!(flow.view(), View::Accounts));

        let mut late = panel(offering(RegionRule::Detected), Vec::new(), None, Vec::new());
        let code = challenge(Duration::minutes(5));
        late.challenge = Some(code.clone());
        let done = flow.finish(2, Ok(late));
        assert_eq!(done.cancel, Some(code.link));
        assert!(matches!(flow.view(), View::Accounts));

        // An answer to an older call than the one that runs is dropped too.
        let (mut flow, linked, _) = opened(vec![camera("a", "NVR")]);
        flow.sync(5);
        let done = flow.finish(
            4,
            Ok(panel(
                offering(RegionRule::Detected),
                Vec::new(),
                None,
                Vec::new(),
            )),
        );
        assert_eq!(done, Finished::default());
        assert!(!flow.idle());
        assert_eq!(flow.selected().map(|a| &a.id), Some(&linked.id));
    }

    #[test]
    fn released_panels_give_up_their_challenge() {
        let mut flow = loaded(panel(
            offering(RegionRule::Detected),
            Vec::new(),
            None,
            Vec::new(),
        ));
        flow.add_account(AccountProvider::HikConnect);
        flow.begin(2, "andi", "pw", Some(SiteId::new()));
        let mut asked = panel(offering(RegionRule::Detected), Vec::new(), None, Vec::new());
        let code = challenge(Duration::minutes(5));
        asked.challenge = Some(code.clone());
        flow.finish(2, Ok(asked));
        flow.verify(3, "123456", Utc::now());
        assert_eq!(flow.release(), Some(code.link));
        assert!(flow.idle());
        assert_eq!(flow.release(), None);
    }

    #[test]
    fn only_importable_cameras_are_ticked_and_kept_across_syncs() {
        let mut needs_permission = camera("p", "NVR");
        needs_permission.access = CameraAccess::NeedsPermission;
        needs_permission.importable = false;
        let mut added = camera("d", "NVR");
        added.added = true;
        let mut missing = camera("m", "Doorbell");
        missing.missing = true;
        let (mut flow, linked, _) = opened(vec![
            camera("a", "NVR"),
            needs_permission,
            added,
            missing,
            camera("b", "Doorbell"),
        ]);
        flow.toggle_pick("p");
        flow.toggle_pick("m");
        assert!(flow.picks.is_empty());
        flow.toggle_all();
        assert_eq!(flow.picks, vec!["a", "b"]);
        assert!(flow.all_picked());

        flow.sync(2);
        let mut cameras = vec![camera("a", "NVR")];
        cameras[0].added = true;
        cameras.push(camera("b", "Doorbell"));
        flow.finish(
            2,
            Ok(panel(
                offering(RegionRule::Detected),
                vec![linked.clone()],
                Some(linked.id.clone()),
                cameras,
            )),
        );
        assert_eq!(flow.picks, vec!["b"]);

        flow.toggle_all();
        assert!(flow.picks.is_empty());
    }

    #[test]
    fn opening_another_account_starts_its_choice_afresh() {
        let (mut flow, first, site) = opened(vec![camera("a", "NVR")]);
        let second = account(AccountProvider::HikConnect, AccountStatus::Active, &site);
        flow.toggle_pick("a");
        flow.toggle_confirmed();
        let Some(AccountAction::Open { account }) = &flow.open(2, second.id.clone()) else {
            panic!("no open sent");
        };
        assert_eq!(account, &second.id);
        flow.finish(
            2,
            Ok(panel(
                offering(RegionRule::Detected),
                vec![first, second.clone()],
                Some(second.id.clone()),
                vec![camera("a", "NVR")],
            )),
        );
        assert!(flow.picks.is_empty());
        assert!(!flow.confirmed);
        assert!(flow.open(3, second.id).is_none());
    }

    #[test]
    fn import_waits_for_explicit_consent_and_sends_the_ticked_cameras() {
        let (mut flow, linked, site) = opened(vec![
            camera("a", "NVR"),
            camera("b", "NVR"),
            camera("c", "NVR"),
        ]);
        flow.toggle_pick("c");
        flow.toggle_pick("a");
        assert!(flow.import(2, Some(site.clone())).is_none());
        assert!(flow.import_blocked(Some(&site)).is_some());
        flow.toggle_confirmed();
        assert!(flow.import(2, None).is_none());
        let Some(AccountAction::Import {
            account,
            site: sent_site,
            cameras,
            save_without_video_check,
        }) = &flow.import(3, Some(site.clone()))
        else {
            panic!("no import sent");
        };
        assert_eq!(account, &linked.id);
        assert_eq!(sent_site, &site);
        assert_eq!(cameras, &vec!["a", "c"]);
        assert!(save_without_video_check);
        assert!(flow.busy());
        assert!(flow.import(4, Some(site)).is_none());
    }

    #[test]
    fn import_results_are_summed_up_and_only_failures_retried() {
        let (mut flow, linked, site) = opened(vec![
            camera("a", "NVR"),
            camera("b", "NVR"),
            camera("c", "NVR"),
            camera("d", "NVR"),
        ]);
        flow.toggle_all();
        flow.toggle_confirmed();
        flow.import(2, Some(site.clone()));
        let mut answer = panel(
            offering(RegionRule::Detected),
            vec![linked.clone()],
            Some(linked.id.clone()),
            vec![
                camera("a", "NVR"),
                camera("b", "NVR"),
                camera("c", "NVR"),
                camera("d", "NVR"),
            ],
        );
        let outcome = |id: &str, outcome| ImportResult {
            id: id.into(),
            outcome,
        };
        answer.results = vec![
            outcome(
                "a",
                AccountImportOutcome::Saved {
                    channel: ChannelId::new(),
                },
            ),
            outcome(
                "b",
                AccountImportOutcome::AlreadyAdded {
                    channel: ChannelId::new(),
                },
            ),
            outcome("c", AccountImportOutcome::NeedsPermission),
            outcome("d", AccountImportOutcome::Failed),
        ];
        let done = flow.finish(2, Ok(answer));
        assert_eq!(done.saved, Some(site.clone()));
        assert!(!flow.busy());
        assert!(flow.picks.is_empty());
        assert_eq!(
            import_summary(flow.results()),
            "4 selected: 1 saved, 1 already added, 1 needs permission, 1 failed"
        );
        let Some(AccountAction::Import { cameras, .. }) = &flow.retry_failed(3, Some(site)) else {
            panic!("no retry sent");
        };
        assert_eq!(cameras, &vec!["d"]);
    }

    #[test]
    fn a_failed_import_reads_the_account_again_and_keeps_the_choice() {
        let (mut flow, linked, site) = opened(vec![camera("a", "NVR")]);
        flow.toggle_pick("a");
        flow.toggle_confirmed();
        flow.import(2, Some(site.clone()));
        let done = flow.finish(
            2,
            Err(VmsError::VendorAccount(
                vms_domain::AccountProblem::SignInRequired,
            )),
        );
        assert_eq!(done.refresh, Some(linked.id.clone()));
        assert_eq!(done.saved, None);
        assert_eq!(flow.picks, vec!["a"]);
        assert!(flow.failure.is_some());

        assert!(matches!(
            flow.reopen(3, linked.id),
            Some(AccountAction::Open { .. })
        ));
        assert!(flow.failure.is_some());
    }

    #[test]
    fn an_account_that_must_sign_in_again_isnt_synced_or_imported() {
        let site = SiteId::new();
        let ended = account(
            AccountProvider::HikConnect,
            AccountStatus::NeedsSignIn,
            &site,
        );
        let mut flow = loaded(panel(
            offering(RegionRule::Choose(vec![AccountRegion::new("ID").unwrap()])),
            vec![ended.clone()],
            Some(ended.id.clone()),
            vec![camera("a", "NVR")],
        ));
        assert!(flow.sync(2).is_none());
        flow.toggle_pick("a");
        flow.toggle_confirmed();
        assert!(flow.import(2, Some(site.clone())).is_none());

        assert!(flow.sign_in_again());
        assert!(matches!(
            flow.view(),
            View::SignIn(s) if s.provider == AccountProvider::HikConnect
                && s.site == Some(site.clone())
                && s.region == Some(ended.region.clone())
        ));
        assert_eq!(
            flow.sign_in_site(&[SiteId::new(), site.clone()], None),
            Some(site)
        );
    }

    #[test]
    fn unlinking_asks_first() {
        let (mut flow, linked, _) = opened(vec![camera("a", "NVR")]);
        assert!(flow.unlink(2).is_none());
        flow.ask_unlink();
        flow.keep_account();
        assert!(flow.unlink(2).is_none());
        flow.ask_unlink();
        assert!(
            matches!(flow.unlink(3), Some(AccountAction::Unlink { ref account }) if account == &linked.id)
        );
        assert!(flow.busy());
        flow.stop();
        assert!(flow.busy());
        let done = flow.finish(
            3,
            Ok(panel(
                offering(RegionRule::Detected),
                Vec::new(),
                None,
                Vec::new(),
            )),
        );
        assert!(done.refocus);
        assert!(matches!(flow.view(), View::Accounts));
        assert!(flow.selected().is_none());
    }

    #[test]
    fn loading_again_keeps_the_open_account() {
        let (mut flow, linked, _) = opened(vec![camera("a", "NVR")]);
        assert!(
            matches!(flow.load(2), Some(AccountAction::Open { ref account }) if account == &linked.id)
        );
    }

    #[test]
    fn a_failed_first_load_can_be_tried_again() {
        let mut flow = Flow::default();
        assert!(matches!(flow.view(), View::Loading));
        flow.load(1);
        flow.finish(1, Err(VmsError::Validation("not available".into())));
        assert!(matches!(flow.view(), View::LoadFailed));
        assert!(matches!(flow.load(2), Some(AccountAction::List)));
        assert!(matches!(flow.view(), View::Loading));
    }

    #[test]
    fn sites_default_to_the_accounts_then_the_last_used() {
        let (a, b, c) = (SiteId::new(), SiteId::new(), SiteId::new());
        let sites = [a.clone(), b.clone()];
        assert_eq!(default_site(&sites, &[Some(&c), Some(&b)]), Some(b.clone()));
        assert_eq!(default_site(&sites, &[None, Some(&c)]), None);
        assert_eq!(
            default_site(std::slice::from_ref(&a), &[Some(&c)]),
            Some(a.clone())
        );

        let (mut flow, _, site) = opened(vec![camera("a", "NVR")]);
        assert_eq!(
            flow.import_site(&[a.clone(), site.clone()], Some(&a)),
            Some(site.clone())
        );
        flow.pick_import_site(a.clone());
        assert_eq!(flow.import_site(&[a.clone(), site.clone()], None), Some(a));
    }

    #[test]
    fn cameras_are_grouped_by_their_device_in_list_order() {
        let cameras = [
            camera("1", "NVR"),
            camera("2", "Doorbell"),
            camera("3", "NVR"),
        ];
        let groups: Vec<(&str, Vec<usize>)> = by_device(&cameras, |_| true)
            .into_iter()
            .map(|(d, rows)| (d, rows.into_iter().map(|(at, _)| at).collect()))
            .collect();
        assert_eq!(groups, vec![("NVR", vec![0, 2]), ("Doorbell", vec![1])]);
    }

    #[test]
    fn filtered_selection_is_scoped_to_the_matching_cameras_even_with_equal_recorder_names() {
        let mut second = camera("b", "NVR");
        second.recorder_id = "second".into();
        second.channel = 3;
        let (mut flow, _, _) = opened(vec![camera("a", "NVR"), second, camera("c", "Lobby")]);
        assert_eq!(by_device(flow.cameras(), |_| true).len(), 3);
        flow.toggle_pick("c");
        flow.query = "nvr".into();
        flow.toggle_all();
        assert_eq!(flow.picks.len(), 3);
        flow.query = "3".into();
        flow.toggle_all();
        assert_eq!(flow.picks, ["c", "a"]);
        flow.query = "no result".into();
        flow.toggle_all();
        assert_eq!(flow.picks, ["c", "a"]);
    }
}
