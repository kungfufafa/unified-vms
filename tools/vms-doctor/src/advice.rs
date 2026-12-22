//! What to do next when a step fails, for the brand being tested.

use vms_domain::{AccountProblem, DeviceProblem, Vendor};

/// The next thing to try after the vendor's account service refused a step.
pub fn account_step(problem: AccountProblem) -> &'static str {
    use AccountProblem as P;
    match problem {
        P::CredentialsRejected => {
            "Sign in to the vendor's own app with the same username and password first. Then \
             run again. Every wrong try counts toward a block."
        }
        P::CodeRejected | P::LinkExpired => {
            "Run the case again and type the newest code. Older codes stop working when a new \
             one is sent."
        }
        P::Locked => {
            "Wait until the vendor's block ends and do not try from any app meanwhile. Then run \
             again."
        }
        P::VerifyInApp => {
            "The account asks for a confirmation in the vendor's own app. Confirm it there, or \
             use an account that gets its codes by email or phone."
        }
        P::DeviceLimit => "Remove an old device from the account in the vendor's app.",
        P::SignInRequired => {
            "The vendor ended the session early. Run the case again and note how long the \
             session lasted."
        }
        P::AccessRevoked => "The owner turned off access. Turn it on in the vendor's app.",
        P::WrongRegion => {
            "The account belongs to a region this sign-in did not reach. Write the country of \
             the account in the note."
        }
        P::Unreachable => {
            "Check this computer's internet connection. The vendor's service may also be busy."
        }
        P::NotAvailable | P::UnexpectedResponse => {
            "The vendor answered in a way this version does not know. Copy the code number the \
             log line above shows into the note."
        }
    }
}

/// The next thing to try after `problem` on a device reached with `method`.
pub fn next_step(problem: &DeviceProblem, method: Vendor) -> String {
    use DeviceProblem as P;
    use Vendor as V;
    let p2p = method.uses_p2p();
    let text = match (problem, method) {
        (P::Unreachable, _) if p2p => {
            "Check the serial number, that the device is online with P2P turned on, and this \
             computer's internet connection."
        }
        (P::Unreachable, V::EzvizAccount | V::HikConnectAccount) => {
            "The vendor's relay did not answer. Check that the camera is online in the vendor's \
             app and that this network allows other ports than 443."
        }
        (
            P::CredentialsRejected { .. } | P::PasswordMissing,
            V::EzvizAccount | V::HikConnectAccount,
        ) => {
            "This camera's video is encrypted. Type the verification code from its label, or \
             the encryption password if you changed it."
        }
        (P::Unreachable, V::Ezviz) => {
            "Check the address and that this computer is on the camera's network. Battery \
             cameras and doorbells usually cannot stream on the local network."
        }
        (P::Unreachable, _) => {
            "Check the address, that the device is powered, and that this computer is on its \
             network. A firewall between them can also hide it."
        }
        (P::NameNotFound, _) => "Check the spelling, or type the IP address instead.",
        (P::Refused, V::Hikvision) => {
            "Check the HTTP port on the recorder under Configuration › Network › Basic \
             Settings › Port. It is 80 by default. Port 8000 is the SDK port, not the web port."
        }
        (P::Refused, V::Dahua) => {
            "Check the HTTP port under Network › Port, 80 by default. Ports 37777 and 37778 are \
             SDK ports, not the web port."
        }
        (P::Refused, V::Onvif) => {
            "Turn on ONVIF in the camera's settings and check the port it uses, usually 80."
        }
        (P::Refused, _) => "Check the web port in the device's network settings.",
        (P::Tls | P::HttpsRequired, _) => {
            "This tool uses plain HTTP. Turn on HTTP for the local network, or test HTTPS in the \
             app, which can pin the device's certificate."
        }
        (P::CredentialsRejected { .. }, V::Ezviz) => {
            "Use the 6 capital letters of the verification code on the camera label, or the \
             encryption password if you set one. The username is admin. Cameras on an EZVIZ \
             recorder use the recorder's password."
        }
        (P::CredentialsRejected { .. }, V::Hikvision) => {
            "Use the device password set at activation, not the Hik-Connect account password. \
             Hikvision blocks this computer after a few wrong tries, often 5 or 7, for about 30 \
             minutes. Tries in a browser on this computer count too."
        }
        (P::CredentialsRejected { .. }, V::Dahua | V::DahuaEasy4ip) => {
            "Use the device password set at initialization, not the DMSS account password. \
             Dahua locks the account for every app after a few wrong tries, usually 5."
        }
        (P::CredentialsRejected { .. }, V::Imou) => {
            "Use the device password. Older Imou cameras use the safety code on the label until \
             the password is changed in Imou Life."
        }
        (P::CredentialsRejected { .. }, _) => {
            "Check the username and password with whoever set up the device. Every wrong try \
             can count toward a lock."
        }
        (P::Locked { .. }, _) => {
            "The device locked after wrong passwords. Wait until the lock ends, often 30 \
             minutes, and do not try from any app meanwhile. Then run again with the right \
             password."
        }
        (P::AccessDenied, V::Imou) => {
            "If the owner limits other apps, they open Imou Life › Me › Settings › Account and \
             Security › Third-Party Client Authorization and turn this camera on."
        }
        (P::AccessDenied, V::Dahua) => {
            "Use an admin account, or one with live view rights. Also check that CGI is on under \
             Network › Basic services."
        }
        (P::AccessDenied, _) => {
            "Use an admin account, or give this account live view of the camera on the device."
        }
        (P::ApiUnavailable, V::Hikvision) => {
            "This does not answer like a Hikvision device. Check the brand and the web port."
        }
        (P::ApiUnavailable, V::Dahua) => {
            "This does not answer like a Dahua device, or CGI is off. Turn on CGI under Network \
             › Basic services."
        }
        (P::ApiUnavailable, V::Onvif) => {
            "The ONVIF service did not answer. Turn on ONVIF in the camera's settings, and on \
             some models add an ONVIF user."
        }
        (P::ApiUnavailable, _) => "The device did not answer as expected. Check the brand chosen.",
        (P::WrongBrand { detected }, _) => {
            return format!(
                "This looks like {} device. Run the case again and choose that brand. No \
                 password was sent.",
                detected.map_or("another brand's".to_string(), |b| format!(
                    "a {}",
                    b.label()
                ))
            );
        }
        (P::UnsupportedAuth, V::Hikvision) => {
            "Set RTSP and web authentication to digest under Configuration › System › Security. \
             No password was sent."
        }
        (P::UnsupportedAuth, _) => {
            "The device only offers a sign-in this app does not support. Set RTSP authentication \
             to digest on the device. No password was sent."
        }
        (P::RtspUnavailable, V::Ezviz) => {
            "Turn on RTSP in the EZVIZ app: Profile › Settings › LAN Live View, pick the camera, \
             then Local service settings. Firmware updates can turn it off again."
        }
        (P::RtspUnavailable, V::Imou | V::Onvif | V::GenericRtsp) => {
            "Turn on RTSP or ONVIF for the camera if the model offers it, and check the video \
             port, usually 554."
        }
        (P::RtspUnavailable | P::RtspTimeout, _) => {
            "Check the RTSP port on the device, 554 by default, and that nothing between this \
             computer and the device blocks it."
        }
        (P::StreamNotFound, V::GenericRtsp) => {
            "Check the RTSP path against the camera's manual. Paths are case sensitive."
        }
        (P::StreamNotFound, _) => {
            "Pick another channel. A recorder channel without a camera, or with its camera \
             offline, has no video."
        }
        (P::DeviceBusy, _) => {
            "Close other apps and browsers that show this device's video, then run again."
        }
        (
            P::PasswordMissing
            | P::SecretStoreUnavailable
            | P::NotSignedIn
            | P::NotAllowed
            | P::Other,
            _,
        ) => {
            "Read the detail above. Run the case again, and report it with this evidence if it \
              repeats."
        }
    };
    text.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_password_names_the_brand_password_to_use() {
        let refused = DeviceProblem::CredentialsRejected { tries_left: None };
        assert!(next_step(&refused, Vendor::Ezviz).contains("verification code"));
        assert!(next_step(&refused, Vendor::Hikvision).contains("not the Hik-Connect"));
        assert!(next_step(&refused, Vendor::Dahua).contains("not the DMSS"));
        assert!(next_step(&refused, Vendor::Imou).contains("safety code"));
    }

    #[test]
    fn a_closed_video_port_says_where_rtsp_is_turned_on() {
        assert!(next_step(&DeviceProblem::RtspUnavailable, Vendor::Ezviz).contains("EZVIZ app"));
        assert!(next_step(&DeviceProblem::Refused, Vendor::Dahua).contains("37777"));
        assert!(
            next_step(
                &DeviceProblem::WrongBrand {
                    detected: Some(Vendor::Dahua)
                },
                Vendor::Hikvision
            )
            .contains("a Dahua device")
        );
    }
}
