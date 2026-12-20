use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use serde::Serialize;
use tiny_http::ResponseBox;
use vms_application::{AlarmWatch, AppService, alarms_supported};
use vms_domain::{Action, ChannelId, DeviceId, Vendor};

use crate::api::{ApiError, json_response};

const MAX_WATCHERS: usize = 32;
const MAX_EVENTS: usize = 100;

#[derive(Default)]
pub(crate) struct Hub {
    watchers: Mutex<Vec<Arc<AtomicBool>>>,
    events: Arc<Mutex<VecDeque<Event>>>,
}

#[derive(Clone, Serialize)]
struct Event {
    channel_id: ChannelId,
    device_id: DeviceId,
    kind: &'static str,
    received_at: DateTime<Utc>,
}

#[derive(Serialize)]
struct SupportedDevice {
    id: DeviceId,
    name: String,
    brand: Vendor,
}

fn supported(app: &AppService) -> Result<Vec<SupportedDevice>, ApiError> {
    let mut devices = Vec::new();
    for device in app.devices(None)? {
        if alarms_supported(device.vendor)
            && app
                .channels(&device.id)?
                .iter()
                .any(|channel| app.can_on_channel(&channel.id, Action::ViewLive))
        {
            devices.push(SupportedDevice {
                id: device.id,
                name: device.name,
                brand: device.vendor,
            });
        }
    }
    Ok(devices)
}

impl Hub {
    pub(crate) fn status(&self, app: &AppService) -> Result<ResponseBox, ApiError> {
        let supported = supported(app)?;
        let watching = self
            .watchers
            .lock()
            .iter()
            .any(|stop| !stop.load(Ordering::Acquire));
        let events: Vec<_> = self.events.lock().iter().cloned().collect();
        let events: Vec<_> = events
            .into_iter()
            .filter(|event| app.can_on_channel(&event.channel_id, Action::ViewLive))
            .collect();
        Ok(json_response(
            200,
            serde_json::json!({ "supported_devices": supported, "watching": watching, "events": events }),
        ))
    }

    pub(crate) fn start(
        &self,
        app: &Arc<AppService>,
        busy: &Arc<Mutex<usize>>,
    ) -> Result<(), ApiError> {
        let mut watchers = self.watchers.lock();
        watchers.retain(|stop| !stop.load(Ordering::Acquire));
        if !watchers.is_empty() {
            return Ok(());
        }
        let devices = supported(app)?;
        let count = devices.len();
        {
            let mut running = busy.lock();
            if *running + count > MAX_WATCHERS {
                return Err(ApiError::new(503, "Too many active alarm subscriptions."));
            }
            *running += count;
        }
        let permits = (0..count).map(|_| Worker(busy.clone())).collect::<Vec<_>>();
        for (device, permit) in devices.into_iter().zip(permits) {
            let stop = Arc::new(AtomicBool::new(false));
            let shutdown = stop.clone();
            let events = self.events.clone();
            let app = app.clone();
            if let Err(error) = thread::Builder::new().spawn(move || {
                let _permit = permit;
                let result = app.watch_alarms(&device.id, &shutdown, |event| {
                    if let AlarmWatch::Alarm(channel_id, kind) = event {
                        let mut events = events.lock();
                        if shutdown.load(Ordering::Acquire) {
                            return;
                        }
                        if events.len() == MAX_EVENTS {
                            events.pop_back();
                        }
                        events.push_front(Event { device_id: device.id.clone(), channel_id, kind: kind.label(), received_at: Utc::now() });
                    }
                });
                shutdown.store(true, Ordering::Release);
                if let Err(error) = result {
                    tracing::debug!(device_id = %device.id, error = %vms_security::redact_text(&error.to_string()), "alarm watcher stopped");
                }
            }) {
                for stop in watchers.drain(..) {
                    stop.store(true, Ordering::Release);
                }
                tracing::warn!(%error, "could not spawn alarm watcher");
                return Err(ApiError::new(503, "Could not start alarm watching."));
            }
            watchers.push(stop);
        }
        Ok(())
    }

    pub(crate) fn stop(&self) {
        for stop in self.watchers.lock().drain(..) {
            stop.store(true, Ordering::Release);
        }
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Worker(Arc<Mutex<usize>>);

impl Drop for Worker {
    fn drop(&mut self) {
        *self.0.lock() -= 1;
    }
}
