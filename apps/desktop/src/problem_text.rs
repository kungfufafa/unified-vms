//! What to tell people when a device call fails (spec §7): a short title and the help that
//! goes under it. Pure functions, so every problem and brand is covered by unit tests.
use vms_domain::{DeviceProblem, FailureKind, Vendor, VmsError};
use vms_media::AuthRefusal;

/// Title and help for `problem` on a `vendor` device at `host`, as the Add wizard shows
/// them: its brand step is one step back.
///
/// `DeviceProblem::Other` has no help of its own: the error's detail is the help, which
/// [`error_text`] fills in.
pub fn problem_text(
    problem: &DeviceProblem,
    vendor: Vendor,
    host: &str,
    http_port: u16,
    _rtsp_port: u16,
) -> (String, String) {
    text_for(
        problem,
        vendor,
        host,
        http_port,
        cfg!(target_os = "linux"),
        false,
    )
}

/// [`problem_text`] for the Edit form, where the brand is fixed and there is no step to go
/// back to: a device of another brand is removed and added again.
pub fn edit_problem_text(
    problem: &DeviceProblem,
    vendor: Vendor,
    host: &str,
    http_port: u16,
    _rtsp_port: u16,
) -> (String, String) {
    text_for(
        problem,
        vendor,
        host,
        http_port,
        cfg!(target_os = "linux"),
        true,
    )
}

/// [`problem_text`] (or [`edit_problem_text`] when `edit`) for a failed call, with the
/// error's detail as the help of `DeviceProblem::Other`. Error messages never hold
/// credentials.
pub fn error_text(
    error: &VmsError,
    vendor: Vendor,
    host: &str,
    http_port: u16,
    rtsp_port: u16,
    edit: bool,
) -> (String, String) {
    match error {
        VmsError::CertificateUntrusted { .. } => {
            return (
                "Review this device's HTTPS certificate".into(),
                "Compare this SHA-256 fingerprint with the one on the device before trusting it."
                    .into(),
            );
        }
        VmsError::CertificateMismatch { .. } => return certificate_changed(),
        _ => {}
    }
    let problem = error.device_problem();
    let (title, help) = if edit {
        edit_problem_text(&problem, vendor, host, http_port, rtsp_port)
    } else {
        problem_text(&problem, vendor, host, http_port, rtsp_port)
    };
    match problem {
        DeviceProblem::Other => (title, message(error)),
        _ => (title, help),
    }
}

pub(crate) fn certificate_changed() -> (String, String) {
    (
        "The device's HTTPS certificate changed".into(),
        "The connection was blocked. Verify the change on the device before resetting the saved pin.".into(),
    )
}

/// One line for a status bar or a tile: the problem's title, or for an unclassified
/// failure its detail, which says more.
pub fn error_line(
    error: &VmsError,
    vendor: Vendor,
    host: &str,
    http_port: u16,
    rtsp_port: u16,
) -> String {
    let (title, help) = error_text(error, vendor, host, http_port, rtsp_port, false);
    if error.device_problem() == DeviceProblem::Other {
        help
    } else {
        title
    }
}

/// A backend error as a sentence: a validation message as it is, any other error with
/// its kind ("Storage error: …").
pub fn message(error: &VmsError) -> String {
    match error {
        VmsError::Validation(m) => sentence(m),
        e => sentence(&e.to_string()),
    }
}

/// Whether a video session failed because the device refused its stream to the saved account
/// while the password works ([`vms_media::Refused::Stream`]): its failure class is "not
/// found", so a sub stream may still fall back to the main stream.
pub fn stream_refused(failure: FailureKind, detail: Option<&str>) -> bool {
    failure == FailureKind::NotFound
        && detail.is_some_and(|d| d.trim() == vms_media::Refused::Stream.detail())
}

/// The device problem behind a failed video session of a `vendor` device, when its failure
/// class maps to one. A transport failure counts as the video port refusing the connection
/// when the detail says so, else as the device being out of reach. A stream the device
/// refused to the saved account reads as the account not being allowed to watch it, except
/// on EZVIZ, whose cameras answer a path they don't have that way once the code worked.
pub fn stream_problem(
    failure: FailureKind,
    detail: Option<&str>,
    vendor: Vendor,
) -> Option<DeviceProblem> {
    match failure {
        FailureKind::Authentication => {
            Some(DeviceProblem::CredentialsRejected { tries_left: None })
        }
        FailureKind::AccessDenied => Some(DeviceProblem::AccessDenied),
        FailureKind::NotFound if vendor != Vendor::Ezviz && stream_refused(failure, detail) => {
            Some(DeviceProblem::AccessDenied)
        }
        FailureKind::NotFound => Some(DeviceProblem::StreamNotFound),
        FailureKind::DeviceLimit => Some(DeviceProblem::DeviceBusy),
        FailureKind::Transport
            if detail.is_some_and(|d| d.to_ascii_lowercase().contains("refused")) =>
        {
            Some(DeviceProblem::RtspUnavailable)
        }
        FailureKind::Transport => Some(DeviceProblem::Unreachable),
        FailureKind::Codec
        | FailureKind::ResourceLimit
        | FailureKind::Stalled
        | FailureKind::EndOfStream
        | FailureKind::Unknown => None,
    }
}

/// One line for a tile whose video stopped because the device refused the saved password,
/// now or for another tile (video then doesn't ask the device again until the password
/// changes or Check connection passes), or asks for Basic sign-in: the problem's title and,
/// for a refused password, where to change it. Only administrators can edit a device.
pub fn refusal_line(
    refusal: AuthRefusal,
    vendor: Vendor,
    host: &str,
    http_port: u16,
    rtsp_port: u16,
    can_edit: bool,
) -> String {
    let (title, _) = problem_text(&refusal.problem(), vendor, host, http_port, rtsp_port);
    match refusal {
        AuthRefusal::Rejected if can_edit => format!("{title} · Use Edit connection to change it"),
        AuthRefusal::Rejected => format!("{title} · Ask an administrator to update it"),
        AuthRefusal::Basic => title,
    }
}

/// One line for a device whose saved password vms-media holds back after `problem`: a
/// refused password and Basic sign-in read as [`refusal_line`], a lock as its title.
pub fn held_back_line(
    problem: &DeviceProblem,
    vendor: Vendor,
    host: &str,
    http_port: u16,
    rtsp_port: u16,
    can_edit: bool,
) -> String {
    let refusal = match problem {
        DeviceProblem::CredentialsRejected { .. } => AuthRefusal::Rejected,
        DeviceProblem::UnsupportedAuth => AuthRefusal::Basic,
        other => return problem_text(other, vendor, host, http_port, rtsp_port).0,
    };
    refusal_line(refusal, vendor, host, http_port, rtsp_port, can_edit)
}

/// `text` with its first letter in upper case, for backend messages shown as sentences.
pub fn sentence(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

fn plural(n: u32, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// The copy of §7; `edit` swaps the lines that send the person back to the brand step.
fn text_for(
    problem: &DeviceProblem,
    vendor: Vendor,
    host: &str,
    http_port: u16,
    linux: bool,
    edit: bool,
) -> (String, String) {
    use DeviceProblem as P;
    let ezviz = vendor == Vendor::Ezviz;
    let (title, help): (String, String) = match problem {
        P::Unreachable if vendor.uses_p2p() => (
            "Can't reach the device over P2P".into(),
            "Check the serial number, that the device is online with P2P turned on, and this \
             computer's internet connection."
                .into(),
        ),
        P::Unreachable if vendor.uses_serial() => (
            "Can't reach the cloud service".into(),
            "Check the regional API domain and this computer's internet connection.".into(),
        ),
        P::AccessDenied if vendor.uses_serial() && !vendor.uses_p2p() => (
            "Cloud access denied".into(),
            "Check the access token and the account's permission to view this device.".into(),
        ),
        P::StreamNotFound if vendor.uses_serial() && !vendor.uses_p2p() => (
            "Cloud video unavailable".into(),
            "Check that the channel is online and live streaming is enabled on the vendor platform.".into(),
        ),
        P::Unreachable => (
            format!("Can't reach {host}"),
            format!(
                "Check the address and that this computer and the device are on the same \
                 network. The device may be off or still starting.{}",
                if ezviz {
                    " Battery cameras and doorbells usually can't stream on the local network."
                } else {
                    ""
                }
            ),
        ),
        P::NameNotFound => (
            format!("Can't find {host}"),
            "Check the spelling, or use the IP address.".into(),
        ),
        P::Refused => (
            format!("{host} refused the connection on port {http_port}"),
            format!(
                "The web port may be different. Check it in the device's network settings \
                 and under Advanced.{}",
                if vendor == Vendor::Hikvision && !edit {
                    " If it's an EZVIZ camera, go back and choose EZVIZ."
                } else {
                    ""
                }
            ),
        ),
        P::Tls => (
            "Couldn't set up HTTPS with the device".into(),
            "Check the HTTPS port and certificate on the device.".into(),
        ),
        P::CredentialsRejected { .. } if ezviz => (
            "The verification code was rejected".into(),
            "Use the 6 capital letters on the camera label. If you set an encryption \
             password, use that. Cameras connected to an EZVIZ recorder use the recorder's \
             password."
                .into(),
        ),
        P::CredentialsRejected { tries_left } => (
            "Wrong username or password".into(),
            format!(
                "Check the password with whoever set up the device. Wrong passwords typed in \
                 a browser on this computer count too.{}",
                tries_left.map_or_else(String::new, |n| format!(
                    " {} left before the device blocks this computer.",
                    plural(n, "try", "tries")
                ))
            ),
        ),
        P::Locked { .. } if vendor == Vendor::Dahua => (
            "The account is locked".into(),
            "Too many wrong passwords. The lock affects every app that uses this account. \
             Wait, then try again with the right password."
                .into(),
        ),
        P::Locked { unlock_in_s } => (
            "The device has blocked this computer".into(),
            format!(
                "Too many wrong passwords. Wait {}, then try again with the right password.",
                unlock_in_s.map_or_else(
                    || "about 30 minutes".to_string(),
                    |s| plural(s.div_ceil(60).max(1), "minute", "minutes")
                )
            ),
        ),
        P::AccessDenied => (
            "This account isn't allowed to do that".into(),
            format!(
                "Use an administrator account of the device.{}",
                if vendor == Vendor::Dahua {
                    " Also check that CGI is on under Network › Basic services."
                } else {
                    ""
                }
            ),
        ),
        P::ApiUnavailable => match vendor {
            Vendor::Hikvision => (
                "This doesn't look like a Hikvision device".into(),
                "Check the brand and the web port.".into(),
            ),
            Vendor::Dahua => (
                "This doesn't look like a Dahua device, or CGI is off".into(),
                "Turn on CGI in the device's web page under Network › Basic services.".into(),
            ),
            Vendor::DahuaEasy4ip | Vendor::Imou => (
                "The device didn't answer as expected".into(),
                "Check the serial number and that the device is a Dahua or Imou model.".into(),
            ),
            Vendor::HikConnect | Vendor::EzvizCloud => (
                "Cloud API unavailable".into(),
                "Check the regional API domain and the device permissions.".into(),
            ),
            Vendor::Ezviz | Vendor::GenericRtsp => (
                "The camera didn't answer as expected".into(),
                "Check the address and the video port.".into(),
            ),
            Vendor::Onvif => (
                "The ONVIF service didn't answer as expected".into(),
                "Check the web port and enable ONVIF in the device settings.".into(),
            ),
        },
        P::WrongBrand {
            detected: Some(brand),
        } => {
            let article = if *brand == Vendor::Ezviz { "an" } else { "a" };
            (
                format!("This looks like {article} {} device", brand.label()),
                if edit {
                    format!(
                        "Check the address. To add it as {}, remove this device and add it \
                         again.",
                        brand.label()
                    )
                } else {
                    format!(
                        "Go back and choose {}. No password was sent.",
                        brand.label()
                    )
                },
            )
        }
        P::WrongBrand { detected: None } => (
            "This looks like a device of another brand".into(),
            if edit {
                "Check the address. To add it as another brand, remove this device and add it \
                 again."
            } else {
                "Go back and choose the device's brand. No password was sent."
            }
            .into(),
        ),
        P::HttpsRequired => (
            "The device only accepts HTTPS".into(),
            "Turn on HTTPS under Advanced and verify the device's certificate fingerprint."
                .into(),
        ),
        P::UnsupportedAuth => (
            "The device asks for a sign-in method this app doesn't support".into(),
            "Set web and RTSP authentication to digest (MD5) in the device's security \
             settings."
                .into(),
        ),
        P::RtspUnavailable if ezviz => (
            "Local video (RTSP) is off".into(),
            "In the EZVIZ app, go to Profile › Settings › LAN Live View and tap Start \
             scanning. Pick the camera, open its settings › Local service settings and turn \
             on RTSP. Firmware updates can turn it off again. Battery cameras and doorbells \
             usually don't have RTSP."
                .into(),
        ),
        P::RtspUnavailable => (
            "The video port refused the connection".into(),
            "Check the RTSP port under Advanced (usually 554).".into(),
        ),
        P::RtspTimeout => (
            "The video port didn't answer".into(),
            "Check the RTSP port under Advanced. If the device is reached through a router, \
             forward that port too."
                .into(),
        ),
        P::StreamNotFound if ezviz => (
            "No local video stream found".into(),
            "This model may not support local video. Battery cameras and doorbells usually \
             don't."
                .into(),
        ),
        P::StreamNotFound => (
            "The device has no video on that channel".into(),
            "Check that a camera is connected to the recorder.".into(),
        ),
        P::DeviceBusy => (
            "The device is busy".into(),
            "It may have reached its limit of video connections. Close other viewers and try \
             again."
                .into(),
        ),
        P::PasswordMissing => (
            "No saved password for this device".into(),
            "Use Edit connection to enter it.".into(),
        ),
        P::SecretStoreUnavailable => (
            "Can't use this computer's password store".into(),
            format!(
                "Device passwords can't be saved or read.{}",
                if linux {
                    " Install and unlock GNOME Keyring or KWallet, then restart Unified VMS."
                } else {
                    ""
                }
            ),
        ),
        P::NotSignedIn => ("Your session ended".into(), "Sign in again.".into()),
        P::NotAllowed => (
            "Your account can't do that".into(),
            "Ask an administrator.".into(),
        ),
        P::Other => ("Couldn't connect".into(), String::new()),
    };
    (title, help)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST: &str = "192.168.1.64";
    const HTTP: u16 = 8080;

    /// One of each problem; `index` proves the list covers every variant.
    fn samples() -> Vec<DeviceProblem> {
        use DeviceProblem as P;
        vec![
            P::Unreachable,
            P::NameNotFound,
            P::Refused,
            P::Tls,
            P::CredentialsRejected { tries_left: None },
            P::CredentialsRejected {
                tries_left: Some(3),
            },
            P::Locked { unlock_in_s: None },
            P::Locked {
                unlock_in_s: Some(600),
            },
            P::AccessDenied,
            P::ApiUnavailable,
            P::WrongBrand { detected: None },
            P::WrongBrand {
                detected: Some(Vendor::Dahua),
            },
            P::HttpsRequired,
            P::UnsupportedAuth,
            P::RtspUnavailable,
            P::RtspTimeout,
            P::StreamNotFound,
            P::DeviceBusy,
            P::PasswordMissing,
            P::SecretStoreUnavailable,
            P::NotSignedIn,
            P::NotAllowed,
            P::Other,
        ]
    }

    /// Exhaustive on purpose: a new variant fails to compile here until it has a sample.
    fn index(p: &DeviceProblem) -> usize {
        use DeviceProblem as P;
        match p {
            P::Unreachable => 0,
            P::NameNotFound => 1,
            P::Refused => 2,
            P::Tls => 3,
            P::CredentialsRejected { .. } => 4,
            P::Locked { .. } => 5,
            P::AccessDenied => 6,
            P::ApiUnavailable => 7,
            P::WrongBrand { .. } => 8,
            P::HttpsRequired => 9,
            P::UnsupportedAuth => 10,
            P::RtspUnavailable => 11,
            P::RtspTimeout => 12,
            P::StreamNotFound => 13,
            P::DeviceBusy => 14,
            P::PasswordMissing => 15,
            P::SecretStoreUnavailable => 16,
            P::NotSignedIn => 17,
            P::NotAllowed => 18,
            P::Other => 19,
        }
    }

    fn text(p: &DeviceProblem, v: Vendor) -> (String, String) {
        text_for(p, v, HOST, HTTP, false, false)
    }

    #[test]
    fn samples_cover_every_problem() {
        let mut seen: Vec<usize> = samples().iter().map(index).collect();
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(seen, (0..20).collect::<Vec<_>>());
    }

    #[test]
    fn every_problem_and_brand_has_copy() {
        for p in samples() {
            for v in Vendor::ALL {
                for (linux, edit) in [(false, false), (true, false), (false, true), (true, true)] {
                    let (title, help) = text_for(&p, v, HOST, HTTP, linux, edit);
                    let what = format!("{p:?} on {v:?}, edit {edit}");
                    assert!(!title.trim().is_empty(), "{what}: title");
                    assert!(!title.ends_with('.'), "{what}: titles have no final period");
                    for t in [&title, &help] {
                        assert!(!t.contains(['{', '}']), "{what}: placeholder left in {t}");
                        assert!(!t.contains("  "), "{what}: double space in {t}");
                    }
                    if p == DeviceProblem::Other {
                        assert!(help.is_empty(), "{what}: Other takes the error's detail");
                    } else {
                        assert!(help.ends_with('.'), "{what}: help is full sentences");
                    }
                }
            }
        }
    }

    #[test]
    fn placeholders_are_filled() {
        use DeviceProblem as P;
        let (t, _) = text(&P::Unreachable, Vendor::Hikvision);
        assert_eq!(t, "Can't reach 192.168.1.64");
        let (t, _) = text(&P::NameNotFound, Vendor::Dahua);
        assert_eq!(t, "Can't find 192.168.1.64");
        let (t, _) = text(&P::Refused, Vendor::Dahua);
        assert_eq!(t, "192.168.1.64 refused the connection on port 8080");
        let (_, h) = text(
            &P::CredentialsRejected {
                tries_left: Some(3),
            },
            Vendor::Hikvision,
        );
        assert!(
            h.ends_with("count too. 3 tries left before the device blocks this computer."),
            "{h}"
        );
        let (_, h) = text(
            &P::CredentialsRejected {
                tries_left: Some(1),
            },
            Vendor::Dahua,
        );
        assert!(h.ends_with(" 1 try left before the device blocks this computer."));
        let (_, h) = text(
            &P::Locked {
                unlock_in_s: Some(600),
            },
            Vendor::Hikvision,
        );
        assert_eq!(
            h,
            "Too many wrong passwords. Wait 10 minutes, then try again with the right password."
        );
        let (_, h) = text(
            &P::Locked {
                unlock_in_s: Some(30),
            },
            Vendor::Hikvision,
        );
        assert!(h.contains("Wait 1 minute, then"), "{h}");
        let (_, h) = text(&P::Locked { unlock_in_s: None }, Vendor::Ezviz);
        assert!(h.contains("Wait about 30 minutes, then"), "{h}");
        let (t, h) = text(
            &P::WrongBrand {
                detected: Some(Vendor::Dahua),
            },
            Vendor::Hikvision,
        );
        assert_eq!(t, "This looks like a Dahua device");
        assert_eq!(h, "Go back and choose Dahua. No password was sent.");
        let (t, h) = text(
            &P::WrongBrand {
                detected: Some(Vendor::Ezviz),
            },
            Vendor::Hikvision,
        );
        assert_eq!(t, "This looks like an EZVIZ device");
        assert_eq!(h, "Go back and choose EZVIZ. No password was sent.");
    }

    #[test]
    fn brand_lines_appear_only_for_their_brand() {
        use DeviceProblem as P;
        let line = |p: &P, needle: &str, brand: Vendor| {
            for v in Vendor::ALL {
                let (t, h) = text(p, v);
                let found = t.contains(needle) || h.contains(needle);
                assert_eq!(found, v == brand, "{p:?} on {v:?}: {needle}");
            }
        };
        line(
            &P::Unreachable,
            "Battery cameras and doorbells usually can't stream on the local network.",
            Vendor::Ezviz,
        );
        line(
            &P::Refused,
            "If it's an EZVIZ camera, go back and choose EZVIZ.",
            Vendor::Hikvision,
        );
        line(
            &P::CredentialsRejected { tries_left: None },
            "The verification code was rejected",
            Vendor::Ezviz,
        );
        line(
            &P::Locked { unlock_in_s: None },
            "The lock affects every app that uses this account.",
            Vendor::Dahua,
        );
        line(
            &P::AccessDenied,
            "Also check that CGI is on under Network › Basic services.",
            Vendor::Dahua,
        );
        line(
            &P::ApiUnavailable,
            "This doesn't look like a Hikvision device",
            Vendor::Hikvision,
        );
        line(
            &P::ApiUnavailable,
            "This doesn't look like a Dahua device, or CGI is off",
            Vendor::Dahua,
        );
        line(
            &P::RtspUnavailable,
            "Local video (RTSP) is off",
            Vendor::Ezviz,
        );
        line(
            &P::StreamNotFound,
            "No local video stream found",
            Vendor::Ezviz,
        );

        let (t, _) = text(&P::CredentialsRejected { tries_left: None }, Vendor::Dahua);
        assert_eq!(t, "Wrong username or password");
        let (t, h) = text(&P::ApiUnavailable, Vendor::Ezviz);
        assert_eq!(t, "The camera didn't answer as expected");
        assert_eq!(h, "Check the address and the video port.");
        let (t, h) = text(&P::RtspUnavailable, Vendor::Hikvision);
        assert_eq!(t, "The video port refused the connection");
        assert_eq!(h, "Check the RTSP port under Advanced (usually 554).");
        let (t, _) = text(&P::StreamNotFound, Vendor::Dahua);
        assert_eq!(t, "The device has no video on that channel");
    }

    #[test]
    fn edit_never_sends_the_person_back_to_the_brand_step() {
        use DeviceProblem as P;
        for p in samples() {
            for v in Vendor::ALL {
                let (add_title, _) = text(&p, v);
                let (title, help) = edit_problem_text(&p, v, HOST, HTTP, 554);
                assert_eq!(title, add_title, "{p:?} on {v:?}: titles don't change");
                assert!(!help.contains("go back"), "{p:?} on {v:?}: {help}");
                assert!(!help.contains("Go back"), "{p:?} on {v:?}: {help}");
            }
        }
        let (_, h) = edit_problem_text(
            &P::WrongBrand {
                detected: Some(Vendor::Dahua),
            },
            Vendor::Hikvision,
            HOST,
            HTTP,
            554,
        );
        assert_eq!(
            h,
            "Check the address. To add it as Dahua, remove this device and add it again."
        );
        let (_, h) = edit_problem_text(&P::Refused, Vendor::Hikvision, HOST, HTTP, 554);
        assert_eq!(
            h,
            "The web port may be different. Check it in the device's network settings and \
             under Advanced."
        );
        let e = VmsError::device(
            P::WrongBrand {
                detected: Some(Vendor::Ezviz),
            },
            "answered as EZVIZ",
        );
        let (_, h) = error_text(&e, Vendor::Hikvision, HOST, 80, 554, true);
        assert_eq!(
            h,
            "Check the address. To add it as EZVIZ, remove this device and add it again."
        );
    }

    #[test]
    fn keyring_help_names_linux_stores_only_on_linux() {
        let p = DeviceProblem::SecretStoreUnavailable;
        let keyring = "Install and unlock GNOME Keyring or KWallet, then restart Unified VMS.";
        let (_, other) = text_for(&p, Vendor::Hikvision, HOST, HTTP, false, false);
        let (_, linux) = text_for(&p, Vendor::Hikvision, HOST, HTTP, true, false);
        assert_eq!(other, "Device passwords can't be saved or read.");
        assert_eq!(
            linux,
            format!("Device passwords can't be saved or read. {keyring}")
        );
    }

    #[test]
    fn other_problems_use_the_error_detail() {
        let e = VmsError::device(DeviceProblem::Other, "unexpected reply (HTTP 500)");
        let (t, h) = error_text(&e, Vendor::Hikvision, HOST, 80, 554, false);
        assert_eq!(t, "Couldn't connect");
        assert_eq!(h, "Unexpected reply (HTTP 500)");
        let e = VmsError::Storage("disk full".into());
        let (_, h) = error_text(&e, Vendor::Dahua, HOST, 80, 554, true);
        assert_eq!(h, "Storage error: disk full");
        let e = VmsError::device(DeviceProblem::PasswordMissing, "no credential");
        let (t, h) = error_text(&e, Vendor::Dahua, HOST, 80, 554, false);
        assert_eq!(t, "No saved password for this device");
        assert_eq!(h, "Use Edit connection to enter it.");
        assert_eq!(
            error_line(&e, Vendor::Dahua, HOST, 80, 554),
            "No saved password for this device"
        );
        let e = VmsError::Media("pipeline failed".into());
        assert_eq!(
            error_line(&e, Vendor::Dahua, HOST, 80, 554),
            "Media error: pipeline failed"
        );
    }

    #[test]
    fn stream_failures_map_to_problems() {
        use FailureKind as F;
        let hik = Vendor::Hikvision;
        assert_eq!(
            stream_problem(F::Authentication, None, hik),
            Some(DeviceProblem::CredentialsRejected { tries_left: None })
        );
        assert_eq!(
            stream_problem(
                F::AccessDenied,
                Some("Unhandled error (Forbidden (403))"),
                hik
            ),
            Some(DeviceProblem::AccessDenied)
        );
        assert_eq!(
            stream_problem(F::NotFound, None, hik),
            Some(DeviceProblem::StreamNotFound)
        );
        assert_eq!(
            stream_problem(F::NotFound, Some("Not Found (404)"), Vendor::Dahua),
            Some(DeviceProblem::StreamNotFound)
        );
        assert_eq!(
            stream_problem(F::DeviceLimit, None, hik),
            Some(DeviceProblem::DeviceBusy)
        );
        assert_eq!(
            stream_problem(
                F::Transport,
                Some("Could not connect (Connection refused)"),
                hik
            ),
            Some(DeviceProblem::RtspUnavailable)
        );
        assert_eq!(
            stream_problem(F::Transport, Some("timed out"), hik),
            Some(DeviceProblem::Unreachable)
        );
        assert_eq!(
            stream_problem(F::Transport, None, hik),
            Some(DeviceProblem::Unreachable)
        );
        for f in [
            F::Codec,
            F::ResourceLimit,
            F::Stalled,
            F::EndOfStream,
            F::Unknown,
        ] {
            assert_eq!(stream_problem(f, None, hik), None, "{f:?}");
        }
    }

    #[test]
    fn a_camera_the_account_may_not_watch_says_so() {
        use FailureKind as F;
        // What a live session that went offline for a refused stream holds (vms-media).
        let refused = vms_media::Refused::Stream;
        let detail = vms_security::redact_text(refused.detail());
        assert_eq!(refused.failure(), F::NotFound);
        assert!(stream_refused(refused.failure(), Some(&detail)));
        assert!(!stream_refused(F::NotFound, Some("Not Found (404)")));
        assert!(!stream_refused(F::NotFound, None));
        assert!(!stream_refused(F::Authentication, Some(&detail)));
        for vendor in [Vendor::Hikvision, Vendor::Dahua, Vendor::GenericRtsp] {
            let problem = stream_problem(F::NotFound, Some(&detail), vendor);
            assert_eq!(problem, Some(DeviceProblem::AccessDenied), "{vendor:?}");
            let (title, _) = problem_text(&problem.unwrap(), vendor, HOST, HTTP, 554);
            assert_eq!(title, "This account isn't allowed to do that");
        }
        // EZVIZ answers a path it doesn't have that way once the code worked.
        assert_eq!(
            stream_problem(F::NotFound, Some(&detail), Vendor::Ezviz),
            Some(DeviceProblem::StreamNotFound)
        );
    }

    #[test]
    fn refused_video_points_to_edit_connection() {
        let line = |r, v, edit| refusal_line(r, v, HOST, HTTP, 554, edit);
        assert_eq!(
            line(AuthRefusal::Rejected, Vendor::Hikvision, true),
            "Wrong username or password · Use Edit connection to change it"
        );
        assert_eq!(
            line(AuthRefusal::Rejected, Vendor::Ezviz, true),
            "The verification code was rejected · Use Edit connection to change it"
        );
        assert_eq!(
            line(AuthRefusal::Rejected, Vendor::Dahua, false),
            "Wrong username or password · Ask an administrator to update it"
        );
        assert_eq!(
            line(AuthRefusal::Basic, Vendor::Dahua, true),
            "The device asks for a sign-in method this app doesn't support"
        );
        for r in [AuthRefusal::Rejected, AuthRefusal::Basic] {
            for v in Vendor::ALL {
                for edit in [false, true] {
                    let l = line(r, v, edit);
                    assert!(!l.ends_with('.') && !l.contains("  "), "{l}");
                }
            }
        }
    }

    #[test]
    fn held_back_devices_read_like_their_tiles() {
        let line = |p: &DeviceProblem, v, edit| held_back_line(p, v, HOST, HTTP, 554, edit);
        let rejected = DeviceProblem::CredentialsRejected { tries_left: None };
        for v in Vendor::ALL {
            for edit in [false, true] {
                assert_eq!(
                    line(&rejected, v, edit),
                    refusal_line(AuthRefusal::Rejected, v, HOST, HTTP, 554, edit)
                );
                assert_eq!(
                    line(&DeviceProblem::UnsupportedAuth, v, edit),
                    refusal_line(AuthRefusal::Basic, v, HOST, HTTP, 554, edit)
                );
            }
        }
        assert_eq!(
            line(
                &DeviceProblem::Locked { unlock_in_s: None },
                Vendor::Hikvision,
                true
            ),
            "The device has blocked this computer"
        );
        assert_eq!(
            line(
                &DeviceProblem::Locked { unlock_in_s: None },
                Vendor::Dahua,
                false
            ),
            "The account is locked"
        );
    }

    #[test]
    fn https_help_names_the_certificates_the_app_accepts() {
        for p in samples() {
            for v in Vendor::ALL {
                for (linux, edit) in [(false, false), (true, false), (false, true), (true, true)] {
                    let (title, help) = text_for(&p, v, HOST, HTTP, linux, edit);
                    assert!(!help.contains("computer trusts"), "{p:?}: {help}");
                    assert!(!title.contains("computer trusts"), "{p:?}: {title}");
                }
            }
        }
        let (_, help) = text(&DeviceProblem::HttpsRequired, Vendor::Hikvision);
        assert_eq!(
            help,
            "Turn on HTTPS under Advanced and verify the device's certificate fingerprint."
        );
    }

    #[test]
    fn sentence_capitalizes_the_first_letter() {
        assert_eq!(sentence("site name is required"), "Site name is required");
        assert_eq!(sentence(""), "");
    }
}
