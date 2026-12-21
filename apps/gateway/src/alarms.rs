use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use serde::Serialize;
use tiny_http::ResponseBox;
use vms_application::{AlarmWatch, AppService, alarms_supported};
use vms_domain::{Action, ChannelId, DeviceId, DeviceProblem, Vendor, VmsError};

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
    state: Mutex<WatchState>,
}

#[derive(Clone, Copy)]
enum WatchState {
    Connecting,
    Connected,
    Reconnecting,
    Failed(&'static str),
}

#[derive(Clone, Serialize)]
struct Event {
    channel_id: ChannelId,
    device_id: DeviceId,
    kind: &'static str,
    received_at: DateTime<Utc>,
    notify: bool,
}

#[derive(Serialize)]
struct SupportedDevice {
    id: DeviceId,
    name: String,
    brand: Vendor,
    connected: bool,
    state: &'static str,
    error: Option<&'static str>,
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
                state: "idle",
                error: None,
            });
        }
    }
    Ok(devices)
}

fn failure_reason(error: &VmsError) -> &'static str {
    match error.device_problem() {
        DeviceProblem::Unreachable | DeviceProblem::NameNotFound | DeviceProblem::Refused => {
            "Could not reach the recorder. Check its power, network and configured address."
        }
        DeviceProblem::CredentialsRejected { .. }
        | DeviceProblem::PasswordMissing
        | DeviceProblem::AccessDenied => {
            "Recorder credentials or permissions prevented alarm watching. Check the recorder settings."
        }
        DeviceProblem::Locked { .. } => {
            "The recorder account is locked. Wait for it to unlock before retrying."
        }
        DeviceProblem::Tls | DeviceProblem::HttpsRequired => {
            "Could not establish HTTPS to the recorder. Check its connection settings."
        }
        DeviceProblem::SecretStoreUnavailable => {
            "The gateway could not read the recorder password."
        }
        _ => "The alarm stream could not continue. Check the recorder and gateway logs.",
    }
}

impl Hub {
    pub(crate) fn status(
        &self,
        app: &AppService,
        push_available: bool,
    ) -> Result<ResponseBox, ApiError> {
        let mut supported = supported(app)?;
        let watching = {
            let watchers = self.watchers.lock();
            for device in &mut supported {
                if let Some(watcher) = watchers.iter().find(|watcher| watcher.id == device.id) {
                    let (state, error) = match *watcher.state.lock() {
                        WatchState::Connecting => ("connecting", None),
                        WatchState::Connected => ("connected", None),
                        WatchState::Reconnecting => (
                            "reconnecting",
                            Some(
                                "The alarm stream disconnected. The gateway is trying to reconnect.",
                            ),
                        ),
                        WatchState::Failed(reason) => ("failed", Some(reason)),
                    };
                    device.connected = state == "connected";
                    device.state = state;
                    device.error = error;
                }
            }
            watchers
                .iter()
                .any(|watcher| !watcher.stop.load(Ordering::Acquire))
        };
        let events: Vec<_> = self.events.lock().iter().cloned().collect();
        let events: Vec<_> = events
            .into_iter()
            .filter(|event| app.can_on_channel(&event.channel_id, Action::ViewLive))
            .collect();
        Ok(json_response(
            200,
            serde_json::json!({ "supported_devices": supported, "watching": watching, "events": events, "push_available": push_available }),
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
                state: Mutex::new(WatchState::Connecting),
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
                    AlarmWatch::Connected => *worker.state.lock() = WatchState::Connected,
                    AlarmWatch::Disconnected => *worker.state.lock() = WatchState::Reconnecting,
                    AlarmWatch::Alarm(channel_id, kind, received_at, notify) => {
                        let event = Event { device_id: worker.id.clone(), channel_id, kind: kind.label(), received_at, notify };
                        {
                            let mut events = events.lock();
                            if worker.stop.load(Ordering::Acquire) {
                                return;
                            }
                            if events.len() == MAX_EVENTS {
                                events.pop_back();
                            }
                            events.push_front(event.clone());
                        }
                        if let Some(push) = &push
                            && notify
                            && !worker.stop.load(Ordering::Acquire)
                        {
                            push.enqueue(&subscriptions, &event);
                        }
                    }
                });
                let watchers = all_watchers.lock();
                if let Err(error) = &result {
                    *worker.state.lock() = WatchState::Failed(failure_reason(error));
                    tracing::warn!(device_id = %worker.id, error = %vms_security::redact_text(&error.to_string()), "alarm watcher stopped");
                }
                worker.stop.store(true, Ordering::Release);
                if !watchers.iter().any(|watcher| !watcher.stop.load(Ordering::Acquire)) {
                    subscriptions.lock().clear();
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

    pub(crate) fn stop(&self) {
        let mut watchers = self.watchers.lock();
        self.subscriptions.lock().clear();
        for watcher in watchers.drain(..) {
            watcher.stop.store(true, Ordering::Release);
        }
    }

    pub(crate) fn authorize_push(&self, app: &AppService) -> Result<(), ApiError> {
        if supported(app)?.is_empty() {
            return Err(ApiError::new(
                403,
                "No supported recorder is available to watch.",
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
