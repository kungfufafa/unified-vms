//! The automated part of the account case: the tester's own EZVIZ or Hik-Connect account goes
//! through the app's connector and relay, from sign-in to sign-out. Codes and image checks
//! are always answered by the tester. Whatever happens after a sign-in, the run signs out.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use vms_domain::{
    AccountProblem, AccountProvider, AccountRegion, CameraAccess, DeviceId, StreamQuality, Vendor,
    VendorAccountId, VmsError,
};
use vms_media::{LiveSession, MediaSource};
use vms_security::SecretString;
use vms_vendors::{
    AccountConnector, AccountLogin, CodePrompt, InstallationId, LinkedAccount, ListedChannel,
    ListedDevice, PromptImage, RelayKey, SignInStep, close_relays, open_relay,
};

use crate::advice::account_step;
use crate::device::{Failed, Outcome, Runner, config, first_picture, watch};
use crate::evidence::{Step, Timed, VideoPath, seconds};
use crate::ui::{self, Asked, Ended, Ui};

/// Wrong or repeated answers a run sends before it gives up. The vendor counts them too.
const MAX_ANSWERS: u32 = 3;

pub struct Plan {
    pub expected_channels: u32,
    pub playback: Duration,
}

/// What a run found, plus the values it must keep out of the evidence.
pub struct Found {
    pub outcome: Outcome,
    pub region: Option<AccountRegion>,
    /// Names and serial numbers of the account's cameras.
    pub private: Vec<String>,
}

/// The catalog vendor of a camera that is watched through the account.
fn relay_vendor(provider: AccountProvider) -> Vendor {
    match provider {
        AccountProvider::HikConnect => Vendor::HikConnectAccount,
        _ => Vendor::EzvizAccount,
    }
}

impl Failed {
    fn account(problem: AccountProblem) -> Self {
        Self {
            account: Some(problem),
            ..Self::other(problem.message(), account_step(problem))
        }
    }

    fn call(e: &VmsError, method: Vendor) -> Self {
        match e {
            VmsError::VendorAccount(problem) => Self::account(*problem),
            e => Self::device(e, method),
        }
    }
}

/// Runs every step and returns what it found. [`Ended`] when the input ended; an account that
/// was signed in by then is signed out first.
pub fn run(
    ui: &mut dyn Ui,
    connector: &dyn AccountConnector,
    installation: &InstallationId,
    login: &AccountLogin,
    plan: &Plan,
) -> Asked<Found> {
    let mut runner = Runner::new(
        ui,
        vec![
            Step::AccountSignIn,
            Step::AccountCameras,
            Step::AccountRenewal,
            Step::FirstPicture,
            Step::Playback,
            Step::Reconnect,
            Step::AccountSignOut,
        ],
    );
    let mut found = Found {
        outcome: Outcome::default(),
        region: None,
        private: Vec::new(),
    };
    let started = runner.begin(Step::AccountSignIn);
    let mut linked = match sign_in(&mut runner, connector, installation, login)? {
        Ok(linked) => {
            let detail = format!(
                "The vendor signed the account in, region {}.",
                linked.region
            );
            runner.end(Step::AccountSignIn, started, Ok(detail));
            runner.out.accepted = true;
            linked
        }
        Err(failed) => {
            runner.end(Step::AccountSignIn, started, Err(failed));
            found.outcome = runner.finish();
            return Ok(found);
        }
    };
    found.region = Some(linked.region.clone());
    let ended = signed_in(&mut runner, connector, &mut linked, plan, &mut found);
    sign_out(&mut runner, connector, &linked);
    found.outcome = runner.finish();
    ended.map(|()| found)
}

/// Sends the password once and the tester's answers to the vendor's checks.
fn sign_in(
    r: &mut Runner,
    connector: &dyn AccountConnector,
    installation: &InstallationId,
    login: &AccountLogin,
) -> Asked<Result<LinkedAccount, Failed>> {
    r.out.sign_ins += 1;
    let mut step = connector.sign_in(installation, None, login);
    for _ in 0..MAX_ANSWERS {
        let (pending, prompt, wrong) = match step {
            Ok(SignInStep::Linked(linked)) => return Ok(Ok(linked)),
            Err(problem) => return Ok(Err(Failed::account(problem))),
            Ok(SignInStep::NeedsCode {
                pending,
                prompt,
                wrong,
                ..
            }) => (pending, prompt, wrong),
        };
        if wrong {
            r.ui.say("  The vendor said that answer was wrong.");
        }
        let answer = ask_code(r.ui, &prompt);
        let Some(code) = answer else {
            connector.cancel(pending);
            return Err(Ended);
        };
        if code.expose().trim().is_empty() {
            connector.cancel(pending);
            return Ok(Err(Failed::other(
                "Stopped at the vendor's check.",
                "Run the case again when you can answer the check.",
            )));
        }
        r.out.sign_ins += 1;
        step = connector.submit_code(pending, &code);
    }
    Ok(match step {
        Ok(SignInStep::Linked(linked)) => Ok(linked),
        Ok(SignInStep::NeedsCode { pending, .. }) => {
            connector.cancel(pending);
            Err(Failed::account(AccountProblem::CodeRejected))
        }
        Err(problem) => Err(Failed::account(problem)),
    })
}

/// The tester's answer to a check, empty to stop. None when the input ended.
fn ask_code(ui: &mut dyn Ui, prompt: &CodePrompt) -> Option<SecretString> {
    match prompt {
        CodePrompt::Sent { .. } => {
            ui.say("  The vendor sent a one-time code to the account's email or phone.");
            ui.ask_secret("  Code (hidden), or Enter to stop: ")
        }
        CodePrompt::Image(image) => {
            let file = ImageFile::write(image);
            match &file {
                Some(file) => ui.say(&format!(
                    "  The vendor wants the characters in an image. Open {}",
                    file.0.display()
                )),
                None => ui.say("  The vendor's image check could not be written to a file."),
            }
            ui.ask_secret("  Characters (hidden), or Enter to stop: ")
        }
    }
}

/// An image check in the temporary folder, removed once it is answered.
struct ImageFile(PathBuf);

impl ImageFile {
    fn write(image: &PromptImage) -> Option<Self> {
        let kind = image.media_type().rsplit('/').next()?;
        let name = format!("vms-doctor-check-{:016x}.{kind}", rand::random::<u64>());
        let path = std::env::temp_dir().join(name);
        std::fs::write(&path, image.bytes()).ok()?;
        Some(Self(path))
    }
}

impl Drop for ImageFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Everything between sign-in and sign-out. `Err` only when the input ended.
fn signed_in(
    r: &mut Runner,
    connector: &dyn AccountConnector,
    linked: &mut LinkedAccount,
    plan: &Plan,
    found: &mut Found,
) -> Asked<()> {
    let started = r.begin(Step::AccountCameras);
    let devices = match connector.devices(&linked.region, &linked.session) {
        Ok(devices) => devices,
        Err(problem) => {
            r.end(Step::AccountCameras, started, Err(Failed::account(problem)));
            return Ok(());
        }
    };
    for device in &devices {
        let channels = device.channels.iter().map(|c| c.name.clone());
        found.private.push(device.name.clone());
        found.private.push(device.key.clone());
        found.private.extend(channels);
    }
    let channels: Vec<(&ListedDevice, &ListedChannel)> = devices
        .iter()
        .flat_map(|d| d.channels.iter().map(move |c| (d, c)))
        .collect();
    let listed = channels.len() as u32;
    r.out.channels_found = Some(listed);
    let detail = format!(
        "Cameras found: {listed}, expected: {}. Devices listed: {}.",
        plan.expected_channels,
        devices.len()
    );
    let result = if listed == plan.expected_channels {
        Ok(detail)
    } else {
        Err(Failed::other(
            detail,
            "Compare the list with the vendor's app. Shared cameras count, devices without \
             video do not.",
        ))
    };
    r.end(Step::AccountCameras, started, result);

    r.step(Step::AccountRenewal, || {
        let session = connector
            .refresh(&linked.region, &linked.session)
            .map_err(Failed::account)?;
        linked.session = session;
        let again = connector
            .devices(&linked.region, &linked.session)
            .map_err(Failed::account)?;
        let again: usize = again.iter().map(|d| d.channels.len()).sum();
        if again == channels.len() {
            Ok(((), "The renewed session lists the same cameras.".into()))
        } else {
            Err(Failed::other(
                format!("The renewed session lists {again} cameras, {listed} before."),
                "Run the case again. If it repeats, report it with this evidence.",
            ))
        }
    });

    let open: Vec<usize> = (0..channels.len())
        .filter(|i| channels[*i].1.access == CameraAccess::Allowed)
        .collect();
    if open.is_empty() {
        return Ok(());
    }
    r.ui.say("");
    let picked = ui::choice(
        r.ui,
        "Camera to play. Names show only here and are not saved:",
        &open,
        |i| {
            let (device, channel) = channels[i];
            let state = match channel.online {
                Some(true) => "online",
                Some(false) => "offline",
                None => "state unknown",
            };
            format!("{} · {} ({state})", device.name, channel.name)
        },
    )?;
    let (device, channel) = channels[picked];
    r.out.serial = device.serial.clone();
    let code =
        r.ui.ask_secret(
            "Verification code from the camera label (hidden), or Enter if its video is not \
             encrypted: ",
        )
        .ok_or(Ended)?;
    let code = (!code.expose().trim().is_empty()).then_some(code);
    let video = Video {
        connector,
        linked,
        device: &device.key,
        code: code.as_ref(),
        method: relay_vendor(connector.provider()),
        key: RelayKey {
            account: VendorAccountId::new(),
            device: DeviceId::new(),
            channel: channel.number,
            quality: StreamQuality::Main,
        },
    };
    video.play(r, plan.playback);
    video.close();
    Ok(())
}

struct Video<'a> {
    connector: &'a dyn AccountConnector,
    linked: &'a LinkedAccount,
    device: &'a str,
    code: Option<&'a SecretString>,
    method: Vendor,
    key: RelayKey,
}

impl Video<'_> {
    fn play(&self, r: &mut Runner, playback: Duration) {
        let opened = r.step(Step::FirstPicture, || {
            let started = Instant::now();
            let (session, mut picture) = self.open()?;
            picture.ms = started.elapsed().as_millis() as u64;
            let detail = format!(
                "{}x{} after {}.",
                picture.width,
                picture.height,
                seconds(picture.ms)
            );
            Ok(((session, picture), detail))
        });
        r.out.path = VideoPath::account_relay(&self.key.device);
        let Some((session, picture)) = opened else {
            return;
        };
        r.out.first_picture = Some(picture);

        let started = r.begin(Step::Playback);
        let (watched, result) = watch(r.ui, &session, playback, self.method);
        r.out.playback = Some(watched);
        r.end(Step::Playback, started, result);
        r.out.path = VideoPath::account_relay(&self.key.device);
        session.stop();
        self.close();

        let started = r.begin(Step::Reconnect);
        let result = self.open().map(|(session, _)| {
            session.stop();
            format!(
                "A new relay session showed a picture after {}.",
                seconds(started.elapsed().as_millis() as u64)
            )
        });
        r.out.reconnect = Some(Timed {
            passed: result.is_ok(),
            ms: started.elapsed().as_millis() as u64,
        });
        r.end(Step::Reconnect, started, result);
    }

    /// Asks the vendor for a stream and plays it, as the app does when a camera opens.
    fn open(&self) -> Result<(LiveSession, crate::evidence::Picture), Failed> {
        let failed = |e: VmsError| Failed::call(&e, self.method);
        vms_media::init().map_err(|e| {
            Failed::other(
                format!("GStreamer could not start: {e}"),
                "Install the GStreamer runtime as described in docs/INSTALL.md.",
            )
        })?;
        let ticket = self
            .connector
            .video(
                &self.linked.region,
                &self.linked.session,
                self.device,
                self.key.channel,
            )
            .map_err(failed)?;
        let uri = open_relay(self.key.clone(), ticket, self.code, None).map_err(failed)?;
        let source = MediaSource::Rtsp {
            uri,
            username: None,
            password: None,
            prefer_tcp: true,
        };
        let session = LiveSession::start(source, config(self.method));
        let picture = first_picture(&session, self.method)?;
        Ok((session, picture))
    }

    fn close(&self) {
        close_relays(|key| *key == self.key);
    }
}

/// Ends the vendor session and checks that the vendor no longer accepts it.
fn sign_out(r: &mut Runner, connector: &dyn AccountConnector, linked: &LinkedAccount) {
    r.step(Step::AccountSignOut, || {
        connector.sign_out(&linked.region, &linked.session);
        match connector.devices(&linked.region, &linked.session) {
            Err(AccountProblem::SignInRequired) => {
                Ok(((), "The vendor no longer accepts the session.".into()))
            }
            Err(problem) => Err(Failed::account(problem)),
            Ok(_) => Err(Failed::other(
                "The vendor still accepts the session after the sign-out.",
                "Remove \"Unified VMS\" from the signed-in devices in the vendor's app.",
            )),
        }
    });
}
