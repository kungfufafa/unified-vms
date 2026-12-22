//! Vendor adapters: translate vendor protocols into canonical domain types (PRD §5).
//!
//! Every adapter exposes probe, channel enumeration, live and playback descriptors and
//! recording range search. Operations the device or integration path cannot perform return
//! [`VmsError::UnsupportedCapability`] instead of timing out.
//!
//! Device failures come back as [`VmsError::Device`] with a [`DeviceProblem`] the UI can
//! explain. Probes are lockout-aware: credentials go out at most once per endpoint or stream
//! path, and nowhere else once the device rejected them.
//!
//! Hardware status: request/response formats follow public vendor documentation and are
//! exercised against synthetic fixtures only. See `docs/COMPATIBILITY.md`.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

mod account_video;
pub mod accounts;
pub mod alarms;
mod auth;
mod backchannel;
mod cloud;
mod dahua;
mod dahua_p2p;
mod dhip;
pub mod discovery;
mod ezviz;
mod generic;
mod hikvision;
mod http;
mod net;
mod onvif;
mod p2p;
mod pins;
mod probe;
mod relay;
mod rtsp;
pub mod talk;
#[cfg(test)]
mod test_support;
mod xml;

pub use account_video::AccountSource;
pub use accounts::{
    AccountConnector, AccountLogin, CodePrompt, EzvizFamilyConnector, InstallationId,
    LinkedAccount, ListedChannel, ListedDevice, PendingSignIn, PromptImage, SignInStep,
};
pub use dahua::DahuaAdapter;
pub use ezviz::EzvizAdapter;
pub use generic::GenericRtspAdapter;
pub use hikvision::HikvisionAdapter;
pub use http::{HttpClient, HttpResponse};
pub use p2p::{
    P2pPackets, P2pReport, P2pRoute, P2pStage, discard_p2p_draft, load_p2p_profile, p2p_available,
    p2p_report, release_p2p, remove_p2p_profile, save_p2p_profile,
};
pub use pins::pin_endpoint;
pub use relay::{
    RelayKey, RelayReport, RelayState, RelayTicket, close_relays, open_relay, relay_report,
    running_relay,
};

use chrono::{DateTime, Utc};
use std::sync::Arc;
use std::time::Duration;
use vms_domain::*;
use vms_security::{DeviceCredential, SecretString};

/// Everything an adapter needs to talk to one device. Credentials are borrowed from the
/// secret store for the duration of the call only.
///
/// Build it with [`DeviceContext::new`] and, when the device is already saved,
/// [`DeviceContext::with_channels`].
#[non_exhaustive]
pub struct DeviceContext<'a> {
    pub device: &'a Device,
    pub credential: Option<&'a DeviceCredential>,
    pub http: &'a HttpClient,
    /// Channels already saved for the device (empty for a device not saved yet), so a probe
    /// can try stream paths that are known to work first.
    pub channels: &'a [Channel],
    /// The linked account that lists the device, for vendors reached through one
    /// ([`Vendor::uses_account`]).
    pub account: Option<&'a dyn AccountSource>,
}

impl<'a> DeviceContext<'a> {
    /// A context for `device` without known channels.
    pub fn new(
        device: &'a Device,
        credential: Option<&'a DeviceCredential>,
        http: &'a HttpClient,
    ) -> Self {
        Self {
            device,
            credential,
            http,
            channels: &[],
            account: None,
        }
    }

    /// The same context with the device's saved channels.
    pub fn with_channels(self, channels: &'a [Channel]) -> Self {
        Self { channels, ..self }
    }

    /// The same context with the account the device is reached through.
    pub fn with_account(self, account: Option<&'a dyn AccountSource>) -> Self {
        Self { account, ..self }
    }

    /// `http(s)://host:port` of the device's web API.
    pub fn base_url(&self) -> String {
        let scheme = if self.device.https { "https" } else { "http" };
        format!(
            "{scheme}://{}:{}",
            host_for_url(&self.device.host),
            self.device.http_port
        )
    }

    /// `rtsp://host:port` of the device's video port, without credentials.
    pub fn rtsp_base(&self) -> String {
        format!(
            "rtsp://{}:{}",
            host_for_url(&self.device.host),
            self.device.rtsp_port
        )
    }

    /// GET a path of the device's web API, answering a sign-in challenge at most once.
    pub(crate) fn get(&self, path: &str) -> VmsResult<HttpResponse> {
        self.http.request(
            &format!("{}{path}", self.base_url()),
            None,
            self.credential,
            Some(self.device.vendor),
        )
    }

    /// POST an XML body to a path of the device's web API.
    pub(crate) fn post_xml(&self, path: &str, body: &str) -> VmsResult<HttpResponse> {
        self.http.request(
            &format!("{}{path}", self.base_url()),
            Some(body),
            self.credential,
            Some(self.device.vendor),
        )
    }

    /// PUT an XML body to a path of the device's web API.
    pub(crate) fn put_xml(&self, path: &str, body: &str) -> VmsResult<HttpResponse> {
        self.http.put_xml(
            &format!("{}{path}", self.base_url()),
            body,
            self.credential,
            Some(self.device.vendor),
        )
    }

    /// Opens a path of the device's web API that the device keeps writing to, for at
    /// most `read_for`. Signs in like [`DeviceContext::get`].
    pub(crate) fn open_stream(
        &self,
        path: &str,
        read_for: std::time::Duration,
    ) -> VmsResult<Box<dyn std::io::Read + Send>> {
        self.http.open_stream(
            &format!("{}{path}", self.base_url()),
            self.credential,
            Some(self.device.vendor),
            read_for,
        )
    }

    /// Starts a request to a path of the device's web API whose body is written bit by
    /// bit. Signs in like [`DeviceContext::get`]. Plain HTTP only.
    pub(crate) fn open_upload(
        &self,
        method: &'static str,
        path: &str,
        headers: &[(&str, &str)],
    ) -> VmsResult<std::net::TcpStream> {
        self.http.open_upload(
            method,
            &format!("{}{path}", self.base_url()),
            headers,
            self.credential,
            Some(self.device.vendor),
        )
    }

    /// The saved channel with this index, if any.
    pub(crate) fn known_channel(&self, index: u32) -> Option<&'a Channel> {
        self.channels.iter().find(|c| c.index == index)
    }

    /// A fresh RTSP check session for the device's video port, limited by the HTTP timeout.
    pub(crate) fn rtsp_session(&self) -> rtsp::RtspSession<'a> {
        rtsp::RtspSession::new(
            &self.device.host,
            self.device.rtsp_port,
            self.credential,
            self.http.timeout(),
        )
        .with_cancellation(self.http.cancelled.as_deref())
    }

    fn clock(&self) -> DeviceClock {
        let tz = self
            .device
            .timezone
            .as_deref()
            .and_then(|t| parse_timezone(t).ok())
            .unwrap_or(chrono_tz::UTC);
        DeviceClock::new(tz, self.device.clock_offset_ms.unwrap_or(0))
    }
}

/// The host as it goes into a URL: IPv6 addresses in brackets (once).
fn host_for_url(host: &str) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    }
}

/// RTSP source description. The URI never contains credentials; they travel separately
/// and are handed to `rtspsrc` as properties.
#[derive(Clone)]
pub struct StreamDescriptor {
    pub uri: String,
    pub username: Option<String>,
    pub password: Option<SecretString>,
    pub quality: StreamQuality,
    /// Playback streams carry the requested range so the player can map position to time.
    pub range: Option<TimeRange>,
    pub onvif_replay: bool,
    pub prefer_tcp: bool,
}

impl std::fmt::Debug for StreamDescriptor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamDescriptor")
            .field("uri", &vms_security::redact_uri(&self.uri))
            .field("username", &self.username)
            .field("quality", &self.quality)
            .field("range", &self.range)
            .finish_non_exhaustive()
    }
}

impl StreamDescriptor {
    pub fn new(uri: String, credential: Option<&DeviceCredential>, quality: StreamQuality) -> Self {
        Self {
            uri,
            username: credential.map(|c| c.username.clone()),
            password: credential.map(|c| c.password.clone()),
            quality,
            range: None,
            onvif_replay: false,
            prefer_tcp: true,
        }
    }
}

/// A channel a probe found. Build it with [`ProbedChannel::new`].
///
/// A saved channel keeps its own stream paths after a probe: the probe's paths only fill
/// missing ones, unless a `replaces_*` flag says the live video check proved the saved
/// path wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ProbedChannel {
    pub index: u32,
    pub onvif_source_token: Option<String>,
    pub name: String,
    /// RTSP path (with query) of the main stream when the brand's default isn't the one
    /// that works. Never holds credentials.
    pub live_path: Option<String>,
    /// RTSP path (with query) of the sub stream when the brand's default isn't the one that
    /// works; the main stream's path when the device has no sub stream.
    pub sub_path: Option<String>,
    /// The live video check proved the saved main stream path missing: `live_path` (the
    /// brand's default when `None`) replaces it.
    pub replaces_live_path: bool,
    /// The live video check proved the saved sub stream path missing, or found a sub stream
    /// where the saved path stands in for a missing one: `sub_path` (the brand's default
    /// when `None`) replaces it.
    pub replaces_sub_path: bool,
}

impl ProbedChannel {
    /// A channel with the brand's default stream paths.
    pub fn new(index: u32, name: impl Into<String>) -> Self {
        Self {
            index,
            onvif_source_token: None,
            name: name.into(),
            live_path: None,
            sub_path: None,
            replaces_live_path: false,
            replaces_sub_path: false,
        }
    }

    /// The same channel with an explicit main stream path.
    pub fn with_live_path(self, path: impl Into<String>) -> Self {
        Self {
            live_path: Some(path.into()),
            ..self
        }
    }

    /// The same channel with an explicit sub stream path.
    pub fn with_sub_path(self, path: impl Into<String>) -> Self {
        Self {
            sub_path: Some(path.into()),
            ..self
        }
    }

    /// The same channel with `replaces_live_path` and `replaces_sub_path` set as given.
    pub fn replacing_saved_paths(self, live: bool, sub: bool) -> Self {
        Self {
            replaces_live_path: live,
            replaces_sub_path: sub,
            ..self
        }
    }
}

/// What the probe learned about live video (RTSP) with the given credentials.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RtspStatus {
    /// The device described a stream to these credentials, signing in exactly as live view
    /// does, so live view will authenticate.
    Verified,
    /// The device rejected these credentials for live video.
    CredentialsRejected,
    /// The device asks for an RTSP sign-in live view can't answer (only Basic, MD5-sess or
    /// SHA-256 digest).
    UnsupportedAuth,
    /// The video port refused the connection or didn't answer.
    Unreachable,
    /// Not checked: the brand has no check, or checking could have counted toward a lockout.
    #[default]
    NotChecked,
}

/// Identity, channels and capability evidence of a device. Build it with
/// [`ProbeResult::new`]. No field ever holds a credential or a URL with credentials.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ProbeResult {
    pub kind: DeviceKind,
    /// The name the device reports for itself, cleaned for display.
    pub name: Option<String>,
    pub model: Option<String>,
    pub firmware: Option<String>,
    pub serial: Option<String>,
    pub channels: Vec<ProbedChannel>,
    pub capabilities: CapabilitySet,
    pub device_time: Option<DateTime<Utc>>,
    pub probed_at: DateTime<Utc>,
    /// Things to tell the person although the probe succeeded, as sentences for the UI.
    pub warnings: Vec<String>,
    /// Outcome of the live video check.
    pub rtsp: RtspStatus,
    /// A management call refused the credentials. Do not try the video port.
    pub management_refused: bool,
    /// The RTSP URI (no credentials) of the stream the live video check got described with
    /// these credentials, after the device asked for them. Video re-proves the password on it
    /// before it holds a password back that another stream refused (see
    /// `vms_media::note_proven`).
    pub verified_stream: Option<String>,
}

impl ProbeResult {
    /// An empty result: no channels, default capabilities, no warnings, RTSP not checked.
    pub fn new(kind: DeviceKind, probed_at: DateTime<Utc>) -> Self {
        Self {
            kind,
            name: None,
            model: None,
            firmware: None,
            serial: None,
            channels: Vec::new(),
            capabilities: CapabilitySet::default(),
            device_time: None,
            probed_at,
            warnings: Vec::new(),
            rtsp: RtspStatus::NotChecked,
            management_refused: false,
            verified_stream: None,
        }
    }

    /// The same result with one more channel.
    pub fn with_channel(mut self, channel: ProbedChannel) -> Self {
        self.channels.push(channel);
        self
    }

    /// Device clock minus local clock, used to correct recording times.
    pub fn clock_offset_ms(&self) -> Option<i64> {
        self.device_time
            .map(|t| (t - self.probed_at).num_milliseconds())
    }
}

pub trait VendorAdapter: Send + Sync {
    fn vendor(&self) -> Vendor;

    /// Identify the device, enumerate channels and record capability evidence.
    fn probe(&self, ctx: &DeviceContext) -> VmsResult<ProbeResult>;

    fn live_stream(
        &self,
        ctx: &DeviceContext,
        channel: &Channel,
        quality: StreamQuality,
    ) -> VmsResult<StreamDescriptor>;

    /// Recorded spans reported by the device inside `range`, sorted and clipped.
    fn search_recordings(
        &self,
        ctx: &DeviceContext,
        channel: &Channel,
        range: TimeRange,
    ) -> VmsResult<Vec<RecordingSpan>>;

    fn playback_stream(
        &self,
        ctx: &DeviceContext,
        channel: &Channel,
        range: TimeRange,
    ) -> VmsResult<StreamDescriptor>;

    /// Signs in to the device's web API with the context's password: the request a probe
    /// starts with and needs (`GET /ISAPI/System/deviceInfo` on Hikvision, `GET
    /// /cgi-bin/magicBox.cgi?action=getDeviceType` on Dahua), so an account that passed a
    /// connection check may make it. The password goes out at most once, like on every
    /// request. Tells a password the device no longer takes from a request this account may
    /// not make. Devices without a local web API fail with [`DeviceProblem::ApiUnavailable`]
    /// without contacting the device.
    fn sign_in(&self, ctx: &DeviceContext) -> VmsResult<()> {
        let _ = ctx;
        Err(VmsError::device(
            DeviceProblem::ApiUnavailable,
            "the device has no local web API",
        ))
    }

    /// Sets the device's clock to `now`, in the device's own time zone. On Hikvision this
    /// switches the clock to manual, so a recorder that followed an NTP server stops
    /// following it. Brands without it here fail with [`DeviceProblem::ApiUnavailable`]
    /// without contacting the device.
    fn set_clock(&self, ctx: &DeviceContext, now: chrono::DateTime<chrono::Utc>) -> VmsResult<()> {
        let _ = (ctx, now);
        Err(VmsError::device(
            DeviceProblem::ApiUnavailable,
            "this brand's clock can't be set from here",
        ))
    }

    /// Opens a line to the speaker of `channel` (see [`talk`]). Brands without it here fail
    /// with [`DeviceProblem::ApiUnavailable`] without contacting the device.
    fn talk(&self, ctx: &DeviceContext, channel: &Channel) -> VmsResult<talk::TalkLine> {
        let _ = (ctx, channel);
        Err(VmsError::device(
            DeviceProblem::ApiUnavailable,
            "devices of this brand can't be talked to from here",
        ))
    }

    /// Opens the device's stream of alarms as they happen (see [`alarms`]). The stream
    /// holds no credential and ends by itself after a while; open a new one to go on.
    /// Brands without it here fail with [`DeviceProblem::ApiUnavailable`] without
    /// contacting the device.
    fn alarms(&self, ctx: &DeviceContext) -> VmsResult<alarms::AlarmStream> {
        let _ = ctx;
        Err(VmsError::device(
            DeviceProblem::ApiUnavailable,
            "alarms of this brand can't be watched from here",
        ))
    }

    /// Restarts the device. It is away for a minute or two and records nothing meanwhile.
    /// Brands without it here fail with [`DeviceProblem::ApiUnavailable`] without contacting
    /// the device.
    fn reboot(&self, ctx: &DeviceContext) -> VmsResult<()> {
        let _ = ctx;
        Err(VmsError::device(
            DeviceProblem::ApiUnavailable,
            "this brand can't be restarted from here",
        ))
    }

    /// Starts (`start`) or stops the move `mv` of a PTZ camera. A started move goes on until
    /// it is stopped, so every start needs its stop. Brands without PTZ here fail with an
    /// unsupported-capability error without contacting the device.
    fn ptz(
        &self,
        ctx: &DeviceContext,
        channel: &Channel,
        mv: vms_domain::PtzMove,
        start: bool,
    ) -> VmsResult<()> {
        let _ = (ctx, channel, mv, start);
        Err(VmsError::unsupported(
            vms_domain::CapabilityKind::Ptz,
            "PTZ isn't available for this brand here",
        ))
    }

    fn ptz_presets(&self, _ctx: &DeviceContext, _channel: &Channel) -> VmsResult<Vec<PtzPreset>> {
        Err(VmsError::unsupported(
            CapabilityKind::Ptz,
            "PTZ presets are not available",
        ))
    }

    fn goto_ptz_preset(
        &self,
        _ctx: &DeviceContext,
        _channel: &Channel,
        _token: &str,
    ) -> VmsResult<()> {
        Err(VmsError::unsupported(
            CapabilityKind::Ptz,
            "PTZ presets are not available",
        ))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PtzPreset {
    pub token: String,
    pub name: String,
}

pub fn adapter_for(vendor: Vendor) -> Arc<dyn VendorAdapter> {
    match vendor {
        Vendor::EzvizCloud | Vendor::HikConnect => Arc::new(cloud::CloudAdapter(vendor)),
        Vendor::DahuaEasy4ip | Vendor::Imou => Arc::new(dahua_p2p::DahuaP2pAdapter(vendor)),
        Vendor::EzvizAccount | Vendor::HikConnectAccount => {
            Arc::new(account_video::AccountAdapter(vendor))
        }
        Vendor::Dahua => Arc::new(DahuaAdapter),
        Vendor::Hikvision => Arc::new(HikvisionAdapter),
        Vendor::Ezviz => Arc::new(EzvizAdapter),
        Vendor::GenericRtsp => Arc::new(GenericRtspAdapter),
        Vendor::Onvif => Arc::new(onvif::OnvifAdapter),
    }
}

/// Where video of `device` is played from: the device's own host and video port, or the
/// loopback port that leads to a device reached by serial number once it was contacted in
/// this process. `vms-media` keeps what it knows about a device's sign-in under this address.
pub fn media_endpoint(device: &Device) -> (String, u16) {
    if matches!(device.vendor, Vendor::DahuaEasy4ip | Vendor::Imou)
        && let Some(port) = p2p::local_rtsp_port(device)
    {
        return ("127.0.0.1".to_string(), port);
    }
    (device.host.clone(), device.rtsp_port)
}

/// Checks whether a direct device accepts a TCP connection on its video or management port.
/// Serial-only devices have no direct endpoint and return no observation.
pub fn device_reachable(device: &Device) -> Option<bool> {
    if device.vendor.uses_serial() {
        return None;
    }
    let timeout = Duration::from_secs(2);
    let reachable = |port| {
        port != 0
            && rtsp::RtspSession::new(&device.host, port, None, timeout)
                .connect()
                .is_ok()
    };
    Some(
        reachable(device.rtsp_port)
            || device.vendor != Vendor::GenericRtsp
                && device.http_port != device.rtsp_port
                && reachable(device.http_port),
    )
}

/// Time limit of one device request, and of the live video check of a probe.
pub const DEFAULT_HTTP_TIMEOUT: Duration = Duration::from_secs(8);

/// Sort, clip to `range` and merge touching spans of the same kind.
pub fn normalize_spans(mut spans: Vec<RecordingSpan>, range: TimeRange) -> Vec<RecordingSpan> {
    spans.retain_mut(|s| match s.range.intersect(&range) {
        Some(r) => {
            s.range = r;
            true
        }
        None => false,
    });
    spans.sort_by_key(|s| s.range.start);
    let mut out: Vec<RecordingSpan> = Vec::with_capacity(spans.len());
    for s in spans {
        match out.last_mut() {
            Some(last) if last.kind == s.kind && s.range.start <= last.range.end => {
                if s.range.end > last.range.end {
                    last.range = TimeRange {
                        start: last.range.start,
                        end: s.range.end,
                    };
                }
            }
            _ => out.push(s),
        }
    }
    out
}

/// The stream path saved for a channel: the live override for the main stream, the sub
/// override (else the live override) for the sub stream.
pub(crate) fn require_channel_override(channel: &Channel, quality: StreamQuality) -> Option<&str> {
    match quality {
        StreamQuality::Main => channel.live_path_override.as_deref(),
        StreamQuality::Sub => channel
            .sub_path_override
            .as_deref()
            .or(channel.live_path_override.as_deref()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_bracket_ipv6_hosts_once() {
        let http = HttpClient::default();
        let site = SiteId::new();
        for (host, web, video) in [
            (
                "192.168.1.64",
                "http://192.168.1.64:80",
                "rtsp://192.168.1.64:554",
            ),
            ("fe80::1", "http://[fe80::1]:80", "rtsp://[fe80::1]:554"),
            ("[fe80::1]", "http://[fe80::1]:80", "rtsp://[fe80::1]:554"),
            ("nvr.local", "http://nvr.local:80", "rtsp://nvr.local:554"),
        ] {
            let device = Device::new(site.clone(), "NVR", Vendor::Hikvision, host);
            let ctx = DeviceContext::new(&device, None, &http);
            assert_eq!(ctx.base_url(), web);
            assert_eq!(ctx.rtsp_base(), video);
        }
    }

    #[test]
    fn probe_result_builders() {
        let at = Utc::now();
        let mut r = ProbeResult::new(DeviceKind::Nvr, at)
            .with_channel(
                ProbedChannel::new(1, "Lobby")
                    .with_live_path("/a")
                    .with_sub_path("/b"),
            )
            .with_channel(ProbedChannel::new(2, "Gate").replacing_saved_paths(false, true));
        assert_eq!(r.rtsp, RtspStatus::NotChecked);
        assert_eq!(r.channels[0].live_path.as_deref(), Some("/a"));
        assert_eq!(r.channels[0].sub_path.as_deref(), Some("/b"));
        assert!(!r.channels[0].replaces_live_path && !r.channels[0].replaces_sub_path);
        assert_eq!(r.channels[1].live_path, None);
        assert!(!r.channels[1].replaces_live_path && r.channels[1].replaces_sub_path);
        assert_eq!(r.clock_offset_ms(), None);
        r.device_time = Some(at + chrono::Duration::milliseconds(1500));
        assert_eq!(r.clock_offset_ms(), Some(1500));
    }
}
