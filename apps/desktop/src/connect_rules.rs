//! The rules behind the guided Add device flow: the methods offered first, what each brand
//! offers instead of an account sign-in, where a label's serial number leads, which local
//! connection a device can use and how an import of several devices adds up. Pure functions
//! over plain data, so they are unit-tested without a window.
//!
//! What a brand supports comes from [`vms_application::easy_connect::connection_options`]:
//! a route it doesn't return (an account sign-in, P2P by serial number) is never offered.
use vms_application::RtspStatus;
use vms_application::easy_connect::{ConnectionOptions, connection_options, matches_serial};
use vms_domain::{AccountProvider, DeviceProblem, Vendor};
use vms_vendors::discovery::Discovered;

/// The first screen of Add device: how to connect, before any brand or password.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// Hik-Connect, DMSS, EZVIZ or Imou Life: what each offers today.
    Account,
    /// Search the network for devices that answer, without signing in.
    Find,
    /// Read the serial number from a label photo or type it, then find the device.
    Label,
    Serial,
    /// Type the address of a device.
    Address,
    /// The brand list with ONVIF, RTSP URL, cloud token and the SmartPSS file.
    Advanced,
}

pub const METHODS: [Method; 5] = [
    Method::Account,
    Method::Find,
    Method::Label,
    Method::Serial,
    Method::Address,
];

impl Method {
    pub fn title(self) -> &'static str {
        match self {
            Self::Account => "Connect an existing account",
            Self::Find => "Discover local devices",
            Self::Label => "Scan a QR code",
            Self::Serial => "Connect by serial number",
            Self::Address => "Manual connection",
            Self::Advanced => "Advanced setup",
        }
    }

    pub fn caption(self) -> &'static str {
        match self {
            Self::Account => "Hik-Connect, DMSS, EZVIZ or Imou Life",
            Self::Find => "Lists recorders and cameras that answer, without signing in",
            Self::Label => "Use the camera or a photo of the device label",
            Self::Serial => "Match the full serial number on the label",
            Self::Address => "Enter an IP address or choose ONVIF or RTSP",
            Self::Advanced => "ONVIF, RTSP URL, cloud token or a SmartPSS file",
        }
    }

    /// The suffix of its debug selector and element id.
    pub fn key(self) -> &'static str {
        match self {
            Self::Account => "account",
            Self::Find => "find",
            Self::Label => "label",
            Self::Serial => "serial",
            Self::Address => "address",
            Self::Advanced => "advanced",
        }
    }
}

/// A route that works for a brand whose account sign-in isn't offered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Alternative {
    Find,
    Label(Vendor),
}

impl Alternative {
    pub fn label(self) -> &'static str {
        match self {
            Self::Find => "Find on the network",
            Self::Label(_) => "Scan QR or type serial number",
        }
    }
}

/// What the account screen shows for a brand: every account starts as not verified in
/// Unified VMS, so there is no sign-in form, only why and a route that works.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountCard {
    pub brand: Vendor,
    pub account: &'static str,
    pub reason: &'static str,
    pub alternative: Alternative,
}

/// The account service of an Easy Connect brand.
pub fn account_provider(brand: Vendor) -> Option<AccountProvider> {
    match brand {
        Vendor::Hikvision => Some(AccountProvider::HikConnect),
        Vendor::Dahua => Some(AccountProvider::Dmss),
        Vendor::Ezviz => Some(AccountProvider::Ezviz),
        Vendor::Imou => Some(AccountProvider::ImouLife),
        _ => None,
    }
}

pub fn account_card(options: &ConnectionOptions) -> AccountCard {
    let alternative = if options.p2p.is_some() {
        Alternative::Label(options.brand)
    } else {
        Alternative::Find
    };
    AccountCard {
        brand: options.brand,
        account: options.account,
        reason: options.account_reason,
        alternative,
    }
}

/// The account cards of every Easy Connect brand, from the `options` this computer, or the
/// gateway it is connected to, has for each.
pub fn account_cards(options: impl Fn(Vendor) -> ConnectionOptions) -> Vec<AccountCard> {
    vms_application::easy_connect::BRANDS
        .iter()
        .map(|brand| account_card(&options(*brand)))
        .collect()
}

/// The adapters that reach a `brand` device on the local network, the recommended one first.
/// ONVIF and an RTSP URL are offered as explicit compatibility choices, never switched to.
pub fn local_methods(options: &ConnectionOptions) -> Vec<Vendor> {
    let mut methods: Vec<Vendor> = Vec::new();
    for method in options.local.iter().chain(options.compatibility) {
        if !method.uses_serial() && !methods.contains(method) {
            methods.push(*method);
        }
    }
    methods
}

/// The adapter a found device starts with: its brand's, or `None` when the brand isn't known
/// or has no local adapter (the person picks one).
pub fn found_adapter(found: Option<Vendor>) -> Option<Vendor> {
    match found? {
        Vendor::Hikvision | Vendor::Dahua | Vendor::Ezviz | Vendor::Onvif => found,
        Vendor::Imou => connection_options(Vendor::Imou)
            .local
            .filter(|local| !local.uses_serial()),
        _ => None,
    }
}

/// The brands a device of unknown brand can be added as in an import, by its adapter.
pub const FOUND_CHOICES: [Vendor; 4] = [
    Vendor::Hikvision,
    Vendor::Dahua,
    Vendor::Ezviz,
    Vendor::Onvif,
];

/// The brand whose labels a device of `vendor` carries: the brand itself, or the brand of a
/// serial connection (Hik-Connect, EZVIZ, Dahua P2P).
pub fn label_brand(vendor: Vendor) -> Option<Vendor> {
    match vendor {
        Vendor::Hikvision | Vendor::HikConnect | Vendor::HikConnectAccount => {
            Some(Vendor::Hikvision)
        }
        Vendor::Dahua | Vendor::DahuaEasy4ip => Some(Vendor::Dahua),
        Vendor::Ezviz | Vendor::EzvizCloud | Vendor::EzvizAccount => Some(Vendor::Ezviz),
        Vendor::Imou => Some(Vendor::Imou),
        Vendor::Onvif | Vendor::GenericRtsp => None,
    }
}

/// Whether new devices can be added over P2P with `adapter`: only while the `options` of its
/// brand ([`label_brand`]) offer it, on this computer or through the gateway.
pub fn p2p_offered(adapter: Vendor, options: &ConnectionOptions) -> bool {
    adapter.uses_p2p() && options.p2p == Some(adapter)
}

/// A local adapter's name and the line that says when to use it.
pub fn local_method_text(adapter: Vendor, recommended: bool) -> (&'static str, &'static str) {
    let name = match adapter {
        Vendor::Hikvision => "Hikvision ISAPI",
        Vendor::Dahua => "Dahua HTTP API",
        Vendor::Ezviz => "EZVIZ local video",
        Vendor::Onvif => "ONVIF",
        Vendor::GenericRtsp => "RTSP stream URL",
        other => other.label(),
    };
    let caption = match adapter {
        Vendor::Onvif if !recommended => "Compatibility: for a device with ONVIF turned on",
        Vendor::GenericRtsp => "Compatibility: one stream whose URL you know",
        _ if recommended => "Recommended: keeps a recorder's channel list",
        _ => "The brand's own connection",
    };
    (name, caption)
}

/// Where a serial number can lead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// Find the device on this network (or the gateway's) by its serial number.
    Local,
    /// Through the vendor's P2P service, with this adapter. Experimental.
    P2p(Vendor),
}

/// The routes of a brand's serial number: the local search always, P2P only when the brand
/// has it.
pub fn label_routes(options: &ConnectionOptions) -> Vec<Route> {
    let mut routes = vec![Route::Local];
    if let Some(p2p) = options.p2p {
        routes.push(Route::P2p(p2p));
    }
    routes
}

/// What the label screen says when the device may be outside this network and there is no
/// P2P: a gateway at its site, never a token.
pub fn off_network_help(options: &ConnectionOptions, gateway: bool) -> Option<String> {
    if options.p2p.is_some() {
        return None;
    }
    let brand = options.brand.label();
    Some(if gateway {
        format!(
            "This gateway finds {brand} devices on its own network. For a device at another \
             site, use a gateway at that site."
        )
    } else {
        format!(
            "This computer finds {brand} devices on its own network. To watch a device at \
             another site without a token, use a gateway at that site."
        )
    })
}

/// A serial number as the screens show it: the first two and last four characters, the rest
/// hidden. Short ones keep only their last two.
pub fn mask_serial(serial: &str) -> String {
    let chars: Vec<char> = serial.trim().chars().collect();
    let n = chars.len();
    let (head, tail) = if n >= 8 { (2, 4) } else { (0, n.min(2)) };
    let hidden = n.saturating_sub(head + tail);
    chars[..head]
        .iter()
        .chain(std::iter::repeat_n(&'•', hidden))
        .chain(&chars[n - tail..])
        .collect()
}

/// The devices of a search that report `serial` for `brand`, and the ones the person may pick
/// by hand: the same brand or brand unknown. Nothing is matched on a name, model or a part
/// of the serial number.
pub fn serial_matches<'a>(
    found: &'a [Discovered],
    brand: Vendor,
    serial: &str,
) -> (Vec<&'a Discovered>, Vec<&'a Discovered>) {
    let (exact, rest): (Vec<_>, Vec<_>) =
        found.iter().partition(|d| matches_serial(d, brand, serial));
    let local = connection_options(brand).local;
    let others = rest
        .into_iter()
        .filter(|d| d.vendor.is_none() || d.vendor == Some(brand) || d.vendor == local)
        .collect();
    (exact, others)
}

/// The line over a search: whose network is searched.
pub fn scan_context(gateway: Option<&str>) -> String {
    match gateway {
        Some(origin) => format!("Searching the network of the gateway at {origin}"),
        None => "Searching the network this computer is on".to_string(),
    }
}

/// The line on the first screen: where the device is added from.
pub fn add_context(gateway: Option<&str>) -> String {
    match gateway {
        Some(origin) => format!("Adding through the gateway at {origin}"),
        None => "Adding from this computer".to_string(),
    }
}

/// A stage of a connection over P2P, as the screens show its progress.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Session,
    SignIn,
    Video,
}

impl Stage {
    pub const ALL: [Stage; 3] = [Stage::Session, Stage::SignIn, Stage::Video];

    pub fn label(self) -> &'static str {
        match self {
            Self::Session => "P2P session",
            Self::SignIn => "Sign-in",
            Self::Video => "Video",
        }
    }
}

/// The stage a failed P2P test stopped at.
pub fn failed_stage(problem: &DeviceProblem) -> Stage {
    use DeviceProblem as P;
    match problem {
        P::CredentialsRejected { .. }
        | P::Locked { .. }
        | P::AccessDenied
        | P::UnsupportedAuth
        | P::PasswordMissing => Stage::SignIn,
        P::RtspUnavailable | P::RtspTimeout | P::StreamNotFound | P::DeviceBusy => Stage::Video,
        P::Unreachable
        | P::NameNotFound
        | P::Refused
        | P::Tls
        | P::ApiUnavailable
        | P::WrongBrand { .. }
        | P::HttpsRequired
        | P::SecretStoreUnavailable
        | P::NotSignedIn
        | P::NotAllowed
        | P::Other => Stage::Session,
    }
}

/// Whether the picture check may run after a passed test: not when video refused the
/// account or asks for a sign-in this app can't answer, since each try would count toward a
/// lockout.
pub fn preview_allowed(rtsp: RtspStatus) -> bool {
    !matches!(
        rtsp,
        RtspStatus::CredentialsRejected | RtspStatus::UnsupportedAuth
    )
}

/// Whether a failed picture check may be tried again with the same password.
pub fn preview_retry_allowed(problem: &DeviceProblem) -> bool {
    !crate::device_rules::refused_sign_in(problem)
}

/// Whether Add device may save: once a picture showed, or after the person agreed to save the
/// device without one.
pub fn may_save(picture: bool, inventory_only: bool) -> bool {
    picture || inventory_only
}

/// The channel the picture check starts with: the lowest numbered.
pub fn first_channel(indexes: impl IntoIterator<Item = u32>) -> Option<u32> {
    indexes.into_iter().min()
}

/// What a shown picture proves, by how the device was reached.
pub fn proof_label(adapter: Vendor, gateway: bool) -> &'static str {
    if adapter.uses_p2p() {
        "Picture received over P2P · experimental"
    } else if gateway {
        "Picture received through the gateway"
    } else {
        "Local live · picture received"
    }
}

/// How an item of an import of several devices stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ItemOutcome {
    Waiting,
    Running,
    Saved,
    Duplicate,
    /// `blocked`: the device refused the password, so it isn't sent again until it changes.
    Failed {
        blocked: bool,
    },
}

/// The counts of an import: selected, saved, already added and failed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImportCounts {
    pub selected: usize,
    pub saved: usize,
    pub duplicate: usize,
    pub failed: usize,
}

pub fn import_counts<'a>(items: impl IntoIterator<Item = &'a ItemOutcome>) -> ImportCounts {
    let mut counts = ImportCounts::default();
    for item in items {
        counts.selected += 1;
        match item {
            ItemOutcome::Saved => counts.saved += 1,
            ItemOutcome::Duplicate => counts.duplicate += 1,
            ItemOutcome::Failed { .. } => counts.failed += 1,
            ItemOutcome::Waiting | ItemOutcome::Running => {}
        }
    }
    counts
}

/// "12 selected → 9 saved, 2 already added, 1 failed", leaving out what is zero.
pub fn import_line(counts: ImportCounts) -> String {
    let parts: Vec<String> = [
        (counts.saved, "saved"),
        (counts.duplicate, "already added"),
        (counts.failed, "failed"),
    ]
    .into_iter()
    .filter(|(n, _)| *n > 0)
    .map(|(n, what)| format!("{n} {what}"))
    .collect();
    if parts.is_empty() {
        format!("{} selected", counts.selected)
    } else {
        format!("{} selected → {}", counts.selected, parts.join(", "))
    }
}

/// Whether "Try again" takes an item: one that failed and isn't waiting for a new password.
pub fn retries(item: &ItemOutcome) -> bool {
    matches!(item, ItemOutcome::Failed { blocked: false })
}

/// The file that keeps the choice of the classic Add device wizard.
pub const CLASSIC_FILE: &str = "add-device-wizard";

/// Whether the saved choice is the classic wizard (the guided one by default).
pub fn parse_classic(text: &str) -> bool {
    text.trim() == "classic"
}

#[cfg(test)]
mod tests {
    use super::*;
    use vms_application::easy_connect::BRANDS;

    fn found(address: &str, vendor: Option<Vendor>, serial: Option<&str>) -> Discovered {
        Discovered {
            address: address.into(),
            model: None,
            vendor,
            serial: serial.map(str::to_string),
        }
    }

    #[test]
    fn five_methods_come_first_and_name_no_token() {
        assert_eq!(METHODS.len(), 5);
        for method in METHODS {
            for text in [method.title(), method.caption()] {
                assert!(!text.trim().is_empty());
                assert!(!text.ends_with('.'), "{text}");
            }
            if method != Method::Advanced {
                let caption = method.caption().to_lowercase();
                assert!(!caption.contains("token") && !caption.contains("domain"));
            }
        }
    }

    #[test]
    fn every_account_card_has_a_reason_and_a_working_route() {
        let cards = account_cards(connection_options);
        assert_eq!(cards.len(), BRANDS.len());
        for card in cards {
            assert!(!card.account.trim().is_empty(), "{:?}", card.brand);
            assert!(!card.reason.trim().is_empty(), "{:?}", card.brand);
            let options = connection_options(card.brand);
            match card.alternative {
                Alternative::Label(brand) => {
                    assert_eq!(brand, card.brand);
                    assert!(options.p2p.is_some());
                }
                Alternative::Find => assert!(options.p2p.is_none()),
            }
        }
    }

    #[test]
    fn account_route_follows_p2p_support() {
        let mut options = connection_options(Vendor::Dahua);
        options.p2p = None;
        assert_eq!(account_card(&options).alternative, Alternative::Find);
        options.p2p = Some(Vendor::DahuaEasy4ip);
        assert_eq!(
            account_card(&options).alternative,
            Alternative::Label(Vendor::Dahua)
        );
        let mut imou = connection_options(Vendor::Imou);
        imou.p2p = None;
        assert_eq!(account_card(&imou).alternative, Alternative::Find);
    }

    #[test]
    fn p2p_is_offered_only_when_the_brand_has_it() {
        for brand in BRANDS {
            let mut options = connection_options(brand);
            options.p2p = None;
            assert_eq!(label_routes(&options), vec![Route::Local], "{brand:?}");
            assert!(off_network_help(&options, false).is_some());
            let help = off_network_help(&options, true).unwrap();
            assert!(!help.to_lowercase().contains("token"));
            options.p2p = Some(Vendor::DahuaEasy4ip);
            assert_eq!(
                label_routes(&options),
                vec![Route::Local, Route::P2p(Vendor::DahuaEasy4ip)]
            );
            assert_eq!(off_network_help(&options, false), None);
        }
    }

    #[test]
    fn local_methods_offer_compatibility_explicitly() {
        let mut hik = connection_options(Vendor::Hikvision);
        hik.local = Some(Vendor::Hikvision);
        assert_eq!(
            local_methods(&hik),
            vec![Vendor::Hikvision, Vendor::Onvif, Vendor::GenericRtsp]
        );
        let mut ezviz = connection_options(Vendor::Ezviz);
        ezviz.local = Some(Vendor::Ezviz);
        assert_eq!(
            local_methods(&ezviz),
            vec![Vendor::Ezviz, Vendor::GenericRtsp]
        );
        let mut imou = connection_options(Vendor::Imou);
        imou.local = None;
        assert_eq!(
            local_methods(&imou),
            vec![Vendor::Onvif, Vendor::GenericRtsp]
        );
        imou.local = Some(Vendor::Onvif);
        assert_eq!(
            local_methods(&imou),
            vec![Vendor::Onvif, Vendor::GenericRtsp]
        );
        for brand in BRANDS {
            let methods = local_methods(&connection_options(brand));
            assert!(!methods.iter().any(|v| v.uses_serial()), "{brand:?}");
            for (i, method) in methods.iter().enumerate() {
                let (name, caption) = local_method_text(*method, i == 0);
                assert!(!name.is_empty() && !caption.is_empty());
            }
        }
    }

    #[test]
    fn found_devices_keep_only_local_adapters() {
        assert_eq!(
            found_adapter(Some(Vendor::Hikvision)),
            Some(Vendor::Hikvision)
        );
        assert_eq!(found_adapter(Some(Vendor::Ezviz)), Some(Vendor::Ezviz));
        assert_eq!(found_adapter(None), None);
        assert!(found_adapter(Some(Vendor::Imou)).is_none_or(|v| !v.uses_serial()));
    }

    #[test]
    fn serial_connections_keep_their_brand_and_p2p_follows_it() {
        assert_eq!(label_brand(Vendor::HikConnect), Some(Vendor::Hikvision));
        assert_eq!(label_brand(Vendor::DahuaEasy4ip), Some(Vendor::Dahua));
        assert_eq!(label_brand(Vendor::EzvizCloud), Some(Vendor::Ezviz));
        assert_eq!(label_brand(Vendor::Onvif), None);
        for adapter in [Vendor::DahuaEasy4ip, Vendor::Imou] {
            let mut options = connection_options(label_brand(adapter).unwrap());
            options.p2p = None;
            assert!(!p2p_offered(adapter, &options), "{adapter:?}");
            options.p2p = Some(adapter);
            assert!(p2p_offered(adapter, &options), "{adapter:?}");
        }
        let mut hik = connection_options(Vendor::Hikvision);
        hik.p2p = Some(Vendor::Hikvision);
        assert!(!p2p_offered(Vendor::Hikvision, &hik));
        assert!(!p2p_offered(Vendor::HikConnect, &hik));
    }

    #[test]
    fn serials_are_masked_without_losing_their_ends() {
        assert_eq!(mask_serial("5TEST00ABC10042"), "5T•••••••••0042");
        assert_eq!(mask_serial(" X12345678 "), "X1•••5678");
        assert_eq!(mask_serial("ABC123"), "••••23");
        assert_eq!(mask_serial("A"), "A");
        assert_eq!(mask_serial(""), "");
        assert!(!mask_serial("5TEST00ABC10042").contains("ABC1"));
    }

    #[test]
    fn serial_matching_needs_the_reported_serial() {
        let list = [
            found("192.168.1.64", Some(Vendor::Hikvision), Some("X12345678")),
            found("192.168.1.65", Some(Vendor::Hikvision), Some("X12345679")),
            found("192.168.1.66", None, None),
            found("192.168.1.108", Some(Vendor::Dahua), Some("X12345678")),
        ];
        let (exact, others) = serial_matches(&list, Vendor::Hikvision, "X12345678");
        let exact: Vec<&str> = exact.iter().map(|d| d.address.as_str()).collect();
        let others: Vec<&str> = others.iter().map(|d| d.address.as_str()).collect();
        assert!(!exact.contains(&"192.168.1.65"));
        assert!(!exact.contains(&"192.168.1.66"));
        assert!(!others.contains(&"192.168.1.108"));
        assert!(others.contains(&"192.168.1.66"));
        let (none, _) = serial_matches(&list, Vendor::Hikvision, "2345678");
        assert!(none.is_empty(), "a part of a serial never matches");
    }

    #[test]
    fn contexts_name_the_network_searched() {
        assert_eq!(
            scan_context(None),
            "Searching the network this computer is on"
        );
        assert!(scan_context(Some("https://gw.example")).contains("https://gw.example"));
        assert!(add_context(Some("https://gw.example")).contains("gateway"));
        assert_eq!(add_context(None), "Adding from this computer");
    }

    #[test]
    fn p2p_failures_name_their_stage() {
        use DeviceProblem as P;
        assert_eq!(failed_stage(&P::Unreachable), Stage::Session);
        assert_eq!(
            failed_stage(&P::CredentialsRejected { tries_left: None }),
            Stage::SignIn
        );
        assert_eq!(
            failed_stage(&P::Locked { unlock_in_s: None }),
            Stage::SignIn
        );
        assert_eq!(failed_stage(&P::StreamNotFound), Stage::Video);
        assert_eq!(failed_stage(&P::Other), Stage::Session);
    }

    #[test]
    fn pictures_never_resend_a_refused_password() {
        assert!(preview_allowed(RtspStatus::Verified));
        assert!(preview_allowed(RtspStatus::NotChecked));
        assert!(preview_allowed(RtspStatus::Unreachable));
        assert!(!preview_allowed(RtspStatus::CredentialsRejected));
        assert!(!preview_allowed(RtspStatus::UnsupportedAuth));
        assert!(!preview_retry_allowed(
            &DeviceProblem::CredentialsRejected { tries_left: None }
        ));
        assert!(!preview_retry_allowed(&DeviceProblem::Locked {
            unlock_in_s: None
        }));
        assert!(preview_retry_allowed(&DeviceProblem::StreamNotFound));
    }

    #[test]
    fn saving_without_a_picture_needs_consent() {
        assert!(may_save(true, false));
        assert!(may_save(false, true));
        assert!(!may_save(false, false));
        assert_eq!(first_channel([3, 1, 2]), Some(1));
        assert_eq!(first_channel([]), None);
    }

    #[test]
    fn proof_names_how_the_picture_came() {
        assert!(proof_label(Vendor::Hikvision, false).contains("Local live"));
        assert!(proof_label(Vendor::Hikvision, true).contains("gateway"));
        assert!(proof_label(Vendor::DahuaEasy4ip, false).contains("experimental"));
        assert!(proof_label(Vendor::Imou, true).contains("experimental"));
    }

    #[test]
    fn import_summary_counts_each_outcome() {
        let items = [
            ItemOutcome::Saved,
            ItemOutcome::Saved,
            ItemOutcome::Duplicate,
            ItemOutcome::Failed { blocked: true },
            ItemOutcome::Failed { blocked: false },
            ItemOutcome::Waiting,
        ];
        let counts = import_counts(&items);
        assert_eq!(
            counts,
            ImportCounts {
                selected: 6,
                saved: 2,
                duplicate: 1,
                failed: 2,
            }
        );
        assert_eq!(
            import_line(counts),
            "6 selected → 2 saved, 1 already added, 2 failed"
        );
        assert_eq!(
            import_line(import_counts(&[ItemOutcome::Waiting])),
            "1 selected"
        );
        let retried: Vec<bool> = items.iter().map(retries).collect();
        assert_eq!(retried, [false, false, false, false, true, false]);
    }

    #[test]
    fn the_guided_wizard_is_the_default() {
        assert!(parse_classic("classic\n"));
        assert!(!parse_classic(""));
        assert!(!parse_classic("guided"));
    }
}
