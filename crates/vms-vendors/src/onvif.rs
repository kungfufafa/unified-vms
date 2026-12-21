//! ONVIF Media 1 (Profile S), PTZ 2, PullPoint, and Profile G services.

use crate::*;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use roxmltree::{Document, Node};
use sha1::{Digest, Sha1};
use url::Url;

const DEVICE: &str = "http://www.onvif.org/ver10/device/wsdl";
const MEDIA: &str = "http://www.onvif.org/ver10/media/wsdl";
const PTZ: &str = "http://www.onvif.org/ver20/ptz/wsdl";
const EVENTS: &str = "http://www.onvif.org/ver10/events/wsdl";
const SEARCH: &str = "http://www.onvif.org/ver10/search/wsdl";
const REPLAY: &str = "http://www.onvif.org/ver10/replay/wsdl";
const SEARCH_PAGE_SIZE: usize = 64;
const INVALID_SEARCH_TOKEN: &str = "search token is no longer valid";
const NOTIFY: &str = "http://docs.oasis-open.org/wsn/b-2";
const SUBSCRIPTION: &str = "http://docs.oasis-open.org/wsn/bw-2/SubscriptionManager";
const ADDRESSING: &str = "http://www.w3.org/2005/08/addressing";
const WSSE: &str =
    "http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-wssecurity-secext-1.0.xsd";
const WSU: &str =
    "http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-wssecurity-utility-1.0.xsd";

pub struct OnvifAdapter;

#[derive(Clone)]
struct Camera {
    source: String,
    profiles: Vec<Profile>,
}

#[derive(Clone)]
struct Profile {
    token: String,
    source_configuration: Option<String>,
    name: String,
    pixels: u64,
    ptz: bool,
}

struct Services {
    media: String,
    ptz: Option<String>,
    events: Option<String>,
    search: Option<String>,
    replay: Option<String>,
}

fn children<'a, 'i>(node: Node<'a, 'i>, local: &'a str) -> impl Iterator<Item = Node<'a, 'i>> {
    node.children().filter(move |n| n.has_tag_name(local))
}

fn value<'a>(node: Node<'a, '_>, local: &str) -> Option<&'a str> {
    node.children()
        .find(|n| n.has_tag_name(local))
        .and_then(|n| n.text())
        .map(str::trim)
        .filter(|t| !t.is_empty())
}

fn descendant<'a, 'i>(node: Node<'a, 'i>, local: &str) -> Option<Node<'a, 'i>> {
    node.descendants().find(|n| n.has_tag_name(local))
}

fn protocol(message: &'static str) -> VmsError {
    VmsError::Protocol(format!("ONVIF: {message}"))
}

fn parse(body: &str) -> VmsResult<Document<'_>> {
    Document::parse(body).map_err(|_| protocol("invalid SOAP XML"))
}

fn digest(nonce: &[u8], created: &str, password: &str) -> String {
    let mut sha = Sha1::new();
    sha.update(nonce);
    sha.update(created.as_bytes());
    sha.update(password.as_bytes());
    STANDARD.encode(sha.finalize())
}

fn username_token(credential: &DeviceCredential, now: DateTime<Utc>) -> String {
    let nonce: [u8; 20] = rand::random();
    let created = now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let password = digest(&nonce, &created, credential.password.expose());
    let nonce = STANDARD.encode(nonce);
    let user = xml::escape(&credential.username);
    format!(
        r#"<wsse:Security s:mustUnderstand="1" xmlns:wsse="{WSSE}" xmlns:wsu="{WSU}">
<wsse:UsernameToken><wsse:Username>{user}</wsse:Username>
<wsse:Password Type="http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-username-token-profile-1.0#PasswordDigest">{password}</wsse:Password>
<wsse:Nonce EncodingType="http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-soap-message-security-1.0#Base64Binary">{nonce}</wsse:Nonce>
<wsu:Created>{created}</wsu:Created></wsse:UsernameToken></wsse:Security>"#
    )
}

struct Soap<'a> {
    http: &'a HttpClient,
    credential: Option<&'a DeviceCredential>,
    offset: i64,
}

impl<'a> Soap<'a> {
    fn new(ctx: &DeviceContext<'a>) -> Self {
        Self {
            http: ctx.http,
            credential: ctx.credential,
            offset: ctx.device.clock_offset_ms.unwrap_or_default(),
        }
    }

    fn call(
        &self,
        endpoint: &str,
        namespace: &str,
        action: &str,
        operation: &str,
        args: &str,
    ) -> VmsResult<String> {
        self.call_with_headers(endpoint, namespace, action, operation, args, "")
    }

    fn call_with_headers(
        &self,
        endpoint: &str,
        namespace: &str,
        action: &str,
        operation: &str,
        args: &str,
        extra_headers: &str,
    ) -> VmsResult<String> {
        let security = self.credential.map_or_else(String::new, |cred| {
            username_token(
                cred,
                Utc::now() + chrono::Duration::milliseconds(self.offset),
            )
        });
        let id = uuid::Uuid::new_v4();
        let to = xml::escape(endpoint);
        let envelope = format!(
            r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"
xmlns:a="{ADDRESSING}" xmlns:m="{namespace}"
xmlns:tt="http://www.onvif.org/ver10/schema">
<s:Header><a:Action>{action}</a:Action><a:To>{to}</a:To><a:MessageID>urn:uuid:{id}</a:MessageID>{security}{extra_headers}</s:Header>
<s:Body><m:{operation}>{args}</m:{operation}></s:Body></s:Envelope>"#
        );
        let response = self.http.soap(endpoint, action, &envelope)?;
        match response.status {
            401 => {
                return Err(VmsError::device(
                    DeviceProblem::CredentialsRejected { tries_left: None },
                    "ONVIF rejected the credentials",
                ));
            }
            403 => {
                return Err(VmsError::device(
                    DeviceProblem::AccessDenied,
                    "ONVIF operation denied",
                ));
            }
            404 | 405 => {
                return Err(VmsError::device(
                    DeviceProblem::ApiUnavailable,
                    "ONVIF service not found; check the web port and enable ONVIF on the device",
                ));
            }
            _ => {}
        }
        let doc = parse(&response.body)?;
        let body = descendant(doc.root(), "Body").ok_or_else(|| protocol("missing SOAP Body"))?;
        if let Some(fault) = descendant(body, "Fault") {
            if fault.descendants().filter_map(|n| n.text()).any(|t| {
                matches!(
                    t.trim().rsplit(':').next(),
                    Some("NotAuthorized" | "FailedAuthentication")
                )
            }) {
                return Err(VmsError::device(
                    DeviceProblem::CredentialsRejected { tries_left: None },
                    "ONVIF rejected the credentials",
                ));
            }
            if namespace == SEARCH
                && fault
                    .descendants()
                    .filter(|n| n.has_tag_name("Value"))
                    .any(|n| {
                        n.text()
                            .is_some_and(|t| t.trim().rsplit(':').next() == Some("InvalidToken"))
                    })
            {
                return Err(protocol(INVALID_SEARCH_TOKEN));
            }
            return Err(protocol("device returned a SOAP fault"));
        }
        if !(200..300).contains(&response.status) {
            return Err(protocol("unexpected HTTP status"));
        }
        Ok(response.body)
    }

    fn request(&self, endpoint: &str, ns: &str, op: &str, args: &str) -> VmsResult<String> {
        self.call(endpoint, ns, &format!("{ns}/{op}"), op, args)
    }
}

fn device_service(ctx: &DeviceContext) -> String {
    format!("{}/onvif/device_service", ctx.base_url())
}

fn read_device_time(ctx: &DeviceContext) -> VmsResult<Option<DateTime<Utc>>> {
    let soap = Soap {
        credential: None,
        ..Soap::new(ctx)
    };
    let body = match soap.request(&device_service(ctx), DEVICE, "GetSystemDateAndTime", "") {
        Ok(body) => body,
        Err(error)
            if matches!(
                error.device_problem(),
                DeviceProblem::CredentialsRejected { .. }
                    | DeviceProblem::AccessDenied
                    | DeviceProblem::ApiUnavailable
                    | DeviceProblem::Other
            ) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    let doc = parse(&body)?;
    Ok(descendant(doc.root(), "UTCDateTime").and_then(|utc| {
        let date = children(utc, "Date").next()?;
        let time = children(utc, "Time").next()?;
        let number = |node, key| value(node, key)?.parse::<u32>().ok();
        chrono::NaiveDate::from_ymd_opt(
            value(date, "Year")?.parse().ok()?,
            number(date, "Month")?,
            number(date, "Day")?,
        )?
        .and_hms_opt(
            number(time, "Hour")?,
            number(time, "Minute")?,
            number(time, "Second")?,
        )
        .map(|t| t.and_utc())
    }))
}

// Service addresses are supplied by the device, but credentials stay on the configured
// origin, including for a pull-point with a unique path or query.
fn service_url(base: &str, advertised: &str) -> VmsResult<String> {
    let base = Url::parse(base).map_err(|_| protocol("invalid device address"))?;
    let url = base
        .join(advertised)
        .map_err(|_| protocol("invalid service address"))?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(protocol("invalid service address"));
    }
    let origin = &base[..url::Position::BeforePath];
    let path = &url[url::Position::BeforePath..];
    Ok(format!("{origin}{path}"))
}

fn services(ctx: &DeviceContext) -> VmsResult<Services> {
    let endpoint = device_service(ctx);
    let soap = Soap::new(ctx);
    let body = soap.request(
        &endpoint,
        DEVICE,
        "GetCapabilities",
        "<m:Category>All</m:Category>",
    )?;
    let doc = parse(&body)?;
    let caps =
        descendant(doc.root(), "Capabilities").ok_or_else(|| protocol("no device capabilities"))?;
    let find = |name| {
        descendant(caps, name)
            .and_then(|n| value(n, "XAddr").or_else(|| n.attribute("XAddr")))
            .map(|addr| service_url(&endpoint, addr))
            .transpose()
    };
    let mut found = Services {
        media: find("Media")?.ok_or_else(|| protocol("no ONVIF Media service"))?,
        ptz: find("PTZ")?,
        events: find("Events")?,
        search: find("Search")?,
        replay: find("Replay")?,
    };
    if found.search.is_none() || found.replay.is_none() {
        // Some Profile G devices only advertise their extensions via GetServices.
        if let Ok(body) = soap.request(
            &endpoint,
            DEVICE,
            "GetServices",
            "<m:IncludeCapability>false</m:IncludeCapability>",
        ) && let Ok(doc) = parse(&body)
        {
            for svc in doc.descendants().filter(|n| n.has_tag_name("Service")) {
                let slot = match value(svc, "Namespace") {
                    Some(SEARCH) => &mut found.search,
                    Some(REPLAY) => &mut found.replay,
                    _ => continue,
                };
                if slot.is_none()
                    && let Some(addr) = value(svc, "XAddr")
                {
                    *slot = Some(service_url(&endpoint, addr)?);
                }
            }
        }
    }
    Ok(found)
}

fn cameras(body: &str) -> VmsResult<Vec<Camera>> {
    let doc = parse(body)?;
    let mut sources = std::collections::BTreeMap::<String, Vec<Profile>>::new();
    for p in doc.descendants().filter(|n| n.has_tag_name("Profiles")) {
        let Some(token) = p.attribute("token").filter(|t| !t.is_empty()) else {
            continue;
        };
        let Some(configuration) = children(p, "VideoSourceConfiguration").next() else {
            continue;
        };
        let Some(source) = value(configuration, "SourceToken") else {
            continue;
        };
        let size = children(p, "VideoEncoderConfiguration")
            .next()
            .and_then(|n| descendant(n, "Resolution"));
        let dim = |key| {
            size.and_then(|s| value(s, key))
                .and_then(|n| n.parse::<u32>().ok())
                .unwrap_or_default()
        };
        sources
            .entry(source.to_string())
            .or_default()
            .push(Profile {
                token: token.to_string(),
                source_configuration: configuration.attribute("token").map(str::to_owned),
                name: value(p, "Name").unwrap_or(token).to_string(),
                pixels: u64::from(dim("Width")) * u64::from(dim("Height")),
                ptz: children(p, "PTZConfiguration").next().is_some(),
            });
    }
    if sources.is_empty() {
        return Err(protocol("no video profiles"));
    }
    Ok(sources
        .into_iter()
        .map(|(source, mut profiles)| {
            profiles.sort_by(|a, b| b.pixels.cmp(&a.pixels).then_with(|| a.token.cmp(&b.token)));
            Camera { source, profiles }
        })
        .collect())
}

fn get_cameras(ctx: &DeviceContext, svc: &Services) -> VmsResult<Vec<Camera>> {
    cameras(&Soap::new(ctx).request(&svc.media, MEDIA, "GetProfiles", "")?)
}

fn camera<'a>(cameras: &'a [Camera], channel: &Channel) -> VmsResult<&'a Camera> {
    let token = channel
        .onvif_source_token
        .as_deref()
        .ok_or_else(|| protocol("channel is not bound to a video source; reprobe the device"))?;
    cameras
        .iter()
        .find(|camera| camera.source == token)
        .ok_or_else(|| protocol("video source not found"))
}

fn stream_uri(ctx: &DeviceContext, body: &str) -> VmsResult<String> {
    let doc = parse(body)?;
    let uri = descendant(doc.root(), "Uri")
        .and_then(|n| n.text())
        .ok_or_else(|| protocol("missing stream URI"))?;
    let url = Url::parse(uri.trim()).map_err(|_| protocol("invalid stream URI"))?;
    if url.scheme() != "rtsp" || url.host().is_none() || url.fragment().is_some() {
        return Err(protocol("invalid RTSP stream URI"));
    }
    // Strip userinfo and don't forward the device's saved credentials to an advertised host.
    let host = host_for_url(&ctx.device.host);
    let port = if ctx.device.rtsp_port == 554 {
        url.port().unwrap_or(554)
    } else {
        ctx.device.rtsp_port
    };
    let path = &url[url::Position::BeforePath..];
    Ok(format!("rtsp://{host}:{port}{path}"))
}

fn get_stream(ctx: &DeviceContext, svc: &Services, profile: &Profile) -> VmsResult<String> {
    let token = xml::escape(&profile.token);
    let body = Soap::new(ctx).request(&svc.media, MEDIA, "GetStreamUri",
        &format!("<m:StreamSetup><tt:Stream>RTP-Unicast</tt:Stream><tt:Transport><tt:Protocol>RTSP</tt:Protocol></tt:Transport></m:StreamSetup><m:ProfileToken>{token}</m:ProfileToken>"))?;
    stream_uri(ctx, &body)
}

fn ptz_request(ctx: &DeviceContext, channel: &Channel, op: &str, tail: &str) -> VmsResult<String> {
    let svc = services(ctx)?;
    let endpoint = svc
        .ptz
        .as_deref()
        .ok_or_else(|| VmsError::unsupported(CapabilityKind::Ptz, "no ONVIF PTZ service"))?;
    let cams = get_cameras(ctx, &svc)?;
    let profile = camera(&cams, channel)?
        .profiles
        .iter()
        .find(|p| p.ptz)
        .ok_or_else(|| {
            VmsError::unsupported(CapabilityKind::Ptz, "this camera has no PTZ profile")
        })?;
    let token = xml::escape(&profile.token);
    Soap::new(ctx).request(
        endpoint,
        PTZ,
        op,
        &format!("<m:ProfileToken>{token}</m:ProfileToken>{tail}"),
    )
}

impl VendorAdapter for OnvifAdapter {
    fn vendor(&self) -> Vendor {
        Vendor::Onvif
    }

    fn sign_in(&self, ctx: &DeviceContext) -> VmsResult<()> {
        Soap::new(ctx).request(&device_service(ctx), DEVICE, "GetDeviceInformation", "")?;
        Ok(())
    }

    fn probe(&self, ctx: &DeviceContext) -> VmsResult<ProbeResult> {
        let started = Utc::now();
        let device_time = read_device_time(ctx)?;
        let now = started + (Utc::now() - started) / 2;
        let mut result = ProbeResult::new(DeviceKind::IpCamera, now);
        result.device_time = device_time;
        let mut device = ctx.device.clone();
        device.clock_offset_ms = result.clock_offset_ms().or(device.clock_offset_ms);
        let ctx =
            &DeviceContext::new(&device, ctx.credential, ctx.http).with_channels(ctx.channels);
        let body =
            Soap::new(ctx).request(&device_service(ctx), DEVICE, "GetDeviceInformation", "")?;
        let doc = parse(&body)?;
        if let Some(info) = descendant(doc.root(), "GetDeviceInformationResponse") {
            result.model = value(info, "Model").map(str::to_owned);
            result.firmware = value(info, "FirmwareVersion").map(str::to_owned);
            result.serial = value(info, "SerialNumber").map(str::to_owned);
        }
        let svc = services(ctx)?;
        let cams = get_cameras(ctx, &svc)?;
        get_stream(ctx, &svc, &cams[0].profiles[0])?;
        result.channels = cams
            .iter()
            .zip(1..)
            .map(|(c, i)| ProbedChannel {
                onvif_source_token: Some(c.source.clone()),
                ..ProbedChannel::new(i, &c.profiles[0].name)
            })
            .collect();
        result.capabilities = CapabilitySet::new(
            CapabilityKind::ALL
                .into_iter()
                .map(|kind| {
                    let offered = match kind {
                        CapabilityKind::LiveView => true,
                        CapabilityKind::SubStream => cams.iter().any(|c| c.profiles.len() > 1),
                        CapabilityKind::Ptz => {
                            svc.ptz.is_some()
                                && cams.iter().any(|c| c.profiles.iter().any(|p| p.ptz))
                        }
                        CapabilityKind::Events => svc.events.is_some(),
                        CapabilityKind::RecordingSearch => svc.search.is_some(),
                        CapabilityKind::Replay | CapabilityKind::Export => {
                            svc.search.is_some() && svc.replay.is_some()
                        }
                        CapabilityKind::Audio => false,
                    };
                    let status = if offered {
                        CapabilityStatus::Partial
                    } else {
                        CapabilityStatus::Unsupported
                    };
                    CapabilityRecord::new(
                        kind,
                        status,
                        if offered {
                            "ONVIF service reported by device"
                        } else {
                            "ONVIF capability not reported"
                        },
                        now,
                    )
                })
                .collect(),
        );
        Ok(result)
    }

    fn live_stream(
        &self,
        ctx: &DeviceContext,
        channel: &Channel,
        quality: StreamQuality,
    ) -> VmsResult<StreamDescriptor> {
        let svc = services(ctx)?;
        let cams = get_cameras(ctx, &svc)?;
        let profiles = &camera(&cams, channel)?.profiles;
        let (profile, quality) = match (quality, profiles.len()) {
            (StreamQuality::Sub, n) if n > 1 => (&profiles[n - 1], StreamQuality::Sub),
            _ => (&profiles[0], StreamQuality::Main),
        };
        Ok(StreamDescriptor::new(
            get_stream(ctx, &svc, profile)?,
            ctx.credential,
            quality,
        ))
    }

    fn ptz(
        &self,
        ctx: &DeviceContext,
        channel: &Channel,
        mv: PtzMove,
        start: bool,
    ) -> VmsResult<()> {
        if start && !mv.is_still() {
            let mut velocity = String::new();
            if mv.pan != 0 || mv.tilt != 0 {
                velocity.push_str(&format!(r#"<tt:PanTilt x="{}" y="{}"/>"#, mv.pan, mv.tilt));
            }
            if mv.zoom != 0 {
                velocity.push_str(&format!(r#"<tt:Zoom x="{}"/>"#, mv.zoom));
            }
            ptz_request(
                ctx,
                channel,
                "ContinuousMove",
                &format!("<m:Velocity>{velocity}</m:Velocity><m:Timeout>PT2S</m:Timeout>"),
            )?;
        } else {
            ptz_request(
                ctx,
                channel,
                "Stop",
                "<m:PanTilt>true</m:PanTilt><m:Zoom>true</m:Zoom>",
            )?;
        }
        Ok(())
    }

    fn ptz_presets(&self, ctx: &DeviceContext, channel: &Channel) -> VmsResult<Vec<PtzPreset>> {
        let body = ptz_request(ctx, channel, "GetPresets", "")?;
        let doc = parse(&body)?;
        Ok(doc
            .descendants()
            .filter(|n| n.has_tag_name("Preset"))
            .filter_map(|p| {
                let token = p.attribute("token")?;
                Some(PtzPreset {
                    token: token.to_owned(),
                    name: value(p, "Name").unwrap_or(token).to_owned(),
                })
            })
            .collect())
    }

    fn goto_ptz_preset(
        &self,
        ctx: &DeviceContext,
        channel: &Channel,
        token: &str,
    ) -> VmsResult<()> {
        ptz_request(
            ctx,
            channel,
            "GotoPreset",
            &format!("<m:PresetToken>{}</m:PresetToken>", xml::escape(token)),
        )?;
        Ok(())
    }

    fn alarms(&self, ctx: &DeviceContext) -> VmsResult<alarms::AlarmStream> {
        let svc = services(ctx)?;
        let endpoint = svc.events.as_deref().ok_or_else(|| {
            VmsError::unsupported(CapabilityKind::Events, "no ONVIF events service")
        })?;
        let cameras = get_cameras(ctx, &svc)?;
        let sources = ctx
            .channels
            .iter()
            .filter_map(|c| {
                let camera = camera(&cameras, c).ok()?;
                Some(AlarmSource {
                    index: c.index,
                    token: camera.source.clone(),
                    configurations: camera
                        .profiles
                        .iter()
                        .filter_map(|p| p.source_configuration.clone())
                        .collect(),
                })
            })
            .collect::<Vec<_>>();
        let soap = Soap::new(ctx);
        let body = soap.call(
            endpoint,
            EVENTS,
            &format!("{EVENTS}/EventPortType/CreatePullPointSubscriptionRequest"),
            "CreatePullPointSubscription",
            "<m:InitialTerminationTime>PT60S</m:InitialTerminationTime>",
        )?;
        let doc = parse(&body)?;
        let reference = descendant(doc.root(), "SubscriptionReference")
            .ok_or_else(|| protocol("missing PullPoint reference"))?;
        let addr =
            value(reference, "Address").ok_or_else(|| protocol("missing PullPoint address"))?;
        let pull = service_url(endpoint, addr)?;
        let headers = reference_headers(reference, &body)?;
        let mut subscription = PullPoint {
            endpoint: pull,
            headers,
            http: ctx.http.clone(),
            credential: ctx.credential.cloned(),
            offset: soap.offset,
            renew_at: renewal_time(&doc),
        };
        Ok(alarms::AlarmStream::pull(move || {
            subscription.poll(&sources)
        }))
    }

    fn search_recordings(
        &self,
        ctx: &DeviceContext,
        channel: &Channel,
        range: TimeRange,
    ) -> VmsResult<Vec<RecordingSpan>> {
        let svc = services(ctx)?;
        Ok(recording_segments(ctx, &svc, channel, range)?
            .into_iter()
            .map(|(_, range)| RecordingSpan {
                range,
                kind: RecordingKind::Other,
            })
            .collect())
    }

    fn playback_stream(
        &self,
        ctx: &DeviceContext,
        channel: &Channel,
        range: TimeRange,
    ) -> VmsResult<StreamDescriptor> {
        let svc = services(ctx)?;
        let endpoint = svc.replay.as_deref().ok_or_else(|| {
            VmsError::unsupported(CapabilityKind::Replay, "no ONVIF Replay service")
        })?;
        let found = recording_segments(ctx, &svc, channel, range)?
            .into_iter()
            .find(|(_, span)| *span == range)
            .ok_or(VmsError::RecordingGap {
                requested: range.start,
                nearest: None,
            })?;
        let token = xml::escape(&found.0);
        let body = Soap::new(ctx).request(endpoint, REPLAY, "GetReplayUri",
            &format!("<m:StreamSetup><tt:Stream>RTP-Unicast</tt:Stream><tt:Transport><tt:Protocol>RTSP</tt:Protocol></tt:Transport></m:StreamSetup><m:RecordingToken>{token}</m:RecordingToken>"))?;
        let mut stream =
            StreamDescriptor::new(stream_uri(ctx, &body)?, ctx.credential, StreamQuality::Main);
        stream.range = Some(range);
        stream.onvif_replay = true;
        Ok(stream)
    }
}

struct PullPoint {
    endpoint: String,
    headers: String,
    http: HttpClient,
    credential: Option<DeviceCredential>,
    offset: i64,
    renew_at: std::time::Instant,
}

impl PullPoint {
    fn call(
        &self,
        namespace: &str,
        action: &str,
        operation: &str,
        args: &str,
    ) -> VmsResult<String> {
        Soap {
            http: &self.http,
            credential: self.credential.as_ref(),
            offset: self.offset,
        }
        .call_with_headers(
            &self.endpoint,
            namespace,
            action,
            operation,
            args,
            &self.headers,
        )
    }

    fn poll(&mut self, sources: &[AlarmSource]) -> VmsResult<Vec<AlarmEvent>> {
        if std::time::Instant::now() >= self.renew_at {
            let response = self.call(
                NOTIFY,
                &format!("{SUBSCRIPTION}/RenewRequest"),
                "Renew",
                "<m:TerminationTime>PT60S</m:TerminationTime>",
            )?;
            self.renew_at = renewal_time(&parse(&response)?);
        }
        let body = self.call(
            EVENTS,
            &format!("{EVENTS}/PullPointSubscription/PullMessagesRequest"),
            "PullMessages",
            "<m:Timeout>PT3S</m:Timeout><m:MessageLimit>32</m:MessageLimit>",
        )?;
        alarms_from(&body, sources)
    }
}

impl Drop for PullPoint {
    fn drop(&mut self) {
        let _ = self.call(
            NOTIFY,
            &format!("{SUBSCRIPTION}/UnsubscribeRequest"),
            "Unsubscribe",
            "",
        );
    }
}

fn renewal_time(doc: &Document<'_>) -> std::time::Instant {
    let absolute = |name| {
        descendant(doc.root(), name)
            .and_then(|n| n.text())
            .and_then(|time| DateTime::parse_from_rfc3339(time).ok())
    };
    let lifetime = absolute("TerminationTime")
        .zip(absolute("CurrentTime"))
        .and_then(|(end, start)| (end - start).to_std().ok())
        .unwrap_or(Duration::from_secs(60));
    std::time::Instant::now()
        + lifetime
            .saturating_sub(Duration::from_secs(5))
            .min(Duration::from_secs(55))
}

fn reference_headers(reference: Node<'_, '_>, xml: &str) -> VmsResult<String> {
    let mut headers = String::new();
    if let Some(parameters) = children(reference, "ReferenceParameters").next() {
        for parameter in parameters.children().filter(Node::is_element) {
            write_parameter(parameter, xml, &mut headers, 0)?;
        }
    }
    Ok(headers)
}

fn write_parameter(node: Node<'_, '_>, xml: &str, out: &mut String, depth: usize) -> VmsResult<()> {
    use std::fmt::Write as _;
    let escape_attr = |value: &str| {
        xml::escape(value)
            .replace('"', "&quot;")
            .replace('\t', "&#9;")
            .replace('\n', "&#10;")
            .replace('\r', "&#13;")
    };
    if depth >= 32 {
        return Err(protocol(
            "PullPoint reference parameter is nested too deeply",
        ));
    }
    let root = depth == 0;
    if let Some(text) = node.text().filter(|_| node.is_text()) {
        out.push_str(&xml::escape(text));
    } else if node.is_element() {
        let name = xml[node.range()][1..]
            .split(|c: char| c.is_whitespace() || matches!(c, '/' | '>'))
            .next()
            .unwrap_or_default();
        let _ = write!(out, "<{name}");
        for ns in node.namespaces().filter(|ns| ns.name() != Some("xml")) {
            if root
                || node
                    .parent_element()
                    .and_then(|p| p.lookup_namespace_uri(ns.name()))
                    != Some(ns.uri())
            {
                let uri = escape_attr(ns.uri());
                if let Some(prefix) = ns.name() {
                    let _ = write!(out, " xmlns:{prefix}=\"{uri}\"");
                } else {
                    let _ = write!(out, " xmlns=\"{uri}\"");
                }
            }
        }
        if root {
            let mut p = "onvif-wsa".to_string();
            while node.lookup_namespace_uri(Some(&p)).is_some() {
                p.push('-');
            }
            let _ = write!(
                out,
                " xmlns:{p}=\"{ADDRESSING}\" {p}:IsReferenceParameter=\"true\""
            );
        }
        for attr in node.attributes() {
            if root && attr.namespace() == Some(ADDRESSING) && attr.name() == "IsReferenceParameter"
            {
                continue;
            }
            let _ = write!(
                out,
                " {}=\"{}\"",
                &xml[attr.range_qname()],
                escape_attr(attr.value())
            );
        }
        out.push('>');
        for child in node.children() {
            write_parameter(child, xml, out, depth + 1)?;
        }
        let _ = write!(out, "</{name}>");
    }
    Ok(())
}

struct AlarmSource {
    index: u32,
    token: String,
    configurations: Vec<String>,
}

fn alarms_from(body: &str, sources: &[AlarmSource]) -> VmsResult<Vec<AlarmEvent>> {
    let doc = parse(body)?;
    Ok(doc
        .descendants()
        .filter(|n| n.has_tag_name("NotificationMessage"))
        .filter_map(|n| {
            let topic = value(n, "Topic")?;
            let leaf = topic
                .rsplit('/')
                .next()?
                .rsplit(':')
                .next()?
                .to_ascii_lowercase();
            let kind = match leaf.as_str() {
                "motion" | "motionalarm" => AlarmKind::Motion,
                "crossed" | "linecrossing" => AlarmKind::LineCrossing,
                "fielddetector" | "intrusion" => AlarmKind::Intrusion,
                "tamper" | "tamperdetector" => AlarmKind::Tamper,
                "input" | "digitalinput" => AlarmKind::AlarmInput,
                "videoloss" => AlarmKind::VideoLoss,
                _ => return None,
            };
            let msg = n
                .descendants()
                .find(|n| n.has_tag_name("Message") && children(*n, "Data").next().is_some())?;
            if matches!(
                msg.attribute("PropertyOperation"),
                Some("Initialized" | "Deleted")
            ) {
                return None;
            }
            let data = children(msg, "Data").next()?;
            if !children(data, "SimpleItem").any(|i| {
                matches!(
                    i.attribute("Name"),
                    Some(
                        "IsMotion"
                            | "State"
                            | "LogicalState"
                            | "IsTamper"
                            | "IsVideoLoss"
                            | "IsInside"
                            | "IsCrossed"
                    )
                ) && matches!(i.attribute("Value"), Some("true" | "1"))
            }) {
                return None;
            }
            let source = children(msg, "Source").next()?;
            let token = |name| {
                children(source, "SimpleItem")
                    .find(|i| i.attribute("Name") == Some(name))
                    .and_then(|i| i.attribute("Value"))
            };
            let matched = if let Some(token) = token("VideoSourceToken") {
                sources.iter().find(|s| s.token == token)?
            } else {
                let token = token("VideoSourceConfigurationToken")?;
                sources
                    .iter()
                    .find(|s| s.configurations.iter().any(|c| c == token))?
            };
            Some(AlarmEvent {
                channel: matched.index,
                kind,
            })
        })
        .collect())
}

struct Recording {
    token: String,
    tracks: Vec<String>,
}

fn search_pages(
    soap: &Soap,
    endpoint: &str,
    operation: &str,
    arg: &str,
    item: &str,
    mut collect: impl FnMut(Node<'_, '_>),
) -> VmsResult<bool> {
    let args = format!(
        "{arg}<m:MinResults>1</m:MinResults><m:MaxResults>{SEARCH_PAGE_SIZE}</m:MaxResults><m:WaitTime>PT1S</m:WaitTime>"
    );
    let mut completed = false;
    for _ in 0..12 {
        let body = match soap.request(endpoint, SEARCH, operation, &args) {
            Err(e) if completed && e == protocol(INVALID_SEARCH_TOKEN) => return Ok(true),
            result => result?,
        };
        let doc = parse(&body)?;
        let list = descendant(doc.root(), "ResultList")
            .ok_or_else(|| protocol("missing recording search results"))?;
        let count = children(list, item).inspect(|&n| collect(n)).count();
        completed = value(list, "SearchState") == Some("Completed");
        if completed && count < SEARCH_PAGE_SIZE {
            return Ok(true);
        }
    }
    Ok(false)
}

fn recording_segments(
    ctx: &DeviceContext,
    svc: &Services,
    channel: &Channel,
    range: TimeRange,
) -> VmsResult<Vec<(String, TimeRange)>> {
    let recordings = recordings(ctx, svc, channel)?;
    if recordings.is_empty() {
        return Ok(Vec::new());
    }
    let endpoint = svc.search.as_deref().ok_or_else(|| {
        VmsError::unsupported(CapabilityKind::RecordingSearch, "no ONVIF Search service")
    })?;
    let soap = Soap::new(ctx);
    let scope: String = recordings
        .iter()
        .map(|r| {
            format!(
                "<tt:IncludedRecordings>{}</tt:IncludedRecordings>",
                xml::escape(&r.token)
            )
        })
        .collect();
    let body = soap.request(endpoint, SEARCH, "FindEvents", &format!(
        "<m:StartPoint>{}</m:StartPoint><m:EndPoint>{}</m:EndPoint><m:Scope>{scope}</m:Scope><m:SearchFilter><TopicExpression xmlns=\"http://docs.oasis-open.org/wsn/b-2\" xmlns:tns1=\"http://www.onvif.org/ver10/topics\" Dialect=\"http://www.onvif.org/ver10/tev/topicExpression/ConcreteSet\">tns1:RecordingHistory/Track/State</TopicExpression></m:SearchFilter><m:IncludeStartState>true</m:IncludeStartState><m:KeepAliveTime>PT10S</m:KeepAliveTime>",
        range.start.to_rfc3339(), range.end.to_rfc3339(),
    ))?;
    let doc = parse(&body)?;
    let token = descendant(doc.root(), "SearchToken")
        .and_then(|n| n.text())
        .ok_or_else(|| protocol("missing recording event search token"))?;
    let arg = format!("<m:SearchToken>{}</m:SearchToken>", xml::escape(token));
    let mut events = Vec::new();
    let result = search_pages(
        &soap,
        endpoint,
        "GetEventSearchResults",
        &arg,
        "Result",
        |n| {
            events.extend(track_state(n));
        },
    );
    let _ = soap.request(endpoint, SEARCH, "EndSearch", &arg);
    if !result? {
        return Err(protocol("recording event search did not complete"));
    }
    Ok(track_segments(&recordings, events, range))
}

type TrackState = (String, String, DateTime<Utc>, bool);

fn track_state(n: Node<'_, '_>) -> Option<TrackState> {
    let event = children(n, "Event").next()?;
    let topic = value(event, "Topic")?.rsplit(':').next()?;
    if topic != "RecordingHistory/Track/State" {
        return None;
    }
    let message = descendant(event, "Data")?;
    let present = children(message, "SimpleItem")
        .find(|item| item.attribute("Name") == Some("IsDataPresent"))?;
    let present = match present.attribute("Value")? {
        "true" | "1" => true,
        "false" | "0" => false,
        _ => return None,
    };
    Some((
        value(n, "RecordingToken")?.to_owned(),
        value(n, "TrackToken")?.to_owned(),
        DateTime::parse_from_rfc3339(value(n, "Time")?)
            .ok()?
            .with_timezone(&Utc),
        present,
    ))
}

fn track_segments(
    recordings: &[Recording],
    mut events: Vec<TrackState>,
    range: TimeRange,
) -> Vec<(String, TimeRange)> {
    events.sort_by_key(|event| event.2);
    let mut segments = Vec::new();
    for recording in recordings {
        let mut observed = Vec::new();
        for track in &recording.tracks {
            let mut start = None;
            for (_, _, at, present) in events
                .iter()
                .filter(|(r, t, _, _)| r == &recording.token && t == track)
            {
                if *present {
                    start.get_or_insert(*at);
                } else if let Some(from) = start.take()
                    && let Ok(range) = TimeRange::new(from, *at)
                {
                    observed.push(RecordingSpan {
                        range,
                        kind: RecordingKind::Other,
                    });
                }
            }
            if let Some(from) = start
                && let Ok(range) = TimeRange::new(from, range.end)
            {
                observed.push(RecordingSpan {
                    range,
                    kind: RecordingKind::Other,
                });
            }
        }
        segments.extend(
            normalize_spans(observed, range)
                .into_iter()
                .map(|span| (recording.token.clone(), span.range)),
        );
    }
    segments.sort_by_key(|(_, range)| (range.start, range.end));
    segments
}

fn recordings(ctx: &DeviceContext, svc: &Services, channel: &Channel) -> VmsResult<Vec<Recording>> {
    let endpoint = svc.search.as_deref().ok_or_else(|| {
        VmsError::unsupported(CapabilityKind::RecordingSearch, "no ONVIF Search service")
    })?;
    let cams = get_cameras(ctx, svc)?;
    let source = &camera(&cams, channel)?.source;
    let soap = Soap::new(ctx);
    let body = soap.request(
        endpoint,
        SEARCH,
        "FindRecordings",
        "<m:Scope/><m:KeepAliveTime>PT30S</m:KeepAliveTime>",
    )?;
    let doc = parse(&body)?;
    let token = descendant(doc.root(), "SearchToken")
        .and_then(|n| n.text())
        .ok_or_else(|| protocol("missing recording search token"))?;
    let arg = format!("<m:SearchToken>{}</m:SearchToken>", xml::escape(token));
    let mut matches = Vec::new();
    let collected = search_pages(
        &soap,
        endpoint,
        "GetRecordingSearchResults",
        &arg,
        "RecordingInformation",
        |n| {
            let recorded_source = children(n, "Source").next().and_then(|s| {
                value(s, "VideoSourceToken")
                    .or_else(|| {
                        children(s, "Extension")
                            .next()
                            .and_then(|ext| value(ext, "VideoSourceToken"))
                    })
                    .or_else(|| value(s, "SourceId"))
            });
            if recorded_source != Some(source) {
                return;
            }
            let Some(token) = value(n, "RecordingToken") else {
                return;
            };
            let tracks: Vec<_> = children(n, "Track")
                .filter(|track| value(*track, "TrackType") == Some("Video"))
                .filter_map(|track| value(track, "TrackToken").map(str::to_owned))
                .collect();
            if !tracks.is_empty()
                && !matches
                    .iter()
                    .any(|recording: &Recording| recording.token == token)
            {
                matches.push(Recording {
                    token: token.to_owned(),
                    tracks,
                });
            }
        },
    );
    let _ = soap.request(endpoint, SEARCH, "EndSearch", &arg);
    collected.map(|_| matches)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_drains_a_full_completed_page_before_using_results() {
        use crate::test_support::{FakeDevice, Reply};
        use std::sync::atomic::{AtomicUsize, Ordering};

        for terminal_fault in [false, true] {
            let page = AtomicUsize::new(0);
            let mock = FakeDevice::http(move |_| match page.fetch_add(1, Ordering::Relaxed) {
                0 => Reply::ok(&format!(
                    "<Envelope><Body><ResultList><SearchState>Completed</SearchState>{}</ResultList></Body></Envelope>",
                    "<Result><State>start</State></Result>".repeat(SEARCH_PAGE_SIZE),
                )),
                1 if terminal_fault => Reply::ok(
                    "<Envelope><Body><Fault><Code><Subcode><Value>ter:InvalidToken</Value></Subcode></Code></Fault></Body></Envelope>",
                ),
                1 => Reply::ok(
                    "<Envelope><Body><ResultList><SearchState>Completed</SearchState><Result><State>stop</State></Result></ResultList></Body></Envelope>",
                ),
                _ => panic!("unexpected search request"),
            });
            let mut device = Device::new(SiteId::new(), "Recorder", Vendor::Onvif, "127.0.0.1");
            device.http_port = mock.port;
            let http = HttpClient::default();
            let ctx = DeviceContext::new(&device, None, &http);
            let mut states = Vec::new();
            assert!(
                search_pages(
                    &Soap::new(&ctx),
                    &ctx.base_url(),
                    "GetEventSearchResults",
                    "<m:SearchToken>events</m:SearchToken>",
                    "Result",
                    |n| states.push(value(n, "State").unwrap().to_string()),
                )
                .unwrap()
            );
            assert_eq!(
                states.len(),
                SEARCH_PAGE_SIZE + usize::from(!terminal_fault)
            );
            assert_eq!(
                states.last().unwrap(),
                if terminal_fault { "start" } else { "stop" }
            );
            assert_eq!(mock.seen().len(), 2);
        }
    }

    #[test]
    fn username_token_digest_uses_raw_nonce() {
        assert_eq!(
            digest(b"nonce", "2025-01-02T03:04:05Z", "password"),
            "h9sNiHvNsD+z+8lLTk1I5/0/DTA="
        );
    }

    #[test]
    fn media_profiles_group_by_source_and_rank_by_resolution() {
        let body = r#"<r xmlns:m="media" xmlns:t="schema"><m:Profiles token="sub">
<t:VideoSourceConfiguration><t:SourceToken>A</t:SourceToken></t:VideoSourceConfiguration>
<t:VideoEncoderConfiguration><t:Resolution><t:Width>320</t:Width><t:Height>240</t:Height></t:Resolution></t:VideoEncoderConfiguration>
</m:Profiles><m:Profiles token="main"><t:Name>Front &amp; Yard</t:Name>
<t:VideoSourceConfiguration><t:SourceToken>A</t:SourceToken></t:VideoSourceConfiguration>
<t:VideoEncoderConfiguration><t:Resolution><t:Width>1920</t:Width><t:Height>1080</t:Height></t:Resolution></t:VideoEncoderConfiguration>
<t:PTZConfiguration/></m:Profiles></r>"#;
        let cams = cameras(body).unwrap();
        assert_eq!(cams.len(), 1);
        assert_eq!(cams[0].profiles[0].name, "Front & Yard");
        assert!(cams[0].profiles[0].ptz);
        assert_eq!(cams[0].profiles[1].token, "sub");
        let mut channel = Channel::new(DeviceId::new(), 1, "Front").unwrap();
        assert!(camera(&cams, &channel).is_err());
        channel.onvif_source_token = Some("missing".into());
        assert!(camera(&cams, &channel).is_err());
        channel.onvif_source_token = Some("A".into());
        assert_eq!(camera(&cams, &channel).unwrap().source, "A");
    }

    #[test]
    fn availability_keeps_video_gaps_and_recording_token_boundaries() {
        let base: DateTime<Utc> = "2025-01-02T03:10:00Z".parse().unwrap();
        let at = |seconds| base + chrono::Duration::seconds(seconds);
        let interval = |start, end| TimeRange::new(at(start), at(end)).unwrap();
        let recordings = [
            Recording {
                token: "first".into(),
                tracks: vec!["video".into()],
            },
            Recording {
                token: "second".into(),
                tracks: vec!["video".into()],
            },
        ];
        let event = |token: &str, track: &str, seconds, present| {
            (token.to_owned(), track.to_owned(), at(seconds), present)
        };
        let events = vec![
            event("first", "video", 0, true),
            event("first", "video", 10, false),
            event("first", "audio", 10, true),
            event("first", "video", 20, true),
            event("first", "video", 30, false),
            event("second", "video", 30, true),
            event("second", "video", 40, false),
        ];
        assert_eq!(
            track_segments(&recordings, events, interval(0, 40)),
            [
                ("first".into(), interval(0, 10)),
                ("first".into(), interval(20, 30)),
                ("second".into(), interval(30, 40)),
            ]
        );
    }

    #[test]
    fn advertised_services_cannot_change_origin() {
        let url = service_url(
            "https://camera:8443/onvif/device_service",
            "http://192.168.1.2/onvif/pull?session=3",
        )
        .unwrap();
        assert_eq!(url, "https://camera:8443/onvif/pull?session=3");
        assert!(service_url("https://camera/onvif/device_service", "file:///etc/passwd").is_err());
    }

    #[test]
    fn pullpoint_headers_keep_inherited_namespaces_and_mark_parameters() {
        let xml = r#"<Envelope xmlns:w="http://www.w3.org/2005/08/addressing" xmlns:p="urn:device">
<SubscriptionReference><w:ReferenceParameters><p:Subscription p:id="&quot;4&quot;">
<Id xmlns="urn:token">one &amp; two</Id></p:Subscription>
</w:ReferenceParameters></SubscriptionReference></Envelope>"#;
        let doc = parse(xml).unwrap();
        let headers = reference_headers(
            descendant(doc.root(), "SubscriptionReference").unwrap(),
            xml,
        )
        .unwrap();
        let headers = parse(&headers).unwrap();
        let parameter = headers.root_element();
        assert!(parameter.has_tag_name(("urn:device", "Subscription")));
        assert_eq!(parameter.attribute(("urn:device", "id")), Some("\"4\""));
        assert_eq!(
            parameter.attribute((ADDRESSING, "IsReferenceParameter")),
            Some("true")
        );
        let id = parameter.children().find(Node::is_element).unwrap();
        assert!(id.has_tag_name(("urn:token", "Id")));
        assert_eq!(id.text(), Some("one & two"));
    }

    #[test]
    fn uses_discovered_onvif_media_ptz_events_and_recording_endpoints() {
        use crate::test_support::{FakeDevice, Reply};
        use std::sync::atomic::{AtomicBool, Ordering};

        let replaced_source = Arc::new(AtomicBool::new(false));
        let mock = FakeDevice::http({
            let replaced_source = replaced_source.clone();
            move |req| {
                assert_eq!(req.method, "POST");
                let action = req.header("content-type").unwrap();
                let (path, response) = [
                ("GetSystemDateAndTime", "/onvif/device_service", "<GetSystemDateAndTimeResponse><SystemDateAndTime><UTCDateTime><Time><Hour>5</Hour><Minute>4</Minute><Second>3</Second></Time><Date><Year>2025</Year><Month>1</Month><Day>2</Day></Date></UTCDateTime></SystemDateAndTime></GetSystemDateAndTimeResponse>"),
                ("GetDeviceInformation", "/onvif/device_service", "<GetDeviceInformationResponse><Model>Test camera</Model></GetDeviceInformationResponse>"),
                ("GetCapabilities", "/onvif/device_service", "<Capabilities><Media><XAddr>/media</XAddr></Media><PTZ><XAddr>/ptz</XAddr></PTZ><Events><XAddr>/events</XAddr></Events></Capabilities>"),
                ("GetServices", "/onvif/device_service", "<GetServicesResponse><Service><Namespace>http://www.onvif.org/ver10/search/wsdl</Namespace><XAddr>/search</XAddr></Service><Service><Namespace>http://www.onvif.org/ver10/replay/wsdl</Namespace><XAddr>/replay</XAddr></Service></GetServicesResponse>"),
                ("GetProfiles", "/media", "<Profiles token='profile'><Name>Entrance</Name><VideoSourceConfiguration token='configuration'><SourceToken>video</SourceToken></VideoSourceConfiguration><PTZConfiguration/></Profiles>"),
                ("GetStreamUri", "/media", "<MediaUri><Uri>rtsp://untrusted.example:8554/camera?stream=1</Uri></MediaUri>"),
                ("ContinuousMove", "/ptz", "<ContinuousMoveResponse/>"),
                ("Stop", "/ptz", "<StopResponse/>"),
                ("GetPresets", "/ptz", "<GetPresetsResponse><Preset token='home'><Name>Home</Name></Preset></GetPresetsResponse>"),
                ("GotoPreset", "/ptz", "<GotoPresetResponse/>"),
                ("CreatePullPointSubscriptionRequest", "/events", "<SubscriptionReference><Address>/pull?subscription=1</Address></SubscriptionReference><CurrentTime>2025-01-02T03:00:00Z</CurrentTime><TerminationTime>2025-01-02T03:00:04Z</TerminationTime>"),
                ("RenewRequest", "/pull?subscription=1", "<RenewResponse><CurrentTime>2025-01-02T03:00:00Z</CurrentTime><TerminationTime>2025-01-02T03:01:00Z</TerminationTime></RenewResponse>"),
                ("PullMessagesRequest", "/pull?subscription=1", "<NotificationMessage><Topic>v:RuleEngine/CellMotionDetector/Motion</Topic><Message><Source><SimpleItem Name='VideoSourceConfigurationToken' Value='configuration'/></Source><Data><SimpleItem Name='IsMotion' Value='true'/></Data></Message></NotificationMessage>"),
                ("UnsubscribeRequest", "/pull?subscription=1", "<UnsubscribeResponse/>"),
                ("FindRecordings", "/search", "<FindRecordingsResponse><SearchToken>search</SearchToken></FindRecordingsResponse>"),
                ("GetRecordingSearchResults", "/search", "<ResultList><SearchState>Completed</SearchState><RecordingInformation><RecordingToken>recording</RecordingToken><Source><SourceId>urn:device:video</SourceId><VideoSourceToken>video</VideoSourceToken></Source><EarliestRecording>2025-01-02T03:00:00Z</EarliestRecording><LatestRecording>2025-01-02T04:00:00Z</LatestRecording><Track><TrackToken>video-track</TrackToken><TrackType>Video</TrackType></Track></RecordingInformation></ResultList>"),
                ("FindEvents", "/search", "<FindEventsResponse><SearchToken>events</SearchToken></FindEventsResponse>"),
                ("GetEventSearchResults", "/search", "<ResultList><SearchState>Completed</SearchState><Result><RecordingToken>recording</RecordingToken><TrackToken>video-track</TrackToken><Time>2025-01-02T03:10:00Z</Time><Event><Topic>tns1:RecordingHistory/Track/State</Topic><Message><Data><SimpleItem Name='IsDataPresent' Value='true'/></Data></Message></Event></Result><Result><RecordingToken>recording</RecordingToken><TrackToken>video-track</TrackToken><Time>2025-01-02T03:15:00Z</Time><Event><Topic>tns1:RecordingHistory/Track/State</Topic><Message><Data><SimpleItem Name='IsDataPresent' Value='false'/></Data></Message></Event></Result></ResultList>"),
                ("EndSearch", "/search", "<EndSearchResponse/>"),
                ("GetReplayUri", "/replay", "<GetReplayUriResponse><Uri>rtsp://127.0.0.1:8554/replay</Uri></GetReplayUriResponse>"),
            ]
            .into_iter()
            .find_map(|(op, path, response)| action.ends_with(&format!("/{op}\"")).then_some((path, response)))
            .expect("known ONVIF operation");
                assert_eq!(req.target, path);
                let envelope = format!("<Envelope><Body>{response}</Body></Envelope>");
                let envelope = if replaced_source.load(Ordering::Relaxed) {
                    envelope.replace(
                        "<VideoSourceToken>video</VideoSourceToken>",
                        "<VideoSourceToken>retired</VideoSourceToken>",
                    )
                } else {
                    envelope
                };
                Reply::ok(&envelope)
            }
        });
        let mut device = Device::new(SiteId::new(), "Camera", Vendor::Onvif, "127.0.0.1");
        device.http_port = mock.port;
        let http = HttpClient::default();
        let credential = DeviceCredential::new("operator", "test-password");
        let ctx = DeviceContext::new(&device, Some(&credential), &http);
        let probe = OnvifAdapter.probe(&ctx).unwrap();
        assert_eq!(
            mock.seen()[0]
                .header("content-type")
                .unwrap()
                .split('/')
                .next_back(),
            Some("GetSystemDateAndTime\"")
        );
        assert_eq!(
            probe.device_time,
            Some("2025-01-02T05:04:03Z".parse().unwrap())
        );
        assert_eq!(probe.model.as_deref(), Some("Test camera"));
        let mut channel = Channel::new(device.id.clone(), 1, &probe.channels[0].name).unwrap();
        channel.onvif_source_token = probe.channels[0].onvif_source_token.clone();
        let ctx = ctx.with_channels(std::slice::from_ref(&channel));
        let stream = OnvifAdapter
            .live_stream(&ctx, &channel, StreamQuality::Main)
            .unwrap();
        assert_eq!(stream.uri, "rtsp://127.0.0.1:8554/camera?stream=1");
        OnvifAdapter
            .ptz(&ctx, &channel, PtzMove::LEFT, true)
            .unwrap();
        OnvifAdapter
            .ptz(&ctx, &channel, PtzMove::LEFT, false)
            .unwrap();
        assert_eq!(
            OnvifAdapter.ptz_presets(&ctx, &channel).unwrap()[0].name,
            "Home"
        );
        OnvifAdapter
            .goto_ptz_preset(&ctx, &channel, "home")
            .unwrap();
        let mut alarms = OnvifAdapter.alarms(&ctx).unwrap();
        assert_eq!(
            alarms.next_tick(),
            alarms::AlarmTick::Alarm(AlarmEvent {
                channel: 1,
                kind: AlarmKind::Motion
            })
        );
        drop(alarms);
        assert!(mock.seen().iter().any(|req| {
            req.header("content-type")
                .is_some_and(|value| value.contains("/RenewRequest"))
        }));
        assert!(mock.seen().iter().any(|req| {
            req.header("content-type")
                .is_some_and(|value| value.contains("UnsubscribeRequest"))
        }));
        let range = TimeRange::new(
            "2025-01-02T03:10:00Z".parse().unwrap(),
            "2025-01-02T03:15:00Z".parse().unwrap(),
        )
        .unwrap();
        let spans = OnvifAdapter
            .search_recordings(&ctx, &channel, range)
            .unwrap();
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].range, range);
        let replay = OnvifAdapter.playback_stream(&ctx, &channel, range).unwrap();
        assert_eq!(replay.uri, "rtsp://127.0.0.1:8554/replay");
        assert_eq!(replay.range, Some(range));
        assert!(replay.onvif_replay);
        let past_end =
            TimeRange::new(range.start, range.end + chrono::Duration::seconds(1)).unwrap();
        assert!(matches!(
            OnvifAdapter.playback_stream(&ctx, &channel, past_end),
            Err(VmsError::RecordingGap { .. })
        ));
        replaced_source.store(true, Ordering::Relaxed);
        assert!(
            OnvifAdapter
                .search_recordings(&ctx, &channel, range)
                .unwrap()
                .is_empty()
        );
        assert!(matches!(
            OnvifAdapter.playback_stream(&ctx, &channel, range),
            Err(VmsError::RecordingGap { .. }),
        ));
    }
}
