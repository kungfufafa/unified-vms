//! The hardware cases of section 6 of the Easy Connect plan, as a table.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use vms_domain::Vendor;

pub const BRANDS: [Vendor; 4] = [
    Vendor::Hikvision,
    Vendor::Dahua,
    Vendor::Ezviz,
    Vendor::Imou,
];

pub struct Case {
    pub id: &'static str,
    pub title: &'static str,
    /// What to set up before the run.
    pub prepare: &'static str,
    pub expected: &'static str,
    pub run: Run,
    /// The brands the case applies to. The tester picks one when there are several.
    pub brands: &'static [Vendor],
    /// The case is done only once every brand above passed, not just one of them.
    pub each_brand: bool,
    /// Steps a person checks and answers with pass, fail or not run.
    pub checks: &'static [Check],
}

pub enum Run {
    /// The tool connects to the device itself with one of these adapters.
    Device {
        methods: &'static [Vendor],
        expect: Expect,
    },
    /// Only the checklist: the case runs in the app. `device` asks for the model tested.
    Guided { device: bool },
    /// The tool signs in to a vendor account itself, with the app's own connector.
    Account,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Expect {
    Picture,
    /// The device must refuse the password once and the run must stop there.
    Refusal,
}

pub struct Check {
    pub instruction: &'static str,
    pub expected: &'static str,
}

/// The vendor app account that goes with a brand.
pub fn account(brand: Vendor) -> &'static str {
    match brand {
        Vendor::Hikvision | Vendor::HikConnect | Vendor::HikConnectAccount => "Hik-Connect",
        Vendor::Dahua | Vendor::DahuaEasy4ip => "DMSS",
        Vendor::Ezviz | Vendor::EzvizCloud | Vendor::EzvizAccount => "EZVIZ",
        Vendor::Imou => "Imou Life",
        Vendor::GenericRtsp | Vendor::Onvif => "none",
    }
}

pub fn find(id: &str) -> Option<&'static Case> {
    CASES.iter().find(|c| c.id.eq_ignore_ascii_case(id.trim()))
}

/// A case in a record: written as its ID, read back only when the ID is known.
#[derive(Clone, Copy)]
pub struct CaseRef(pub &'static Case);

impl std::fmt::Debug for CaseRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0.id)
    }
}

impl PartialEq for CaseRef {
    fn eq(&self, other: &Self) -> bool {
        self.0.id == other.0.id
    }
}

impl Serialize for CaseRef {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.0.id)
    }
}

impl<'de> Deserialize<'de> for CaseRef {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let id = String::deserialize(d)?;
        find(&id)
            .map(CaseRef)
            .ok_or_else(|| serde::de::Error::custom("unknown case"))
    }
}

const fn check(instruction: &'static str, expected: &'static str) -> Check {
    Check {
        instruction,
        expected,
    }
}

/// An account case of the plan: one check run in the app for each account service.
const fn account_case(id: &'static str, title: &'static str, checks: &'static [Check]) -> Case {
    Case {
        id,
        title,
        prepare: "Run this in the app for each account service on desktop, web and the phone \
                  app. Use a test account you are allowed to use. EZVIZ and Hik-Connect have a \
                  sign-in once an administrator turns on its trial. DMSS and Imou Life have \
                  none yet, so answer not run for them.",
        expected: checks[0].expected,
        run: Run::Guided { device: false },
        brands: &BRANDS,
        each_brand: true,
        checks,
    }
}

pub static CASES: [Case; 22] = [
    Case {
        id: "H1",
        title: "Hikvision recorder on the local network",
        prepare: "Use a Hikvision NVR on this computer's network with ONVIF turned off. \
                  Know how many cameras it has.",
        expected: "Recorder found, channel count matches, a picture shows, a restart works.",
        run: Run::Device {
            methods: &[Vendor::Hikvision],
            expect: Expect::Picture,
        },
        brands: &[Vendor::Hikvision],
        each_brand: false,
        checks: &[check(
            "In the app, open Add device and search the network.",
            "The recorder appears in the list although ONVIF is off.",
        )],
    },
    Case {
        id: "D1",
        title: "Dahua recorder on the local network without internet",
        prepare: "Use a Dahua recorder on this computer's network. Unplug its internet \
                  uplink or block it in the router before the run.",
        expected: "CGI and RTSP work, the channel list and a picture show.",
        run: Run::Device {
            methods: &[Vendor::Dahua],
            expect: Expect::Picture,
        },
        brands: &[Vendor::Dahua],
        each_brand: false,
        checks: &[check(
            "Confirm the recorder had no internet during the run.",
            "The run passed while the recorder was cut off from the internet.",
        )],
    },
    Case {
        id: "D2",
        title: "Dahua by serial number from a cellular network",
        prepare: "Connect this computer to a phone hotspot, not the recorder's network. \
                  P2P must be on in the recorder. This computer needs a P2P service profile.",
        expected: "A picture, five minutes of live video and a reconnect. Direct or relay \
                   noted if known.",
        run: Run::Device {
            methods: &[Vendor::DahuaEasy4ip],
            expect: Expect::Picture,
        },
        brands: &[Vendor::Dahua],
        each_brand: false,
        checks: &[check(
            "If the app shows whether the link was direct or relayed, write it in the note.",
            "The connection type is recorded, or the note says it was not shown.",
        )],
    },
    Case {
        id: "E1",
        title: "EZVIZ with RTSP on, then off",
        prepare: "Turn on RTSP for the camera in the EZVIZ app first. Keep the verification \
                  code from the camera label at hand.",
        expected: "A picture while RTSP is on. With RTSP off the app explains it and never \
                   asks for a token.",
        run: Run::Device {
            methods: &[Vendor::Ezviz],
            expect: Expect::Picture,
        },
        brands: &[Vendor::Ezviz],
        each_brand: false,
        checks: &[check(
            "Turn RTSP off in the EZVIZ app, then connect the camera again in Unified VMS.",
            "The app says local video (RTSP) is off and how to turn it on. It asks for no token.",
        )],
    },
    Case {
        id: "E2",
        title: "EZVIZ with a faulty stream description",
        prepare: "Use an EZVIZ camera known to send a broken stream description (SDP).",
        expected: "The media failure is told apart from a sign-in failure. Diagnostics hold no \
                   address or code.",
        run: Run::Device {
            methods: &[Vendor::Ezviz],
            expect: Expect::Picture,
        },
        brands: &[Vendor::Ezviz],
        each_brand: false,
        checks: &[check(
            "In the app, open the device's diagnostics and read the report.",
            "It names a video problem, not a password problem, and shows no address or code.",
        )],
    },
    Case {
        id: "I1",
        title: "Imou by QR label and serial number from another network",
        prepare: "Connect this computer to another network than the camera. This computer \
                  needs a P2P service profile.",
        expected: "Safety code and a changed password are tested separately. A picture shows.",
        run: Run::Device {
            methods: &[Vendor::Imou],
            expect: Expect::Picture,
        },
        brands: &[Vendor::Imou],
        each_brand: false,
        checks: &[
            check(
                "In the app on a phone, scan the QR label of the camera.",
                "The serial number is filled in and the site stays chosen.",
            ),
            check(
                "Test once with the safety code and once with a changed device password.",
                "Each is reported on its own. A wrong one stops after one sign-in.",
            ),
        ],
    },
    Case {
        id: "I2",
        title: "Imou on the local network through ONVIF or RTSP",
        prepare: "Turn on ONVIF or RTSP for the camera if the model offers it. Cut the camera \
                  and this computer off from the internet.",
        expected: "Live video without internet, or the model's limit written down.",
        run: Run::Device {
            methods: &[Vendor::Onvif, Vendor::GenericRtsp],
            expect: Expect::Picture,
        },
        brands: &[Vendor::Imou],
        each_brand: false,
        checks: &[check(
            "If the model has no local video service, write its model and that limit in the note.",
            "Video played without internet, or the note names the limit.",
        )],
    },
    Case {
        id: "G1",
        title: "Hikvision and EZVIZ through a branch gateway over HTTPS",
        prepare: "Install the gateway at the branch with HTTPS. Use a phone on cellular data \
                  without VPN.",
        expected: "Search works on the branch network and video plays from outside without VPN.",
        run: Run::Guided { device: true },
        brands: &[Vendor::Hikvision, Vendor::Ezviz],
        each_brand: true,
        checks: &[
            check(
                "On the gateway, search the branch network.",
                "The device is found.",
            ),
            check(
                "From the phone on cellular data, open the gateway address and play the camera.",
                "Video plays without VPN.",
            ),
        ],
    },
    Case {
        id: "N1",
        title: "QR label outside the local network without a gateway",
        prepare: "Use a Hikvision or EZVIZ label. Be on another network than the device and \
                  have no gateway.",
        expected: "The reason and the next step show before any password is asked for.",
        run: Run::Guided { device: true },
        brands: &[Vendor::Hikvision, Vendor::Ezviz],
        each_brand: false,
        checks: &[check(
            "Scan the label in the app.",
            "The app says why it cannot connect and what to do, before asking for a password.",
        )],
    },
    Case {
        id: "N2",
        title: "Wrong password on a test device",
        prepare: "Use a test device whose lock you can clear. Type a wrong password on purpose.",
        expected: "One sign-in, no automatic retry and no switch to another adapter.",
        run: Run::Device {
            methods: &[
                Vendor::Hikvision,
                Vendor::Dahua,
                Vendor::Ezviz,
                Vendor::Onvif,
            ],
            expect: Expect::Refusal,
        },
        brands: &BRANDS,
        each_brand: false,
        checks: &[check(
            "In the app, connect the same device with a wrong password once.",
            "One attempt. The app neither retries nor tries another adapter.",
        )],
    },
    Case {
        id: "N3",
        title: "Changed address, duplicate, cancel and double save",
        prepare: "Use one device you can move to another address.",
        expected: "No password goes to a new address, no duplicate and no late result.",
        run: Run::Guided { device: true },
        brands: &BRANDS,
        each_brand: false,
        checks: &[
            check(
                "Test the device, change its address, then save.",
                "The app asks for the password again before it contacts the new address.",
            ),
            check(
                "Add the same device a second time.",
                "The app names the existing device and saves nothing.",
            ),
            check(
                "Start a test and select Stop testing before it ends.",
                "The form comes back and no late result appears.",
            ),
            check("Select Save twice quickly.", "One device is saved."),
        ],
    },
    Case {
        id: "S1",
        title: "Existing EZVIZ or Hik-Connect account, signed in by this tool",
        prepare: "Have the app's username and password at hand, and the phone or mailbox that \
                  gets its codes. Use your own account or one you are allowed to use. Know how \
                  many cameras the app shows. Read docs/ACCOUNT_CONNECTORS.md first.",
        expected: "Sign-in, the full camera list, a renewed session, a picture through the \
                   vendor's relay, a reconnect and a sign-out that ends the session.",
        run: Run::Account,
        brands: &[Vendor::Ezviz, Vendor::Hikvision],
        each_brand: true,
        checks: &[check(
            "Open the vendor's app and look at the account's signed-in devices.",
            "\"Unified VMS\" was listed at most once during the run. The note says if it stays \
             after the sign-out.",
        )],
    },
    account_case(
        "A1",
        "Existing account without VPN or developer project",
        &[Check {
            instruction: "Link a valid account and open the camera picker.",
            expected: "Allowed devices show without any API key, API domain or token field.",
        }],
    ),
    account_case(
        "A2",
        "Expired, cancelled or interrupted one-time code",
        &[Check {
            instruction: "Let a code expire, cancel one, and come back from another app.",
            expected: "The site stays chosen, old requests are refused and no account is linked \
                       twice.",
        }],
    ),
    account_case(
        "A3",
        "Second account, shared device and multichannel recorder",
        &[Check {
            instruction: "Link a second account that shares a recorder with several channels.",
            expected: "The first account stays active, access stays separate and no channel \
                       goes missing.",
        }],
    ),
    account_case(
        "A4",
        "Bulk import with offline, duplicate, partial failure and retry",
        &[Check {
            instruction: "Import many cameras where some are offline or already added, then \
                          retry.",
            expected: "The summary is accurate and no camera is added twice.",
        }],
    ),
    account_case(
        "A5",
        "Cloud list works but local video is out of reach",
        &[Check {
            instruction: "Import a camera whose video this computer cannot reach.",
            expected: "The app offers a gateway or help for the device and shows no false live \
                       status.",
        }],
    ),
    account_case(
        "A6",
        "Imou remote permission off, then turned on by the owner",
        &[Check {
            instruction: "Connect while the owner's permission is off, then after the owner \
                          turns it on.",
            expected: "The app explains the permission and retries only when asked, without \
                       resending the password on its own.",
        }],
    ),
    account_case(
        "A7",
        "Session ends, permission revoked, account unlinked or site access changed",
        &[Check {
            instruction: "End the vendor session, revoke a permission, unlink the account and \
                          change site access.",
            expected: "Linked sessions stop, streams without permission close, other \
                       connections stay.",
        }],
    ),
    account_case(
        "A8",
        "Account linked on the web, then opened on the phone and remote desktop",
        &[Check {
            instruction: "Link the account on the web, then open it in the phone app and the \
                          remote desktop.",
            expected: "Access through the same gateway follows the VMS role without a new \
                       vendor login.",
        }],
    ),
    account_case(
        "A9",
        "Phone camera refused, gallery picked or serial typed",
        &[Check {
            instruction: "On a phone, refuse the camera permission, then pick a gallery photo, \
                          then type the serial.",
            expected: "All three keep the site and no photo is stored on the server.",
        }],
    ),
    account_case(
        "A10",
        "Two users sign in to a vendor at the same time",
        &[Check {
            instruction: "Two users start a vendor sign-in at the same time and finish them in \
                          swapped order.",
            expected: "Callbacks cannot be swapped and no secret appears in logs or caches.",
        }],
    ),
];
