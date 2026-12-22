#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use serde::Serialize;
use tracing::{Event, Subscriber};
use tracing_subscriber::{Layer, filter::LevelFilter, layer::Context, registry::LookupSpan};
use vms_domain::{DeviceKind, Vendor};

pub const FILE_NAME: &str = "unified-vms-diagnostics.json";
pub const MAX_BUNDLE_BYTES: usize = 256 * 1024;
const LOG_LIMIT: usize = 512;
/// Connections listed in one bundle, so it stays under [`MAX_BUNDLE_BYTES`].
const CONNECTION_LIMIT: usize = 100;

#[derive(Clone, Default)]
pub struct Journal(Arc<Mutex<VecDeque<LogEntry>>>);

#[derive(Clone, Serialize)]
struct LogEntry {
    at: DateTime<Utc>,
    level: &'static str,
    module: &'static str,
    line: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    event: Option<&'static str>,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Service {
    Desktop,
    Gateway,
}

#[derive(Serialize)]
struct Bundle {
    schema_version: u32,
    generated_at: DateTime<Utc>,
    system: SystemInfo,
    devices: Vec<DeviceCount>,
    connections: Vec<serde_json::Value>,
    logs: Vec<LogEntry>,
}

#[derive(Serialize)]
struct SystemInfo {
    service: Service,
    version: &'static str,
    os: &'static str,
    architecture: &'static str,
}

#[derive(Serialize)]
struct DeviceCount {
    vendor: &'static str,
    kind: &'static str,
    count: usize,
}

impl Journal {
    pub fn layer<S>(&self) -> impl Layer<S> + use<S>
    where
        S: Subscriber + for<'a> LookupSpan<'a>,
    {
        JournalLayer(self.clone()).with_filter(LevelFilter::INFO)
    }

    /// `connections` say how P2P and account video of single devices are doing. They go in
    /// as they are, so they must name no device, account or address.
    pub fn bundle(
        &self,
        service: Service,
        devices: impl IntoIterator<Item = (Vendor, DeviceKind)>,
        connections: impl IntoIterator<Item = serde_json::Value>,
    ) -> serde_json::Result<Vec<u8>> {
        let mut counts = BTreeMap::new();
        for (vendor, kind) in devices {
            *counts.entry((vendor.as_str(), kind.as_str())).or_insert(0) += 1;
        }
        let logs = self.0.lock().iter().cloned().collect();
        serde_json::to_vec_pretty(&Bundle {
            schema_version: 1,
            generated_at: Utc::now(),
            system: SystemInfo {
                service,
                version: env!("CARGO_PKG_VERSION"),
                os: std::env::consts::OS,
                architecture: std::env::consts::ARCH,
            },
            devices: counts
                .into_iter()
                .map(|((vendor, kind), count)| DeviceCount {
                    vendor,
                    kind,
                    count,
                })
                .collect(),
            connections: connections.into_iter().take(CONNECTION_LIMIT).collect(),
            logs,
        })
    }
}

struct JournalLayer(Journal);

impl<S: Subscriber> Layer<S> for JournalLayer {
    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        // Never read event fields (including message), span fields, paths, or targets.
        // Credentials can appear unlabelled, so redaction by pattern cannot protect them.
        let meta = event.metadata();
        let (Some(module), Some(line)) = (meta.module_path(), meta.line()) else {
            return;
        };
        if module.len() > 96
            || !module.split("::").all(|part| {
                !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            })
            || !matches!(
                module.split("::").next(),
                Some(
                    "unified_vms"
                        | "unified_vms_gateway"
                        | "vms_application"
                        | "vms_diagnostics"
                        | "vms_media"
                        | "vms_recording"
                        | "vms_storage"
                        | "vms_vendors"
                )
            )
        {
            return;
        }
        let event = match (module, meta.name()) {
            ("unified_vms_gateway", "gateway.started") => Some("gateway.started"),
            ("unified_vms_gateway::api", "gateway.request_failed") => {
                Some("gateway.request_failed")
            }
            ("unified_vms", "desktop.started") => Some("desktop.started"),
            ("vms_media::session", "media.session_failed") => Some("media.session_failed"),
            _ => None,
        };
        let mut logs = self.0.0.lock();
        if logs.len() == LOG_LIMIT {
            logs.pop_front();
        }
        logs.push_back(LogEntry {
            at: Utc::now(),
            level: meta.level().as_str(),
            module,
            line,
            event,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use tracing_subscriber::prelude::*;

    #[test]
    fn bundle_omits_all_message_fields_span_values_and_targets() {
        let journal = Journal::default();
        let subscriber = tracing_subscriber::registry().with(journal.layer());
        let line = tracing::subscriber::with_default(subscriber, || {
            let _span = tracing::info_span!("test", passphrase = "SPAN-SECRET").entered();
            tracing::debug!("ignored debug");
            let line = line!() + 1;
            tracing::warn!(
                name: "PRIVATE-EVENT-NAME",
                target: "/home/TARGET-SECRET",
                password = "PASSWORD-SECRET",
                api_key = "API-KEY-SECRET",
                "rtsp://rtsp-user:RTSP-PASSWORD@host/STREAM-PATH?token=URL-TOKEN \
                Authorization: Bearer BEARER-TOKEN Cookie: session=SESSION-TOKEN \
                unlabelled-secret /home/SENSITIVE-HOME C:\\Users\\SENSITIVE-WINDOWS"
            );
            line
        });
        let bytes = journal
            .bundle(
                Service::Gateway,
                [(Vendor::Hikvision, DeviceKind::Nvr); 2],
                vec![json!({ "vendor": "dahua_p2p" }); 2 * CONNECTION_LIMIT],
            )
            .unwrap();
        let text = String::from_utf8(bytes).unwrap();
        for secret in [
            "SPAN-SECRET",
            "TARGET-SECRET",
            "PRIVATE-EVENT-NAME",
            "PASSWORD-SECRET",
            "API-KEY-SECRET",
            "rtsp-user",
            "RTSP-PASSWORD",
            "STREAM-PATH",
            "URL-TOKEN",
            "BEARER-TOKEN",
            "SESSION-TOKEN",
            "unlabelled-secret",
            "SENSITIVE-HOME",
            "SENSITIVE-WINDOWS",
            "ignored debug",
        ] {
            assert!(!text.contains(secret), "diagnostics included {secret}");
        }
        let report: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(report["schema_version"], 1);
        assert_eq!(report["system"]["service"], "gateway");
        assert_eq!(
            report["devices"],
            json!([{ "vendor": "hikvision", "kind": "nvr", "count": 2 }])
        );
        let connections = report["connections"].as_array().unwrap();
        assert_eq!(connections.len(), CONNECTION_LIMIT);
        let logs = report["logs"].as_array().unwrap();
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0]["module"], module_path!());
        assert_eq!(logs[0]["line"], line);
        assert_eq!(logs[0]["level"], "WARN");
    }

    #[test]
    fn journal_is_shared_bounded_and_keeps_the_most_recent_events() {
        let journal = Journal::default();
        tracing::subscriber::with_default(
            tracing_subscriber::registry().with(journal.clone().layer()),
            || {
                tracing::error!("oldest");
                for _ in 0..LOG_LIMIT {
                    tracing::info!("latest");
                }
            },
        );
        let bytes = journal.bundle(Service::Desktop, [], []).unwrap();
        assert!(bytes.len() <= MAX_BUNDLE_BYTES);
        let report: Value = serde_json::from_slice(&bytes).unwrap();
        let logs = report["logs"].as_array().unwrap();
        assert_eq!(logs.len(), LOG_LIMIT);
        assert!(logs.iter().all(|entry| entry["level"] == "INFO"));
    }
}
