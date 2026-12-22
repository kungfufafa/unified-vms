//! Devices and sites: testing a connection before anything is saved, adding a device with
//! everything its test found in one write, editing its address and password, checking it
//! again, and removing devices and empty sites.
//!
//! Device passwords only go to the OS password store, under the device's own
//! [`CredentialRef::for_device`]. A saved password is only ever sent to the address it was
//! saved for. Nothing here holds the database lock while it talks to a device or to the
//! password store. Adding, editing and removing devices run one at a time and never during
//! a setup import, so a failed change never puts back or deletes a password another one
//! just saved.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use vms_domain::*;
use vms_security::{DeviceCredential, redact_text};
use vms_storage::{AuditOutcome, Database};
use vms_vendors::alarms::alarms_supported;
use vms_vendors::{
    DeviceContext, GenericRtspAdapter, ProbeResult, ProbedChannel, RtspStatus, adapter_for,
};

use crate::{AppService, note_accepted, note_refused, refused_sign_in, store_error};

/// Refusal to send a saved password to an address it wasn't saved for.
const NEW_ADDRESS_NEEDS_PASSWORD: &str = "enter the password to connect to the new address";
/// Refusal to test a new device without a password.
const PASSWORD_REQUIRED: &str = "enter the device's password";
/// A probe result that no longer matches the saved device.
const DEVICE_CHANGED: &str = "the device changed during the check";

/// What [`AppService::update_device`] does with the device's saved password.
#[derive(Debug, Clone)]
pub enum CredentialChange {
    /// Keep the saved password. Refused when the address of a device with a saved
    /// password changes, so a saved password never goes to an address it wasn't saved for.
    Keep,
    /// Save this username and password instead. If saving the device fails, the previous
    /// password is put back.
    Replace(DeviceCredential),
    /// Delete the saved password.
    Remove,
}

impl CredentialChange {
    /// `keep`, `replace` or `remove`, for audit details.
    fn as_str(&self) -> &'static str {
        match self {
            Self::Keep => "keep",
            Self::Replace(_) => "replace",
            Self::Remove => "remove",
        }
    }
}

impl AppService {
    fn certificate_target(
        &self,
        draft: &Device,
        existing: Option<&DeviceId>,
    ) -> VmsResult<(User, String, u16)> {
        let user = match existing {
            Some(id) => {
                let saved = self.db.lock().device(id);
                let (user, device) = self.managed(saved, |d| d.site_id.clone())?;
                if same_host(draft, &device) && draft.http_port == device.http_port {
                    user
                } else {
                    self.authorize(Action::ManageDevice, &AccessTarget::global())?
                }
            }
            None => self.authorize(Action::ManageDevice, &AccessTarget::global())?,
        };
        if !draft.https
            || draft.vendor.uses_serial()
            || matches!(draft.vendor, Vendor::GenericRtsp | Vendor::Ezviz)
        {
            return Err(VmsError::Validation(
                "This endpoint does not use a device HTTPS certificate".into(),
            ));
        }
        draft.validate()?;
        let (host, port) = vms_vendors::pin_endpoint(&draft.host, draft.http_port);
        Ok((user, host, port))
    }

    pub fn device_certificate(
        &self,
        draft: &Device,
        existing: Option<&DeviceId>,
    ) -> VmsResult<Option<String>> {
        let (_, host, port) = self.certificate_target(draft, existing)?;
        self.db.lock().device_certificate_pin(&host, port)
    }

    pub fn inspect_device_certificate(
        &self,
        draft: &Device,
        existing: Option<&DeviceId>,
    ) -> VmsResult<Option<String>> {
        self.audit_certificate_attempt(
            draft,
            existing,
            "device.certificate.inspect",
            |host, port| {
                let pin = self.db.lock().device_certificate_pin(host, port)?;
                let ctx = DeviceContext::new(draft, None, &self.http);
                let (presented, reason) = self.http.inspect_certificate(&ctx.base_url())?;
                match pin {
                    Some(expected) if expected != presented => Err(VmsError::CertificateMismatch {
                        expected,
                        presented,
                    }),
                    Some(_) => Ok(Some(presented)),
                    None => match reason {
                        None => Ok(None),
                        Some(reason) => Err(VmsError::CertificateTrustRequired {
                            fingerprint: presented,
                            reason,
                        }),
                    },
                }
            },
        )
    }

    pub fn trust_device_certificate(
        &self,
        draft: &Device,
        existing: Option<&DeviceId>,
        fingerprint: &str,
    ) -> VmsResult<()> {
        self.audit_certificate_attempt(draft, existing, "device.certificate.trust", |host, port| {
            if fingerprint.len() != 64
                || !fingerprint
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                return Err(VmsError::Validation(
                    "Invalid SHA-256 certificate fingerprint".into(),
                ));
            }
            let ctx = DeviceContext::new(draft, None, &self.http);
            let (presented, reason) = self.http.inspect_certificate(&ctx.base_url())?;
            if presented != fingerprint {
                return Err(VmsError::CertificateMismatch {
                    expected: fingerprint.to_owned(),
                    presented,
                });
            }
            if reason.is_none() {
                return Err(VmsError::Validation(
                    "This HTTPS certificate is already trusted by the system".into(),
                ));
            }
            self.db
                .lock()
                .trust_device_certificate(host, port, fingerprint)
        })
    }

    fn audit_certificate_attempt<T>(
        &self,
        draft: &Device,
        existing: Option<&DeviceId>,
        action: &str,
        run: impl FnOnce(&str, u16) -> VmsResult<T>,
    ) -> VmsResult<T> {
        let (user, target, result) = match self.certificate_target(draft, existing) {
            Ok((user, host, port)) => {
                let result = run(&host, port);
                (Some(user), format!("{host}:{port}"), result)
            }
            Err(error) => (
                self.current_user(),
                existing.map_or_else(|| "device draft".into(), ToString::to_string),
                Err(error),
            ),
        };
        let status = match &result {
            Err(VmsError::CertificateTrustRequired { .. })
                if action == "device.certificate.inspect" =>
            {
                AuditOutcome::Success
            }
            Err(VmsError::PermissionDenied { .. } | VmsError::Unauthenticated) => {
                AuditOutcome::Denied
            }
            _ => outcome(&result),
        };
        self.audit(user.as_ref(), action, &target, status, result_code(&result));
        result
    }

    pub fn reset_device_certificate(
        &self,
        draft: &Device,
        existing: Option<&DeviceId>,
    ) -> VmsResult<()> {
        let (user, host, port) = self.certificate_target(draft, existing)?;
        let result = self.db.lock().reset_device_certificate(&host, port);
        self.audit(
            Some(&user),
            "device.certificate.reset",
            &format!("{host}:{port}"),
            outcome(&result),
            "reset HTTPS certificate pin",
        );
        result
    }

    pub fn orphan_certificate_pins(&self) -> VmsResult<Vec<(String, u16, String)>> {
        self.authorize(Action::ManageDevice, &AccessTarget::global())?;
        self.db.lock().orphan_certificate_pins()
    }

    pub fn retire_orphan_certificate_pin(
        &self,
        host: &str,
        port: u16,
        fingerprint: &str,
    ) -> VmsResult<()> {
        let user = self.authorize(Action::ManageDevice, &AccessTarget::global())?;
        let result = self
            .db
            .lock()
            .retire_orphan_certificate_pin(host, port, fingerprint);
        self.audit(
            Some(&user),
            "device.certificate.retire",
            &format!("{host}:{port}"),
            outcome(&result),
            result_code(&result),
        );
        result
    }
    /// Tests a connection to a device without saving it: probes `draft` the way adding it
    /// would and returns what was found, or the error whose [`VmsError::device_problem`]
    /// says what stopped it.
    ///
    /// `credential` is the username and password to try. Without one, `existing` names the
    /// saved device whose password to use, and only while brand, host, ports and HTTPS are
    /// the saved ones; otherwise it fails with Validation("enter the password to connect to
    /// the new address") before anything is sent (a saved device without a password is
    /// tested without one). A new Hikvision, Dahua or EZVIZ device needs a credential.
    /// Requires ManageDevice (on the saved device's site with `existing`). Writes nothing
    /// but the `device.test` audit row. A password the device refuses at sign-in is noted
    /// for video and searches (see [`vms_media::note_rejection`]). A test that passes notes
    /// for video the stream its video sign-in described with the password (see
    /// [`vms_media::note_proven`]), or, when the video sign-in refused the camera it checked
    /// ([`RtspStatus::CredentialsRejected`]: the account may not watch it, the password is
    /// right), that the password works (see [`vms_media::note_acceptance`]). A test that
    /// passes lifts the notes of the device, whatever its video sign-in found. A test talks
    /// to the device for up to several seconds: call it off the UI thread.
    pub fn test_device(
        &self,
        draft: &Device,
        credential: Option<&DeviceCredential>,
        existing: Option<&DeviceId>,
    ) -> VmsResult<ProbeResult> {
        self.test_device_with_rtsp_paths(draft, credential, existing, None)
    }

    /// Tests a device, using the supplied main and optional sub paths for a Generic RTSP draft.
    pub fn test_device_with_rtsp_paths(
        &self,
        draft: &Device,
        credential: Option<&DeviceCredential>,
        existing: Option<&DeviceId>,
        paths: Option<(&str, Option<&str>)>,
    ) -> VmsResult<ProbeResult> {
        self.test_device_cancellable(draft, credential, existing, paths, None)
    }

    /// Each test shares the session's HTTP pool, but owns its cancellation signal.
    pub fn test_device_cancellable(
        &self,
        draft: &Device,
        credential: Option<&DeviceCredential>,
        existing: Option<&DeviceId>,
        paths: Option<(&str, Option<&str>)>,
        cancelled: Option<Arc<AtomicBool>>,
    ) -> VmsResult<ProbeResult> {
        let (user, saved) = match existing {
            Some(id) => {
                let found = self.db.lock().device(id);
                let (user, device) = self.managed(found, |d| d.site_id.clone())?;
                (user, Some(device))
            }
            None => (
                self.authorize(Action::ManageDevice, &AccessTarget::global())?,
                None,
            ),
        };
        let mut draft = draft.clone();
        normalize_ports(&mut draft);
        draft.validate()?;
        if credential.is_none() {
            match &saved {
                Some(saved) if saved.credential_ref.is_some() && !same_address(&draft, saved) => {
                    return Err(VmsError::Validation(NEW_ADDRESS_NEEDS_PASSWORD.into()));
                }
                None if draft.vendor != Vendor::GenericRtsp => {
                    return Err(VmsError::Validation(PASSWORD_REQUIRED.into()));
                }
                _ => {}
            }
        }
        let result = self.probe_draft(&draft, credential, saved.as_ref(), paths, cancelled);
        if result.is_ok() {
            lift_rejections(&draft);
        } else if saved.is_none() {
            vms_vendors::discard_p2p_draft(&draft);
        }
        let target = saved.as_ref().map_or(&draft.id, |d| &d.id);
        let detail = format!(
            "vendor={} host={} result={}",
            draft.vendor.as_str(),
            audit_host(&draft),
            result_code(&result)
        );
        self.audit(
            Some(&user),
            "device.test",
            target.as_str(),
            outcome(&result),
            &detail,
        );
        result
    }

    pub fn test_rtsp_device(
        &self,
        draft: &Device,
        path: &str,
        credential: Option<&DeviceCredential>,
    ) -> VmsResult<ProbeResult> {
        let user = self.authorize(Action::ManageDevice, &AccessTarget::global())?;
        if draft.vendor != Vendor::GenericRtsp {
            return Err(VmsError::Validation(
                "Expected a generic RTSP device".into(),
            ));
        }
        draft.validate()?;
        let ctx = DeviceContext::new(draft, credential, &self.http);
        let result = GenericRtspAdapter.probe_path(&ctx, path);
        if let Some(credential) = credential {
            match &result {
                Ok(probe) => note_passed(draft, credential, probe),
                Err(e) if refused_sign_in(e) => note_refused(draft, credential),
                _ => {}
            }
        }
        if result.is_ok() {
            lift_rejections(draft);
        }
        self.audit(
            Some(&user),
            "device.test",
            draft.id.as_str(),
            outcome(&result),
            &format!(
                "vendor=generic_rtsp host={} result={}",
                draft.host,
                result_code(&result)
            ),
        );
        result
    }

    /// Probes `draft` with `credential`, else with the password saved for `saved`, trying
    /// the saved device's known stream paths first.
    fn probe_draft(
        &self,
        draft: &Device,
        credential: Option<&DeviceCredential>,
        saved: Option<&Device>,
        paths: Option<(&str, Option<&str>)>,
        cancelled: Option<Arc<AtomicBool>>,
    ) -> VmsResult<ProbeResult> {
        let stored;
        let credential = match (credential, saved) {
            (Some(given), _) => Some(given),
            (None, Some(saved)) => {
                stored = self.saved_credential(saved)?;
                stored.as_ref()
            }
            (None, None) => None,
        };
        let channels = match (draft.vendor, paths, saved) {
            (Vendor::GenericRtsp, Some((main, sub)), _) => {
                let mut channel = Channel::new(draft.id.clone(), 1, &draft.name)?;
                channel.live_path_override = Some(main.into());
                channel.sub_path_override = sub.map(str::to_owned);
                channel.validate()?;
                vec![channel]
            }
            (_, _, Some(saved)) => self.db.lock().channels(&saved.id)?,
            _ => Vec::new(),
        };
        if draft.vendor == Vendor::GenericRtsp
            && !channels
                .iter()
                .any(|channel| channel.index == 1 && channel.live_path_override.is_some())
        {
            return Err(VmsError::Validation("A main RTSP path is required.".into()));
        }
        let scoped = cancelled.map(|stop| self.http.for_probe(stop));
        let http = scoped.as_ref().unwrap_or(&self.http);
        http.check_active()?;
        let source = self.account_source(draft, credential);
        let ctx = DeviceContext::new(draft, credential, http)
            .with_channels(&channels)
            .with_account(source.as_ref().map(|s| s as _));
        let result = adapter_for(draft.vendor).probe(&ctx).and_then(|probe| {
            http.check_active()?;
            Ok(probe)
        });
        if let Some(credential) = credential {
            match &result {
                Ok(probe) => note_passed(draft, credential, probe),
                Err(e) if refused_sign_in(e) => note_refused(draft, credential),
                Err(_) => {}
            }
        }
        result
    }

    /// Adds a device that [`AppService::test_device`] found and returns its cameras.
    ///
    /// The password goes to the OS password store first. Then one database write saves
    /// `new_site` (when given; the device goes into it), the device, its cameras and its
    /// capability evidence from `probe`. If that write fails, nothing is saved and the
    /// password is deleted again. A single camera takes the device's name. An EZVIZ camera
    /// uses its video port as its web port, so cameras behind one router are told apart.
    /// A device that is already added (the same host and web port, or the same brand and
    /// serial number) is refused with Validation("this device is already added as
    /// “{name}”") before anything is saved. Requires ManageDevice on the device's site.
    /// `device` ends up as saved: its `credential_ref`, kind, clock offset and probe time are
    /// set here, never taken from the caller, and `probe` overrides its model, firmware and
    /// serial number when it has them.
    pub fn add_device(
        &self,
        new_site: Option<&Site>,
        device: &mut Device,
        credential: Option<&DeviceCredential>,
        probe: &ProbeResult,
    ) -> VmsResult<Vec<Channel>> {
        let _passwords = self.device_passwords.lock();
        if let Some(site) = new_site {
            site.validate()?;
            device.site_id = site.id.clone();
        }
        let user = self.authorize(
            Action::ManageDevice,
            &AccessTarget::site(device.site_id.clone()),
        )?;
        normalize_ports(device);
        device.validate()?;
        let key = CredentialRef::for_device(&device.id);
        device.credential_ref = credential.map(|_| key.clone());
        device.clock_offset_ms = None;
        device.last_probed_at = None;
        let serial = probe.serial.clone().or_else(|| device.serial.clone());
        let duplicate = Self::added_as(&self.db.lock(), device, serial.as_deref(), None)?;
        if let Some(name) = duplicate {
            return Err(already_added(&name));
        }
        let mut probe = probe.clone();
        if single_camera(&probe) {
            for channel in &mut probe.channels {
                channel.name = device.name.clone();
            }
        }
        if let Some(credential) = credential {
            self.secrets.put(&key, credential).map_err(store_error)?;
        }
        let saved = self.db.lock().write(|db| {
            if let Some(site) = new_site {
                insert_site(db, site)?;
            }
            if let Some(name) = Self::added_as(db, device, serial.as_deref(), None)? {
                return Err(already_added(&name));
            }
            db.upsert_device(device)?;
            let channels = Self::apply_probe(db, &device.id, device, &probe)?;
            Ok((db.device(&device.id)?, channels))
        });
        let (stored, channels) = match saved {
            Ok(saved) => saved,
            Err(e) => {
                if credential.is_some() {
                    self.forget_secret(&key);
                }
                return Err(e);
            }
        };
        *device = stored;
        if let Some(site) = new_site {
            self.audit(
                Some(&user),
                "site.save",
                site.id.as_str(),
                AuditOutcome::Success,
                &site.name,
            );
        }
        let detail = format!(
            "vendor={} host={} http_port={} rtsp_port={} https={} channels={} credential={}",
            device.vendor.as_str(),
            audit_host(device),
            device.http_port,
            device.rtsp_port,
            device.https,
            channels.len(),
            if credential.is_some() {
                "saved"
            } else {
                "none"
            }
        );
        self.audit(
            Some(&user),
            "device.add",
            device.id.as_str(),
            AuditOutcome::Success,
            &detail,
        );
        Ok(channels)
    }

    /// Saves what `probe` found about device `id`, inside a [`Database::write`]: kind,
    /// model, firmware, serial, clock offset, probe time, cameras and capability evidence.
    /// Returns the device's cameras.
    ///
    /// The device is read again first: a removed device is NotFound and never comes back,
    /// and a device whose address isn't the one `probed_from` was probed at fails with
    /// Validation("the device changed during the check"). Saved cameras keep their name,
    /// area, on/off state and stream paths; a stream path they lack is filled from the probe
    /// (a name or path that no longer passes validation is replaced, so the camera can be
    /// saved). Only a path the live video check proved wrong is replaced, and only when the
    /// check verified the sign-in ([`RtspStatus::Verified`]): a saved path the device no
    /// longer has, or the main stream standing in for a sub stream that is back. New cameras
    /// take the probed names and paths. No camera is ever deleted.
    fn apply_probe(
        db: &Database,
        id: &DeviceId,
        probed_from: &Device,
        probe: &ProbeResult,
    ) -> VmsResult<Vec<Channel>> {
        let mut device = db.device(id)?;
        if !same_address(&device, probed_from) {
            return Err(VmsError::Validation(DEVICE_CHANGED.into()));
        }
        device.kind = probe.kind;
        device.model = probe.model.clone().or(device.model);
        device.firmware = probe.firmware.clone().or(device.firmware);
        device.serial = probe.serial.clone().or(device.serial);
        device.clock_offset_ms = probe.clock_offset_ms().or(device.clock_offset_ms);
        device.last_probed_at = Some(probe.probed_at);
        db.upsert_device(&device)?;
        let saved = db.channels(id)?;
        let verified = probe.rtsp == RtspStatus::Verified;
        let mut seen = HashSet::new();
        let mut seen_sources = HashSet::new();
        let mut free_indexes =
            (1..=MAX_CHANNEL_INDEX).filter(|i| !saved.iter().any(|c| c.index == *i));
        for found in &probe.channels {
            let current = if device.vendor == Vendor::Onvif {
                let Some(source) = found
                    .onvif_source_token
                    .as_deref()
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                if !seen_sources.insert(source) {
                    continue;
                }
                saved
                    .iter()
                    .find(|c| c.onvif_source_token.as_deref() == Some(source))
            } else {
                if !(1..=MAX_CHANNEL_INDEX).contains(&found.index) || !seen.insert(found.index) {
                    continue;
                }
                saved.iter().find(|c| c.index == found.index)
            };
            let channel = match current {
                Some(current) => {
                    let refreshed = refreshed(current, found, verified);
                    if refreshed == *current {
                        continue;
                    }
                    refreshed
                }
                None if device.vendor == Vendor::Onvif => {
                    let index = free_indexes.next().ok_or_else(|| {
                        VmsError::Validation("No free channel indexes for ONVIF sources".into())
                    })?;
                    let mut channel = found.clone();
                    channel.index = index;
                    new_channel(id, &channel)?
                }
                None => new_channel(id, found)?,
            };
            db.upsert_channel(&channel)?;
        }
        db.replace_capabilities_in(id, &probe.capabilities)?;
        db.channels(id)
    }

    /// Checks a saved device again with its saved password and saves what was found
    /// (identity, clock offset, new cameras, capability evidence) in one write. A check that
    /// passes lets video and searches use the password again after the device refused it,
    /// whatever its video sign-in found; a refused sign-in stops them from sending it (see
    /// [`vms_media::note_rejection`]). A check that passes notes for video the stream its
    /// video sign-in described with the password (see [`vms_media::note_proven`]), or, when
    /// the video sign-in refused the camera it checked ([`RtspStatus::CredentialsRejected`]:
    /// the account may not watch it), that the password works (see
    /// [`vms_media::note_acceptance`]).
    ///
    /// Cameras keep their names, areas and stream paths, except a stream path the check
    /// proved wrong once it verified the sign-in: a saved path the device no longer has, or
    /// the main stream standing in for a sub stream that is back. Fails with
    /// Validation("the device changed during the check") when the device was edited
    /// meanwhile and NotFound when it was removed, saving nothing. Requires ManageDevice on
    /// the device's site. Talks to the device: call it off the UI thread.
    /// Sets the clock of device `id` to this computer's time, in the device's time zone,
    /// then checks the connection again so recording times use the new clock. Requires
    /// ManageDevice on its site and is written to the audit log either way. Talks to the
    /// device: call it off the UI thread.
    pub fn set_device_clock(&self, id: &DeviceId) -> VmsResult<()> {
        let found = self.db.lock().device(id);
        let (user, device) = self.managed(found, |d| d.site_id.clone())?;
        let adapter = adapter_for(device.vendor);
        let result =
            self.with_unrefused_context(&device, |ctx| adapter.set_clock(ctx, chrono::Utc::now()));
        let (outcome, detail) = match &result {
            Ok(()) => (AuditOutcome::Success, String::new()),
            Err(e) => (AuditOutcome::Failed, e.to_string()),
        };
        self.audit(
            Some(&user),
            "device.set_clock",
            id.as_str(),
            outcome,
            &detail,
        );
        if result.is_ok() {
            // The saved clock offset is out of date now; a check reads it again.
            let _ = self.probe_device(id);
        }
        result
    }

    /// Restarts device `id`. Requires ManageDevice on its site and is written to the audit
    /// log either way. Talks to the device: call it off the UI thread. A password the device
    /// refused before isn't sent.
    pub fn reboot_device(&self, id: &DeviceId) -> VmsResult<()> {
        let found = self.db.lock().device(id);
        let (user, device) = self.managed(found, |d| d.site_id.clone())?;
        let adapter = adapter_for(device.vendor);
        let result = self.with_unrefused_context(&device, |ctx| adapter.reboot(ctx));
        let (outcome, detail) = match &result {
            Ok(()) => (AuditOutcome::Success, String::new()),
            Err(e) => (AuditOutcome::Failed, e.to_string()),
        };
        self.audit(Some(&user), "device.reboot", id.as_str(), outcome, &detail);
        result
    }

    /// Watches device `id` for alarms until `stop` is set, telling `on` when the device
    /// is connected and about every alarm on a camera the signed-in user may view live.
    /// Returns `Ok` once stopped and an error when the device can't be reached or signed
    /// in to; calling it again later is safe, because a password the device refused before
    /// isn't sent. Blocking for as long as it watches: run it on its own thread.
    pub fn watch_alarms(
        &self,
        id: &DeviceId,
        stop: &std::sync::atomic::AtomicBool,
        mut on: impl FnMut(AlarmWatch),
    ) -> VmsResult<()> {
        use std::sync::atomic::Ordering;
        use vms_vendors::alarms::AlarmTick;
        while !stop.load(Ordering::Relaxed) {
            let (device, channels, credential, credential_version) = {
                let _passwords = self.device_passwords.lock();
                let (device, channels) = {
                    let db = self.db.lock();
                    (db.device(id)?, db.channels(id)?)
                };
                let credential = self.saved_credential(&device)?;
                (
                    device,
                    channels,
                    credential,
                    self.alarm_credential_version(id),
                )
            };
            let adapter = adapter_for(device.vendor);
            let opened = self.context_with_credential(&device, true, credential.as_ref(), |ctx| {
                adapter.alarms(ctx)
            });
            drop(credential);
            let mut stream = opened?;
            on(AlarmWatch::Connected);
            let changed = loop {
                if stop.load(Ordering::Relaxed) {
                    return Ok(());
                }
                let tick = stream.next_tick();
                if stop.load(Ordering::Relaxed) {
                    return Ok(());
                }
                let (current, current_channels) = {
                    let db = self.db.lock();
                    (db.device(id)?, db.channels(id)?)
                };
                if !same_alarm_input(&device, &channels, &current, &current_channels)
                    || credential_version != self.alarm_credential_version(id)
                {
                    break true;
                }
                match tick {
                    AlarmTick::Alarm(event) => {
                        if let Some(channel) =
                            current_channels.iter().find(|c| c.index == event.channel)
                            && self.can_on_channel(&channel.id, Action::ViewLive)
                        {
                            let at = chrono::Utc::now();
                            self.db
                                .lock()
                                .record_alarm(&current, channel, event.kind, at)?;
                            let notify = self.alarm_notifications_allowed(&current, &channel.id, at)
                                .unwrap_or_else(|error| {
                                    tracing::warn!(%error, "could not evaluate alarm notifications");
                                    false
                                });
                            on(AlarmWatch::Alarm(
                                channel.id.clone(),
                                event.kind,
                                at,
                                notify,
                            ));
                        }
                    }
                    AlarmTick::Idle => {}
                    AlarmTick::Ended => break false,
                }
            };
            on(AlarmWatch::Disconnected);
            if changed {
                continue;
            }
            // A stream that broke right away must not turn into a busy loop.
            for _ in 0..50 {
                if stop.load(Ordering::Relaxed) {
                    return Ok(());
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
        Ok(())
    }

    fn alarm_credential_version(&self, id: &DeviceId) -> u64 {
        self.alarm_credential_versions
            .lock()
            .get(id)
            .copied()
            .unwrap_or_default()
    }

    /// Recorders and cameras that answer a search of the local network within `wait`, with
    /// no sign-in. Requires ManageDevice. Blocking: call it off the UI thread.
    pub fn discover_devices(
        &self,
        wait: std::time::Duration,
    ) -> VmsResult<Vec<vms_vendors::discovery::Discovered>> {
        self.authorize(Action::ManageDevice, &AccessTarget::global())?;
        vms_vendors::discovery::discover(wait)
            .map_err(|e| VmsError::Validation(format!("the network couldn't be searched: {e}")))
    }

    pub fn probe_device(&self, id: &DeviceId) -> VmsResult<ProbeResult> {
        let found = self.db.lock().device(id);
        let (user, device) = self.managed(found, |d| d.site_id.clone())?;
        let adapter = adapter_for(device.vendor);
        let result = self
            .with_context(&device, |ctx| {
                let probe = adapter.probe(ctx)?;
                if let Some(credential) = ctx.credential {
                    note_passed(&device, credential, &probe);
                }
                Ok(probe)
            })
            .and_then(|probe| {
                let channels = self
                    .db
                    .lock()
                    .write(|db| Self::apply_probe(db, id, &device, &probe))?;
                Ok((probe, channels.len()))
            });
        match result {
            Ok((probe, channels)) => {
                lift_rejections(&device);
                let detail = format!(
                    "kind={} channels={channels} rtsp={} warnings={}",
                    probe.kind.as_str(),
                    rtsp_code(probe.rtsp),
                    probe.warnings.len()
                );
                self.audit(
                    Some(&user),
                    "device.probe",
                    id.as_str(),
                    AuditOutcome::Success,
                    &detail,
                );
                Ok(probe)
            }
            Err(e) => {
                let detail = format!("result={} {e}", e.device_problem().code());
                self.audit(
                    Some(&user),
                    "device.probe",
                    id.as_str(),
                    AuditOutcome::Failed,
                    &detail,
                );
                Err(e)
            }
        }
    }

    /// Refreshes paths on the existing cameras without importing device identity or capabilities.
    pub fn refresh_stream_paths(&self, saved: &Device) -> VmsResult<Vec<Channel>> {
        let id = &saved.id;
        let (device, credential) = {
            let _passwords = self.device_passwords.lock();
            let found = self.db.lock().device(id);
            let (_, device) = self.managed(found, |d| d.site_id.clone())?;
            if !same_address(saved, &device) {
                return Err(VmsError::Validation(DEVICE_CHANGED.into()));
            }
            let credential = self.saved_credential(&device)?;
            (device, credential)
        };
        let channels = self.db.lock().channels(id)?;
        let source = self.account_source(&device, credential.as_ref());
        let ctx = DeviceContext::new(&device, credential.as_ref(), &self.http)
            .with_channels(&channels)
            .with_account(source.as_ref().map(|s| s as _));
        // A refusal on an obsolete path says nothing about the other streams.
        let probe = adapter_for(device.vendor).probe(&ctx)?;
        let _passwords = self.device_passwords.lock();
        let current = self.db.lock().device(id)?;
        self.managed(Ok(current.clone()), |d| d.site_id.clone())?;
        if !same_address(&device, &current)
            || current.credential_ref != device.credential_ref
            || self.saved_credential(&current)? != credential
        {
            return Err(VmsError::Validation(DEVICE_CHANGED.into()));
        }
        let verified = probe.rtsp == RtspStatus::Verified;
        self.db.lock().write(|db| {
            let mut channels = db.channels(id)?;
            for channel in &mut channels {
                if let Some(found) = probe
                    .channels
                    .iter()
                    .find(|found| found.index == channel.index)
                {
                    let (live, sub) = refreshed_paths(channel, found, verified);
                    if channel.live_path_override != live || channel.sub_path_override != sub {
                        channel.live_path_override = live;
                        channel.sub_path_override = sub;
                        db.upsert_channel(channel)?;
                    }
                }
            }
            Ok(channels)
        })
    }

    /// Saves a device's name, site, address (host, ports, HTTPS) and time zone from
    /// `device`, and changes its saved password as `credential` says. The brand never
    /// changes, and what probes found (kind, model, serial, cameras…) is kept.
    ///
    /// A device with a saved password needs a new password (or none) at a changed address:
    /// [`CredentialChange::Keep`] is then refused with Validation("enter the password to
    /// connect to the new address"). Pass
    /// the result of a [`AppService::test_device`] of the new values as `probe` to save
    /// what it found; without one, a changed address clears the capability evidence until
    /// the next check. A replaced password goes to the password store before the database
    /// write and the previous one is put back if the write fails. A password the device
    /// refused stays refused for video and searches through an edit that keeps it at the same
    /// host and video port, unless `probe` passed. Requires ManageDevice on the device's
    /// current and new site. Returns the device's cameras.
    pub fn update_device(
        &self,
        device: &Device,
        credential: CredentialChange,
        probe: Option<&ProbeResult>,
    ) -> VmsResult<Vec<Channel>> {
        self.update_device_inner(device, credential, probe, true, None)
    }

    /// Edits a device without probing or invalidating its saved capabilities.
    pub fn update_device_preserving_capabilities(
        &self,
        device: &Device,
        credential: CredentialChange,
    ) -> VmsResult<Vec<Channel>> {
        self.update_device_with_rtsp_paths(device, credential, None)
    }

    /// Edits a device and any supplied Generic RTSP paths without probing or invalidating
    /// saved capabilities. An omitted path stays unchanged; an empty sub path clears it.
    pub fn update_device_with_rtsp_paths(
        &self,
        device: &Device,
        credential: CredentialChange,
        paths: Option<(Option<&str>, Option<&str>)>,
    ) -> VmsResult<Vec<Channel>> {
        self.update_device_inner(device, credential, None, false, paths)
    }

    fn update_device_inner(
        &self,
        device: &Device,
        credential: CredentialChange,
        probe: Option<&ProbeResult>,
        clear_capabilities_on_move: bool,
        paths: Option<(Option<&str>, Option<&str>)>,
    ) -> VmsResult<Vec<Channel>> {
        let _passwords = self.device_passwords.lock();
        let found = self.db.lock().device(&device.id);
        let (user, stored) = self.managed(found, |d| d.site_id.clone())?;
        if device.site_id != stored.site_id {
            self.authorize(
                Action::ManageDevice,
                &AccessTarget::site(device.site_id.clone()),
            )?;
        }
        let key = CredentialRef::for_device(&stored.id);
        let mut updated = Device {
            name: device.name.trim().to_string(),
            site_id: device.site_id.clone(),
            host: device.host.trim().to_string(),
            http_port: device.http_port,
            rtsp_port: device.rtsp_port,
            https: device.https,
            timezone: device.timezone.clone(),
            credential_ref: match &credential {
                CredentialChange::Keep => stored.credential_ref.clone(),
                CredentialChange::Replace(_) => Some(key.clone()),
                CredentialChange::Remove => None,
            },
            ..stored.clone()
        };
        normalize_ports(&mut updated);
        updated.validate()?;
        if let Some((main, sub)) = paths {
            if stored.vendor != Vendor::GenericRtsp {
                return Err(VmsError::Validation(
                    "RTSP paths can only be edited for Generic RTSP devices.".into(),
                ));
            }
            for path in main.into_iter().chain(sub.filter(|path| !path.is_empty())) {
                validate_rtsp_path(path)?;
            }
        }
        let moved = !same_address(&updated, &stored);
        if moved && stored.credential_ref.is_some() && matches!(credential, CredentialChange::Keep)
        {
            return Err(VmsError::Validation(NEW_ADDRESS_NEEDS_PASSWORD.into()));
        }
        let duplicate = Self::added_as(&self.db.lock(), &updated, None, Some(&stored.id))?;
        if let Some(name) = duplicate {
            return Err(already_added(&name));
        }
        // The new password goes in first; the old one is kept to put it back on failure.
        let previous = match &credential {
            CredentialChange::Replace(new) => {
                let old = self.secrets.get(&key).map_err(store_error)?;
                self.secrets.put(&key, new).map_err(store_error)?;
                Some(old)
            }
            CredentialChange::Keep | CredentialChange::Remove => None,
        };
        let written = self.db.lock().write(|db| {
            let current = db.device(&stored.id)?;
            if !same_address(&current, &stored) || current.credential_ref != stored.credential_ref {
                return Err(VmsError::Validation(DEVICE_CHANGED.into()));
            }
            if let Some(name) = Self::added_as(db, &updated, None, Some(&stored.id))? {
                return Err(already_added(&name));
            }
            // Probe fields may have changed meanwhile: only the edited ones come from here.
            let row = Device {
                name: updated.name.clone(),
                site_id: updated.site_id.clone(),
                host: updated.host.clone(),
                http_port: updated.http_port,
                rtsp_port: updated.rtsp_port,
                https: updated.https,
                timezone: updated.timezone.clone(),
                credential_ref: updated.credential_ref.clone(),
                ..current
            };
            db.upsert_device(&row)?;
            match probe {
                Some(probe) => Self::apply_probe(db, &row.id, &row, probe),
                None => {
                    if moved && clear_capabilities_on_move {
                        db.replace_capabilities_in(&row.id, &CapabilitySet::default())?;
                    }
                    let mut channels = db.channels(&row.id)?;
                    if let Some((main, sub)) = paths {
                        let channel = channels
                            .iter_mut()
                            .find(|channel| channel.index == 1)
                            .ok_or_else(|| VmsError::not_found("channel", 1))?;
                        if let Some(main) = main {
                            channel.live_path_override = Some(main.into());
                        }
                        if let Some(sub) = sub {
                            channel.sub_path_override = (!sub.is_empty()).then(|| sub.into());
                        }
                        channel.validate()?;
                        db.upsert_channel(channel)?;
                    }
                    Ok(channels)
                }
            }
        });
        let channels = match written {
            Ok(channels) => channels,
            Err(e) => {
                if let Some(old) = previous {
                    self.restore_secret(&key, old.as_ref());
                }
                return Err(e);
            }
        };
        if matches!(credential, CredentialChange::Remove) {
            self.forget_secret(&key);
        }
        let alarm_credential_changed = match &credential {
            CredentialChange::Keep => false,
            CredentialChange::Replace(new) => {
                stored.credential_ref.as_ref() != Some(&key)
                    || previous.as_ref().and_then(Option::as_ref) != Some(new)
            }
            CredentialChange::Remove => stored.credential_ref.is_some(),
        };
        if alarm_credential_changed && alarms_supported(stored.vendor) {
            *self
                .alarm_credential_versions
                .lock()
                .entry(stored.id.clone())
                .or_default() += 1;
        }
        // A password the device refused stays refused through an edit that keeps it at the
        // same video address: video may sign in again with a new password, none, another
        // address, or after `probe` (a check of these values) passed.
        let readdressed = !same_host(&updated, &stored) || updated.rtsp_port != stored.rtsp_port;
        if readdressed || !matches!(credential, CredentialChange::Keep) {
            for device in [&stored, &updated] {
                let (host, port) = vms_vendors::media_endpoint(device);
                vms_media::clear_rejections(&host, port);
            }
        } else if probe.is_some() {
            lift_rejections(&updated);
        }
        if readdressed || !matches!(credential, CredentialChange::Keep) {
            vms_vendors::release_p2p(&stored);
        }
        let detail = format!(
            "host={}->{} http_port={}->{} rtsp_port={}->{} https={}->{} credential={}",
            audit_host(&stored),
            audit_host(&updated),
            stored.http_port,
            updated.http_port,
            stored.rtsp_port,
            updated.rtsp_port,
            stored.https,
            updated.https,
            credential.as_str()
        );
        self.audit(
            Some(&user),
            "device.update",
            stored.id.as_str(),
            AuditOutcome::Success,
            &detail,
        );
        Ok(channels)
    }

    /// The username saved for a device; `None` when it has no usable saved password.
    /// Requires ManageDevice on the device's site. Reads the OS password store, which can
    /// wait on an unlock prompt: call it off the UI thread.
    pub fn device_username(&self, id: &DeviceId) -> VmsResult<Option<String>> {
        let found = self.db.lock().device(id);
        let (_, device) = self.managed(found, |d| d.site_id.clone())?;
        match self.saved_credential(&device) {
            Ok(credential) => Ok(credential.map(|c| c.username.clone())),
            Err(e) if e.device_problem() == DeviceProblem::PasswordMissing => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Removes a device with its cameras (and their places in groups and layouts) and
    /// deletes its saved password. Deleting the password is best-effort: a password store
    /// failure is logged and noted in the audit row, never returned. Requires ManageDevice
    /// on the device's site.
    pub fn delete_device(&self, id: &DeviceId) -> VmsResult<()> {
        let _passwords = self.device_passwords.lock();
        let found = self.db.lock().device(id);
        let (user, device) = self.managed(found, |d| d.site_id.clone())?;
        let deleted = self.db.lock().delete_device(id);
        if let Err(e) = deleted {
            self.audit(
                Some(&user),
                "device.delete",
                id.as_str(),
                AuditOutcome::Failed,
                &format!("name={} {e}", device.name),
            );
            return Err(e);
        }
        vms_vendors::release_p2p(&device);
        vms_vendors::close_relays(|k| k.device == *id);
        let credential = if self.forget_secret(&CredentialRef::for_device(id)) {
            "deleted"
        } else {
            "kept"
        };
        self.audit(
            Some(&user),
            "device.delete",
            id.as_str(),
            AuditOutcome::Success,
            &format!("name={} credential={credential}", device.name),
        );
        Ok(())
    }

    /// Deletes a site without devices, with its areas and the groups and layouts scoped to
    /// it. A site that still has devices is refused with Validation("remove the site's
    /// devices before deleting it"). Requires ManageDevice on the site.
    pub fn delete_site(&self, id: &SiteId) -> VmsResult<()> {
        let found = self.db.lock().site(id);
        let (user, site) = self.managed(found, |s| s.id.clone())?;
        self.db.lock().delete_site(id)?;
        self.audit(
            Some(&user),
            "site.delete",
            id.as_str(),
            AuditOutcome::Success,
            &site.name,
        );
        Ok(())
    }

    /// Proves the OS password store works now: saves, reads back and deletes a throwaway
    /// entry. The OS may show an unlock prompt: call it off the UI thread.
    pub fn secrets_ok(&self) -> VmsResult<()> {
        self.secrets.check()
    }

    /// Authorizes ManageDevice on the site of `found`, a device or site just read. When it
    /// couldn't be read, only someone allowed ManageDevice everywhere learns why, so ids
    /// can't be probed.
    fn managed<T>(
        &self,
        found: VmsResult<T>,
        site: impl FnOnce(&T) -> SiteId,
    ) -> VmsResult<(User, T)> {
        match found {
            Ok(row) => {
                let user = self.authorize(Action::ManageDevice, &AccessTarget::site(site(&row)))?;
                Ok((user, row))
            }
            Err(e) => {
                self.authorize(Action::ManageDevice, &AccessTarget::global())?;
                Err(e)
            }
        }
    }

    /// The name of the saved device `device` would duplicate: the same id, the same host and
    /// web port, or the same brand and serial number. `except` is the device being edited.
    pub(crate) fn added_as(
        db: &Database,
        device: &Device,
        serial: Option<&str>,
        except: Option<&DeviceId>,
    ) -> VmsResult<Option<String>> {
        let serial = serial.map(str::trim).filter(|s| !s.is_empty());
        let same_serial = |d: &Device| {
            serial.is_some_and(|s| {
                crate::easy_connect::connection_options(d.vendor).brand
                    == crate::easy_connect::connection_options(device.vendor).brand
                    && d.serial
                        .as_deref()
                        .is_some_and(|x| x.trim().eq_ignore_ascii_case(s))
            })
        };
        Ok(db
            .devices(None)?
            .into_iter()
            .filter(|d| Some(&d.id) != except)
            .find(|d| d.id == device.id || same_place(d, device) || same_serial(d))
            .map(|d| d.name))
    }

    /// Deletes a device's password from the OS password store as cleanup. A failure is
    /// logged, never returned; `false` when the entry may still be there.
    pub(crate) fn forget_secret(&self, key: &CredentialRef) -> bool {
        match self.secrets.delete(key) {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!(
                    entry = key.as_str(),
                    error = %redact_text(&e.to_string()),
                    "couldn't delete a device password from the password store"
                );
                false
            }
        }
    }

    /// Puts back the password a failed change replaced (or deletes the new one when there
    /// was none). A failure is logged: the entry then holds the new password.
    pub(crate) fn restore_secret(&self, key: &CredentialRef, previous: Option<&DeviceCredential>) {
        let restored = match previous {
            Some(credential) => self.secrets.put(key, credential),
            None => self.secrets.delete(key),
        };
        if let Err(e) = restored {
            tracing::error!(
                entry = key.as_str(),
                error = %redact_text(&e.to_string()),
                "couldn't put a device password back after a failed change"
            );
        }
    }
}

/// Saves `site` as a new site; an existing site is never overwritten this way.
fn insert_site(db: &Database, site: &Site) -> VmsResult<()> {
    match db.site(&site.id) {
        Ok(_) => Err(VmsError::Validation("the new site already exists".into())),
        Err(VmsError::NotFound { .. }) => db.upsert_site(site),
        Err(e) => Err(e),
    }
}

fn already_added(name: &str) -> VmsError {
    VmsError::Validation(format!("this device is already added as “{name}”"))
}

/// EZVIZ cameras have no web port to reach: their video port stands in for it, so two
/// cameras behind one router are told apart by their forwarded video ports.
pub(crate) fn normalize_ports(device: &mut Device) {
    if device.vendor == Vendor::Ezviz {
        device.http_port = device.rtsp_port;
    }
}

/// The port that identifies a device at its host: the web port, or an EZVIZ camera's
/// video port (also for cameras saved before [`normalize_ports`]).
fn web_port(device: &Device) -> u16 {
    if device.vendor == Vendor::Ezviz {
        device.rtsp_port
    } else {
        device.http_port
    }
}

fn audit_host(device: &Device) -> &str {
    if device.vendor.uses_serial() {
        "[serial]"
    } else {
        &device.host
    }
}

fn same_host(a: &Device, b: &Device) -> bool {
    a.host.trim().eq_ignore_ascii_case(b.host.trim())
}

/// Whether two devices are at the same host and web port, where only one device fits.
fn same_place(a: &Device, b: &Device) -> bool {
    same_host(a, b) && (a.http_port == b.http_port || web_port(a) == web_port(b))
}

/// Whether two devices are reached the same way (brand, host, ports, HTTPS): what a saved
/// password belongs to and what a probe result describes.
fn same_address(a: &Device, b: &Device) -> bool {
    a.vendor == b.vendor
        && same_host(a, b)
        && web_port(a) == web_port(b)
        && a.rtsp_port == b.rtsp_port
        && a.https == b.https
}

fn same_alarm_input(a: &Device, channels: &[Channel], b: &Device, current: &[Channel]) -> bool {
    a.vendor == b.vendor
        && same_host(a, b)
        && a.http_port == b.http_port
        && a.https == b.https
        && a.credential_ref == b.credential_ref
        && channels
            .iter()
            .map(|channel| (&channel.id, channel.index, &channel.onvif_source_token))
            .eq(current
                .iter()
                .map(|channel| (&channel.id, channel.index, &channel.onvif_source_token)))
}

/// After a connection check passed, live view, playback, export and recording searches may
/// sign in to the device again: vms-media stops asking a device once it refused a password.
/// A check passes once the device's sign-in accepted the password, so this holds whatever
/// its video sign-in found: refused on the camera it checked (the account may not watch that
/// camera), or answerable only with Basic (video's pre-check finds that again without
/// sending the password).
fn lift_rejections(device: &Device) {
    // A cloud connection has no video address of its own; one reached over P2P has a
    // loopback one.
    let (host, port) = vms_vendors::media_endpoint(device);
    if !device.vendor.uses_serial() || host != device.host {
        vms_media::clear_rejections(&host, port);
    }
}

/// A probe of `device` with `credential` passed: video learns what it proved. The stream the
/// video sign-in described with the password ([`ProbeResult::verified_stream`]) is where a
/// video session the device refuses on another stream re-proves the password before the
/// refusal counts for the device (see [`vms_media::note_proven`]): a camera this account may
/// not watch fails alone, even when it opens first. When the probe found the video sign-in
/// refused on the camera it checked ([`RtspStatus::CredentialsRejected`]), the device's own
/// sign-in (the web API, or EZVIZ's main stream) accepted the password: the account may not
/// watch every camera, so video puts the first camera the device refuses down to the account
/// (see [`vms_media::note_acceptance`]).
fn note_passed(device: &Device, credential: &DeviceCredential, probe: &ProbeResult) {
    if let Some(uri) = &probe.verified_stream {
        let (host, port) = vms_vendors::media_endpoint(device);
        vms_media::note_proven(
            &host,
            port,
            &credential.username,
            credential.password.expose(),
            uri,
        );
    }
    if probe.rtsp == RtspStatus::CredentialsRejected {
        note_accepted(device, credential);
    }
}

/// Whether the device is one camera, which then carries the device's name.
fn single_camera(probe: &ProbeResult) -> bool {
    probe.kind == DeviceKind::IpCamera && probe.channels.len() == 1
}

/// A saved camera after a probe: what people set stays. Stream paths it lacks come from
/// the probe, as do a name or path that no longer pass validation. When the live video
/// check `verified` the probe's sign-in, a path the probe marks as replacing the saved one
/// replaces it ([`ProbedChannel::replaces_live_path`], [`ProbedChannel::replaces_sub_path`]).
fn refreshed(current: &Channel, found: &ProbedChannel, verified: bool) -> Channel {
    let mut channel = current.clone();
    if validate_name(&channel.name).is_err() {
        channel.name = camera_name(found);
    }
    (channel.live_path_override, channel.sub_path_override) =
        refreshed_paths(current, found, verified);
    channel
}

fn refreshed_paths(
    current: &Channel,
    found: &ProbedChannel,
    verified: bool,
) -> (Option<String>, Option<String>) {
    (
        path_after_probe(
            current.live_path_override.clone(),
            &found.live_path,
            verified && found.replaces_live_path,
        ),
        path_after_probe(
            current.sub_path_override.clone(),
            &found.sub_path,
            verified && found.replaces_sub_path,
        ),
    )
}

/// A saved stream path after a probe: the probed one when it `replaces` the saved one (the
/// brand's default when there is none), else the saved one, else the probed one.
fn path_after_probe(
    saved: Option<String>,
    probed: &Option<String>,
    replaces: bool,
) -> Option<String> {
    if replaces {
        return valid_path(probed.clone());
    }
    valid_path(saved).or_else(|| valid_path(probed.clone()))
}

/// A camera of the device that isn't saved yet, with the probed name and stream paths.
pub(crate) fn new_channel(device: &DeviceId, found: &ProbedChannel) -> VmsResult<Channel> {
    let mut channel = Channel::new(device.clone(), found.index, camera_name(found))?;
    channel.onvif_source_token = found.onvif_source_token.clone();
    channel.live_path_override = valid_path(found.live_path.clone());
    channel.sub_path_override = valid_path(found.sub_path.clone());
    Ok(channel)
}

/// The probed camera name, or "Camera {n}" when it doesn't pass the name rules.
fn camera_name(found: &ProbedChannel) -> String {
    let name = found.name.trim();
    if validate_name(name).is_ok() {
        name.to_string()
    } else {
        format!("Camera {}", found.index)
    }
}

/// A stream path, if a camera may be saved with it.
fn valid_path(path: Option<String>) -> Option<String> {
    path.filter(|p| validate_rtsp_path(p).is_ok())
}

fn outcome<T>(result: &VmsResult<T>) -> AuditOutcome {
    if result.is_ok() {
        AuditOutcome::Success
    } else {
        AuditOutcome::Failed
    }
}

/// `ok`, or the problem code of a failed device call, for audit details.
fn result_code<T>(result: &VmsResult<T>) -> &'static str {
    match result {
        Ok(_) => "ok",
        Err(e) => e.device_problem().code(),
    }
}

/// Stable name of a live video check outcome, for audit details.
fn rtsp_code(status: RtspStatus) -> &'static str {
    match status {
        RtspStatus::Verified => "verified",
        RtspStatus::CredentialsRejected => "credentials_rejected",
        RtspStatus::UnsupportedAuth => "unsupported_auth",
        RtspStatus::Unreachable => "unreachable",
        RtspStatus::NotChecked => "not_checked",
    }
}

/// What [`AppService::watch_alarms`] tells while it watches a device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AlarmWatch {
    /// The device's alarm stream is open.
    Connected,
    /// The device's alarm stream ended and will be reopened.
    Disconnected,
    /// An alarm started on this camera.
    Alarm(
        ChannelId,
        vms_domain::AlarmKind,
        chrono::DateTime<chrono::Utc>,
        bool,
    ),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{PW, TestStore, service, service_with};
    use chrono::Utc;
    use parking_lot::Mutex;
    use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::Duration;
    use vms_security::SecretStore;

    const SECRET: &str = "s3cret-Device-pw";
    const NEW_SECRET: &str = "n3w-Device-pw";
    /// How long a paused password store call waits for another thread before it goes on.
    const PAUSE: Duration = Duration::from_millis(200);

    #[test]
    fn alarm_input_ignores_video_port_edits() {
        let site = Site::new("Lab", "UTC").unwrap();
        let device = Device::new(site.id, "Recorder", Vendor::Hikvision, "127.0.0.1");
        let channels = [Channel::new(device.id.clone(), 1, "Lobby").unwrap()];
        let mut edited = device.clone();
        edited.rtsp_port = 8554;
        assert!(same_alarm_input(&device, &channels, &edited, &channels));
    }

    #[test]
    fn alarm_input_ignores_camera_labels_and_video_paths() {
        let site = Site::new("Lab", "UTC").unwrap();
        let device = Device::new(site.id, "Recorder", Vendor::Hikvision, "127.0.0.1");
        let channel = Channel::new(device.id.clone(), 1, "Lobby").unwrap();
        let mut edited = channel.clone();
        edited.name = "Entrance".into();
        edited.live_path_override = Some("/video".into());
        assert!(same_alarm_input(&device, &[channel], &device, &[edited]));
    }

    #[test]
    fn alarm_input_changes_when_a_camera_is_discovered() {
        let site = Site::new("Lab", "UTC").unwrap();
        let device = Device::new(site.id, "Recorder", Vendor::Hikvision, "127.0.0.1");
        let channels = [Channel::new(device.id.clone(), 1, "Lobby").unwrap()];
        let discovered = [
            channels[0].clone(),
            Channel::new(device.id.clone(), 2, "Gate").unwrap(),
        ];
        assert!(!same_alarm_input(&device, &channels, &device, &discovered));
    }

    #[test]
    fn alarm_input_changes_when_the_alarm_endpoint_moves() {
        let site = Site::new("Lab", "UTC").unwrap();
        let device = Device::new(site.id, "Recorder", Vendor::Hikvision, "127.0.0.1");
        let channels = [Channel::new(device.id.clone(), 1, "Lobby").unwrap()];
        let mut edited = device.clone();
        edited.http_port = 8080;
        assert!(!same_alarm_input(&device, &channels, &edited, &channels));
    }

    /// An EZVIZ camera's video port on loopback. It wants a Digest sign-in for DESCRIBE and
    /// then describes the stream paths it has at that moment.
    struct VideoPort {
        port: u16,
        paths: Arc<Mutex<Vec<&'static str>>>,
    }

    impl VideoPort {
        fn start(paths: &[&'static str]) -> Self {
            Self::start_with_refusal(paths, None)
        }

        fn start_with_refusal(paths: &[&'static str], refused: Option<&'static str>) -> Self {
            Self::start_with_auth(paths, refused, true)
        }

        fn start_open(paths: &[&'static str]) -> Self {
            Self::start_with_auth(paths, None, false)
        }

        fn start_with_auth(
            paths: &[&'static str],
            refused: Option<&'static str>,
            auth: bool,
        ) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let paths = Arc::new(Mutex::new(paths.to_vec()));
            let has = paths.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    let has = has.clone();
                    std::thread::spawn(move || answer_rtsp(stream, &has, refused, auth));
                }
            });
            Self { port, paths }
        }

        /// From now on the camera has these stream paths.
        fn serve(&self, paths: &[&'static str]) {
            *self.paths.lock() = paths.to_vec();
        }
    }

    /// Answers RTSP requests on one connection until it closes.
    fn answer_rtsp(
        stream: TcpStream,
        has: &Mutex<Vec<&'static str>>,
        refused: Option<&str>,
        auth: bool,
    ) {
        const SDP: &str = "v=0\r\nm=video 0 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\n";
        let mut writer = stream.try_clone().unwrap();
        let mut reader = BufReader::new(stream);
        loop {
            let mut head = Vec::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                if line.trim().is_empty() {
                    break;
                }
                head.push(line.trim_end().to_string());
            }
            let header = |name: &str| {
                head.iter().skip(1).find_map(|l| {
                    let (key, value) = l.split_once(':')?;
                    key.trim()
                        .eq_ignore_ascii_case(name)
                        .then(|| value.trim().to_string())
                })
            };
            let cseq = header("cseq").unwrap_or_default();
            let mut request = head.first().map_or("", String::as_str).split_whitespace();
            let method = request.next().unwrap_or_default();
            let path = request
                .next()
                .and_then(|uri| uri.splitn(4, '/').nth(3))
                .map(|p| format!("/{p}"))
                .unwrap_or_default();
            let reply = if method == "OPTIONS" {
                format!("RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\n\r\n")
            } else if (auth && header("authorization").is_none()) || refused == Some(path.as_str())
            {
                format!(
                    "RTSP/1.0 401 Unauthorized\r\nCSeq: {cseq}\r\n\
                     WWW-Authenticate: Digest realm=\"cam\", nonce=\"5e7a1c\"\r\n\r\n"
                )
            } else if has.lock().contains(&path.as_str()) {
                format!(
                    "RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nContent-Type: application/sdp\r\n\
                     Content-Length: {}\r\n\r\n{SDP}",
                    SDP.len()
                )
            } else {
                format!("RTSP/1.0 404 Not Found\r\nCSeq: {cseq}\r\n\r\n")
            };
            if writer.write_all(reply.as_bytes()).is_err() {
                return;
            }
        }
    }

    fn cred() -> DeviceCredential {
        DeviceCredential::new("viewer", SECRET)
    }

    /// A web port that refuses every password with a Digest challenge, and the number of
    /// requests it read.
    fn refusing_web_port() -> (u16, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(AtomicUsize::new(0));
        let counted = requests.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let counted = counted.clone();
                std::thread::spawn(move || {
                    let mut writer = stream.try_clone().unwrap();
                    let mut reader = BufReader::new(stream);
                    loop {
                        let mut length = 0;
                        let mut lines = 0;
                        loop {
                            let mut line = String::new();
                            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                                return;
                            }
                            if line.trim().is_empty() {
                                break;
                            }
                            lines += 1;
                            if let Some((name, value)) = line.split_once(':')
                                && name.trim().eq_ignore_ascii_case("content-length")
                            {
                                length = value.trim().parse().unwrap_or(0);
                            }
                        }
                        if lines == 0 {
                            continue;
                        }
                        let mut body = vec![0u8; length];
                        if reader.read_exact(&mut body).is_err() {
                            return;
                        }
                        counted.fetch_add(1, Ordering::SeqCst);
                        let reply = "HTTP/1.1 401 Unauthorized\r\n\
                                     WWW-Authenticate: Digest realm=\"cam\", nonce=\"5e7a1c\", qop=\"auth\"\r\n\
                                     Content-Length: 0\r\n\r\n";
                        if writer.write_all(reply.as_bytes()).is_err() {
                            return;
                        }
                    }
                });
            }
        });
        (port, requests)
    }

    fn store_and_service() -> (Arc<TestStore>, AppService) {
        let store = Arc::new(TestStore::default());
        let svc = service_with(store.clone());
        (store, svc)
    }

    /// A loopback port nothing listens on: connecting to it is refused at once.
    fn closed_port() -> u16 {
        TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    }

    /// A listener that never accepts, to tell whether anything tried to connect.
    fn silent_listener() -> (TcpListener, u16) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        (listener, port)
    }

    fn nobody_connected(listener: &TcpListener) -> bool {
        matches!(listener.accept(), Err(e) if e.kind() == ErrorKind::WouldBlock)
    }

    fn saved_site(svc: &AppService, name: &str) -> Site {
        let site = Site::new(name, "Asia/Jakarta").unwrap();
        svc.save_site(&site).unwrap();
        site
    }

    /// A Hikvision recorder on loopback whose web and video ports refuse connections.
    fn recorder(site: &Site) -> Device {
        let mut d = Device::new(site.id.clone(), "NVR Lobby", Vendor::Hikvision, "127.0.0.1");
        d.http_port = closed_port();
        d.rtsp_port = closed_port();
        d
    }

    fn nvr_probe(channels: &[(u32, &str)]) -> ProbeResult {
        let now = Utc::now();
        let mut probe = ProbeResult::new(DeviceKind::Nvr, now);
        for (index, name) in channels {
            probe = probe.with_channel(ProbedChannel::new(*index, *name));
        }
        probe.model = Some("DS-7608NI".into());
        probe.serial = Some("DS7608-0001".into());
        probe.capabilities = CapabilitySet::new(vec![CapabilityRecord::new(
            CapabilityKind::LiveView,
            CapabilityStatus::Supported,
            "RTSP /Streaming/Channels/101 answered",
            now,
        )]);
        probe
    }

    /// A recorder with cameras "Lobby" and "Gate", added with [`cred`].
    fn added(svc: &AppService, site: &Site) -> Device {
        let mut d = recorder(site);
        svc.add_device(
            None,
            &mut d,
            Some(&cred()),
            &nvr_probe(&[(1, "Lobby"), (2, "Gate")]),
        )
        .unwrap();
        d
    }

    /// Another recorder, at `host`, with camera "Yard" and no serial number.
    fn added_at(
        svc: &AppService,
        site: &Site,
        host: &str,
        credential: Option<&DeviceCredential>,
    ) -> Device {
        let mut d = recorder(site);
        d.host = host.into();
        let mut probe = nvr_probe(&[(1, "Yard")]);
        probe.serial = None;
        svc.add_device(None, &mut d, credential, &probe).unwrap();
        d
    }

    /// (outcome, detail) of the audit rows with `action`, oldest first.
    fn audited(svc: &AppService, action: &str) -> Vec<(String, String)> {
        let mut rows: Vec<_> = svc
            .db
            .lock()
            .audit_events(1000)
            .unwrap()
            .into_iter()
            .filter(|e| e.action == action)
            .map(|e| (e.outcome, e.detail))
            .collect();
        rows.reverse();
        rows
    }

    fn sign_in_as_operator(svc: &AppService, grants: impl Fn(&User) -> Vec<Grant>) {
        let op = User::new("op", "Operator", Role::Operator).unwrap();
        svc.create_user(&op, PW, &grants(&op)).unwrap();
        svc.logout();
        svc.login("op", PW).unwrap();
    }

    #[test]
    fn certificate_attempts_audit_validation_failures_and_denials() {
        let svc = service();
        let site = saved_site(&svc, "Jakarta HQ");
        let mut draft = recorder(&site);
        assert!(svc.inspect_device_certificate(&draft, None).is_err());
        draft.https = true;
        assert!(
            svc.trust_device_certificate(&draft, None, "not a fingerprint")
                .is_err()
        );
        sign_in_as_operator(&svc, |_| vec![]);
        assert!(svc.trust_device_certificate(&draft, None, "").is_err());
        assert_eq!(audited(&svc, "device.certificate.inspect")[0].0, "failed");
        let rows = audited(&svc, "device.certificate.trust");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].0, "failed");
        assert_eq!(rows[1].0, "denied");
        assert!(
            rows.iter()
                .all(|(_, detail)| !detail.contains("not a fingerprint"))
        );
    }

    #[test]
    fn can_follows_role_grants_and_session_without_auditing() {
        let svc = service();
        assert!(svc.can(Action::ManageDevice));
        assert!(svc.can(Action::ManageUsers));
        let site = saved_site(&svc, "Jakarta HQ");
        let d = added(&svc, &site);
        let ch = svc.channels(&d.id).unwrap().remove(0);
        sign_in_as_operator(&svc, |op| {
            vec![Grant {
                user_id: op.id.clone(),
                scope: Scope::Channel(ch.id.clone()),
                action: Action::ViewLive,
            }]
        });
        assert!(!svc.can(Action::ManageDevice));
        assert!(!svc.can(Action::ViewLive), "a camera grant isn't global");
        assert!(svc.can_on_channel(&ch.id, Action::ViewLive));
        assert!(!svc.can_on_channel(&ch.id, Action::Export));
        assert!(!svc.can_on_channel(&ChannelId::new(), Action::ViewLive));
        svc.logout();
        assert!(!svc.can(Action::ViewLive));
        assert!(!svc.can_on_channel(&ch.id, Action::ViewLive));
        let events = svc.db.lock().audit_events(100).unwrap();
        assert!(events.iter().all(|e| e.outcome != "denied"), "{events:?}");
    }

    #[test]
    fn saved_passwords_are_checked_before_anything_is_sent() {
        let (store, svc) = store_and_service();
        let site = saved_site(&svc, "Jakarta HQ");
        let d = added(&svc, &site);
        let ch = svc.channels(&d.id).unwrap().remove(0);
        let live = |svc: &AppService| svc.live_stream(&ch.id, StreamQuality::Main);
        assert_eq!(live(&svc).unwrap().username.as_deref(), Some("viewer"));
        let problem = |svc: &AppService| live(svc).unwrap_err().device_problem();
        let set_ref = |r: Option<CredentialRef>| {
            let mut row = svc.db.lock().device(&d.id).unwrap();
            row.credential_ref = r;
            svc.db.lock().upsert_device(&row).unwrap();
        };

        // Another device's entry is never read, even when the reference points at it.
        let other_cred = DeviceCredential::new("other", "other-Device-pw");
        let other = added_at(&svc, &site, "192.168.1.30", Some(&other_cred));
        set_ref(other.credential_ref.clone());
        assert_eq!(problem(&svc), DeviceProblem::PasswordMissing);

        set_ref(None);
        assert_eq!(problem(&svc), DeviceProblem::PasswordMissing);

        let own = CredentialRef::for_device(&d.id);
        set_ref(Some(own.clone()));
        store.delete(&own).unwrap();
        assert_eq!(problem(&svc), DeviceProblem::PasswordMissing);

        store.put(&own, &cred()).unwrap();
        store.fail_get.store(true, Ordering::SeqCst);
        let err = live(&svc).unwrap_err();
        assert_eq!(err.device_problem(), DeviceProblem::SecretStoreUnavailable);
        store.fail_get.store(false, Ordering::SeqCst);
        assert!(live(&svc).is_ok());

        // A check of a device without a password never reaches the device.
        let (listener, port) = silent_listener();
        let mut row = svc.db.lock().device(&d.id).unwrap();
        row.http_port = port;
        row.credential_ref = None;
        svc.db.lock().upsert_device(&row).unwrap();
        let err = svc.probe_device(&d.id).unwrap_err();
        assert_eq!(err.device_problem(), DeviceProblem::PasswordMissing);
        assert!(nobody_connected(&listener));

        // Generic RTSP sources may have no password at all.
        let mut generic = Device::new(site.id.clone(), "Cam", Vendor::GenericRtsp, "10.0.0.9");
        svc.save_device(&mut generic, None).unwrap();
        let mut cam = Channel::new(generic.id.clone(), 1, "Cam").unwrap();
        cam.live_path_override = Some("/live".into());
        svc.save_channel(&cam).unwrap();
        let s = svc.live_stream(&cam.id, StreamQuality::Main).unwrap();
        assert_eq!((s.username, s.password), (None, None));
    }

    #[test]
    fn a_connection_test_saves_nothing_but_its_audit_row() {
        let (store, svc) = store_and_service();
        let site = saved_site(&svc, "Jakarta HQ");
        let video = VideoPort::start_open(&["/live"]);
        let mut generic = Device::new(site.id.clone(), "Cam", Vendor::GenericRtsp, "127.0.0.1");
        generic.rtsp_port = video.port;
        let probe = svc
            .test_device_with_rtsp_paths(&generic, None, None, Some(("/live", None)))
            .unwrap();
        assert_eq!(probe.channels.len(), 1);
        assert_eq!(probe.rtsp, RtspStatus::Verified);

        let draft = recorder(&site);
        let err = svc.test_device(&draft, Some(&cred()), None).unwrap_err();
        assert_eq!(err.device_problem(), DeviceProblem::Refused);
        assert_eq!(
            svc.test_device(&draft, None, None).unwrap_err(),
            VmsError::Validation(PASSWORD_REQUIRED.into())
        );

        assert!(svc.db.lock().devices(None).unwrap().is_empty());
        assert_eq!(store.puts.load(Ordering::SeqCst), 0);
        assert!(store.refs().is_empty());
        let rows = audited(&svc, "device.test");
        assert_eq!(
            rows,
            [
                (
                    "success".into(),
                    "vendor=generic_rtsp host=127.0.0.1 result=ok".into()
                ),
                (
                    "failed".into(),
                    "vendor=hikvision host=127.0.0.1 result=refused".into()
                ),
            ]
        );
    }

    #[test]
    fn a_saved_password_is_only_sent_to_its_own_address() {
        let svc = service();
        let site = saved_site(&svc, "Jakarta HQ");
        let d = added(&svc, &site);
        // Unchanged address: the saved password is used, and the device's port refuses.
        let err = svc.test_device(&d, None, Some(&d.id)).unwrap_err();
        assert_eq!(err.device_problem(), DeviceProblem::Refused);

        let (listener, port) = silent_listener();
        let changes: [&dyn Fn(&mut Device); 5] = [
            &|d| d.http_port = port,
            &|d| d.rtsp_port = port,
            &|d| d.https = true,
            &|d| d.host = "localhost".into(),
            &|d| d.vendor = Vendor::Dahua,
        ];
        for change in changes {
            let mut moved = d.clone();
            change(&mut moved);
            assert_eq!(
                svc.test_device(&moved, None, Some(&d.id)).unwrap_err(),
                VmsError::Validation(NEW_ADDRESS_NEEDS_PASSWORD.into())
            );
        }
        assert!(nobody_connected(&listener));
        // With a new password the new address is tried.
        let mut moved = d.clone();
        moved.http_port = closed_port();
        let err = svc
            .test_device(&moved, Some(&cred()), Some(&d.id))
            .unwrap_err();
        assert_eq!(err.device_problem(), DeviceProblem::Refused);

        // A saved device without a password has nothing to send.
        let bare = added_at(&svc, &site, "192.168.1.31", None);
        let err = svc.test_device(&bare, None, Some(&bare.id)).unwrap_err();
        assert_eq!(err.device_problem(), DeviceProblem::PasswordMissing);

        // Testing a saved device needs the right to manage it; unknown ids stay unknown.
        sign_in_as_operator(&svc, |_| Vec::new());
        assert!(matches!(
            svc.test_device(&d, None, Some(&d.id)),
            Err(VmsError::PermissionDenied { .. })
        ));
        assert!(matches!(
            svc.test_device(&d, None, Some(&DeviceId::new())),
            Err(VmsError::PermissionDenied { .. })
        ));
    }

    #[test]
    fn a_device_without_a_saved_password_moves_without_one() {
        let svc = service();
        let site = saved_site(&svc, "Jakarta HQ");
        let mut cam = Device::new(site.id.clone(), "Cam", Vendor::GenericRtsp, "10.0.0.9");
        let probe = ProbeResult::new(DeviceKind::Unknown, Utc::now())
            .with_channel(ProbedChannel::new(1, "Cam").with_live_path("/live"));
        svc.add_device(None, &mut cam, None, &probe).unwrap();
        let mut moved = cam.clone();
        let video = VideoPort::start_open(&["/live"]);
        moved.host = "127.0.0.1".into();
        moved.rtsp_port = video.port;
        svc.test_device(&moved, None, Some(&cam.id)).unwrap();
        svc.update_device(&moved, CredentialChange::Keep, None)
            .unwrap();
        let stored = svc.db.lock().device(&cam.id).unwrap();
        assert_eq!(
            (stored.host.as_str(), stored.rtsp_port),
            ("127.0.0.1", video.port)
        );
        assert_eq!(stored.credential_ref, None);
    }

    #[test]
    fn adding_saves_the_site_device_cameras_and_password_together() {
        let (store, svc) = store_and_service();
        let site = Site::new("Bandung", "Asia/Jakarta").unwrap();
        let mut d = Device::new(SiteId::new(), "NVR Lobby", Vendor::Hikvision, "127.0.0.1");
        d.credential_ref = Some(CredentialRef::from_raw("unified-vms/device/someone-else"));
        d.clock_offset_ms = Some(i64::MAX);
        let mut probe = nvr_probe(&[(1, "Lobby")])
            .with_channel(ProbedChannel::new(2, "Gate").with_sub_path("/Streaming/Channels/201"));
        probe.device_time = Some(probe.probed_at + chrono::Duration::milliseconds(1500));
        let channels = svc
            .add_device(Some(&site), &mut d, Some(&cred()), &probe)
            .unwrap();

        assert_eq!(d.site_id, site.id);
        assert_eq!(svc.db.lock().site(&site.id).unwrap(), site);
        let names: Vec<_> = channels.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["Lobby", "Gate"]);
        assert_eq!(channels[0].sub_path_override, None);
        assert_eq!(
            channels[1].sub_path_override.as_deref(),
            Some("/Streaming/Channels/201")
        );
        let stored = svc.db.lock().device(&d.id).unwrap();
        assert_eq!(stored, d);
        assert_eq!(stored.kind, DeviceKind::Nvr);
        assert_eq!(stored.model.as_deref(), Some("DS-7608NI"));
        assert_eq!(stored.serial.as_deref(), Some("DS7608-0001"));
        assert_eq!(stored.clock_offset_ms, Some(1500));
        assert!(stored.last_probed_at.is_some());
        let key = CredentialRef::for_device(&d.id);
        assert_eq!(stored.credential_ref, Some(key.clone()));
        assert_eq!(store.refs(), [key.as_str()]);
        assert_eq!(store.password(&key).as_deref(), Some(SECRET));
        assert_eq!(
            svc.capabilities(&d.id)
                .unwrap()
                .status(CapabilityKind::LiveView, None),
            CapabilityStatus::Supported
        );
        assert_eq!(audited(&svc, "site.save").len(), 1);
        let rows = audited(&svc, "device.add");
        assert_eq!(rows.len(), 1);
        assert!(
            rows[0].1.contains("channels=2 credential=saved"),
            "{rows:?}"
        );
    }

    #[test]
    fn an_ezviz_camera_is_known_by_its_video_port_and_named_after_itself() {
        let svc = service();
        let site = saved_site(&svc, "Rumah");
        let probe = |main: &str| {
            ProbeResult::new(DeviceKind::IpCamera, Utc::now()).with_channel(
                ProbedChannel::new(1, "Camera")
                    .with_live_path(main)
                    .with_sub_path("/ch1/sub"),
            )
        };
        let code = DeviceCredential::new("admin", "ABCDEF");
        let mut cam = Device::new(site.id.clone(), "Teras", Vendor::Ezviz, "203.0.113.7");
        cam.rtsp_port = 10554;
        let channels = svc
            .add_device(None, &mut cam, Some(&code), &probe("/ch1/main"))
            .unwrap();
        assert_eq!(cam.http_port, 10554);
        assert_eq!(channels.len(), 1);
        assert_eq!(channels[0].name, "Teras");
        assert_eq!(channels[0].live_path_override.as_deref(), Some("/ch1/main"));
        assert_eq!(channels[0].sub_path_override.as_deref(), Some("/ch1/sub"));

        // Another camera behind the same router has its own forwarded video port.
        let mut other = Device::new(site.id.clone(), "Garasi", Vendor::Ezviz, "203.0.113.7");
        other.rtsp_port = 10555;
        svc.add_device(None, &mut other, Some(&code), &probe("/ch1/main"))
            .unwrap();
        let mut again = Device::new(site.id.clone(), "Teras 2", Vendor::Ezviz, "203.0.113.7");
        again.rtsp_port = 10554;
        assert_eq!(
            svc.add_device(None, &mut again, Some(&code), &probe("/ch1/main"))
                .unwrap_err(),
            already_added("Teras")
        );

        // Editing the video port moves the web port along.
        let mut moved = cam.clone();
        moved.rtsp_port = 10556;
        svc.update_device(&moved, CredentialChange::Replace(code.clone()), None)
            .unwrap();
        let stored = svc.db.lock().device(&cam.id).unwrap();
        assert_eq!((stored.http_port, stored.rtsp_port), (10556, 10556));
    }

    #[test]
    fn a_device_already_added_is_refused_before_its_password_is_saved() {
        let (store, svc) = store_and_service();
        let site = saved_site(&svc, "Jakarta HQ");
        let d = added(&svc, &site);
        let puts = store.puts.load(Ordering::SeqCst);
        let probe = nvr_probe(&[(1, "Lobby")]);

        let mut same_place = recorder(&site);
        same_place.name = "Other".into();
        same_place.host = "127.0.0.1".into();
        same_place.http_port = d.http_port;
        let mut same_serial = recorder(&site);
        same_serial.host = "nvr.local".into();
        let mut same_id = recorder(&site);
        same_id.id = d.id.clone();
        same_id.host = "192.168.1.40".into();
        let mut other_transport = recorder(&site);
        other_transport.vendor = Vendor::HikConnect;
        other_transport.host = "DS7608-0001".into();
        for mut dup in [same_place, same_serial, same_id, other_transport] {
            assert_eq!(
                svc.add_device(None, &mut dup, Some(&cred()), &probe)
                    .unwrap_err(),
                already_added("NVR Lobby")
            );
        }
        assert_eq!(store.puts.load(Ordering::SeqCst), puts);

        // The same serial number from another brand is another device.
        let mut dahua = recorder(&site);
        dahua.vendor = Vendor::Dahua;
        dahua.host = "192.168.1.108".into();
        svc.add_device(None, &mut dahua, Some(&cred()), &probe)
            .unwrap();
    }

    #[test]
    fn a_second_add_of_the_same_device_waits_and_leaves_the_first_password() {
        let (store, svc) = store_and_service();
        let svc = Arc::new(svc);
        let site = saved_site(&svc, "Jakarta HQ");
        let device = recorder(&site);
        let key = CredentialRef::for_device(&device.id);
        // The first add stops while saving its password, until the second add is done or
        // has waited long enough.
        let (paused_tx, paused) = mpsc::channel();
        let (resume, resume_rx) = mpsc::channel::<()>();
        let mut first = true;
        store.on_put(move |_| {
            if std::mem::take(&mut first) {
                paused_tx.send(()).unwrap();
                let _ = resume_rx.recv_timeout(PAUSE);
            }
            Ok(())
        });
        let add = |password: &'static str| {
            let svc = svc.clone();
            let mut device = device.clone();
            std::thread::spawn(move || {
                let credential = DeviceCredential::new("viewer", password);
                let probe = nvr_probe(&[(1, "Lobby")]);
                svc.add_device(None, &mut device, Some(&credential), &probe)
            })
        };
        let first_add = add(SECRET);
        paused.recv_timeout(Duration::from_secs(10)).unwrap();
        let second_add = add(NEW_SECRET).join().unwrap();
        let _ = resume.send(());
        first_add.join().unwrap().unwrap();
        assert_eq!(second_add.unwrap_err(), already_added("NVR Lobby"));
        assert_eq!(
            store.puts.load(Ordering::SeqCst),
            1,
            "refused before saving"
        );
        assert_eq!(store.password(&key).as_deref(), Some(SECRET));
        let stored = svc.db.lock().device(&device.id).unwrap();
        assert_eq!(stored.credential_ref, Some(key));
        assert_eq!(audited(&svc, "device.add").len(), 1);
    }

    #[test]
    fn onvif_reprobe_keeps_channel_ids_bound_to_their_sources() {
        let (_, svc) = store_and_service();
        let site = saved_site(&svc, "Jakarta HQ");
        let mut device = Device::new(site.id, "Recorder", Vendor::Onvif, "192.0.2.1");
        let make_probe = |tokens: &[&str]| {
            let mut result = ProbeResult::new(DeviceKind::Nvr, Utc::now());
            result.channels = tokens
                .iter()
                .zip(1..)
                .map(|(token, index)| {
                    let mut channel = ProbedChannel::new(index, *token);
                    channel.onvif_source_token = Some((*token).to_string());
                    channel
                })
                .collect();
            result
        };
        let before = svc
            .add_device(None, &mut device, None, &make_probe(&["back", "front"]))
            .unwrap();
        let db = svc.db.lock();
        let after = db
            .write(|db| {
                AppService::apply_probe(db, &device.id, &device, &make_probe(&["front", "yard"]))
            })
            .unwrap();
        assert_eq!(before, after[..2]);
        assert_eq!(after[2].onvif_source_token.as_deref(), Some("yard"));
        assert_ne!(after[2].id, before[0].id);
    }

    #[test]
    fn a_failed_add_saves_nothing_and_deletes_the_new_password() {
        let (store, svc) = store_and_service();
        let taken = saved_site(&svc, "Jakarta HQ");
        let probe = nvr_probe(&[(1, "Lobby")]);

        // The new site's name is taken.
        let clash = Site::new("Jakarta HQ", "Asia/Jakarta").unwrap();
        let mut d = recorder(&taken);
        let err = svc
            .add_device(Some(&clash), &mut d, Some(&cred()), &probe)
            .unwrap_err();
        assert_eq!(
            err,
            VmsError::Validation("a site with this name already exists".into())
        );
        // The device's site is gone.
        let mut lost = recorder(&taken);
        lost.site_id = SiteId::new();
        let err = svc
            .add_device(None, &mut lost, Some(&cred()), &probe)
            .unwrap_err();
        assert_eq!(
            err,
            VmsError::Validation("referenced item no longer exists".into())
        );

        assert_eq!(store.puts.load(Ordering::SeqCst), 2, "saved first");
        assert!(store.refs().is_empty(), "and deleted again");
        assert!(svc.db.lock().devices(None).unwrap().is_empty());
        assert_eq!(svc.db.lock().sites().unwrap(), [taken]);
        assert!(audited(&svc, "device.add").is_empty());

        // A password store that can't save stops the add before the database.
        store.fail_put.store(true, Ordering::SeqCst);
        let err = svc
            .add_device(None, &mut d, Some(&cred()), &probe)
            .unwrap_err();
        assert_eq!(err.device_problem(), DeviceProblem::SecretStoreUnavailable);
        assert!(svc.db.lock().devices(None).unwrap().is_empty());
    }

    #[test]
    fn a_probe_keeps_what_people_set_and_adds_new_cameras() {
        let svc = service();
        let site = saved_site(&svc, "Jakarta HQ");
        let d = added(&svc, &site);
        let area = Area::new(site.id.clone(), None, "Lantai 1").unwrap();
        svc.db.lock().upsert_area(&area).unwrap();
        let saved = svc.channels(&d.id).unwrap();
        let mut lobby = saved[0].clone();
        lobby.name = "Kasir".into();
        lobby.area_id = Some(area.id.clone());
        lobby.enabled = false;
        lobby.live_path_override = Some("/custom/main".into());
        svc.save_channel(&lobby).unwrap();
        let gate = saved[1].clone();

        let mut probe = nvr_probe(&[]);
        probe = probe
            .with_channel(
                ProbedChannel::new(1, "Camera 01")
                    .with_live_path("/probed/101")
                    .with_sub_path("/probed/102"),
            )
            .with_channel(ProbedChannel::new(3, "Gudang").with_live_path("/probed/301"))
            .with_channel(ProbedChannel::new(3, "Twice"))
            .with_channel(ProbedChannel::new(MAX_CHANNEL_INDEX + 1, "Too far"))
            .with_channel(ProbedChannel::new(4, "\u{202E}"));
        probe.model = Some("DS-7616NI".into());
        probe.capabilities = CapabilitySet::default();
        let channels = svc
            .db
            .lock()
            .write(|db| AppService::apply_probe(db, &d.id, &d, &probe))
            .unwrap();

        assert_eq!(channels.len(), 4);
        let kept = &channels[0];
        assert_eq!(kept.id, lobby.id);
        assert_eq!(kept.name, "Kasir");
        assert_eq!(kept.area_id, Some(area.id));
        assert!(!kept.enabled);
        assert_eq!(kept.live_path_override.as_deref(), Some("/custom/main"));
        assert_eq!(kept.sub_path_override.as_deref(), Some("/probed/102"));
        assert_eq!(channels[1], gate, "a camera the probe didn't list stays");
        assert_eq!(channels[2].name, "Gudang");
        assert_eq!(
            channels[2].live_path_override.as_deref(),
            Some("/probed/301")
        );
        assert_eq!(channels[3].name, "Camera 4");
        let stored = svc.db.lock().device(&d.id).unwrap();
        assert_eq!(stored.model.as_deref(), Some("DS-7616NI"));
        assert_eq!(stored.serial.as_deref(), Some("DS7608-0001"));
        assert!(svc.capabilities(&d.id).unwrap().records().is_empty());
    }

    #[test]
    fn a_probe_replaces_only_paths_its_verified_check_proved_wrong() {
        let svc = service();
        let site = saved_site(&svc, "Jakarta HQ");
        let d = added(&svc, &site);
        let mut lobby = svc.channels(&d.id).unwrap().remove(0);
        lobby.live_path_override = Some("/old/main".into());
        lobby.sub_path_override = Some("/Streaming/Channels/101".into());
        svc.save_channel(&lobby).unwrap();
        let probe = |rtsp| {
            let mut probe = nvr_probe(&[])
                .with_channel(
                    ProbedChannel::new(1, "Lobby")
                        .with_live_path("/new/main")
                        .replacing_saved_paths(true, true),
                )
                .with_channel(
                    ProbedChannel::new(2, "Gate").with_sub_path("/Streaming/Channels/201"),
                );
            probe.rtsp = rtsp;
            probe
        };
        let apply = |probe: &ProbeResult| {
            svc.db
                .lock()
                .write(|db| AppService::apply_probe(db, &d.id, &d, probe))
                .unwrap()
        };

        // Without a verified sign-in nothing is replaced; missing paths are still filled.
        let channels = apply(&probe(RtspStatus::NotChecked));
        assert_eq!(channels[0].live_path_override.as_deref(), Some("/old/main"));
        assert_eq!(
            channels[0].sub_path_override.as_deref(),
            Some("/Streaming/Channels/101")
        );
        assert_eq!(
            channels[1].sub_path_override.as_deref(),
            Some("/Streaming/Channels/201")
        );

        // Verified: replaced, and a sub path of `None` goes back to the brand's default.
        let channels = apply(&probe(RtspStatus::Verified));
        assert_eq!(channels[0].live_path_override.as_deref(), Some("/new/main"));
        assert_eq!(channels[0].sub_path_override, None);
        assert_eq!(channels[0].name, "Lobby");
        assert_eq!(
            channels[1].sub_path_override.as_deref(),
            Some("/Streaming/Channels/201"),
            "a path the probe doesn't replace stays"
        );
    }

    #[test]
    fn a_check_saves_the_stream_paths_an_ezviz_camera_answers_on_now() {
        let svc = service();
        let site = saved_site(&svc, "Rumah");
        let video = VideoPort::start(&["/ch1/main"]);
        let code = DeviceCredential::new("admin", "ABCDEF");
        let mut cam = Device::new(site.id.clone(), "Teras", Vendor::Ezviz, "127.0.0.1");
        cam.rtsp_port = video.port;

        // Added while the sub stream is off: the main stream stands in for it.
        let probe = svc.test_device(&cam, Some(&code), None).unwrap();
        assert_eq!(probe.rtsp, RtspStatus::Verified);
        assert_eq!(probe.warnings.len(), 1, "{:?}", probe.warnings);
        svc.add_device(None, &mut cam, Some(&code), &probe).unwrap();
        let saved = svc.channels(&cam.id).unwrap().remove(0);
        assert_eq!(saved.sub_path_override.as_deref(), Some("/ch1/main"));

        // Turned on in the EZVIZ app: the next check finds it and saves it.
        video.serve(&["/ch1/main", "/ch1/sub"]);
        let again = svc.probe_device(&cam.id).unwrap();
        assert!(again.warnings.is_empty(), "{:?}", again.warnings);
        let saved = svc.channels(&cam.id).unwrap().remove(0);
        assert_eq!(saved.live_path_override.as_deref(), Some("/ch1/main"));
        assert_eq!(saved.sub_path_override.as_deref(), Some("/ch1/sub"));
        let sub = svc.live_stream(&saved.id, StreamQuality::Sub).unwrap();
        assert_eq!(sub.uri, format!("rtsp://127.0.0.1:{}/ch1/sub", video.port));

        // After a firmware change the camera answers on other paths: the saved ones the
        // check found missing are replaced, so live view uses what the check verified.
        video.serve(&["/Streaming/Channels/101", "/Streaming/Channels/102"]);
        svc.probe_device(&cam.id).unwrap();
        let saved = svc.channels(&cam.id).unwrap().remove(0);
        assert_eq!(saved.name, "Teras");
        let main = svc.live_stream(&saved.id, StreamQuality::Main).unwrap();
        assert_eq!(
            main.uri,
            format!("rtsp://127.0.0.1:{}/Streaming/Channels/101", video.port)
        );
        assert_eq!(
            saved.sub_path_override.as_deref(),
            Some("/Streaming/Channels/102")
        );
    }

    #[test]
    fn an_ezviz_path_refresh_refusal_does_not_block_other_streams() {
        let svc = service();
        let site = saved_site(&svc, "Rumah");
        let original = VideoPort::start(&["/ch1/main", "/ch1/sub"]);
        let moved = VideoPort::start_with_refusal(&["/ch1/sub"], Some("/ch1/main"));
        let code = DeviceCredential::new("admin", "ABCDEF");
        let mut camera = Device::new(site.id, "Teras", Vendor::Ezviz, "127.0.0.1");
        camera.rtsp_port = original.port;
        let probe = svc.test_device(&camera, Some(&code), None).unwrap();
        let channels = svc
            .add_device(None, &mut camera, Some(&code), &probe)
            .unwrap();
        camera.rtsp_port = moved.port;
        svc.update_device_preserving_capabilities(&camera, CredentialChange::Replace(code.clone()))
            .unwrap();
        let saved = svc.db.lock().device(&camera.id).unwrap();

        let error = svc.refresh_stream_paths(&saved).unwrap_err();
        assert!(matches!(
            error.device_problem(),
            DeviceProblem::CredentialsRejected { .. }
        ));
        assert_eq!(svc.channels(&camera.id).unwrap(), channels);
        assert!(!vms_media::is_rejected(
            &saved.host,
            moved.port,
            &code.username,
            code.password.expose()
        ));
    }

    #[test]
    fn a_probe_never_brings_a_device_back_or_lands_on_an_edited_one() {
        let svc = service();
        let site = saved_site(&svc, "Jakarta HQ");
        let d = added(&svc, &site);
        let mut probe = nvr_probe(&[(1, "Lobby"), (2, "Gate"), (3, "New")]);
        probe.model = Some("Other model".into());
        let apply = |svc: &AppService| {
            svc.db
                .lock()
                .write(|db| AppService::apply_probe(db, &d.id, &d, &probe))
        };

        let mut edited = svc.db.lock().device(&d.id).unwrap();
        edited.host = "192.168.1.99".into();
        svc.db.lock().upsert_device(&edited).unwrap();
        assert_eq!(
            apply(&svc).unwrap_err(),
            VmsError::Validation(DEVICE_CHANGED.into())
        );
        assert_eq!(svc.db.lock().device(&d.id).unwrap(), edited);
        assert_eq!(svc.channels(&d.id).unwrap().len(), 2);

        svc.delete_device(&d.id).unwrap();
        assert!(matches!(apply(&svc), Err(VmsError::NotFound { .. })));
        assert!(matches!(
            svc.db.lock().device(&d.id),
            Err(VmsError::NotFound { .. })
        ));
    }

    #[test]
    fn a_refused_password_stays_off_searches_until_a_check_passes() {
        let svc = service();
        let site = saved_site(&svc, "Jakarta HQ");
        let (web, requests) = refusing_web_port();
        let mut d = recorder(&site);
        d.http_port = web;
        svc.add_device(None, &mut d, Some(&cred()), &nvr_probe(&[(1, "Lobby")]))
            .unwrap();
        let channel = svc.channels(&d.id).unwrap().remove(0);
        let refused =
            |password: &str| vms_media::is_rejected("127.0.0.1", d.rtsp_port, "viewer", password);
        assert!(!refused(SECRET));

        // The check is refused: video and searches stop sending the password.
        let err = svc.probe_device(&d.id).unwrap_err();
        assert!(refused_sign_in(&err), "{err:?}");
        assert!(refused(SECRET));
        let asked = requests.load(Ordering::SeqCst);
        let range = TimeRange::new(Utc::now() - chrono::Duration::hours(1), Utc::now()).unwrap();
        let err = svc.search_recordings(&channel.id, range).unwrap_err();
        assert_eq!(
            err.device_problem(),
            DeviceProblem::CredentialsRejected { tries_left: None }
        );
        assert_eq!(requests.load(Ordering::SeqCst), asked, "nothing was sent");
        let rows = audited(&svc, "recording.search");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, "failed");

        // Once a check passes, a search asks the device again, and its refusal counts too.
        vms_media::clear_rejections("127.0.0.1", d.rtsp_port);
        let err = svc.search_recordings(&channel.id, range).unwrap_err();
        assert!(refused_sign_in(&err), "{err:?}");
        assert!(requests.load(Ordering::SeqCst) > asked);
        assert!(refused(SECRET));

        // A test of another password that the device refuses counts for that password.
        let other = DeviceCredential::new("viewer", NEW_SECRET);
        assert!(svc.test_device(&d, Some(&other), Some(&d.id)).is_err());
        assert!(refused(NEW_SECRET));
        vms_media::clear_rejections("127.0.0.1", d.rtsp_port);
    }

    #[test]
    fn an_edit_lifts_a_refusal_only_with_new_connection_values_or_a_passing_check() {
        let svc = service();
        let site = saved_site(&svc, "Jakarta HQ");
        let d = added(&svc, &site);
        let refused =
            |password: &str| vms_media::is_rejected("127.0.0.1", d.rtsp_port, "viewer", password);
        let refuse = || vms_media::note_rejection("127.0.0.1", d.rtsp_port, "viewer", SECRET);
        refuse();
        // Renamed, with the same password at the same address: still refused.
        let mut renamed = d.clone();
        renamed.name = "NVR Lobi".into();
        svc.update_device(&renamed, CredentialChange::Keep, None)
            .unwrap();
        assert!(refused(SECRET));
        // A check of these values that passed lifts it: the device's sign-in accepted the
        // password, even if the video sign-in refused the camera it checked (the account may
        // not watch it) or asks for Basic (video's pre-check finds that again, sending
        // nothing).
        let mut probe = nvr_probe(&[(1, "Lobby"), (2, "Gate")]);
        for rtsp in [
            RtspStatus::UnsupportedAuth,
            RtspStatus::CredentialsRejected,
            RtspStatus::Verified,
        ] {
            probe.rtsp = rtsp;
            svc.update_device(&renamed, CredentialChange::Keep, Some(&probe))
                .unwrap();
            assert!(!refused(SECRET), "{rtsp:?}");
            refuse();
        }
        // So does a new password.
        let new = DeviceCredential::new("viewer", NEW_SECRET);
        svc.update_device(&renamed, CredentialChange::Replace(new), None)
            .unwrap();
        assert!(!refused(SECRET));
    }

    #[test]
    fn a_failed_check_is_audited_and_changes_nothing() {
        let svc = service();
        let site = saved_site(&svc, "Jakarta HQ");
        let d = added(&svc, &site);
        let before = svc.db.lock().device(&d.id).unwrap();
        let err = svc.probe_device(&d.id).unwrap_err();
        assert_eq!(err.device_problem(), DeviceProblem::Refused);
        assert_eq!(svc.db.lock().device(&d.id).unwrap(), before);
        let rows = audited(&svc, "device.probe");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, "failed");
        assert!(rows[0].1.starts_with("result=refused "), "{rows:?}");
    }

    #[test]
    fn an_update_keeps_replaces_or_removes_the_password() {
        let (store, svc) = store_and_service();
        let jakarta = saved_site(&svc, "Jakarta HQ");
        let bandung = saved_site(&svc, "Bandung");
        let d = added(&svc, &jakarta);
        let key = CredentialRef::for_device(&d.id);

        // Name and site change at the same address: the password stays. The brand, the
        // reference and what probes found never come from the caller.
        let mut edit = d.clone();
        edit.name = "NVR Lobi".into();
        edit.site_id = bandung.id.clone();
        edit.vendor = Vendor::Dahua;
        edit.model = Some("forged".into());
        edit.credential_ref = Some(CredentialRef::from_raw("unified-vms/device/other"));
        let channels = svc
            .update_device(&edit, CredentialChange::Keep, None)
            .unwrap();
        assert_eq!(channels.len(), 2);
        let stored = svc.db.lock().device(&d.id).unwrap();
        assert_eq!(stored.name, "NVR Lobi");
        assert_eq!(stored.site_id, bandung.id);
        assert_eq!(stored.vendor, Vendor::Hikvision);
        assert_eq!(stored.model.as_deref(), Some("DS-7608NI"));
        assert_eq!(stored.credential_ref, Some(key.clone()));
        assert_eq!(store.password(&key).as_deref(), Some(SECRET));
        assert!(!svc.capabilities(&d.id).unwrap().records().is_empty());

        // A new address needs a new password.
        let mut moved = stored.clone();
        moved.host = "192.168.1.65".into();
        assert_eq!(
            svc.update_device(&moved, CredentialChange::Keep, None)
                .unwrap_err(),
            VmsError::Validation(NEW_ADDRESS_NEEDS_PASSWORD.into())
        );
        let new = DeviceCredential::new("admin", NEW_SECRET);
        svc.update_device(&moved, CredentialChange::Replace(new.clone()), None)
            .unwrap();
        assert_eq!(store.password(&key).as_deref(), Some(NEW_SECRET));
        let stored = svc.db.lock().device(&d.id).unwrap();
        assert_eq!(stored.host, "192.168.1.65");
        assert!(
            svc.capabilities(&d.id).unwrap().records().is_empty(),
            "evidence of the old address is cleared"
        );

        // With the probe of the new address, what it found is saved.
        let mut back = stored.clone();
        back.host = "127.0.0.1".into();
        let probe = nvr_probe(&[(1, "Lobby"), (2, "Gate"), (3, "Gudang")]);
        let channels = svc
            .update_device(&back, CredentialChange::Replace(new), Some(&probe))
            .unwrap();
        assert_eq!(channels.len(), 3);
        assert!(!svc.capabilities(&d.id).unwrap().records().is_empty());

        // Removing the password deletes it from the store.
        svc.update_device(&back, CredentialChange::Remove, None)
            .unwrap();
        assert_eq!(svc.db.lock().device(&d.id).unwrap().credential_ref, None);
        assert!(!store.has(&key));

        let details: Vec<_> = audited(&svc, "device.update")
            .into_iter()
            .map(|(_, detail)| detail)
            .collect();
        let (web, video) = (d.http_port, d.rtsp_port);
        assert_eq!(
            details,
            [
                format!(
                    "host=127.0.0.1->127.0.0.1 http_port={web}->{web} rtsp_port={video}->{video} https=false->false credential=keep"
                ),
                format!(
                    "host=127.0.0.1->192.168.1.65 http_port={web}->{web} rtsp_port={video}->{video} https=false->false credential=replace"
                ),
                format!(
                    "host=192.168.1.65->127.0.0.1 http_port={web}->{web} rtsp_port={video}->{video} https=false->false credential=replace"
                ),
                format!(
                    "host=127.0.0.1->127.0.0.1 http_port={web}->{web} rtsp_port={video}->{video} https=false->false credential=remove"
                ),
            ]
        );
    }

    #[test]
    fn a_failed_update_puts_the_previous_password_back() {
        let (store, svc) = store_and_service();
        let site = saved_site(&svc, "Jakarta HQ");
        let d = added(&svc, &site);
        let key = CredentialRef::for_device(&d.id);
        let new = || CredentialChange::Replace(DeviceCredential::new("admin", NEW_SECRET));

        let mut lost = d.clone();
        lost.site_id = SiteId::new();
        assert_eq!(
            svc.update_device(&lost, new(), None).unwrap_err(),
            VmsError::Validation("referenced item no longer exists".into())
        );
        assert_eq!(store.password(&key).as_deref(), Some(SECRET));
        assert_eq!(svc.db.lock().device(&d.id).unwrap(), d);

        // A device that had no password is left without one.
        let bare = added_at(&svc, &site, "192.168.1.31", None);
        let mut lost = bare.clone();
        lost.site_id = SiteId::new();
        assert!(svc.update_device(&lost, new(), None).is_err());
        assert!(!store.has(&CredentialRef::for_device(&bare.id)));

        // A store that can't be read: nothing is written anywhere.
        store.fail_get.store(true, Ordering::SeqCst);
        let puts = store.puts.load(Ordering::SeqCst);
        let err = svc.update_device(&d, new(), None).unwrap_err();
        assert_eq!(err.device_problem(), DeviceProblem::SecretStoreUnavailable);
        assert_eq!(store.puts.load(Ordering::SeqCst), puts);
        assert!(audited(&svc, "device.update").is_empty());
    }

    #[test]
    fn the_saved_username_is_read_from_the_devices_own_entry() {
        let (store, svc) = store_and_service();
        let site = saved_site(&svc, "Jakarta HQ");
        let d = added(&svc, &site);
        assert_eq!(
            svc.device_username(&d.id).unwrap().as_deref(),
            Some("viewer")
        );
        let bare = added_at(&svc, &site, "192.168.1.31", None);
        assert_eq!(svc.device_username(&bare.id).unwrap(), None);
        store.fail_get.store(true, Ordering::SeqCst);
        assert_eq!(
            svc.device_username(&d.id).unwrap_err().device_problem(),
            DeviceProblem::SecretStoreUnavailable
        );
        store.fail_get.store(false, Ordering::SeqCst);
        sign_in_as_operator(&svc, |_| Vec::new());
        assert!(matches!(
            svc.device_username(&d.id),
            Err(VmsError::PermissionDenied { .. })
        ));
    }

    #[test]
    fn removing_a_device_survives_a_failing_password_store() {
        let (store, svc) = store_and_service();
        let site = saved_site(&svc, "Jakarta HQ");
        let d = added(&svc, &site);
        let key = CredentialRef::for_device(&d.id);
        store.fail_delete.store(true, Ordering::SeqCst);
        svc.delete_device(&d.id).unwrap();
        assert!(svc.db.lock().devices(None).unwrap().is_empty());
        assert!(store.has(&key), "the store refused");
        store.fail_delete.store(false, Ordering::SeqCst);

        let d2 = added(&svc, &site);
        svc.delete_device(&d2.id).unwrap();
        assert!(!store.has(&CredentialRef::for_device(&d2.id)));
        let rows = audited(&svc, "device.delete");
        assert_eq!(
            rows,
            [
                ("success".into(), "name=NVR Lobby credential=kept".into()),
                ("success".into(), "name=NVR Lobby credential=deleted".into()),
            ]
        );

        // Only those who may manage devices learn whether an id exists.
        assert!(matches!(
            svc.delete_device(&DeviceId::new()),
            Err(VmsError::NotFound { .. })
        ));
        let d3 = added(&svc, &site);
        sign_in_as_operator(&svc, |_| Vec::new());
        for id in [DeviceId::new(), d3.id] {
            assert!(matches!(
                svc.delete_device(&id),
                Err(VmsError::PermissionDenied { .. })
            ));
        }
    }

    #[test]
    fn only_an_empty_site_can_be_removed() {
        let svc = service();
        let site = saved_site(&svc, "Jakarta HQ");
        let d = added(&svc, &site);
        assert_eq!(
            svc.delete_site(&site.id).unwrap_err(),
            VmsError::Validation("remove the site's devices before deleting it".into())
        );
        svc.delete_device(&d.id).unwrap();
        svc.delete_site(&site.id).unwrap();
        assert!(svc.db.lock().sites().unwrap().is_empty());
        assert_eq!(
            audited(&svc, "site.delete"),
            [("success".into(), "Jakarta HQ".into())]
        );
        assert!(matches!(
            svc.delete_site(&site.id),
            Err(VmsError::NotFound { .. })
        ));
        let other = saved_site(&svc, "Bandung");
        sign_in_as_operator(&svc, |_| Vec::new());
        assert!(matches!(
            svc.delete_site(&other.id),
            Err(VmsError::PermissionDenied { .. })
        ));
    }

    #[test]
    fn secrets_ok_reports_whether_the_store_works() {
        let (store, svc) = store_and_service();
        svc.secrets_ok().unwrap();
        assert!(store.refs().is_empty());
        store.fail_get.store(true, Ordering::SeqCst);
        assert_eq!(
            svc.secrets_ok().unwrap_err().device_problem(),
            DeviceProblem::SecretStoreUnavailable
        );
        assert!(store.refs().is_empty(), "the check entry is deleted anyway");
    }

    #[test]
    fn device_passwords_never_reach_sqlite_audit_or_debug_output() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(TestStore::default());
        let svc = AppService::new(
            Database::open(dir.path().join("vms.db")).unwrap(),
            store.clone(),
        );
        svc.bootstrap_admin("admin", "Admin", PW).unwrap();
        svc.login("admin", PW).unwrap();
        let site = saved_site(&svc, "Jakarta HQ");
        let draft = recorder(&site);
        assert!(svc.test_device(&draft, Some(&cred()), None).is_err());
        let d = added(&svc, &site);
        assert!(svc.test_device(&d, None, Some(&d.id)).is_err());
        assert!(svc.probe_device(&d.id).is_err());
        let replace = CredentialChange::Replace(DeviceCredential::new("admin", NEW_SECRET));
        let mut moved = d.clone();
        moved.host = "192.168.1.65".into();
        svc.update_device(&moved, replace.clone(), None).unwrap();
        assert_eq!(
            svc.device_username(&d.id).unwrap().as_deref(),
            Some("admin")
        );
        let kept = added_at(&svc, &site, "192.168.1.32", Some(&cred()));
        svc.delete_device(&d.id).unwrap();

        let device = svc.db.lock().device(&kept.id).unwrap();
        let events = svc.db.lock().audit_events(1000).unwrap();
        let debug = format!(
            "{replace:?} {device:?} {events:?} {:?}",
            nvr_probe(&[(1, "Lobby")])
        );
        for secret in [SECRET, NEW_SECRET] {
            assert!(!debug.contains(secret), "{debug}");
        }
        drop(svc);
        for entry in std::fs::read_dir(dir.path()).unwrap() {
            let bytes = std::fs::read(entry.unwrap().path()).unwrap();
            for secret in [SECRET, NEW_SECRET] {
                assert!(
                    !bytes.windows(secret.len()).any(|w| w == secret.as_bytes()),
                    "a device password reached the database files"
                );
            }
        }
        assert!(store.has(&CredentialRef::for_device(&kept.id)));
    }
}
