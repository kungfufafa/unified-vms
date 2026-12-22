use crate::{AreaId, ChannelId, CredentialRef, DeviceId, SiteId, VmsError, VmsResult};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Vendor {
    Dahua,
    Hikvision,
    Ezviz,
    HikConnect,
    DahuaEasy4ip,
    Imou,
    EzvizCloud,
    /// Video of a camera in a linked EZVIZ account, over the vendor's relay.
    EzvizAccount,
    /// Video of a camera in a linked Hik-Connect account, over the vendor's relay.
    HikConnectAccount,
    /// Manually configured RTSP source; fallback when vendor discovery fails (PRD §4.4).
    GenericRtsp,
    Onvif,
}

impl Vendor {
    pub const ALL: [Vendor; 11] = [
        Self::Dahua,
        Self::Hikvision,
        Self::Ezviz,
        Self::GenericRtsp,
        Self::Onvif,
        Self::HikConnect,
        Self::DahuaEasy4ip,
        Self::Imou,
        Self::EzvizCloud,
        Self::EzvizAccount,
        Self::HikConnectAccount,
    ];

    pub fn uses_serial(self) -> bool {
        matches!(
            self,
            Self::HikConnect
                | Self::DahuaEasy4ip
                | Self::Imou
                | Self::EzvizCloud
                | Self::EzvizAccount
                | Self::HikConnectAccount
        )
    }

    /// Reached with a linked account's sign-in, never with a password of its own. The saved
    /// password, if any, is the camera's verification code, which opens encrypted video.
    pub fn uses_account(self) -> bool {
        matches!(self, Self::EzvizAccount | Self::HikConnectAccount)
    }

    /// Reached over a vendor's cloud service with an access token of its developer platform.
    pub fn uses_access_token(self) -> bool {
        matches!(self, Self::HikConnect | Self::EzvizCloud)
    }

    /// Reached by serial number with the device's own username and password, over Dahua
    /// P2P as in SmartPSS.
    pub fn uses_p2p(self) -> bool {
        matches!(self, Self::DahuaEasy4ip | Self::Imou)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dahua => "dahua",
            Self::Hikvision => "hikvision",
            Self::Ezviz => "ezviz",
            Self::HikConnect => "hik_connect",
            Self::EzvizCloud => "ezviz_cloud",
            Self::EzvizAccount => "ezviz_account",
            Self::HikConnectAccount => "hik_connect_account",
            Self::DahuaEasy4ip => "dahua_easy4ip",
            Self::Imou => "imou",
            Self::GenericRtsp => "generic_rtsp",
            Self::Onvif => "onvif",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Dahua => "Dahua",
            Self::Hikvision => "Hikvision",
            Self::Ezviz => "EZVIZ",
            Self::HikConnect => "Hik-Connect Team",
            Self::EzvizCloud => "EZVIZ Cloud",
            Self::EzvizAccount => "EZVIZ account",
            Self::HikConnectAccount => "Hik-Connect account",
            Self::DahuaEasy4ip => "Dahua P2P",
            Self::Imou => "Imou",
            Self::GenericRtsp => "Generic RTSP",
            Self::Onvif => "ONVIF",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|v| v.as_str() == s)
    }
}

impl fmt::Display for Vendor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceKind {
    Nvr,
    Dvr,
    IpCamera,
    Unknown,
}

impl DeviceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Nvr => "nvr",
            Self::Dvr => "dvr",
            Self::IpCamera => "ip_camera",
            Self::Unknown => "unknown",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Nvr => "NVR",
            Self::Dvr => "DVR",
            Self::IpCamera => "IP camera",
            Self::Unknown => "Unknown",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "nvr" => Self::Nvr,
            "dvr" => Self::Dvr,
            "ip_camera" => Self::IpCamera,
            "unknown" => Self::Unknown,
            _ => return None,
        })
    }
}

/// A location: Kantor Pusat, Cabang A, ...
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Site {
    pub id: SiteId,
    pub name: String,
    /// IANA timezone used for display (e.g. `Asia/Jakarta`). Storage is always UTC.
    pub timezone: String,
    pub sort_order: i64,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
}

impl Site {
    pub fn new(name: impl Into<String>, timezone: impl Into<String>) -> VmsResult<Self> {
        let site = Self {
            id: SiteId::new(),
            name: name.into().trim().to_string(),
            timezone: timezone.into().trim().to_string(),
            sort_order: 0,
            latitude: None,
            longitude: None,
        };
        site.validate()?;
        Ok(site)
    }

    pub fn validate(&self) -> VmsResult<()> {
        require_name("site name", &self.name)?;
        crate::parse_timezone(&self.timezone)?;
        Self::validate_coordinates(self.latitude, self.longitude)
    }

    pub fn set_coordinates(
        &mut self,
        latitude: Option<f64>,
        longitude: Option<f64>,
    ) -> VmsResult<()> {
        Self::validate_coordinates(latitude, longitude)?;
        self.latitude = latitude;
        self.longitude = longitude;
        Ok(())
    }

    fn validate_coordinates(latitude: Option<f64>, longitude: Option<f64>) -> VmsResult<()> {
        match (latitude, longitude) {
            (None, None) => Ok(()),
            (Some(lat), Some(lng)) => {
                if !(-90.0..=90.0).contains(&lat) {
                    return Err(VmsError::Validation(
                        "latitude must be between -90 and 90".into(),
                    ));
                }
                if !(-180.0..=180.0).contains(&lng) {
                    return Err(VmsError::Validation(
                        "longitude must be between -180 and 180".into(),
                    ));
                }
                Ok(())
            }
            _ => Err(VmsError::Validation(
                "enter both latitude and longitude, or leave both blank".into(),
            )),
        }
    }
}

/// Building / floor / zone inside a site. Optional nesting through `parent_id`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Area {
    pub id: AreaId,
    pub site_id: SiteId,
    pub parent_id: Option<AreaId>,
    pub name: String,
    pub sort_order: i64,
}

impl Area {
    pub fn new(
        site_id: SiteId,
        parent_id: Option<AreaId>,
        name: impl Into<String>,
    ) -> VmsResult<Self> {
        let area = Self {
            id: AreaId::new(),
            site_id,
            parent_id,
            name: name.into().trim().to_string(),
            sort_order: 0,
        };
        area.validate()?;
        Ok(area)
    }

    /// Checks what serde can't: the name rules and that the area isn't its own parent.
    /// Cycles across several areas and parents in another site are the caller's to check.
    pub fn validate(&self) -> VmsResult<()> {
        require_name("area name", &self.name)?;
        if self.parent_id.as_ref() == Some(&self.id) {
            return Err(VmsError::Validation(
                "an area can't be its own parent".into(),
            ));
        }
        Ok(())
    }
}

/// Physical NVR / DVR / IP camera. Exposes channels; is not itself a camera.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Device {
    pub id: DeviceId,
    pub site_id: SiteId,
    pub name: String,
    pub vendor: Vendor,
    pub kind: DeviceKind,
    /// Local hostname/IP, or the device serial for cloud connections. Contains no credentials.
    pub host: String,
    pub http_port: u16,
    pub rtsp_port: u16,
    /// Use HTTPS (certificate verified) for the device management API.
    pub https: bool,
    pub model: Option<String>,
    pub firmware: Option<String>,
    pub serial: Option<String>,
    pub credential_ref: Option<CredentialRef>,
    /// IANA timezone of the device clock when it differs from the site's.
    pub timezone: Option<String>,
    /// Device clock minus workstation clock, measured at probe time.
    pub clock_offset_ms: Option<i64>,
    pub last_probed_at: Option<DateTime<Utc>>,
}

impl Device {
    pub fn new(
        site_id: SiteId,
        name: impl Into<String>,
        vendor: Vendor,
        host: impl Into<String>,
    ) -> Self {
        Self {
            id: DeviceId::new(),
            site_id,
            name: name.into().trim().to_string(),
            vendor,
            kind: DeviceKind::Unknown,
            host: host.into().trim().to_string(),
            http_port: 80,
            rtsp_port: 554,
            https: false,
            model: None,
            firmware: None,
            serial: None,
            credential_ref: None,
            timezone: None,
            clock_offset_ms: None,
            last_probed_at: None,
        }
    }

    pub fn validate(&self) -> VmsResult<()> {
        require_name("device name", &self.name)?;
        if self.vendor.uses_serial() {
            validate_device_serial(&self.host)?;
        } else {
            validate_host(&self.host)?;
        }
        if self.http_port == 0 || self.rtsp_port == 0 {
            return Err(VmsError::Validation(
                "ports must be between 1 and 65535".into(),
            ));
        }
        if let Some(tz) = &self.timezone {
            crate::parse_timezone(tz)?;
        }
        Ok(())
    }
}

/// Serial numbers entered in cloud mode are identifiers on the vendor platform.
pub fn validate_device_serial(serial: &str) -> VmsResult<()> {
    if serial.is_empty()
        || serial.len() > 50
        || !serial
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(VmsError::Validation(
            "Enter the serial number from the device label (up to 50 letters, digits or hyphens)"
                .into(),
        ));
    }
    Ok(())
}

/// Longest host accepted: the longest DNS name.
const MAX_HOST_CHARS: usize = 253;

/// Host must be a bare hostname/IP: credentials and schemes are rejected so they can never
/// leak into labels, logs or the database through this field. At most 253 characters.
pub fn validate_host(host: &str) -> VmsResult<()> {
    let host = host.trim();
    if host.is_empty() {
        return Err(VmsError::Validation("host is required".into()));
    }
    if host.chars().count() > MAX_HOST_CHARS {
        return Err(VmsError::Validation(format!(
            "host is longer than {MAX_HOST_CHARS} characters"
        )));
    }
    if host.contains('@') || host.contains("://") || host.contains('/') {
        return Err(VmsError::Validation(
            "host must be a hostname or IP address without scheme, path or credentials".into(),
        ));
    }
    if host.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(VmsError::Validation(
            "host contains invalid characters".into(),
        ));
    }
    Ok(())
}

/// Highest channel index a [`Channel`] may have; indexes start at 1.
pub const MAX_CHANNEL_INDEX: u32 = 512;

/// A camera channel of a device (NVR channel N, or the single channel of an IPC).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Channel {
    pub id: ChannelId,
    pub device_id: DeviceId,
    /// Vendor channel number (1-based for Dahua/Hikvision).
    pub index: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub onvif_source_token: Option<String>,
    /// Friendly operator-facing label, e.g. "Parkiran".
    pub name: String,
    pub area_id: Option<AreaId>,
    pub sort_order: i64,
    pub enabled: bool,
    /// Manual RTSP path+query (no host, no credentials) when discovery is not possible.
    pub live_path_override: Option<String>,
    pub sub_path_override: Option<String>,
}

impl Channel {
    pub fn new(device_id: DeviceId, index: u32, name: impl Into<String>) -> VmsResult<Self> {
        let ch = Self {
            id: ChannelId::new(),
            device_id,
            index,
            onvif_source_token: None,
            name: name.into().trim().to_string(),
            area_id: None,
            sort_order: i64::from(index),
            enabled: true,
            live_path_override: None,
            sub_path_override: None,
        };
        ch.validate()?;
        Ok(ch)
    }

    pub fn validate(&self) -> VmsResult<()> {
        require_name("channel name", &self.name)?;
        if !(1..=MAX_CHANNEL_INDEX).contains(&self.index) {
            return Err(VmsError::Validation(format!(
                "channel index must be between 1 and {MAX_CHANNEL_INDEX}"
            )));
        }
        for path in [&self.live_path_override, &self.sub_path_override]
            .into_iter()
            .flatten()
        {
            validate_rtsp_path(path)?;
        }
        Ok(())
    }
}

/// A manual RTSP path must not embed a host or credentials, and has no whitespace or
/// control characters (they would split or inject lines in an RTSP request).
pub fn validate_rtsp_path(path: &str) -> VmsResult<()> {
    if !path.starts_with('/') {
        return Err(VmsError::Validation("RTSP path must start with '/'".into()));
    }
    if path.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(VmsError::Validation(
            "RTSP path must not contain spaces or control characters".into(),
        ));
    }
    if path.contains('@') || path.contains("://") {
        return Err(VmsError::Validation(
            "RTSP path must not contain a scheme, host or credentials".into(),
        ));
    }
    let lower = path.to_ascii_lowercase();
    let secret_key = |k: &str| {
        ["token", "secret", "pass", "auth"]
            .iter()
            .any(|s| k.contains(s))
            || [
                "user",
                "username",
                "pwd",
                "key",
                "apikey",
                "api_key",
                "sig",
                "signature",
                "session",
                "sessionid",
            ]
            .contains(&k)
    };
    // Key/value pairs can appear in the query or as `;`-separated path parameters.
    if lower
        .split(['?', '&', ';', '/'])
        .filter_map(|kv| kv.split_once('=').map(|(k, _)| k.trim()))
        .any(secret_key)
    {
        return Err(VmsError::Validation(
            "RTSP path must not contain credentials or access tokens; store them in the device credential".into(),
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamQuality {
    /// High-resolution stream for focus/fullscreen.
    Main,
    /// Low-bandwidth stream for grids.
    Sub,
}

impl StreamQuality {
    pub fn label(self) -> &'static str {
        match self {
            Self::Main => "Main",
            Self::Sub => "Sub",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoCodec {
    H264,
    H265,
    Mjpeg,
    Other,
}

/// Longest name accepted, in characters.
const MAX_NAME_CHARS: usize = 120;

/// Checks a display name (site, area, device, camera, group, layout or person): not blank,
/// at most 120 characters, and free of characters that are invisible or change how the
/// text around them reads (control characters, bidi overrides and marks, zero-width
/// characters), so two different names can't look the same.
pub fn validate_name(name: &str) -> VmsResult<()> {
    require_name("name", name)
}

/// [`validate_name`] with the kind of name in the error message.
pub(crate) fn require_name(what: &str, value: &str) -> VmsResult<()> {
    if value.trim().is_empty() {
        return Err(VmsError::Validation(format!("{what} is required")));
    }
    if value.chars().count() > MAX_NAME_CHARS {
        return Err(VmsError::Validation(format!(
            "{what} is longer than {MAX_NAME_CHARS} characters"
        )));
    }
    if value.chars().any(is_hidden_char) {
        return Err(VmsError::Validation(format!(
            "{what} contains control or invisible characters"
        )));
    }
    Ok(())
}

/// Characters that can't be seen or that reorder the text around them.
fn is_hidden_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            // Soft hyphen, Arabic letter mark, Mongolian vowel separator.
            '\u{00AD}' | '\u{061C}' | '\u{180E}'
            // Zero-width space, non-joiner and joiner; left-to-right and right-to-left marks.
            | '\u{200B}'..='\u{200F}'
            // Line and paragraph separators.
            | '\u{2028}' | '\u{2029}'
            // Bidi embeddings and overrides.
            | '\u{202A}'..='\u{202E}'
            // Word joiner and invisible operators.
            | '\u{2060}'..='\u{2064}'
            // Bidi isolates and deprecated format characters.
            | '\u{2066}'..='\u{206F}'
            // Hangul fillers, which render as blanks.
            | '\u{115F}' | '\u{1160}' | '\u{3164}' | '\u{FFA0}'
            // Zero-width no-break space (byte order mark), interlinear annotations.
            | '\u{FEFF}' | '\u{FFF9}'..='\u{FFFB}'
            // Tag characters.
            | '\u{E0000}'..='\u{E007F}'
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_and_channels_are_distinct_entities() {
        let site = Site::new("Kantor Pusat", "Asia/Jakarta").unwrap();
        let nvr = Device::new(site.id.clone(), "NVR-A", Vendor::Dahua, "10.0.0.10");
        nvr.validate().unwrap();
        let parkir = Channel::new(nvr.id.clone(), 1, "Parkiran").unwrap();
        let gudang = Channel::new(nvr.id.clone(), 2, "Gudang").unwrap();
        assert_ne!(parkir.id, gudang.id);
        assert_eq!(parkir.device_id, nvr.id);
        assert_eq!(gudang.device_id, nvr.id);
        assert_ne!(parkir.id.as_str(), nvr.id.as_str());
    }

    #[test]
    fn host_rejects_embedded_credentials() {
        for bad in [
            "admin:pw@10.0.0.1",
            "rtsp://10.0.0.1",
            "10.0.0.1/path",
            "",
            "a b",
        ] {
            assert!(validate_host(bad).is_err(), "{bad} should be rejected");
        }
        for good in ["10.0.0.1", "nvr.kantor.local", "fe80::1"] {
            validate_host(good).unwrap();
        }
    }

    #[test]
    fn manual_rtsp_path_rejects_credentials() {
        validate_rtsp_path("/cam/realmonitor?channel=1&subtype=0").unwrap();
        assert!(validate_rtsp_path("rtsp://x/y").is_err());
        assert!(validate_rtsp_path("/live?user=admin&password=x").is_err());
        assert!(validate_rtsp_path("/live?channel=1&token=abc").is_err());
        assert!(validate_rtsp_path("/live?Access_Token=abc").is_err());
        assert!(validate_rtsp_path("/live?sig=abc&subtype=1").is_err());
        assert!(validate_rtsp_path("/live;user=admin;password=x").is_err());
        assert!(validate_rtsp_path("/token=abc/live").is_err());
        validate_rtsp_path("/Streaming/tracks/101?starttime=20260101T000000Z").unwrap();
        assert!(validate_rtsp_path("live").is_err());
    }

    #[test]
    fn site_requires_valid_timezone() {
        assert!(Site::new("Cabang A", "Mars/Olympus").is_err());
        assert!(Site::new("  ", "Asia/Jakarta").is_err());
    }

    #[test]
    fn site_coordinates_are_optional_but_must_be_a_finite_pair_in_range() {
        let mut site = Site::new("Jakarta", "Asia/Jakarta").unwrap();
        assert_eq!((site.latitude, site.longitude), (None, None));
        for (lat, lng) in [
            (Some(0.0), None),
            (None, Some(0.0)),
            (Some(90.1), Some(0.0)),
            (Some(0.0), Some(-180.1)),
            (Some(f64::NAN), Some(0.0)),
            (Some(0.0), Some(f64::INFINITY)),
        ] {
            assert!(site.set_coordinates(lat, lng).is_err());
        }
        site.set_coordinates(Some(-90.0), Some(180.0)).unwrap();
        assert!(site.validate().is_ok());
        site.latitude = None;
        assert!(site.validate().is_err());
        site.set_coordinates(None, None).unwrap();
        assert!(site.validate().is_ok());
    }

    #[test]
    fn channel_index_starts_at_one() {
        assert!(Channel::new(DeviceId::new(), 0, "x").is_err());
    }

    #[test]
    fn channel_index_is_capped() {
        let device = DeviceId::new();
        Channel::new(device.clone(), MAX_CHANNEL_INDEX, "Last").unwrap();
        assert!(Channel::new(device.clone(), MAX_CHANNEL_INDEX + 1, "Too far").is_err());
        let mut ch = Channel::new(device, 1, "Lobby").unwrap();
        ch.index = u32::MAX;
        assert_eq!(
            ch.validate().unwrap_err(),
            VmsError::Validation("channel index must be between 1 and 512".into())
        );
    }

    #[test]
    fn names_reject_hidden_and_control_characters() {
        for good in [
            "Kantor Pusat",
            "Parkiran B2 — sisi timur",
            "Gudang 📦",
            "カメラ 1",
            "a",
        ] {
            validate_name(good).unwrap();
        }
        for bad in [
            "Lobby\tEast",
            "Lobby\nEast",
            "Lobby\r",
            "\u{7}Bell",
            "Lobby\u{7F}",
            "Lobby\u{85}",
            // Bidi overrides, embeddings, isolates and marks.
            "Exit\u{202E}tixE",
            "\u{202A}Lobby",
            "\u{2066}Lobby\u{2069}",
            "Lobby\u{200F}",
            "Lobby\u{061C}",
            // Zero-width and other invisible characters.
            "Lob\u{200B}by",
            "Lob\u{200C}by",
            "Lob\u{200D}by",
            "Lob\u{2060}by",
            "\u{FEFF}Lobby",
            "Lob\u{AD}by",
            "Lobby\u{3164}",
            "Lobby\u{E0041}",
            "Lobby\u{2028}East",
            "\u{200B}",
        ] {
            assert_eq!(
                validate_name(bad).unwrap_err(),
                VmsError::Validation("name contains control or invisible characters".into()),
                "{bad:?}"
            );
        }
        assert!(validate_name("").is_err());
        assert!(validate_name("   ").is_err());
        validate_name(&"é".repeat(120)).unwrap();
        assert_eq!(
            validate_name(&"é".repeat(121)).unwrap_err(),
            VmsError::Validation("name is longer than 120 characters".into())
        );
    }

    #[test]
    fn every_name_uses_the_name_rules() {
        assert!(Site::new("Kantor\u{202E}", "Asia/Jakarta").is_err());
        assert!(Channel::new(DeviceId::new(), 1, "Cam\u{200B}1").is_err());
        assert!(Area::new(SiteId::new(), None, "Lantai\t2").is_err());
        let mut d = Device::new(SiteId::new(), "NVR", Vendor::Hikvision, "10.0.0.1");
        d.validate().unwrap();
        d.name = "NVR\u{2066}".into();
        assert!(d.validate().is_err());
    }

    #[test]
    fn area_validate_checks_what_serde_skips() {
        let site = SiteId::new();
        let mut area = Area::new(site.clone(), None, "Lantai 2").unwrap();
        area.validate().unwrap();
        area.parent_id = Some(AreaId::new());
        area.validate().unwrap();
        area.parent_id = Some(area.id.clone());
        assert!(area.validate().is_err());
        let blank = Area {
            id: AreaId::new(),
            site_id: site,
            parent_id: None,
            name: " ".into(),
            sort_order: 0,
        };
        assert!(blank.validate().is_err());
    }

    #[test]
    fn rtsp_path_rejects_whitespace_and_control_characters() {
        for bad in [
            "/live main",
            "/live\tmain",
            "/live\r\nAuthorization: x",
            "/live\n",
            "/live\u{0}",
            "/live\u{7F}",
            "/live\u{A0}",
        ] {
            assert_eq!(
                validate_rtsp_path(bad).unwrap_err(),
                VmsError::Validation(
                    "RTSP path must not contain spaces or control characters".into()
                ),
                "{bad:?}"
            );
        }
        validate_rtsp_path("/Streaming/Channels/101").unwrap();
        validate_rtsp_path("/cam/realmonitor?channel=1&subtype=1").unwrap();
    }

    #[test]
    fn host_length_is_capped() {
        validate_host(&"a".repeat(253)).unwrap();
        assert_eq!(
            validate_host(&"a".repeat(254)).unwrap_err(),
            VmsError::Validation("host is longer than 253 characters".into())
        );
        let label = "a".repeat(63);
        let long_name = [label.as_str(); 4].join(".");
        assert_eq!(long_name.len(), 255);
        assert!(validate_host(&long_name).is_err());
    }
}
