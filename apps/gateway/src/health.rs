use std::collections::{HashMap, VecDeque};
use std::io;
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use chrono::Utc;
use parking_lot::Mutex;
use vms_domain::{Device, DeviceHealthSettings, DeviceId};

use crate::{Gateway, alarms};

const PARALLEL_PROBES: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Transition {
    Offline,
    Recovered,
}

#[derive(Default)]
struct State {
    unreachable_since: Option<Instant>,
    last_offline: Option<Instant>,
    reported_offline: bool,
}

impl State {
    fn observe(
        &mut self,
        reachable: bool,
        now: Instant,
        settings: DeviceHealthSettings,
    ) -> Option<Transition> {
        if reachable {
            self.unreachable_since = None;
            return std::mem::take(&mut self.reported_offline).then_some(Transition::Recovered);
        }
        let since = *self.unreachable_since.get_or_insert(now);
        if !self.reported_offline
            && now.duration_since(since)
                >= Duration::from_secs(settings.offline_after_seconds.into())
            && self.last_offline.is_none_or(|last| {
                now.duration_since(last) >= Duration::from_secs(settings.cooldown_seconds.into())
            })
        {
            self.reported_offline = true;
            self.last_offline = Some(now);
            Some(Transition::Offline)
        } else {
            None
        }
    }
}

#[derive(Default)]
pub(crate) struct Health {
    events: Mutex<VecDeque<alarms::Event>>,
}

type Endpoint = (vms_domain::Vendor, String, u16, u16);

struct TrackedDevice {
    endpoint: Endpoint,
    state: State,
}

impl TrackedDevice {
    fn observe(
        devices: &mut HashMap<DeviceId, Self>,
        device: &Device,
        reachable: bool,
        now: Instant,
        settings: DeviceHealthSettings,
    ) -> Option<Transition> {
        let endpoint = (
            device.vendor,
            device.host.clone(),
            device.rtsp_port,
            device.http_port,
        );
        let tracked = devices.entry(device.id.clone()).or_insert_with(|| Self {
            endpoint: endpoint.clone(),
            state: State::default(),
        });
        if tracked.endpoint != endpoint {
            tracked.endpoint = endpoint;
            tracked.state.unreachable_since = None;
        }
        tracked.state.observe(reachable, now, settings)
    }
}

impl Health {
    pub(crate) fn events(&self) -> Vec<alarms::Event> {
        self.events.lock().iter().cloned().collect()
    }

    pub(crate) fn start(gateway: &Arc<Gateway>) -> io::Result<mpsc::Sender<()>> {
        let (stop, receiver) = mpsc::channel();
        let gateway = Arc::downgrade(gateway);
        thread::Builder::new()
            .name("gateway-device-health".into())
            .spawn(move || {
                let mut states = HashMap::new();
                let mut previous = None;
                let mut next = Instant::now();
                loop {
                    {
                        let Some(gateway) = gateway.upgrade() else {
                            return;
                        };
                        if let Ok(settings) = gateway.app.monitor_health_settings() {
                            let changed = previous != Some(settings);
                            if !settings.enabled {
                                states.clear();
                            } else if changed || Instant::now() >= next {
                                next = Instant::now()
                                    + Duration::from_secs(settings.check_interval_seconds.into());
                                if let Ok(devices) = gateway.app.monitor_devices()
                                    && !gateway.health.scan(
                                        devices,
                                        settings,
                                        &mut states,
                                        &gateway,
                                        &receiver,
                                    )
                                {
                                    return;
                                }
                            }
                            previous = Some(settings);
                        }
                    }
                    if !matches!(
                        receiver.recv_timeout(Duration::from_secs(1)),
                        Err(mpsc::RecvTimeoutError::Timeout)
                    ) {
                        return;
                    }
                }
            })?;
        Ok(stop)
    }

    fn scan(
        &self,
        devices: Vec<Device>,
        settings: DeviceHealthSettings,
        states: &mut HashMap<DeviceId, TrackedDevice>,
        gateway: &Gateway,
        stop: &mpsc::Receiver<()>,
    ) -> bool {
        let devices: HashMap<_, _> = devices
            .into_iter()
            .filter(|d| !d.vendor.uses_serial())
            .map(|device| (device.id.clone(), device))
            .collect();
        states.retain(|id, _| devices.contains_key(id));
        let devices: Vec<_> = devices.values().collect();
        for batch in devices.chunks(PARALLEL_PROBES) {
            if !matches!(stop.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                return false;
            }
            let results = thread::scope(|scope| {
                let probes = batch
                    .iter()
                    .map(|device| {
                        thread::Builder::new()
                            .spawn_scoped(scope, || vms_vendors::device_reachable(device))
                    })
                    .collect::<Vec<_>>();
                probes
                    .into_iter()
                    .map(|probe| probe.ok().and_then(|probe| probe.join().ok().flatten()))
                    .collect::<Vec<_>>()
            });
            if !matches!(stop.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                return false;
            }
            if gateway.app.monitor_health_settings().ok() != Some(settings) {
                return true;
            }
            for (device, reachable) in batch.iter().zip(results) {
                if let Some(reachable) = reachable
                    && let Some(transition) =
                        TrackedDevice::observe(states, device, reachable, Instant::now(), settings)
                {
                    let kind = match transition {
                        Transition::Offline => "Device offline",
                        Transition::Recovered => "Device recovered",
                    };
                    let event = alarms::Event::device_health(device, kind, Utc::now());
                    alarms::record(&self.events, &event);
                    if let Some(push) = &gateway.push {
                        gateway.sessions.publish_health(push, &event);
                    }
                }
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sustained_outage_is_paired_with_recovery_and_flaps_cool_down() {
        let mut state = State::default();
        let start = Instant::now();
        let settings = DeviceHealthSettings {
            offline_after_seconds: 5,
            check_interval_seconds: 1,
            cooldown_seconds: 20,
            ..DeviceHealthSettings::default()
        };
        let mut observe = |second, reachable| {
            state.observe(reachable, start + Duration::from_secs(second), settings)
        };
        assert_eq!(observe(0, true), None);
        assert_eq!(observe(1, false), None);
        assert_eq!(observe(4, true), None);
        assert_eq!(observe(5, false), None);
        assert_eq!(observe(9, false), None);
        assert_eq!(observe(10, false), Some(Transition::Offline));
        assert_eq!(observe(11, false), None);
        assert_eq!(observe(12, true), Some(Transition::Recovered));
        assert_eq!(observe(13, false), None);
        assert_eq!(observe(18, false), None);
        assert_eq!(observe(19, true), None);
        assert_eq!(observe(20, false), None);
        assert_eq!(observe(29, false), None);
        assert_eq!(observe(30, false), Some(Transition::Offline));
        assert_eq!(observe(31, true), Some(Transition::Recovered));
        assert_eq!(observe(32, true), None);
    }

    #[test]
    fn address_edit_resets_pending_failures_but_keeps_published_outage() {
        let mut device = Device::new(
            vms_domain::SiteId::new(),
            "Lobby camera",
            vms_domain::Vendor::GenericRtsp,
            "127.0.0.1",
        );
        let mut states = HashMap::new();
        let start = Instant::now();
        let settings = DeviceHealthSettings {
            offline_after_seconds: 5,
            check_interval_seconds: 1,
            cooldown_seconds: 20,
            ..DeviceHealthSettings::default()
        };
        let mut observe = |device: &Device, second, reachable| {
            TrackedDevice::observe(
                &mut states,
                device,
                reachable,
                start + Duration::from_secs(second),
                settings,
            )
        };

        assert_eq!(observe(&device, 0, false), None);
        device.rtsp_port += 1;
        assert_eq!(observe(&device, 5, false), None);
        assert_eq!(observe(&device, 10, false), Some(Transition::Offline));
        device.rtsp_port += 1;
        assert_eq!(observe(&device, 12, true), Some(Transition::Recovered));
        assert_eq!(observe(&device, 13, true), None);
        assert_eq!(observe(&device, 14, false), None);
        assert_eq!(observe(&device, 19, false), None);
    }
}
