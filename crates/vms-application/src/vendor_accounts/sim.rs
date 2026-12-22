//! Simulated account connectors of the four vendors, for unit tests only. They never touch
//! the network: every vendor answer comes from [`SimState`], and every call is counted so
//! tests can prove when the vendor was not contacted.
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use vms_domain::*;
use vms_security::SecretString;
use vms_vendors::{
    AccountConnector, AccountLogin, CodePrompt, InstallationId, LinkedAccount, ListedChannel,
    ListedDevice, PendingSignIn, SignInStep,
};

/// The one-time code every simulated vendor sends. Not hex, so it can't turn up by chance
/// in a hash when tests search the database for it.
pub(crate) const CODE: &str = "QZ7731";

pub(crate) struct SimAccount {
    pub(crate) username: &'static str,
    pub(crate) password: &'static str,
    pub(crate) key: &'static str,
    pub(crate) region: &'static str,
    pub(crate) devices: Vec<ListedDevice>,
}

#[derive(Default)]
pub(crate) struct SimState {
    pub(crate) accounts: Vec<SimAccount>,
    /// Session token to account key.
    sessions: HashMap<String, &'static str>,
    /// Pending sign-in nonce to account key.
    pending: HashMap<String, &'static str>,
    /// Sessions the vendor treats as expired.
    pub(crate) expired: HashSet<String>,
    /// Accounts whose owner withdrew this app's access.
    pub(crate) revoked: HashSet<&'static str>,
    pub(crate) refresh_refused: bool,
    pub(crate) list_fails: bool,
    pub(crate) code_wait: Duration,
    /// A new sign-in gets the account's live session back instead of a new one.
    pub(crate) reuse_sessions: bool,
    next: u64,
}

pub(crate) struct Sim {
    provider: AccountProvider,
    evidence: ConnectorEvidence,
    regions: RegionRule,
    needs_code: bool,
    pub(crate) state: Mutex<SimState>,
    calls: AtomicUsize,
    sign_ins: AtomicUsize,
    cancels: AtomicUsize,
}

impl Sim {
    fn new(
        provider: AccountProvider,
        regions: RegionRule,
        needs_code: bool,
        accounts: Vec<SimAccount>,
    ) -> Self {
        Self {
            provider,
            evidence: proven(),
            regions,
            needs_code,
            state: Mutex::new(SimState {
                accounts,
                code_wait: Duration::from_secs(300),
                ..SimState::default()
            }),
            calls: AtomicUsize::new(0),
            sign_ins: AtomicUsize::new(0),
            cancels: AtomicUsize::new(0),
        }
    }

    /// The same simulator with other evidence.
    pub(crate) fn with_evidence(mut self, evidence: ConnectorEvidence) -> Self {
        self.evidence = evidence;
        self
    }

    /// Every call that would reach the vendor.
    pub(crate) fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    /// Sign-ins with a username and password.
    pub(crate) fn sign_ins(&self) -> usize {
        self.sign_ins.load(Ordering::SeqCst)
    }

    pub(crate) fn cancels(&self) -> usize {
        self.cancels.load(Ordering::SeqCst)
    }

    /// Sessions the vendor still holds open.
    pub(crate) fn open_sessions(&self) -> usize {
        self.state.lock().sessions.len()
    }

    /// Sign-ins the vendor still holds waiting for their code.
    pub(crate) fn open_sign_ins(&self) -> usize {
        self.state.lock().pending.len()
    }

    /// Makes the vendor treat every session issued so far as expired.
    pub(crate) fn expire_sessions(&self) {
        let mut st = self.state.lock();
        let all: Vec<String> = st.sessions.keys().cloned().collect();
        st.expired.extend(all);
    }

    fn call(&self) {
        self.calls.fetch_add(1, Ordering::SeqCst);
    }

    fn issue(&self, st: &mut SimState, key: &'static str) -> SecretString {
        let live = st.sessions.iter().find(|(_, k)| **k == key);
        if st.reuse_sessions
            && let Some((token, _)) = live
        {
            return SecretString::new(token.clone());
        }
        st.next += 1;
        let token = format!("sim-{}-session-{}", self.provider.as_str(), st.next);
        st.sessions.insert(token.clone(), key);
        SecretString::new(token)
    }

    fn linked(&self, st: &mut SimState, key: &'static str) -> Result<SignInStep, AccountProblem> {
        let account = st
            .accounts
            .iter()
            .find(|a| a.key == key)
            .ok_or(AccountProblem::CredentialsRejected)?;
        let (display, region) = (account.username, account.region);
        Ok(SignInStep::Linked(LinkedAccount {
            account_key: SecretString::new(key),
            display: SecretString::new(display),
            region: AccountRegion::new(region).map_err(|_| AccountProblem::WrongRegion)?,
            session: self.issue(st, key),
        }))
    }

    /// The account a live session belongs to.
    fn holder(st: &SimState, session: &SecretString) -> Result<&'static str, AccountProblem> {
        if st.expired.contains(session.expose()) {
            return Err(AccountProblem::SignInRequired);
        }
        st.sessions
            .get(session.expose())
            .copied()
            .ok_or(AccountProblem::SignInRequired)
    }
}

impl AccountConnector for Sim {
    fn provider(&self) -> AccountProvider {
        self.provider
    }

    fn evidence(&self) -> ConnectorEvidence {
        self.evidence
    }

    fn regions(&self) -> RegionRule {
        self.regions.clone()
    }

    fn sign_in(
        &self,
        _: &InstallationId,
        region: Option<&AccountRegion>,
        login: &AccountLogin,
    ) -> Result<SignInStep, AccountProblem> {
        self.call();
        self.sign_ins.fetch_add(1, Ordering::SeqCst);
        let mut st = self.state.lock();
        let account = st
            .accounts
            .iter()
            .find(|a| {
                a.username == login.username.expose() && a.password == login.password.expose()
            })
            .ok_or(AccountProblem::CredentialsRejected)?;
        if region.is_some_and(|r| r.as_str() != account.region) {
            return Err(AccountProblem::WrongRegion);
        }
        let (key, sent_to) = (account.key, account.username);
        if !self.needs_code {
            return self.linked(&mut st, key);
        }
        st.next += 1;
        let nonce = format!("sim-pending-{}", st.next);
        st.pending.insert(nonce.clone(), key);
        Ok(SignInStep::NeedsCode {
            pending: PendingSignIn::new(nonce),
            prompt: CodePrompt::Sent {
                to: Some(SecretString::new(sent_to)),
            },
            wrong: false,
            expires_in: st.code_wait,
        })
    }

    fn submit_code(
        &self,
        pending: PendingSignIn,
        code: &SecretString,
    ) -> Result<SignInStep, AccountProblem> {
        self.call();
        let mut st = self.state.lock();
        let key = st
            .pending
            .remove(pending.expose())
            .ok_or(AccountProblem::LinkExpired)?;
        if code.expose() != CODE {
            return Err(AccountProblem::CodeRejected);
        }
        self.linked(&mut st, key)
    }

    fn cancel(&self, pending: PendingSignIn) {
        self.cancels.fetch_add(1, Ordering::SeqCst);
        self.state.lock().pending.remove(pending.expose());
    }

    fn refresh(
        &self,
        _region: &AccountRegion,
        session: &SecretString,
    ) -> Result<SecretString, AccountProblem> {
        self.call();
        let mut st = self.state.lock();
        if st.refresh_refused {
            return Err(AccountProblem::SignInRequired);
        }
        let key = st
            .sessions
            .get(session.expose())
            .copied()
            .ok_or(AccountProblem::SignInRequired)?;
        if st.revoked.contains(key) {
            return Err(AccountProblem::AccessRevoked);
        }
        st.sessions.remove(session.expose());
        Ok(self.issue(&mut st, key))
    }

    fn devices(
        &self,
        _region: &AccountRegion,
        session: &SecretString,
    ) -> Result<Vec<ListedDevice>, AccountProblem> {
        self.call();
        let st = self.state.lock();
        if st.list_fails {
            return Err(AccountProblem::Unreachable);
        }
        let key = Self::holder(&st, session)?;
        if st.revoked.contains(key) {
            return Err(AccountProblem::AccessRevoked);
        }
        st.accounts
            .iter()
            .find(|a| a.key == key)
            .map(|a| a.devices.clone())
            .ok_or(AccountProblem::SignInRequired)
    }

    fn sign_out(&self, _region: &AccountRegion, session: &SecretString) {
        self.call();
        self.state.lock().sessions.remove(session.expose());
    }
}

/// Evidence of a simulator: everything the account flow needs is "proven", live view isn't
/// (no simulator shows a frame).
fn proven() -> ConnectorEvidence {
    ConnectorEvidence {
        login: Evidence::Proven,
        one_time_code: Evidence::Proven,
        device_list: Evidence::Proven,
        live_local: Evidence::Untested,
        live_remote: Evidence::Untested,
        refresh: Evidence::Proven,
        sync: Evidence::Proven,
    }
}

fn region(code: &str) -> AccountRegion {
    AccountRegion::new(code).unwrap()
}

fn channel(number: u32, name: &str, access: CameraAccess, online: bool) -> ListedChannel {
    ListedChannel {
        number,
        key: format!("ch-{number}"),
        name: name.into(),
        access,
        online: Some(online),
    }
}

fn device(
    key: &str,
    name: &str,
    kind: DeviceKind,
    ownership: Ownership,
    route: Option<(Vendor, &str)>,
    channels: Vec<ListedChannel>,
) -> ListedDevice {
    ListedDevice {
        key: key.into(),
        name: name.into(),
        kind,
        serial: Some(key.into()),
        ownership,
        route: route.map(|(vendor, host)| ImportRoute {
            vendor,
            host: host.into(),
        }),
        local_route: None,
        channels,
    }
}

/// The owner's 4-channel recorder: channel 3 is offline and channel 4 needs permission.
pub(crate) fn hik_recorder(ownership: Ownership) -> ListedDevice {
    use CameraAccess::*;
    device(
        "Q12345678",
        "Gudang NVR",
        DeviceKind::Nvr,
        ownership,
        Some((Vendor::Hikvision, "192.168.1.64")),
        vec![
            channel(1, "Pintu Depan", Allowed, true),
            channel(2, "Parkiran", Allowed, true),
            channel(3, "Gudang", Allowed, false),
            channel(4, "Kasir", NeedsPermission, true),
        ],
    )
}

/// Hik-Connect: asks for a one-time code; the region is chosen. The owner's account lists
/// the recorder and a camera shared from elsewhere (listing only); a second account has the
/// recorder shared with it.
pub(crate) fn hik_connect() -> Sim {
    let shared = device(
        "Q87654321",
        "Rumah Ibu",
        DeviceKind::IpCamera,
        Ownership::Shared,
        None,
        vec![channel(1, "Teras", CameraAccess::Allowed, true)],
    );
    Sim::new(
        AccountProvider::HikConnect,
        RegionRule::Choose(vec![region("ID"), region("SG")]),
        true,
        vec![
            SimAccount {
                username: "andi.wijaya@example.com",
                password: "hik-Owner-pw1",
                key: "hik-owner-001",
                region: "ID",
                devices: vec![hik_recorder(Ownership::Own), shared],
            },
            SimAccount {
                username: "budi@example.net",
                password: "hik-Friend-pw2",
                key: "hik-friend-002",
                region: "ID",
                devices: vec![hik_recorder(Ownership::Shared)],
            },
        ],
    )
}

/// DMSS: no one-time code; a recorder reached by serial number over P2P.
pub(crate) fn dmss() -> Sim {
    Sim::new(
        AccountProvider::Dmss,
        RegionRule::Choose(vec![region("ID")]),
        false,
        vec![SimAccount {
            username: "dmss-user",
            password: "dmss-pw-3",
            key: "dmss-001",
            region: "ID",
            devices: vec![device(
                "6J0ABC1234567",
                "Toko XVR",
                DeviceKind::Dvr,
                Ownership::Own,
                Some((Vendor::DahuaEasy4ip, "6J0ABC1234567")),
                vec![
                    channel(1, "Kasir", CameraAccess::Allowed, true),
                    channel(2, "Gudang", CameraAccess::Allowed, true),
                ],
            )],
        }],
    )
}

/// EZVIZ: asks for a one-time code; the vendor tells the region. One camera has a local
/// address, the other only a listing.
pub(crate) fn ezviz() -> Sim {
    Sim::new(
        AccountProvider::Ezviz,
        RegionRule::Detected,
        true,
        vec![SimAccount {
            username: "+62 812-3456-7890",
            password: "ezviz-pw-4",
            key: "ezviz-001",
            region: "SG",
            devices: vec![
                device(
                    "BD1234567",
                    "Garasi",
                    DeviceKind::IpCamera,
                    Ownership::Own,
                    Some((Vendor::Ezviz, "192.168.1.30")),
                    vec![channel(1, "Garasi", CameraAccess::Allowed, true)],
                ),
                device(
                    "BD7654321",
                    "Vila",
                    DeviceKind::IpCamera,
                    Ownership::Own,
                    None,
                    vec![channel(1, "Vila", CameraAccess::Allowed, true)],
                ),
            ],
        }],
    )
}

/// Imou Life: no one-time code; the vendor tells the region; the owner can withdraw
/// third-party access.
pub(crate) fn imou() -> Sim {
    Sim::new(
        AccountProvider::ImouLife,
        RegionRule::Detected,
        false,
        vec![SimAccount {
            username: "sari@example.org",
            password: "imou-pw-5",
            key: "imou-001",
            region: "ID",
            devices: vec![device(
                "7F0A1B2C3D",
                "Ruang Tamu",
                DeviceKind::IpCamera,
                Ownership::Own,
                Some((Vendor::Imou, "7F0A1B2C3D")),
                vec![channel(1, "Ruang Tamu", CameraAccess::Allowed, true)],
            )],
        }],
    )
}
