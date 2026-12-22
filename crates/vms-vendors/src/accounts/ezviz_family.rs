//! EZVIZ and Hik-Connect consumer accounts. Both apps sign in to the same account service,
//! each at its own address.
//!
//! The service evaluates the owner's own username and password, sends its own one-time code
//! and issues its own session. No developer key, app secret or signature is involved: only
//! an installation id made here and the terminal name the owner sees in their app's list of
//! signed-in devices. An image check is shown to the person signing in and never solved here.
//!
//! This is the service the vendor's apps use, not a published developer API. The requests
//! follow what `pyEzvizApi` (Apache-2.0) documents and what the service answered to made-up
//! accounts. No real account has proven it here, see [`ConnectorEvidence`].
use std::collections::HashMap;
use std::io::Read;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use md5::{Digest, Md5};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use vms_domain::{
    AccountProblem, AccountProvider, AccountRegion, CameraAccess, ConnectorEvidence, DeviceKind,
    DeviceProblem, ImportRoute, Ownership, RegionRule, Vendor, VmsError, VmsResult,
};
use vms_security::SecretString;

use super::{
    AccountConnector, AccountLogin, CodePrompt, InstallationId, LinkedAccount, ListedChannel,
    ListedDevice, PendingSignIn, PromptImage, SignInStep,
};
use crate::relay::RelayTicket;

const TIMEOUT: Duration = Duration::from_secs(20);
const MAX_ANSWER_BYTES: u64 = 8 * 1024 * 1024;
/// All pages of one list together.
const MAX_LIST_BYTES: u64 = 32 * 1024 * 1024;
const MAX_IMAGE_BYTES: u64 = 256 * 1024;
/// Times a sign-in may be sent on to the account's own region.
const MAX_REGION_CHANGES: usize = 2;
const PAGE: usize = 50;
const MAX_PAGES: usize = 40;
/// How long a one-time code is waited for. The service doesn't tell how long it is valid.
const CODE_WAIT: Duration = Duration::from_secs(10 * 60);
const IMAGE_WAIT: Duration = Duration::from_secs(3 * 60);
/// How long the relay list of an account is reused for opening its cameras.
const RESOURCES_FOR: Duration = Duration::from_secs(5 * 60);
/// Domains of the account service. Passwords and sessions go nowhere else.
const DOMAINS: [&str; 5] = [
    "ezvizlife.com",
    "ezviz.com",
    "hik-connect.com",
    "hik-connectru.com",
    "hikvision.com",
];

const LOGIN: &str = "/v3/users/login/v5";
const SEND_CODE: &str = "/v3/users/checkcode/mt/unlogin/v5";
const CAPTCHA: &str = "/v3/captcha";
const REFRESH: &str = "/v3/apigateway/login";
const LOGOUT: &str = "/v3/users/logout/v2";
const DEVICES: &str = "/v3/userdevices/v1/devices/pagelist";
const RESOURCES: &str = "/v3/userdevices/v1/resources/pagelist";
const SERVICE_INFO: &str = "/v3/configurations/system/info";
const STREAM_TOKENS: &str = "/vtdutoken2";
const STREAM_TOKENS_LEGACY: &str = "/api/user/token/get";

type Answer<T> = Result<T, AccountProblem>;

/// Where a connector's requests go.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Endpoint {
    Vendor,
    /// A synthetic service on this computer, told apart by a header naming the vendor host.
    Loopback(u16),
}

pub struct EzvizFamilyConnector {
    provider: AccountProvider,
    agent: ureq::Agent,
    endpoint: Endpoint,
    relays: Mutex<HashMap<String, (Instant, Arc<Relays>)>>,
}

/// What the password store keeps of a signed-in account.
#[derive(Serialize, Deserialize)]
struct Session {
    #[serde(rename = "h")]
    host: String,
    #[serde(rename = "u")]
    user: String,
    #[serde(rename = "s", with = "secret")]
    id: SecretString,
    #[serde(rename = "r", with = "secret")]
    renew: SecretString,
    #[serde(rename = "t")]
    terminal: String,
}

mod secret {
    use serde::{Deserialize, Deserializer, Serializer};
    use vms_security::SecretString;

    pub fn serialize<S: Serializer>(value: &SecretString, out: S) -> Result<S::Ok, S::Error> {
        out.serialize_str(value.expose())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<SecretString, D::Error> {
        String::deserialize(input).map(SecretString::new)
    }
}

impl Session {
    fn save(&self) -> Answer<SecretString> {
        serde_json::to_string(self)
            .map(SecretString::new)
            .map_err(|_| AccountProblem::UnexpectedResponse)
    }

    /// A saved session. One that names a host outside the account service is refused, so a
    /// changed store entry can't send it elsewhere.
    fn load(saved: &SecretString) -> Answer<Self> {
        let session: Self =
            serde_json::from_str(saved.expose()).map_err(|_| AccountProblem::SignInRequired)?;
        if vendor_host(&session.host).as_deref() != Some(&session.host) {
            return Err(AccountProblem::SignInRequired);
        }
        Ok(session)
    }

    /// The signature the stream token service wants: a claim the vendor put in the session.
    fn stream_sign(&self) -> Option<String> {
        let claims = self.id.expose().split('.').nth(1)?;
        let claims = URL_SAFE_NO_PAD.decode(claims.trim_end_matches('=')).ok()?;
        let claims: Value = serde_json::from_slice(&claims).ok()?;
        Some(claims.get("s")?.as_str()?.to_string())
    }
}

/// A sign-in between two answers of the person. Memory only.
#[derive(Serialize, Deserialize)]
struct Pending {
    host: String,
    /// The installation id this sign-in started with.
    terminal: String,
    account: String,
    #[serde(with = "secret")]
    password_md5: SecretString,
    waits_for: WaitsFor,
}

#[derive(Serialize, Deserialize, Clone)]
enum WaitsFor {
    /// The text of an image, before the password is looked at.
    LoginImage,
    /// The text of an image, before a code is sent.
    SendImage(Contact),
    Code(Contact),
}

/// Where the vendor can send a one-time code, as its answer to a sign-in tells.
enum Reported {
    Contact(Contact),
    /// The vendor only takes a confirmation in its own app.
    AppOnly,
    /// It told no contact: the account name itself is one.
    Nothing,
}

#[derive(Serialize, Deserialize, Clone)]
struct Contact {
    address: String,
    by_phone: bool,
}

impl Contact {
    fn message_type(&self) -> &'static str {
        if self.by_phone { "1" } else { "3" }
    }
}

/// What opening an account's cameras takes besides a stream token.
struct Relays {
    channels: Vec<RelayChannel>,
    token_host: Option<String>,
}

/// One channel's place in the vendor's relay list.
struct RelayChannel {
    serial: String,
    number: u32,
    biz_url: String,
    server: Option<(String, u16)>,
}

impl EzvizFamilyConnector {
    /// Panics for a provider of another family.
    pub fn new(provider: AccountProvider) -> Self {
        Self::at(provider, Endpoint::Vendor)
    }

    /// A connector for a synthetic service on 127.0.0.1, which gets the host each request
    /// was meant for in `X-Vendor-Host`. Reaches no vendor.
    pub fn on_loopback(provider: AccountProvider, port: u16) -> Self {
        Self::at(provider, Endpoint::Loopback(port))
    }

    fn at(provider: AccountProvider, endpoint: Endpoint) -> Self {
        assert!(matches!(
            provider,
            AccountProvider::Ezviz | AccountProvider::HikConnect
        ));
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(TIMEOUT))
            .http_status_as_error(false)
            .max_redirects(0)
            .https_only(endpoint == Endpoint::Vendor)
            .user_agent(concat!("UnifiedVMS/", env!("CARGO_PKG_VERSION")))
            .build()
            .into();
        Self {
            provider,
            agent,
            endpoint,
            relays: Mutex::new(HashMap::new()),
        }
    }

    fn first_host(&self) -> &'static str {
        match self.provider {
            AccountProvider::HikConnect => "api.hik-connect.com",
            _ => "apiieu.ezvizlife.com",
        }
    }

    /// The service refuses requests without a client number. These are the numbers of its two
    /// consumer services; it has none for other software and checks no proof of them.
    fn client_type(&self) -> &'static str {
        match self.provider {
            AccountProvider::HikConnect => "55",
            _ => "3",
        }
    }

    fn url(&self, host: &str, path: &str) -> String {
        match self.endpoint {
            Endpoint::Vendor => format!("https://{host}{path}"),
            Endpoint::Loopback(port) => format!("http://127.0.0.1:{port}{path}"),
        }
    }

    fn headers<B>(
        &self,
        request: ureq::RequestBuilder<B>,
        host: &str,
        terminal: &str,
        session: Option<&str>,
    ) -> ureq::RequestBuilder<B> {
        let mut request = request
            .header("clientType", self.client_type())
            .header("featureCode", terminal);
        if let Some(session) = session {
            request = request.header("sessionId", session);
        }
        if self.endpoint != Endpoint::Vendor {
            request = request.header("X-Vendor-Host", host);
        }
        request
    }

    fn get(
        &self,
        session: &Session,
        host: &str,
        path: &str,
        query: &[(&str, &str)],
    ) -> Answer<Value> {
        self.get_within(session, host, path, query, &mut MAX_ANSWER_BYTES.clone())
    }

    /// Like [`Self::get`], taking the size of the answer off `left`.
    fn get_within(
        &self,
        session: &Session,
        host: &str,
        path: &str,
        query: &[(&str, &str)],
        left: &mut u64,
    ) -> Answer<Value> {
        let request = self
            .agent
            .get(self.url(host, path))
            .query_pairs(query.iter().copied());
        read_within(
            self.headers(request, host, &session.terminal, Some(session.id.expose()))
                .call(),
            left,
        )
    }

    fn post(&self, pending: &Pending, path: &str, form: &[(&str, &str)]) -> Answer<Value> {
        let request = self.agent.post(self.url(&pending.host, path));
        read(
            self.headers(request, &pending.host, &pending.terminal, None)
                .send_form(form.iter().copied()),
        )
    }

    /// Sends the password (and the answer to an image or one-time code), following the
    /// account to its own region.
    fn log_in(
        &self,
        mut pending: Pending,
        answer: Option<(&WaitsFor, &str)>,
    ) -> Answer<SignInStep> {
        let terminal_name = STANDARD.encode("Unified VMS");
        for change in 0..=MAX_REGION_CHANGES {
            let mut form = vec![
                ("account", pending.account.as_str()),
                ("password", pending.password_md5.expose()),
                ("featureCode", pending.terminal.as_str()),
                ("cuName", terminal_name.as_str()),
            ];
            match answer {
                Some((WaitsFor::Code(contact), code)) => form.extend([
                    ("msgType", contact.message_type()),
                    ("bizType", "TERMINAL_BIND"),
                    ("smsCode", code),
                ]),
                Some((WaitsFor::LoginImage, text)) if change == 0 => {
                    form.extend([("msgType", "0"), ("imageCode", text)]);
                }
                _ => form.push(("msgType", "0")),
            }
            let body = self.post(&pending, LOGIN, &form)?;
            match meta_code(&body)? {
                200 => return self.signed_in(&pending, &body).map(SignInStep::Linked),
                1100 if change < MAX_REGION_CHANGES => {
                    pending.host = text(&body, "/loginArea/apiDomain")
                        .and_then(vendor_host)
                        .ok_or(AccountProblem::WrongRegion)?;
                }
                1100 | 1102 => return Err(AccountProblem::WrongRegion),
                6002 => return self.send_code(pending, contact(&body), None),
                code @ (1015 | 1101) => {
                    return self.show_image(pending, WaitsFor::LoginImage, code == 1101);
                }
                1011 => {
                    let Some((waits_for @ WaitsFor::Code(contact), _)) = answer else {
                        return Err(AccountProblem::UnexpectedResponse);
                    };
                    let sent_to = SecretString::new(contact.address.clone());
                    return Ok(needs(
                        pending,
                        waits_for.clone(),
                        CodePrompt::Sent { to: Some(sent_to) },
                        true,
                    ));
                }
                code => return Err(login_problem(code)),
            }
        }
        Err(AccountProblem::WrongRegion)
    }

    /// Asks the vendor to send its one-time code to a contact of the account.
    fn send_code(
        &self,
        pending: Pending,
        reported: Reported,
        image: Option<&str>,
    ) -> Answer<SignInStep> {
        let contact = match reported {
            Reported::Contact(contact) => contact,
            Reported::AppOnly => return Err(AccountProblem::VerifyInApp),
            Reported::Nothing => Contact {
                by_phone: !pending.account.contains('@'),
                address: pending.account.clone(),
            },
        };
        let body = self.post(
            &pending,
            SEND_CODE,
            &[
                ("from", &contact.address),
                ("bizType", "TERMINAL_BIND"),
                ("msgType", contact.message_type()),
                ("imageCode", image.unwrap_or_default()),
            ],
        )?;
        match meta_code(&body)? {
            // 1006 and 1026: a code sent a moment ago is still valid.
            200 | 1006 | 1026 => {
                let to = Some(SecretString::new(contact.address.clone()));
                Ok(needs(
                    pending,
                    WaitsFor::Code(contact),
                    CodePrompt::Sent { to },
                    false,
                ))
            }
            code @ (1015 | 1101 | 1141) => self.show_image(
                pending,
                WaitsFor::SendImage(contact),
                code == 1101 && image.is_some(),
            ),
            code => Err(login_problem(code)),
        }
    }

    /// Fetches the vendor's image check for the person signing in.
    fn show_image(&self, pending: Pending, waits_for: WaitsFor, wrong: bool) -> Answer<SignInStep> {
        let account = match &waits_for {
            WaitsFor::SendImage(contact) => &contact.address,
            _ => &pending.account,
        };
        let request = self
            .agent
            .get(self.url(&pending.host, CAPTCHA))
            .query("account", account)
            .query("featureCode", &pending.terminal);
        let mut answer = self
            .headers(request, &pending.host, &pending.terminal, None)
            .call()
            .map_err(|_| AccountProblem::Unreachable)?;
        if !answer.status().is_success() {
            return Err(AccountProblem::Unreachable);
        }
        let mut image = Vec::new();
        answer
            .body_mut()
            .as_reader()
            .take(MAX_IMAGE_BYTES + 1)
            .read_to_end(&mut image)
            .map_err(|_| AccountProblem::Unreachable)?;
        let image = PromptImage::new(image).ok_or(AccountProblem::UnexpectedResponse)?;
        Ok(needs(pending, waits_for, CodePrompt::Image(image), wrong))
    }

    fn signed_in(&self, pending: &Pending, body: &Value) -> Answer<LinkedAccount> {
        let field = |path| text(body, path).ok_or(AccountProblem::UnexpectedResponse);
        let host = match text(body, "/loginArea/apiDomain") {
            Some(domain) => vendor_host(domain).ok_or(AccountProblem::UnexpectedResponse)?,
            None => pending.host.clone(),
        };
        let user = text(body, "/loginUser/userId").unwrap_or(&pending.account);
        let session = Session {
            host,
            user: user.into(),
            id: SecretString::new(field("/loginSession/sessionId")?),
            renew: SecretString::new(field("/loginSession/rfSessionId")?),
            terminal: pending.terminal.clone(),
        };
        Ok(LinkedAccount {
            account_key: SecretString::new(user),
            display: SecretString::new(&*pending.account),
            region: region_of(&session.host)?,
            session: session.save()?,
        })
    }

    /// Every page of a list, checked: a page that fails fails the whole list.
    fn pages(&self, session: &Session, path: &str, filter: &str, rows: &str) -> Answer<Vec<Value>> {
        let mut pages = Vec::new();
        let mut offset = 0;
        let mut left = MAX_LIST_BYTES;
        for _ in 0..MAX_PAGES {
            let body = self.get_within(
                session,
                &session.host,
                path,
                &[
                    ("groupId", "-1"),
                    ("limit", &PAGE.to_string()),
                    ("offset", &offset.to_string()),
                    ("filter", filter),
                ],
                &mut left,
            )?;
            accepted(&body)?;
            let count = body[rows].as_array().map_or(0, Vec::len);
            let more = body.pointer("/page/hasNext").and_then(Value::as_bool) == Some(true);
            pages.push(body);
            if !more {
                return Ok(pages);
            }
            if count == 0 {
                break;
            }
            offset += count;
        }
        Err(AccountProblem::UnexpectedResponse)
    }

    /// The account's relay list, from memory when it was read moments ago and holds
    /// `serial` and `channel`.
    fn relays(&self, session: &Session, serial: &str, channel: u32) -> Answer<Arc<Relays>> {
        let holds = |r: &Relays| {
            r.channels
                .iter()
                .any(|c| c.serial == serial && c.number == channel)
        };
        if let Some((read_at, known)) = self.relays.lock().get(&session.user)
            && read_at.elapsed() < RESOURCES_FOR
            && holds(known)
        {
            return Ok(Arc::clone(known));
        }
        let pages = self.pages(session, RESOURCES, "VTM", "resourceInfos")?;
        let info = self.get(session, &session.host, SERVICE_INFO, &[])?;
        accepted(&info)?;
        let token_host = text(&info, "/systemConfigInfo/authAddr")
            .and_then(vendor_host)
            .or_else(|| {
                let region = session.host.strip_prefix("apii")?.split('.').next()?;
                vendor_host(&format!("{region}auth.ezvizlife.com"))
            });
        let relays = Arc::new(Relays {
            channels: pages.iter().flat_map(relay_channels).collect(),
            token_host,
        });
        self.relays
            .lock()
            .insert(session.user.clone(), (Instant::now(), Arc::clone(&relays)));
        Ok(relays)
    }

    fn stream_token(&self, session: &Session, relays: &Relays) -> Answer<SecretString> {
        let mut refused = AccountProblem::UnexpectedResponse;
        if let (Some(host), Some(sign)) = (&relays.token_host, session.stream_sign()) {
            let answer = self.get(
                session,
                host,
                STREAM_TOKENS,
                &[("ssid", session.id.expose()), ("sign", &sign)],
            );
            match answer {
                Ok(body) if number(&body["retcode"]) == Some(0) => {
                    if let Some(token) = body.pointer("/tokens/0").and_then(Value::as_str) {
                        return Ok(SecretString::new(token));
                    }
                }
                Ok(_) => {}
                Err(problem) => refused = problem,
            }
        }
        let request = self
            .agent
            .post(self.url(&session.host, STREAM_TOKENS_LEGACY));
        let body = read(
            self.headers(
                request,
                &session.host,
                &session.terminal,
                Some(session.id.expose()),
            )
            .send_form([("sessionId", session.id.expose()), ("count", "1")]),
        )?;
        body.pointer("/tokenArray/0")
            .and_then(Value::as_str)
            .map(SecretString::new)
            .ok_or(refused)
    }
}

impl AccountConnector for EzvizFamilyConnector {
    fn provider(&self) -> AccountProvider {
        self.provider
    }

    fn evidence(&self) -> ConnectorEvidence {
        ConnectorEvidence::NONE
    }

    fn regions(&self) -> RegionRule {
        RegionRule::Detected
    }

    fn sign_in(
        &self,
        installation: &InstallationId,
        _: Option<&AccountRegion>,
        login: &AccountLogin,
    ) -> Answer<SignInStep> {
        let pending = Pending {
            host: self.first_host().into(),
            terminal: installation.expose().into(),
            account: login.username.expose().trim().into(),
            password_md5: SecretString::new(hex::encode(Md5::digest(
                login.password.expose().as_bytes(),
            ))),
            waits_for: WaitsFor::LoginImage,
        };
        self.log_in(pending, None)
    }

    fn submit_code(&self, pending: PendingSignIn, code: &SecretString) -> Answer<SignInStep> {
        let pending: Pending =
            serde_json::from_str(pending.expose()).map_err(|_| AccountProblem::LinkExpired)?;
        let waits_for = pending.waits_for.clone();
        match &waits_for {
            WaitsFor::SendImage(contact) => {
                let contact = Reported::Contact(contact.clone());
                self.send_code(pending, contact, Some(code.expose()))
            }
            _ => self.log_in(pending, Some((&waits_for, code.expose()))),
        }
    }

    fn refresh(&self, _: &AccountRegion, session: &SecretString) -> Answer<SecretString> {
        let mut session = Session::load(session)?;
        let request = self.agent.put(self.url(&session.host, REFRESH));
        let body = read(
            self.headers(
                request,
                &session.host,
                &session.terminal,
                Some(session.id.expose()),
            )
            .send_form([
                ("refreshSessionId", session.renew.expose()),
                ("featureCode", session.terminal.as_str()),
            ]),
        )?;
        match meta_code(&body)? {
            200 => {}
            400..=499 | 1000..=1999 => return Err(AccountProblem::SignInRequired),
            code => return Err(unknown_code(code)),
        }
        session.id = text(&body, "/sessionInfo/sessionId")
            .map(SecretString::new)
            .ok_or(AccountProblem::UnexpectedResponse)?;
        if let Some(renew) = text(&body, "/sessionInfo/refreshSessionId") {
            session.renew = SecretString::new(renew);
        }
        session.save()
    }

    fn devices(&self, _: &AccountRegion, session: &SecretString) -> Answer<Vec<ListedDevice>> {
        let session = Session::load(session)?;
        let resources = self.pages(
            &session,
            RESOURCES,
            "VTM,CONNECTION,STATUS,WIFI",
            "resourceInfos",
        )?;
        let listed = if resources.iter().any(|p| p["deviceInfos"].is_array()) {
            None
        } else {
            Some(self.pages(&session, DEVICES, "CONNECTION,STATUS,WIFI", "deviceInfos")?)
        };
        Ok(listed_devices(
            self.provider,
            listed.as_deref().unwrap_or(&resources),
            &resources,
        ))
    }

    fn video(
        &self,
        _: &AccountRegion,
        session: &SecretString,
        device_key: &str,
        channel: u32,
    ) -> VmsResult<RelayTicket> {
        let session = Session::load(session).map_err(VmsError::VendorAccount)?;
        let relays = self
            .relays(&session, device_key, channel)
            .map_err(VmsError::VendorAccount)?;
        let found = relays
            .channels
            .iter()
            .find(|c| c.serial == device_key && c.number == channel)
            .ok_or_else(|| {
                VmsError::device(
                    DeviceProblem::StreamNotFound,
                    "the vendor offers no remote video for this camera",
                )
            })?;
        let (host, port) = found.server.clone().ok_or_else(|| {
            VmsError::device(
                DeviceProblem::StreamNotFound,
                "the vendor named no video server for this camera",
            )
        })?;
        let token = self
            .stream_token(&session, &relays)
            .map_err(VmsError::VendorAccount)?;
        Ok(RelayTicket {
            host,
            port,
            biz_url: found.biz_url.clone(),
            serial: found.serial.clone(),
            channel,
            token,
            loopback: self.endpoint != Endpoint::Vendor,
        })
    }

    fn sign_out(&self, _: &AccountRegion, session: &SecretString) {
        let Ok(session) = Session::load(session) else {
            return;
        };
        self.relays.lock().remove(&session.user);
        let request = self.agent.delete(self.url(&session.host, LOGOUT));
        let _ = self
            .headers(
                request,
                &session.host,
                &session.terminal,
                Some(session.id.expose()),
            )
            .call();
    }
}

fn needs(mut pending: Pending, waits_for: WaitsFor, prompt: CodePrompt, wrong: bool) -> SignInStep {
    let expires_in = match waits_for {
        WaitsFor::Code(_) => CODE_WAIT,
        _ => IMAGE_WAIT,
    };
    pending.waits_for = waits_for;
    SignInStep::NeedsCode {
        pending: PendingSignIn::new(serde_json::to_string(&pending).unwrap_or_default()),
        prompt,
        wrong,
        expires_in,
    }
}

fn read(answer: Result<ureq::http::Response<ureq::Body>, ureq::Error>) -> Answer<Value> {
    read_within(answer, &mut MAX_ANSWER_BYTES.clone())
}

/// The JSON of an answer of at most `left` bytes, which are taken off `left`. The vendor's own
/// words never leave this function.
fn read_within(
    answer: Result<ureq::http::Response<ureq::Body>, ureq::Error>,
    left: &mut u64,
) -> Answer<Value> {
    let mut answer = answer.map_err(|_| AccountProblem::Unreachable)?;
    let status = answer.status().as_u16();
    if !(200..=299).contains(&status) {
        tracing::info!(status, "a vendor account service refused a request");
        return Err(match status {
            401 => AccountProblem::SignInRequired,
            429 | 500..=599 => AccountProblem::Unreachable,
            _ => AccountProblem::UnexpectedResponse,
        });
    }
    let body = answer
        .body_mut()
        .with_config()
        .limit(MAX_ANSWER_BYTES.min(*left))
        .read_to_vec()
        .map_err(|_| AccountProblem::Unreachable)?;
    *left = left.saturating_sub(body.len() as u64);
    serde_json::from_slice(&body).map_err(|_| AccountProblem::UnexpectedResponse)
}

fn text<'a>(body: &'a Value, path: &str) -> Option<&'a str> {
    body.pointer(path)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn number(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str()?.trim().parse().ok())
}

fn meta_code(body: &Value) -> Answer<i64> {
    body.pointer("/meta/code")
        .and_then(number)
        .ok_or(AccountProblem::UnexpectedResponse)
}

/// Whether an answer to a signed-in request is one.
fn accepted(body: &Value) -> Answer<()> {
    match meta_code(body)? {
        200 => Ok(()),
        401 => Err(AccountProblem::SignInRequired),
        code => Err(unknown_code(code)),
    }
}

fn login_problem(code: i64) -> AccountProblem {
    match code {
        1013 | 1014 | 1226 => AccountProblem::CredentialsRejected,
        1012 => AccountProblem::LinkExpired,
        1041 | 1043 | 1400 => AccountProblem::Locked,
        1069 => AccountProblem::DeviceLimit,
        code => unknown_code(code),
    }
}

fn unknown_code(code: i64) -> AccountProblem {
    tracing::info!(
        code,
        "a vendor account service answered with an unknown code"
    );
    AccountProblem::UnexpectedResponse
}

/// The contact a sign-in answer names for the one-time code. Masked ones can't be used.
fn contact(body: &Value) -> Reported {
    let Some(info) = ["loginUser", "contactExt"]
        .into_iter()
        .map(|key| &body[key])
        .find(|v| v.is_object())
    else {
        return Reported::Nothing;
    };
    let usable = |key: &str| {
        info[key]
            .as_str()
            .map(str::trim)
            .filter(|v| !v.is_empty() && !v.contains('*'))
    };
    if let Some(address) = usable("email") {
        return Reported::Contact(Contact {
            address: address.into(),
            by_phone: false,
        });
    }
    if let Some(address) = usable("phone") {
        return Reported::Contact(Contact {
            address: address.into(),
            by_phone: true,
        });
    }
    if ["isSecurityBind", "verifyAccessToken", "accessToken"]
        .iter()
        .any(|key| match &info[*key] {
            Value::Bool(set) => *set,
            Value::String(set) => !set.is_empty(),
            Value::Number(set) => set.as_i64() != Some(0),
            _ => false,
        })
    {
        return Reported::AppOnly;
    }
    Reported::Nothing
}

/// A host the vendor named, when it belongs to the account service.
fn vendor_host(address: &str) -> Option<String> {
    let host = address
        .trim()
        .trim_start_matches("https://")
        .trim_end_matches('/')
        .to_ascii_lowercase();
    let label = DOMAINS
        .iter()
        .find_map(|domain| host.strip_suffix(domain)?.strip_suffix('.'))?;
    let valid = !label.is_empty()
        && host.len() <= 128
        && label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'));
    valid.then_some(host)
}

/// The account's region as its service host tells it: `apiieu.…` is `IEU`, the shared
/// `api.…` is `GLOBAL`.
fn region_of(host: &str) -> Answer<AccountRegion> {
    let label = host.split('.').next().unwrap_or_default();
    let region = label.strip_prefix("api").unwrap_or(label);
    let region = if region.is_empty() { "global" } else { region };
    AccountRegion::new(region).map_err(|_| AccountProblem::UnexpectedResponse)
}

/// The part of a page that tells about device `serial`. The two lists name it differently.
fn about<'a>(page: &'a Value, names: [&str; 2], serial: &str) -> Option<&'a Value> {
    names
        .iter()
        .map(|name| &page[*name][serial])
        .find(|v| v.is_object())
}

fn listed_devices(
    provider: AccountProvider,
    devices: &[Value],
    resources: &[Value],
) -> Vec<ListedDevice> {
    let rows = |pages: &'_ [Value], key: &str| -> Vec<Value> {
        pages
            .iter()
            .filter_map(|p| p[key].as_array())
            .flatten()
            .cloned()
            .collect()
    };
    let resources = rows(resources, "resourceInfos");
    let (relay, local) = match provider {
        AccountProvider::HikConnect => (Vendor::HikConnectAccount, Vendor::Hikvision),
        _ => (Vendor::EzvizAccount, Vendor::Ezviz),
    };
    let mut listed: Vec<ListedDevice> = Vec::new();
    for page in devices {
        for info in page["deviceInfos"].as_array().into_iter().flatten() {
            let Some(serial) = text(info, "/deviceSerial") else {
                continue;
            };
            if listed.iter().any(|d| d.key == serial) {
                continue;
            }
            let name = text(info, "/name").unwrap_or(serial);
            let online = about(page, ["STATUS", "statusInfos"], serial)
                .and_then(|s| number(&s["globalStatus"]))
                .or_else(|| number(&info["status"]))
                .map(|state| state == 1);
            let mut channels: Vec<ListedChannel> = Vec::new();
            let own: Vec<&Value> = resources
                .iter()
                .filter(|r| r["deviceSerial"].as_str() == Some(serial))
                .collect();
            for resource in &own {
                let Some(number) = channel_number(resource, own.len()) else {
                    continue;
                };
                if channels.iter().any(|c| c.number == number) {
                    continue;
                }
                channels.push(ListedChannel {
                    number,
                    key: text(resource, "/resourceId").unwrap_or_default().into(),
                    name: text(resource, "/resourceName").unwrap_or(name).into(),
                    access: CameraAccess::Allowed,
                    online,
                });
            }
            if channels.is_empty() {
                continue;
            }
            channels.sort_by_key(|c| c.number);
            let address = [
                about(page, ["WIFI", "wifiInfos"], serial).map(|w| &w["address"]),
                about(page, ["CONNECTION", "connectionInfos"], serial).map(|c| &c["localIp"]),
            ];
            let address = address
                .into_iter()
                .flatten()
                .filter_map(|a| a.as_str()?.trim().parse::<Ipv4Addr>().ok())
                .find(Ipv4Addr::is_private);
            listed.push(ListedDevice {
                key: serial.into(),
                name: name.into(),
                kind: if channels.len() > 1 || text(info, "/deviceCategory") == Some("XVR") {
                    DeviceKind::Nvr
                } else {
                    DeviceKind::IpCamera
                },
                serial: Some(serial.into()),
                ownership: Ownership::Unknown,
                route: Some(ImportRoute {
                    vendor: relay,
                    host: serial.into(),
                }),
                local_route: address.map(|ip| ImportRoute {
                    vendor: local,
                    host: ip.to_string(),
                }),
                channels,
            });
        }
    }
    listed
}

/// A resource's channel. Number 0 is the recorder itself, or the only lens of a camera that
/// numbers from 0.
fn channel_number(resource: &Value, of: usize) -> Option<u32> {
    match number(&resource["localIndex"])? {
        0 if of == 1 && resource["streamBizUrl"].is_string() => Some(1),
        n => u32::try_from(n).ok().filter(|n| *n > 0),
    }
}

fn relay_channels(page: &Value) -> Vec<RelayChannel> {
    let resources = page["resourceInfos"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    resources
        .iter()
        .filter_map(|resource| {
            let serial = text(resource, "/deviceSerial")?;
            let of = resources
                .iter()
                .filter(|r| r["deviceSerial"].as_str() == Some(serial))
                .count();
            let server = &page["VTM"][resource["resourceId"].as_str()?];
            Some(RelayChannel {
                serial: serial.into(),
                number: channel_number(resource, of)?,
                biz_url: text(resource, "/streamBizUrl").unwrap_or_default().into(),
                server: ["/externalIp", "/domain"]
                    .into_iter()
                    .find_map(|path| text(server, path))
                    .zip(number(&server["port"]).and_then(|p| u16::try_from(p).ok()))
                    .map(|(host, port)| (host.to_string(), port)),
            })
        })
        .collect()
}
