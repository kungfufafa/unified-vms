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
use crate::push::{self, Push, SubscriptionInput, Subscriptions};

const MAX_WATCHERS: usize = 32;
const MAX_EVENTS: usize = 100;

#[derive(Default)]
pub(crate) struct Hub {
    watchers: Arc<Mutex<Vec<Arc<Watcher>>>>,
    events: Arc<Mutex<VecDeque<Event>>>,
    subscriptions: Subscriptions,
}

struct Watcher {
    id: DeviceId,
    stop: AtomicBool,
    connected: AtomicBool,
}

#[derive(Clone, Serialize)]
pub(crate) struct Event {
    #[serde(skip_serializing_if = "Option::is_none")]
    channel_id: Option<ChannelId>,
    device_id: DeviceId,
    #[serde(skip_serializing_if = "Option::is_none")]
    device_name: Option<String>,
    kind: &'static str,
    received_at: DateTime<Utc>,
}

impl Event {
    pub(crate) fn device_health(
        device: &vms_domain::Device,
        kind: &'static str,
        received_at: DateTime<Utc>,
    ) -> Self {
        Self {
            channel_id: None,
            device_id: device.id.clone(),
            device_name: Some(device.name.clone()),
            kind,
            received_at,
        }
    }

    fn visible(&self, app: &AppService) -> bool {
        match &self.channel_id {
            Some(channel) => app.can_on_channel(channel, Action::ViewLive),
            None => app.can_view_device_health(&self.device_id),
        }
    }
}

pub(crate) fn record(events: &Mutex<VecDeque<Event>>, event: &Event) {
    let mut events = events.lock();
    if events.len() == MAX_EVENTS {
        events.pop_back();
    }
    events.push_front(event.clone());
}

fn health_available(app: &AppService) -> Result<bool, ApiError> {
    Ok(app.monitor_health_settings()?.enabled
        && app
            .devices(None)?
            .iter()
            .any(|device| !device.vendor.uses_serial() && app.can_view_device_health(&device.id)))
}

#[derive(Serialize)]
struct SupportedDevice {
    id: DeviceId,
    name: String,
    brand: Vendor,
    connected: bool,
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
                connected: false,
            });
        }
    }
    Ok(devices)
}

impl Hub {
    pub(crate) fn status(
        &self,
        app: &AppService,
        push_available: bool,
        mut health_events: Vec<Event>,
    ) -> Result<ResponseBox, ApiError> {
        let mut supported = supported(app)?;
        let watching = {
            let watchers = self.watchers.lock();
            for device in &mut supported {
                device.connected = watchers.iter().any(|watcher| {
                    watcher.id == device.id
                        && !watcher.stop.load(Ordering::Acquire)
                        && watcher.connected.load(Ordering::Acquire)
                });
            }
            watchers
                .iter()
                .any(|watcher| !watcher.stop.load(Ordering::Acquire))
        };
        health_events.extend(self.events.lock().iter().cloned());
        health_events.retain(|event| event.visible(app));
        health_events.sort_by_key(|event| std::cmp::Reverse(event.received_at));
        health_events.truncate(MAX_EVENTS);
        let health_available = health_available(app)?;
        Ok(json_response(
            200,
            serde_json::json!({ "supported_devices": supported, "watching": watching, "events": health_events, "push_available": push_available, "health_available": health_available }),
        ))
    }

    pub(crate) fn start(
        &self,
        app: &Arc<AppService>,
        busy: &Arc<Mutex<usize>>,
        push: Option<&Push>,
    ) -> Result<(), ApiError> {
        let mut watchers = self.watchers.lock();
        watchers.retain(|watcher| !watcher.stop.load(Ordering::Acquire));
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
            let watcher = Arc::new(Watcher {
                id: device.id,
                stop: AtomicBool::new(false),
                connected: AtomicBool::new(false),
            });
            let worker = watcher.clone();
            let all_watchers = self.watchers.clone();
            let events = self.events.clone();
            let subscriptions = self.subscriptions.clone();
            let push = push.cloned();
            let app = app.clone();
            if let Err(error) = thread::Builder::new().spawn(move || {
                let _permit = permit;
                let result = app.watch_alarms(&worker.id, &worker.stop, |event| match event {
                    AlarmWatch::Connected => worker.connected.store(true, Ordering::Release),
                    AlarmWatch::Disconnected => worker.connected.store(false, Ordering::Release),
                    AlarmWatch::Alarm(channel_id, kind) => {
                        let event = Event { device_id: worker.id.clone(), channel_id: Some(channel_id), device_name: None, kind: kind.label(), received_at: Utc::now() };
                        let all_watchers = all_watchers.lock();
                        if worker.stop.load(Ordering::Acquire) {
                            return;
                        }
                        record(&events, &event);
                        if let Some(push) = &push
                            && event.visible(&app)
                        {
                            push.enqueue(&subscriptions, &event);
                        }
                        drop(all_watchers);
                    }
                });
                let watchers = all_watchers.lock();
                worker.stop.store(true, Ordering::Release);
                if !watchers.iter().any(|watcher| !watcher.stop.load(Ordering::Acquire))
                    && !health_available(&app).unwrap_or(false)
                {
                    subscriptions.lock().clear();
                }
                if let Err(error) = result {
                    tracing::debug!(device_id = %worker.id, error = %vms_security::redact_text(&error.to_string()), "alarm watcher stopped");
                }
            }) {
                for watcher in watchers.drain(..) {
                    watcher.stop.store(true, Ordering::Release);
                }
                tracing::warn!(%error, "could not spawn alarm watcher");
                return Err(ApiError::new(503, "Could not start alarm watching."));
            }
            watchers.push(watcher);
        }
        Ok(())
    }

    fn stop_watchers(&self, clear_subscriptions: bool) {
        let mut watchers = self.watchers.lock();
        if clear_subscriptions {
            self.subscriptions.lock().clear();
        }
        for watcher in watchers.drain(..) {
            watcher.stop.store(true, Ordering::Release);
        }
    }

    pub(crate) fn stop(&self) {
        self.stop_watchers(true);
    }

    pub(crate) fn stop_vendor_watch(&self, app: &AppService) -> Result<(), ApiError> {
        self.stop_watchers(!health_available(app)?);
        Ok(())
    }

    pub(crate) fn publish_health(&self, app: &AppService, push: &Push, event: &Event) {
        if !self.subscriptions.lock().is_empty() && event.visible(app) {
            push.enqueue(&self.subscriptions, event);
        }
    }

    pub(crate) fn authorize_push(&self, app: &AppService) -> Result<(), ApiError> {
        if supported(app)?.is_empty() && !health_available(app)? {
            return Err(ApiError::new(
                403,
                "No device is available for alarm notifications.",
            ));
        }
        Ok(())
    }

    pub(crate) fn subscribe(
        &self,
        app: &AppService,
        input: SubscriptionInput,
    ) -> Result<(), ApiError> {
        self.authorize_push(app)?;
        let watchers = self.watchers.lock();
        if !watchers
            .iter()
            .any(|watcher| !watcher.stop.load(Ordering::Acquire))
            && !health_available(app)?
        {
            return Err(ApiError::new(
                409,
                "Start watching for alarms before enabling push notifications.",
            ));
        }
        push::subscribe(&self.subscriptions, input)
    }

    pub(crate) fn unsubscribe(&self, endpoint: &str) {
        push::unsubscribe(&self.subscriptions, endpoint);
    }

    pub(crate) fn subscribed(&self, endpoint: &str) -> bool {
        push::subscribed(&self.subscriptions, endpoint)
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
