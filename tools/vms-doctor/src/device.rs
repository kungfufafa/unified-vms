//! The automated part of a device case. Every step goes through the app's own vendor
//! adapters and media sessions, prints what it checks, its result and time, and on failure
//! what to do next for the brand. After a refused password the run stops.

use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use vms_domain::{
    AccountProblem, Channel, Device, DeviceKind, DeviceProblem, FailureKind, SessionState, SiteId,
    StreamQuality, Vendor, VmsError,
};
use vms_media::{LiveConfig, LiveSession, MediaSource};
use vms_security::DeviceCredential;
use vms_vendors::{
    DeviceContext, HttpClient, ProbeResult, ProbedChannel, RtspStatus, StreamDescriptor,
    adapter_for,
};

use crate::advice::next_step;
use crate::cases::Expect;
use crate::evidence::{Picture, Playback, Status, Step, StepRecord, Timed, VideoPath, seconds};
use crate::scrub::scrub;
use crate::ui::Ui;

/// A pause this long without a new picture counts as a gap in playback.
pub const GAP: Duration = Duration::from_secs(2);
const KNOCK: Duration = Duration::from_secs(3);

/// Where and how to reach the device. Nothing here is ever written to evidence.
pub struct Target {
    pub method: Vendor,
    /// The address, or the serial number for P2P.
    pub host: String,
    pub web_port: u16,
    pub video_port: u16,
    /// Main stream path, for generic RTSP only.
    pub rtsp_path: Option<String>,
    pub credential: DeviceCredential,
}

pub struct Plan {
    pub expect: Expect,
    pub expected_channels: u32,
    pub channel: u32,
    pub playback: Duration,
}

#[derive(Default)]
pub struct Outcome {
    pub kind: Option<DeviceKind>,
    pub model: Option<String>,
    pub firmware: Option<String>,
    /// Reported by the device. The caller keeps only its salted tag.
    pub serial: Option<String>,
    pub channels_found: Option<u32>,
    pub first_picture: Option<Picture>,
    pub playback: Option<Playback>,
    pub reconnect: Option<Timed>,
    pub restart: Option<Timed>,
    pub path: Option<VideoPath>,
    pub sign_ins: u32,
    pub steps: Vec<StepRecord>,
    pub failure: Option<String>,
    /// The device refused the password and the run stopped there.
    pub refused: bool,
    /// The device accepted the password.
    pub accepted: bool,
}

/// Whether the brand signs in on its video port rather than a web API.
fn signs_in_on_video(method: Vendor) -> bool {
    matches!(method, Vendor::Ezviz | Vendor::GenericRtsp)
}

pub fn has_web_port(method: Vendor) -> bool {
    !method.uses_p2p() && !signs_in_on_video(method)
}

fn plan_steps(method: Vendor, expect: Expect) -> Vec<Step> {
    let mut steps = if method.uses_p2p() {
        vec![Step::P2pService]
    } else {
        vec![Step::Address, Step::WebPort, Step::VideoPort]
    };
    steps.push(Step::SignIn);
    if expect == Expect::Picture {
        steps.extend([
            Step::Identity,
            Step::Channels,
            Step::StreamDescription,
            Step::FirstPicture,
            Step::Playback,
            Step::Reconnect,
            Step::Restart,
        ]);
    }
    steps
}

pub(crate) struct Failed {
    pub problem: Option<DeviceProblem>,
    pub account: Option<AccountProblem>,
    pub detail: String,
    pub next: String,
}

impl Failed {
    pub fn device(e: &VmsError, method: Vendor) -> Self {
        let problem = e.device_problem();
        Self {
            next: next_step(&problem, method),
            detail: scrub(&e.to_string(), &[]),
            problem: Some(problem),
            account: None,
        }
    }

    fn problem(problem: DeviceProblem, detail: impl Into<String>, method: Vendor) -> Self {
        Self {
            next: next_step(&problem, method),
            detail: detail.into(),
            problem: Some(problem),
            account: None,
        }
    }

    pub fn other(detail: impl Into<String>, next: impl Into<String>) -> Self {
        Self {
            problem: None,
            account: None,
            detail: detail.into(),
            next: next.into(),
        }
    }
}

pub(crate) struct Runner<'a> {
    pub ui: &'a mut dyn Ui,
    plan: Vec<Step>,
    pub out: Outcome,
}

impl<'a> Runner<'a> {
    pub fn new(ui: &'a mut dyn Ui, plan: Vec<Step>) -> Self {
        Self {
            ui,
            plan,
            out: Outcome::default(),
        }
    }

    pub fn begin(&mut self, step: Step) -> Instant {
        let n = self
            .plan
            .iter()
            .position(|s| *s == step)
            .map_or(0, |i| i + 1);
        self.ui.say(&format!(
            "\n[{}] Step {n} of {}: {}",
            chrono::Local::now().format("%H:%M:%S"),
            self.plan.len(),
            step.label()
        ));
        Instant::now()
    }

    /// Prints and records how `step` ended. False when it failed.
    pub fn end(&mut self, step: Step, started: Instant, result: Result<String, Failed>) -> bool {
        let ms = started.elapsed().as_millis() as u64;
        let (status, problem, account) = match result {
            Ok(detail) => {
                self.ui.say(&format!("  PASS in {}. {detail}", seconds(ms)));
                (Status::Pass, None, None)
            }
            Err(failed) => {
                self.ui
                    .say(&format!("  FAIL after {}. {}", seconds(ms), failed.detail));
                self.ui.say(&format!("  Next: {}", failed.next));
                self.out.failure.get_or_insert_with(|| {
                    let code = (failed.problem.as_ref().map(DeviceProblem::code))
                        .or(failed.account.map(AccountProblem::code))
                        .unwrap_or("failed");
                    format!("{}: {code}.", step.label())
                });
                if matches!(
                    failed.problem,
                    Some(DeviceProblem::CredentialsRejected { .. } | DeviceProblem::Locked { .. })
                ) {
                    self.out.refused = true;
                    let n = self.out.sign_ins;
                    self.ui.say(&format!(
                        "  The device refused the password. Sign-ins sent with it: {n}. The run \
                         stops here. It does not retry and does not try another adapter."
                    ));
                }
                (Status::Fail, failed.problem, failed.account)
            }
        };
        self.out.steps.push(StepRecord {
            step,
            status,
            ms,
            problem,
            account,
        });
        status == Status::Pass
    }

    pub fn step<T>(
        &mut self,
        step: Step,
        work: impl FnOnce() -> Result<(T, String), Failed>,
    ) -> Option<T> {
        let started = self.begin(step);
        match work() {
            Ok((value, detail)) => {
                self.end(step, started, Ok(detail));
                Some(value)
            }
            Err(failed) => {
                self.end(step, started, Err(failed));
                None
            }
        }
    }

    fn mark(&mut self, step: Step, status: Status, text: &str) {
        self.begin(step);
        self.ui.say(&format!("  {text}"));
        self.out.steps.push(StepRecord {
            step,
            status,
            ms: 0,
            problem: None,
            account: None,
        });
    }

    pub fn finish(mut self) -> Outcome {
        for step in &self.plan {
            if !self.out.steps.iter().any(|s| s.step == *step) {
                self.out.steps.push(StepRecord {
                    step: *step,
                    status: Status::NotRun,
                    ms: 0,
                    problem: None,
                    account: None,
                });
            }
        }
        self.out
    }
}

/// Runs every step that applies and returns what it found.
pub fn run(ui: &mut dyn Ui, target: &Target, plan: &Plan) -> Outcome {
    let mut device = Device::new(
        SiteId::new(),
        "vms-doctor",
        target.method,
        target.host.trim(),
    );
    device.rtsp_port = target.video_port;
    device.http_port = if has_web_port(target.method) {
        target.web_port
    } else {
        target.video_port
    };
    let mut runner = Runner::new(ui, plan_steps(target.method, plan.expect));
    let _ = steps(&mut runner, &device, target, plan);
    if runner.out.path.is_none() {
        runner.out.path = VideoPath::p2p(&device);
    }
    vms_vendors::discard_p2p_draft(&device);
    runner.finish()
}

/// The steps in order. Returns None where the run stops.
fn steps(r: &mut Runner, device: &Device, target: &Target, plan: &Plan) -> Option<()> {
    let method = target.method;
    if method.uses_p2p() {
        r.step(Step::P2pService, || {
            Ok(((), "This computer can open P2P sessions.".into()))
        })?;
    } else {
        reach(r, device)?;
    }

    let channels = match &target.rtsp_path {
        Some(path) => {
            let mut channel = Channel::new(device.id.clone(), 1, "Channel 1").ok()?;
            channel.live_path_override = Some(path.clone());
            vec![channel]
        }
        None => Vec::new(),
    };
    let http = HttpClient::default();
    let ctx = DeviceContext::new(device, Some(&target.credential), &http).with_channels(&channels);
    let adapter = adapter_for(method);
    r.out.sign_ins += 1;
    let probe = if signs_in_on_video(method) {
        let probe = r.step(Step::SignIn, || {
            adapter
                .probe(&ctx)
                .map(|p| {
                    (
                        p,
                        "The camera accepted the password on its video port.".into(),
                    )
                })
                .map_err(|e| Failed::device(&e, method))
        })?;
        r.out.accepted = true;
        if plan.expect == Expect::Refusal {
            return None;
        }
        remember(&mut r.out, &probe);
        r.step(Step::Identity, || Ok(((), describe(&probe))))?;
        probe
    } else {
        r.step(Step::SignIn, || {
            adapter
                .sign_in(&ctx)
                .map(|()| ((), "The device accepted the password.".into()))
                .map_err(|e| Failed::device(&e, method))
        })?;
        r.out.accepted = true;
        if plan.expect == Expect::Refusal {
            return None;
        }
        r.out.sign_ins += 1;
        let probe = r.step(Step::Identity, || {
            adapter
                .probe(&ctx)
                .map(|p| {
                    let detail = describe(&p);
                    (p, detail)
                })
                .map_err(|e| Failed::device(&e, method))
        })?;
        remember(&mut r.out, &probe);
        probe
    };

    let listed = probe.channels.len() as u32;
    r.out.channels_found = Some(listed);
    r.step(Step::Channels, || {
        let detail = format!("Found {listed}, expected {}.", plan.expected_channels);
        if listed == plan.expected_channels {
            Ok(((), detail))
        } else {
            Err(Failed::other(
                detail,
                "Check that every camera is connected and enabled on the recorder, and that \
                 this account may see all channels.",
            ))
        }
    });

    r.step(Step::StreamDescription, || stream_described(&probe, method))?;

    let Some(found) = probe.channels.iter().find(|c| c.index == plan.channel) else {
        let channels = plan.channel;
        r.step::<()>(Step::FirstPicture, || {
            Err(Failed::problem(
                DeviceProblem::StreamNotFound,
                format!("Channel {channels} is not in the device's list."),
                method,
            ))
        });
        return None;
    };
    let channel = to_channel(device, found).ok()?;
    r.out.sign_ins += 1;
    let (stream, session, picture) = r.step(Step::FirstPicture, || {
        vms_media::init().map_err(|e| {
            Failed::other(
                format!("GStreamer could not start: {e}"),
                "Install the GStreamer runtime as described in docs/INSTALL.md.",
            )
        })?;
        let stream = adapter
            .live_stream(&ctx, &channel, StreamQuality::Main)
            .map_err(|e| Failed::device(&e, method))?;
        let session = LiveSession::start(source(&stream), config(method));
        let picture = first_picture(&session, method)?;
        let detail = format!(
            "{}x{} after {}.",
            picture.width,
            picture.height,
            seconds(picture.ms)
        );
        Ok(((stream, session, picture), detail))
    })?;
    r.out.first_picture = Some(picture);

    let started = r.begin(Step::Playback);
    let (playback, result) = watch(r.ui, &session, plan.playback, method);
    r.out.playback = Some(playback);
    r.end(Step::Playback, started, result);
    if r.out.refused {
        return None;
    }
    session.stop();

    r.out.sign_ins += 1;
    let started = r.begin(Step::Reconnect);
    let session = LiveSession::start(source(&stream), config(method));
    let result = first_picture(&session, method);
    session.stop();
    r.out.reconnect = Some(Timed {
        passed: result.is_ok(),
        ms: started.elapsed().as_millis() as u64,
    });
    r.end(
        Step::Reconnect,
        started,
        result.map(|p| format!("A new session showed a picture after {}.", seconds(p.ms))),
    );
    if r.out.refused {
        return None;
    }

    drop(http);
    r.out.path = VideoPath::p2p(device);
    vms_vendors::discard_p2p_draft(device);
    r.out.sign_ins += 2;
    let started = r.begin(Step::Restart);
    let result = restart(device, target, &channels, plan.channel, listed);
    r.out.restart = Some(Timed {
        passed: result.is_ok(),
        ms: started.elapsed().as_millis() as u64,
    });
    r.end(Step::Restart, started, result);
    Some(())
}

/// The address, web port and video port steps.
fn reach(r: &mut Runner, device: &Device) -> Option<()> {
    let method = device.vendor;
    let web = has_web_port(method);
    let (host, http, video) = (device.host.as_str(), device.http_port, device.rtsp_port);
    r.step(Step::Address, || {
        let ports: &[u16] = if web { &[http, video] } else { &[video] };
        for port in ports {
            if knock(host, *port, method)? != Knock::Silent {
                return Ok(((), format!("The device answered on port {port}.")));
            }
        }
        Err(Failed::problem(
            DeviceProblem::Unreachable,
            "Nothing answered within 3 s.",
            method,
        ))
    })?;
    if web {
        r.step(Step::WebPort, || match knock(host, http, method)? {
            Knock::Open => Ok(((), format!("Port {http} is open."))),
            Knock::Closed => Err(Failed::problem(
                DeviceProblem::Refused,
                format!("Port {http} is closed."),
                method,
            )),
            Knock::Silent => Err(Failed::problem(
                DeviceProblem::Unreachable,
                format!("Port {http} did not answer within 3 s."),
                method,
            )),
        })?;
    } else {
        r.mark(
            Step::WebPort,
            Status::Skipped,
            "SKIPPED. This connection signs in on the video port.",
        );
    }
    let open = r
        .step(Step::VideoPort, || match knock(host, video, method)? {
            Knock::Open => Ok(((), format!("Port {video} is open."))),
            Knock::Closed => Err(Failed::problem(
                DeviceProblem::RtspUnavailable,
                format!("Port {video} is closed."),
                method,
            )),
            Knock::Silent => Err(Failed::problem(
                DeviceProblem::RtspTimeout,
                format!("Port {video} did not answer within 3 s."),
                method,
            )),
        })
        .is_some();
    (open || web).then_some(())
}

#[derive(PartialEq)]
enum Knock {
    Open,
    Closed,
    Silent,
}

/// Tries every address the host resolves to: open on any, else closed on any, else silent.
fn knock(host: &str, port: u16, method: Vendor) -> Result<Knock, Failed> {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let addrs: Vec<_> = (host, port)
        .to_socket_addrs()
        .map(Iterator::collect)
        .unwrap_or_default();
    if addrs.is_empty() {
        return Err(Failed::problem(
            DeviceProblem::NameNotFound,
            "The name does not resolve.",
            method,
        ));
    }
    let mut knock = Knock::Silent;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, KNOCK) {
            Ok(_) => return Ok(Knock::Open),
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => knock = Knock::Closed,
            Err(_) => {}
        }
    }
    Ok(knock)
}

fn remember(out: &mut Outcome, probe: &ProbeResult) {
    out.kind = Some(probe.kind);
    out.model.clone_from(&probe.model);
    out.firmware.clone_from(&probe.firmware);
    out.serial.clone_from(&probe.serial);
}

/// What the device said about itself, as a sentence.
fn describe(probe: &ProbeResult) -> String {
    format!(
        "{}, model {}, firmware {}. {}",
        probe.kind.label(),
        probe.model.as_deref().unwrap_or("not reported"),
        probe.firmware.as_deref().unwrap_or("not reported"),
        if probe.serial.is_some() {
            "The serial number is kept only as a salted tag."
        } else {
            "No serial number reported."
        }
    )
}

fn stream_described(probe: &ProbeResult, method: Vendor) -> Result<((), String), Failed> {
    if probe.management_refused {
        return Err(Failed::problem(
            DeviceProblem::AccessDenied,
            "The device refused a management request to this account.",
            method,
        ));
    }
    match probe.rtsp {
        RtspStatus::Verified => Ok((
            (),
            "The video port described a stream after the password.".into(),
        )),
        RtspStatus::NotChecked => Ok((
            (),
            "Not asked during the check for this brand. The picture step below proves it.".into(),
        )),
        RtspStatus::CredentialsRejected => Err(Failed::problem(
            DeviceProblem::CredentialsRejected { tries_left: None },
            "The video port refused this account.",
            method,
        )),
        RtspStatus::UnsupportedAuth => Err(Failed::problem(
            DeviceProblem::UnsupportedAuth,
            "The video port asks for a sign-in this app does not support.",
            method,
        )),
        RtspStatus::Unreachable => Err(Failed::problem(
            DeviceProblem::RtspUnavailable,
            "The video port did not answer the check.",
            method,
        )),
    }
}

/// A camera of the device as the app builds it from a probe, not saved anywhere.
fn to_channel(device: &Device, found: &ProbedChannel) -> vms_domain::VmsResult<Channel> {
    let name = if vms_domain::validate_name(found.name.trim()).is_ok() {
        found.name.trim().to_string()
    } else {
        format!("Camera {}", found.index)
    };
    let mut channel = Channel::new(device.id.clone(), found.index, name)?;
    channel
        .onvif_source_token
        .clone_from(&found.onvif_source_token);
    let valid = |p: &Option<String>| {
        p.clone()
            .filter(|p| vms_domain::validate_rtsp_path(p).is_ok())
    };
    channel.live_path_override = valid(&found.live_path);
    channel.sub_path_override = valid(&found.sub_path);
    Ok(channel)
}

fn source(stream: &StreamDescriptor) -> MediaSource {
    MediaSource::Rtsp {
        uri: stream.uri.clone(),
        username: stream.username.clone(),
        password: stream.password.clone(),
        prefer_tcp: stream.prefer_tcp,
    }
}

/// Full-size pictures, every frame counted, and the app's own reconnect policy.
pub(crate) fn config(method: Vendor) -> LiveConfig {
    LiveConfig {
        max_width: 3840,
        max_height: 2160,
        max_fps: None,
        connect_timeout: Duration::from_secs(if method.uses_p2p() { 15 } else { 10 }),
        ..LiveConfig::default()
    }
}

pub(crate) fn first_picture(session: &LiveSession, method: Vendor) -> Result<Picture, Failed> {
    let started = Instant::now();
    let limit = Duration::from_secs(if method.uses_p2p() { 25 } else { 15 });
    loop {
        if let Some(frame) = session.latest_frame() {
            return Ok(Picture {
                ms: started.elapsed().as_millis() as u64,
                width: frame.width,
                height: frame.height,
            });
        }
        if let Some(refusal) = session.refusal() {
            return Err(Failed::problem(refusal.problem(), refusal.detail(), method));
        }
        if let SessionState::Offline { failure, detail } = session.state() {
            return Err(media_failure(failure, &detail, method));
        }
        if started.elapsed() >= limit {
            let last = session.stats().last_error.unwrap_or_default();
            return Err(Failed::problem(
                DeviceProblem::RtspTimeout,
                format!(
                    "No picture within {} s. {}",
                    limit.as_secs(),
                    scrub(&last, &[])
                )
                .trim_end()
                .to_string(),
                method,
            ));
        }
        std::thread::sleep(Duration::from_millis(40));
    }
}

fn media_failure(failure: FailureKind, detail: &str, method: Vendor) -> Failed {
    let detail = scrub(detail, &[]);
    let problem = match failure {
        FailureKind::Authentication => DeviceProblem::CredentialsRejected { tries_left: None },
        FailureKind::AccessDenied => DeviceProblem::AccessDenied,
        FailureKind::NotFound => DeviceProblem::StreamNotFound,
        FailureKind::DeviceLimit | FailureKind::ResourceLimit => DeviceProblem::DeviceBusy,
        FailureKind::Transport if detail.to_ascii_lowercase().contains("refused") => {
            DeviceProblem::RtspUnavailable
        }
        FailureKind::Transport => DeviceProblem::Unreachable,
        FailureKind::Codec => {
            return Failed::other(
                format!("The video could not be decoded: {detail}"),
                "Set the channel's main stream to H.264 on the device and run again. This is a \
                 video problem, not a password problem.",
            );
        }
        FailureKind::Stalled | FailureKind::EndOfStream | FailureKind::Unknown => {
            return Failed::other(
                format!("The video stopped: {detail}"),
                "This is a video problem, not a password problem. Check the stream settings on \
                 the device and run again.",
            );
        }
    };
    Failed::problem(problem, detail, method)
}

/// Watches the session for `length`, counting pictures, gaps and reconnects.
pub(crate) fn watch(
    ui: &mut dyn Ui,
    session: &LiveSession,
    length: Duration,
    method: Vendor,
) -> (Playback, Result<String, Failed>) {
    let before = session.stats();
    let started = Instant::now();
    let report = (length / 10).clamp(Duration::from_secs(1), Duration::from_secs(30));
    let mut next_report = started + report;
    let mut generation = session.frame_generation();
    let mut last_picture = started;
    let (mut gaps, mut longest) = (0u32, Duration::ZERO);
    let mut refusal = None;
    let mut count_gap = |pause: Duration| {
        if pause >= GAP {
            gaps += 1;
            longest = longest.max(pause);
        }
    };
    while started.elapsed() < length {
        std::thread::sleep(Duration::from_millis(100));
        let now = Instant::now();
        let current = session.frame_generation();
        if current != generation {
            count_gap(now - last_picture);
            generation = current;
            last_picture = now;
        }
        if let Some(r) = session.refusal() {
            refusal = Some(r);
            break;
        }
        if now >= next_report {
            next_report += report;
            let stats = session.stats();
            ui.say(&format!(
                "  {} of {}: {} pictures, {} reconnects, {}",
                clock(now - started),
                clock(length),
                stats.frames - before.frames,
                stats.reconnect_attempts - before.reconnect_attempts,
                session.state().label().to_ascii_lowercase()
            ));
        }
    }
    count_gap(Instant::now() - last_picture);
    let after = session.stats();
    let state = session.state();
    let playback = Playback {
        seconds: started.elapsed().as_secs(),
        frames: after.frames - before.frames,
        gaps,
        longest_gap_ms: longest.as_millis() as u64,
        reconnects: after.reconnect_attempts - before.reconnect_attempts,
        passed: false,
    };
    let detail = format!(
        "{} pictures in {} s, {} gaps, longest {}, {} reconnects.",
        playback.frames,
        playback.seconds,
        playback.gaps,
        seconds(playback.longest_gap_ms),
        playback.reconnects
    );
    if let Some(refusal) = refusal {
        return (
            playback,
            Err(Failed::problem(refusal.problem(), detail, method)),
        );
    }
    let passed = playback.frames > 0
        && playback.gaps == 0
        && playback.reconnects == 0
        && state == SessionState::Playing;
    if passed {
        return (Playback { passed, ..playback }, Ok(detail));
    }
    (
        playback,
        Err(Failed::other(
            format!(
                "{detail} The session ended {}.",
                state.label().to_ascii_lowercase()
            ),
            "Gaps and reconnects point at the network or the device's load. Use a cable, lower \
             the stream's bitrate on the device, and run again.",
        )),
    )
}

/// A new client and a new sign-in, as after a restart of the app.
fn restart(
    device: &Device,
    target: &Target,
    channels: &[Channel],
    index: u32,
    before: u32,
) -> Result<String, Failed> {
    let method = target.method;
    let http = HttpClient::default();
    let ctx = DeviceContext::new(device, Some(&target.credential), &http).with_channels(channels);
    let adapter = adapter_for(method);
    let started = Instant::now();
    let probe = adapter
        .probe(&ctx)
        .map_err(|e| Failed::device(&e, method))?;
    let found = probe.channels.len() as u32;
    if found != before {
        return Err(Failed::other(
            format!("Found {found} channels after the restart, {before} before."),
            "Run the case again. A changing channel list points at the recorder's own state.",
        ));
    }
    let channel = probe
        .channels
        .iter()
        .find(|c| c.index == index)
        .ok_or_else(|| {
            Failed::problem(
                DeviceProblem::StreamNotFound,
                format!("Channel {index} is gone after the restart."),
                method,
            )
        })
        .and_then(|c| to_channel(device, c).map_err(|e| Failed::device(&e, method)))?;
    let stream = adapter
        .live_stream(&ctx, &channel, StreamQuality::Main)
        .map_err(|e| Failed::device(&e, method))?;
    let session = LiveSession::start(source(&stream), config(method));
    let picture = first_picture(&session, method);
    session.stop();
    vms_vendors::discard_p2p_draft(device);
    picture.map(|_| {
        format!(
            "Signed in again, found {found} {} and a picture after {}.",
            if found == 1 { "channel" } else { "channels" },
            seconds(started.elapsed().as_millis() as u64)
        )
    })
}

fn clock(d: Duration) -> String {
    let s = d.as_secs();
    format!("{}:{:02}", s / 60, s % 60)
}
