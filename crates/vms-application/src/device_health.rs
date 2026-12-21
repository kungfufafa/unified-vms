use super::*;

const HEALTH_SETTINGS: &str = "alarms.device_health";

impl AppService {
    pub fn device_health_settings(&self) -> VmsResult<DeviceHealthSettings> {
        self.authorize(Action::ManageDevice, &AccessTarget::global())?;
        self.monitor_health_settings()
    }

    pub fn save_device_health_settings(&self, settings: DeviceHealthSettings) -> VmsResult<()> {
        let user = self.authorize(Action::ManageDevice, &AccessTarget::global())?;
        settings.validate()?;
        let value = serde_json::to_string(&settings)
            .map_err(|error| VmsError::Internal(error.to_string()))?;
        self.db.lock().set_setting(HEALTH_SETTINGS, &value)?;
        self.audit(
            Some(&user),
            "device.health_settings",
            "system",
            AuditOutcome::Success,
            &value,
        );
        Ok(())
    }

    /// Trusted background worker entry point; never exposed to clients.
    pub fn monitor_health_settings(&self) -> VmsResult<DeviceHealthSettings> {
        let Some(value) = self.db.lock().setting(HEALTH_SETTINGS)? else {
            return Ok(DeviceHealthSettings::default());
        };
        let settings: DeviceHealthSettings =
            serde_json::from_str(&value).map_err(|error| VmsError::Storage(error.to_string()))?;
        settings.validate()?;
        Ok(settings)
    }

    /// Trusted background worker entry point; never exposed to clients.
    pub fn monitor_devices(&self) -> VmsResult<Vec<Device>> {
        self.db.lock().devices(None)
    }

    pub fn can_view_device_health(&self, id: &DeviceId) -> bool {
        let found = self.db.lock().device(id);
        let Ok(device) = found else {
            return false;
        };
        self.can_on_site(&device.site_id, Action::ViewLive)
            || self.channels(id).is_ok_and(|channels| {
                channels
                    .iter()
                    .any(|channel| self.can_on_channel(&channel.id, Action::ViewLive))
            })
    }
}
