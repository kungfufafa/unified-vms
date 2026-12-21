use chrono::{DateTime, Utc};
use vms_domain::*;
use vms_storage::{AuditOutcome, NewAuditEvent};

use crate::AppService;

impl AppService {
    pub fn alarm_history(
        &self,
        filter: &AlarmFilter,
        cursor: Option<&AlarmCursor>,
        limit: usize,
    ) -> VmsResult<AlarmPage> {
        let user = self.current_user().ok_or(VmsError::Unauthenticated)?;
        if let (Some(from), Some(to)) = (filter.from, filter.to)
            && from >= to
        {
            return Err(VmsError::Validation(
                "Alarm history end must follow its start.".into(),
            ));
        }
        self.db.lock().alarm_history(&user, filter, cursor, limit)
    }

    pub fn acknowledge_alarm(&self, id: &AlarmId) -> VmsResult<StoredAlarm> {
        let user = self.current_user().ok_or(VmsError::Unauthenticated)?;
        self.db
            .lock()
            .write(|db| db.acknowledge_alarm_in(id, &user))
    }

    fn authorize_notification_target(
        &self,
        target: &NotificationTarget,
    ) -> VmsResult<(User, AccessTarget)> {
        match target {
            NotificationTarget::Site(id) => {
                let access = AccessTarget::site(id.clone());
                let user = self.authorize(Action::ManageDevice, &access)?;
                self.db.lock().site(id)?;
                Ok((user, access))
            }
            NotificationTarget::Channel(id) => {
                let (user, _, device) = self.channel_access(id, Action::ManageDevice)?;
                Ok((user, AccessTarget::channel(device.site_id, id.clone())))
            }
        }
    }

    pub fn notification_rules(&self, target: &NotificationTarget) -> VmsResult<NotificationRules> {
        self.authorize_notification_target(target)?;
        self.db.lock().notification_rules(target)
    }

    pub fn set_notification_rules(
        &self,
        target: &NotificationTarget,
        rules: &NotificationRules,
    ) -> VmsResult<()> {
        let (user, access) = self.authorize_notification_target(target)?;
        self.db.lock().write(|db| {
            db.set_notification_rules_in(target, rules)?;
            db.append_audit_in(&NewAuditEvent {
                user_id: Some(user.id),
                username: Some(user.username),
                action: "alarm.notification_rules".into(),
                target: access.to_string(),
                outcome: AuditOutcome::Success,
                detail: format!(
                    "{} schedule windows, {} mutes",
                    rules.schedule.len(),
                    rules.mutes.len()
                ),
            })?;
            Ok(())
        })
    }

    pub(crate) fn alarm_notifications_allowed(
        &self,
        device: &Device,
        channel: &ChannelId,
        at: DateTime<Utc>,
    ) -> VmsResult<bool> {
        let db = self.db.lock();
        let timezone = parse_timezone(&db.site(&device.site_id)?.timezone)?;
        for target in [
            NotificationTarget::Site(device.site_id.clone()),
            NotificationTarget::Channel(channel.clone()),
        ] {
            if !db.notification_rules(&target)?.permits(at, timezone) {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
