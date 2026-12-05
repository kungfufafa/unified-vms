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
    /// Manually configured RTSP source; fallback when vendor discovery fails (PRD §4.4).
    GenericRtsp,
}

impl Vendor {
    pub const ALL: [Vendor; 4] = [Self::Dahua, Self::Hikvision, Self::Ezviz, Self::GenericRtsp];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dahua => "dahua",
            Self::Hikvision => "hikvision",
            Self::Ezviz => "ezviz",
            Self::GenericRtsp => "generic_rtsp",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Dahua => "Dahua",
            Self::Hikvision => "Hikvision",
            Self::Ezviz => "EZVIZ",
            Self::GenericRtsp => "Generic RTSP",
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
}

impl Site {
    pub fn new(name: impl Into<String>, timezone: impl Into<String>) -> VmsResult<Self> {
        let site = Self {
            id: SiteId::new(),
            name: name.into().trim().to_string(),
            timezone: timezone.into().trim().to_string(),
            sort_order: 0,
        };
        site.validate()?;
        Ok(site)
    }

    pub fn validate(&self) -> VmsResult<()> {
        require_name("site name", &self.name)?;
        crate::parse_timezone(&self.timezone)?;
        Ok(())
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
        require_name("area name", &area.name)?;
        Ok(area)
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
    /// Hostname or IP only — never `user:pass@host`.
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
        validate_host(&self.host)?;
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

/// Host must be a bare hostname/IP: credentials and schemes are rejected so they can never
/// leak into labels, logs or the database through this field.
pub fn validate_host(host: &str) -> VmsResult<()> {
    let host = host.trim();
    if host.is_empty() {
        return Err(VmsError::Validation("host is required".into()));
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

/// A camera channel of a device (NVR channel N, or the single channel of an IPC).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Channel {
    pub id: ChannelId,
    pub device_id: DeviceId,
    /// Vendor channel number (1-based for Dahua/Hikvision).
    pub index: u32,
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
        if self.index == 0 {
            return Err(VmsError::Validation("channel index starts at 1".into()));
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

/// A manual RTSP path must not embed a host or credentials.
pub fn validate_rtsp_path(path: &str) -> VmsResult<()> {
    if !path.starts_with('/') {
        return Err(VmsError::Validation("RTSP path must start with '/'".into()));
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

pub(crate) fn require_name(what: &str, value: &str) -> VmsResult<()> {
    if value.trim().is_empty() {
        return Err(VmsError::Validation(format!("{what} is required")));
    }
    if value.chars().count() > 120 {
        return Err(VmsError::Validation(format!(
            "{what} is longer than 120 characters"
        )));
    }
    Ok(())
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
    fn channel_index_starts_at_one() {
        assert!(Channel::new(DeviceId::new(), 0, "x").is_err());
    }
}
