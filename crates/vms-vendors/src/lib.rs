//! Vendor adapters: translate vendor protocols into canonical domain types (PRD §5).
//!
//! Every adapter exposes probe, channel enumeration, live and playback descriptors and
//! recording range search. Operations the device or integration path cannot perform return
//! [`VmsError::UnsupportedCapability`] instead of timing out.
//!
//! Hardware status: request/response formats follow public vendor documentation and are
//! exercised against synthetic fixtures only. See `docs/compatibility-matrix.md`.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

mod dahua;
mod ezviz;
mod generic;
mod hikvision;
mod http;
mod xml;

pub use dahua::DahuaAdapter;
pub use ezviz::EzvizAdapter;
pub use generic::GenericRtspAdapter;
pub use hikvision::HikvisionAdapter;
pub use http::{HttpClient, HttpResponse};

use chrono::{DateTime, Utc};
use std::sync::Arc;
use std::time::Duration;
use vms_domain::*;
use vms_security::{DeviceCredential, SecretString};

/// Everything an adapter needs to talk to one device. Credentials are borrowed from the
/// secret store for the duration of the call only.
pub struct DeviceContext<'a> {
    pub device: &'a Device,
    pub credential: Option<&'a DeviceCredential>,
    pub http: &'a HttpClient,
}

impl DeviceContext<'_> {
    pub fn base_url(&self) -> String {
        let scheme = if self.device.https { "https" } else { "http" };
        format!(
            "{scheme}://{}:{}",
            host_for_url(&self.device.host),
            self.device.http_port
        )
    }

    pub fn rtsp_base(&self) -> String {
        format!(
            "rtsp://{}:{}",
            host_for_url(&self.device.host),
            self.device.rtsp_port
        )
    }

    fn clock(&self) -> DeviceClock {
        let tz = self
            .device
            .timezone
            .as_deref()
            .and_then(|t| parse_timezone(t).ok())
            .unwrap_or(chrono_tz::UTC);
        DeviceClock::new(tz, self.device.clock_offset_ms.unwrap_or(0))
    }
}

fn host_for_url(host: &str) -> String {
    if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_string()
    }
}

/// RTSP source description. The URI never contains credentials; they travel separately
/// and are handed to `rtspsrc` as properties.
#[derive(Clone)]
pub struct StreamDescriptor {
    pub uri: String,
    pub username: Option<String>,
    pub password: Option<SecretString>,
    pub quality: StreamQuality,
    /// Playback streams carry the requested range so the player can map position to time.
    pub range: Option<TimeRange>,
    pub prefer_tcp: bool,
}

impl std::fmt::Debug for StreamDescriptor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamDescriptor")
            .field("uri", &vms_security::redact_uri(&self.uri))
            .field("username", &self.username)
            .field("quality", &self.quality)
            .field("range", &self.range)
            .finish_non_exhaustive()
    }
}

impl StreamDescriptor {
    pub fn new(uri: String, credential: Option<&DeviceCredential>, quality: StreamQuality) -> Self {
        Self {
            uri,
            username: credential.map(|c| c.username.clone()),
            password: credential.map(|c| c.password.clone()),
            quality,
            range: None,
            prefer_tcp: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbedChannel {
    pub index: u32,
    pub name: String,
}

#[derive(Debug, Clone)]
pub struct ProbeResult {
    pub kind: DeviceKind,
    pub model: Option<String>,
    pub firmware: Option<String>,
    pub serial: Option<String>,
    pub channels: Vec<ProbedChannel>,
    pub capabilities: CapabilitySet,
    pub device_time: Option<DateTime<Utc>>,
    pub probed_at: DateTime<Utc>,
}

impl ProbeResult {
    /// Device clock minus local clock, used to correct recording times.
    pub fn clock_offset_ms(&self) -> Option<i64> {
        self.device_time
            .map(|t| (t - self.probed_at).num_milliseconds())
    }
}

pub trait VendorAdapter: Send + Sync {
    fn vendor(&self) -> Vendor;

    /// Identify the device, enumerate channels and record capability evidence.
    fn probe(&self, ctx: &DeviceContext) -> VmsResult<ProbeResult>;

    fn live_stream(
        &self,
        ctx: &DeviceContext,
        channel: &Channel,
        quality: StreamQuality,
    ) -> VmsResult<StreamDescriptor>;

    /// Recorded spans reported by the device inside `range`, sorted and clipped.
    fn search_recordings(
        &self,
        ctx: &DeviceContext,
        channel: &Channel,
        range: TimeRange,
    ) -> VmsResult<Vec<RecordingSpan>>;

    fn playback_stream(
        &self,
        ctx: &DeviceContext,
        channel: &Channel,
        range: TimeRange,
    ) -> VmsResult<StreamDescriptor>;
}

pub fn adapter_for(vendor: Vendor) -> Arc<dyn VendorAdapter> {
    match vendor {
        Vendor::Dahua => Arc::new(DahuaAdapter),
        Vendor::Hikvision => Arc::new(HikvisionAdapter),
        Vendor::Ezviz => Arc::new(EzvizAdapter),
        Vendor::GenericRtsp => Arc::new(GenericRtspAdapter),
    }
}

pub const DEFAULT_HTTP_TIMEOUT: Duration = Duration::from_secs(8);

/// Sort, clip to `range` and merge touching spans of the same kind.
pub fn normalize_spans(mut spans: Vec<RecordingSpan>, range: TimeRange) -> Vec<RecordingSpan> {
    spans.retain_mut(|s| match s.range.intersect(&range) {
        Some(r) => {
            s.range = r;
            true
        }
        None => false,
    });
    spans.sort_by_key(|s| s.range.start);
    let mut out: Vec<RecordingSpan> = Vec::with_capacity(spans.len());
    for s in spans {
        match out.last_mut() {
            Some(last) if last.kind == s.kind && s.range.start <= last.range.end => {
                if s.range.end > last.range.end {
                    last.range = TimeRange {
                        start: last.range.start,
                        end: s.range.end,
                    };
                }
            }
            _ => out.push(s),
        }
    }
    out
}

pub(crate) fn require_channel_override(channel: &Channel, quality: StreamQuality) -> Option<&str> {
    match quality {
        StreamQuality::Main => channel.live_path_override.as_deref(),
        StreamQuality::Sub => channel
            .sub_path_override
            .as_deref()
            .or(channel.live_path_override.as_deref()),
    }
}
