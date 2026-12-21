use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{OptionalExtension, Row, named_params, params};
use vms_domain::*;

use crate::{Database, bad_value, db_err, parse_ts};

const COLUMNS: &str = "e.id, e.site_id, e.device_id, e.channel_id, e.channel_number,
    e.camera, e.device, e.kind, e.severity, e.first_at, e.last_at, e.payload,
    e.ack_user_id, e.ack_username, e.ack_at";
const VISIBLE: &str = "(:global OR EXISTS (
    SELECT 1 FROM channels c JOIN devices d ON d.id = c.device_id
    JOIN grants g ON g.user_id = :user AND g.action = 'view_live'
    WHERE c.id = e.channel_id AND (
        g.scope_kind = 'global'
        OR (g.scope_kind = 'channel' AND g.scope_id = c.id)
        OR (g.scope_kind = 'site' AND g.scope_id = d.site_id AND g.scope_id = e.site_id)
    )
))";
const HISTORY_FILTERS: &str = "(:from IS NULL OR e.first_at >= :from)
    AND (:to IS NULL OR e.first_at < :to)
    AND (:site IS NULL OR e.site_id = :site)
    AND (:channel IS NULL OR e.channel_id = :channel)
    AND (:kind IS NULL OR e.kind = :kind)";

fn stamp(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::Nanos, true)
}

fn event_row(row: &Row<'_>) -> rusqlite::Result<StoredAlarm> {
    let kind: String = row.get(7)?;
    let severity: String = row.get(8)?;
    let acknowledgment = match row.get::<_, Option<String>>(12)? {
        Some(user_id) => Some(AlarmAcknowledgment {
            user_id: UserId::from_raw(user_id),
            username: row.get(13)?,
            at: parse_ts(&row.get::<_, String>(14)?)?,
        }),
        None => None,
    };
    Ok(StoredAlarm {
        id: AlarmId::from_raw(row.get::<_, String>(0)?),
        site_id: SiteId::from_raw(row.get::<_, String>(1)?),
        device_id: DeviceId::from_raw(row.get::<_, String>(2)?),
        channel_id: ChannelId::from_raw(row.get::<_, String>(3)?),
        channel_number: row.get(4)?,
        camera: row.get(5)?,
        device: row.get(6)?,
        kind: AlarmKind::parse(&kind).ok_or_else(|| bad_value("alarm kind", &kind))?,
        severity: match severity.as_str() {
            "info" => AlarmSeverity::Info,
            "high" => AlarmSeverity::High,
            _ => return Err(bad_value("alarm severity", &severity)),
        },
        first_at: parse_ts(&row.get::<_, String>(9)?)?,
        last_at: parse_ts(&row.get::<_, String>(10)?)?,
        payload: row.get(11)?,
        acknowledgment,
    })
}

fn target_ids(target: &NotificationTarget) -> (Option<&str>, Option<&str>) {
    match target {
        NotificationTarget::Site(id) => (Some(id.as_str()), None),
        NotificationTarget::Channel(id) => (None, Some(id.as_str())),
    }
}

impl Database {
    pub fn record_alarm(
        &self,
        device: &Device,
        channel: &Channel,
        kind: AlarmKind,
        at: DateTime<Utc>,
    ) -> VmsResult<()> {
        let timestamp = stamp(at);
        self.write(|db| {
            let recent: Option<String> = db
                .conn()
                .query_row(
                    "SELECT id FROM events WHERE channel_id = ?1 AND kind = ?2
                 AND last_at >= ?3 AND site_id = ?4 AND ack_at IS NULL ORDER BY last_at DESC LIMIT 1",
                    params![
                        channel.id.as_str(),
                        kind.as_str(),
                        stamp(at - chrono::Duration::seconds(60)),
                        device.site_id.as_str()
                    ],
                    |row| row.get(0),
                )
                .optional()
                .map_err(db_err)?;
            if let Some(id) = recent {
                db.conn()
                    .execute(
                        "UPDATE events SET last_at = max(last_at, ?2) WHERE id = ?1",
                        params![id, timestamp],
                    )
                    .map_err(db_err)?;
            } else {
                let severity = match kind.severity() {
                    AlarmSeverity::Info => "info",
                    AlarmSeverity::High => "high",
                };
                db.conn().execute(
                    "INSERT INTO events (id, site_id, device_id, channel_id, channel_number, camera,
                        device, kind, severity, first_at, last_at, payload)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10, '{}')",
                    params![AlarmId::new().as_str(), device.site_id.as_str(), device.id.as_str(),
                        channel.id.as_str(), channel.index, channel.name, device.name,
                        kind.as_str(), severity, timestamp],
                ).map_err(db_err)?;
            }
            Ok(())
        })
    }

    pub fn alarm(&self, id: &AlarmId) -> VmsResult<StoredAlarm> {
        self.conn()
            .query_row(
                &format!("SELECT {COLUMNS} FROM events e WHERE e.id = ?1"),
                [id.as_str()],
                event_row,
            )
            .optional()
            .map_err(db_err)?
            .ok_or_else(|| VmsError::not_found("alarm", id))
    }

    pub fn alarm_history(
        &self,
        user: &User,
        filter: &AlarmFilter,
        cursor: Option<&AlarmCursor>,
        limit: usize,
    ) -> VmsResult<AlarmPage> {
        if user.disabled {
            return Err(VmsError::Unauthenticated);
        }
        let unacknowledged = self.conn().prepare_cached(&format!(
            "SELECT COUNT(*) FROM events e WHERE {HISTORY_FILTERS} AND e.ack_at IS NULL AND {VISIBLE}"
        )).map_err(db_err)?.query_row(
            named_params! {
                ":from": filter.from.map(stamp),
                ":to": filter.to.map(stamp),
                ":site": filter.site_id.as_ref().map(SiteId::as_str),
                ":channel": filter.channel_id.as_ref().map(ChannelId::as_str),
                ":kind": filter.kind.map(AlarmKind::as_str),
                ":global": user.role.implicit_global(),
                ":user": user.id.as_str(),
            },
            |row| row.get::<_, i64>(0),
        ).map_err(db_err)?;
        let mut query = self
            .conn()
            .prepare_cached(&format!(
                "SELECT {COLUMNS} FROM events e
             WHERE {HISTORY_FILTERS}
               AND (:ack IS NULL OR (e.ack_at IS NOT NULL) = :ack)
               AND (:cursor IS NULL OR (e.first_at, e.id) < (:cursor, :id))
               AND {VISIBLE}
             ORDER BY e.first_at DESC, e.id DESC LIMIT :limit"
            ))
            .map_err(db_err)?;
        let limit = limit.clamp(1, 200);
        let mut events = query
            .query_map(
                named_params! {
                    ":from": filter.from.map(stamp),
                    ":to": filter.to.map(stamp),
                    ":site": filter.site_id.as_ref().map(SiteId::as_str),
                    ":channel": filter.channel_id.as_ref().map(ChannelId::as_str),
                    ":kind": filter.kind.map(AlarmKind::as_str),
                    ":ack": filter.acknowledged,
                    ":cursor": cursor.map(|c| stamp(c.first_at)),
                    ":id": cursor.map(|c| c.id.as_str()),
                    ":global": user.role.implicit_global(),
                    ":user": user.id.as_str(),
                    ":limit": (limit + 1) as i64,
                },
                event_row,
            )
            .map_err(db_err)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db_err)?;
        let next = if events.len() > limit {
            events.pop();
            events.last().map(|event| AlarmCursor {
                first_at: event.first_at,
                id: event.id.clone(),
            })
        } else {
            None
        };
        Ok(AlarmPage {
            events,
            next,
            unacknowledged: unacknowledged as u64,
        })
    }

    pub fn acknowledge_alarm_in(&self, id: &AlarmId, user: &User) -> VmsResult<StoredAlarm> {
        self.require_write("acknowledge_alarm_in")?;
        if user.disabled {
            return Err(VmsError::Unauthenticated);
        }
        let visible = self.conn().query_row(
            &format!("SELECT EXISTS (SELECT 1 FROM events e WHERE e.id = :id AND {VISIBLE})"),
            named_params! {":id": id.as_str(), ":global": user.role.implicit_global(), ":user": user.id.as_str()},
            |row| row.get::<_, bool>(0),
        ).map_err(db_err)?;
        if !visible {
            return Err(VmsError::not_found("alarm", id));
        }
        let changed = self
            .conn()
            .execute(
                "UPDATE events SET ack_user_id = ?2, ack_username = ?3, ack_at = ?4
             WHERE id = ?1 AND ack_at IS NULL",
                params![
                    id.as_str(),
                    user.id.as_str(),
                    user.username,
                    stamp(Utc::now())
                ],
            )
            .map_err(db_err)?;
        let event = self.alarm(id)?;
        if changed != 0 {
            self.append_audit_in(&crate::NewAuditEvent {
                user_id: Some(user.id.clone()),
                username: Some(user.username.clone()),
                action: "alarm.acknowledge".into(),
                target: id.to_string(),
                outcome: crate::AuditOutcome::Success,
                detail: format!("channel {}", event.channel_id),
            })?;
        }
        Ok(event)
    }

    pub fn notification_rules(&self, target: &NotificationTarget) -> VmsResult<NotificationRules> {
        let (site, channel) = target_ids(target);
        let mut schedule = self
            .conn()
            .prepare_cached(
                "SELECT weekday, start_minute, end_minute FROM notification_schedules
             WHERE site_id = ?1 OR channel_id = ?2 ORDER BY weekday, start_minute, end_minute",
            )
            .map_err(db_err)?;
        let schedule = schedule
            .query_map(params![site, channel], |row| {
                Ok(NotificationWindow {
                    weekday: row.get(0)?,
                    start_minute: row.get(1)?,
                    end_minute: row.get(2)?,
                })
            })
            .map_err(db_err)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db_err)?;
        let mut mutes = self
            .conn()
            .prepare_cached(
                "SELECT starts_at, ends_at FROM notification_mutes
             WHERE site_id = ?1 OR channel_id = ?2 ORDER BY starts_at, ends_at",
            )
            .map_err(db_err)?;
        let mutes = mutes
            .query_map(params![site, channel], |row| {
                Ok(NotificationMute {
                    from: parse_ts(&row.get::<_, String>(0)?)?,
                    until: row
                        .get::<_, Option<String>>(1)?
                        .as_deref()
                        .map(parse_ts)
                        .transpose()?,
                })
            })
            .map_err(db_err)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db_err)?;
        Ok(NotificationRules { schedule, mutes })
    }

    pub fn set_notification_rules_in(
        &self,
        target: &NotificationTarget,
        rules: &NotificationRules,
    ) -> VmsResult<()> {
        self.require_write("set_notification_rules_in")?;
        rules.validate()?;
        let (site, channel) = target_ids(target);
        self.conn()
            .execute(
                "DELETE FROM notification_schedules WHERE site_id = ?1 OR channel_id = ?2",
                params![site, channel],
            )
            .map_err(db_err)?;
        self.conn()
            .execute(
                "DELETE FROM notification_mutes WHERE site_id = ?1 OR channel_id = ?2",
                params![site, channel],
            )
            .map_err(db_err)?;
        for w in &rules.schedule {
            self.conn().execute(
                "INSERT INTO notification_schedules (site_id, channel_id, weekday, start_minute, end_minute)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![site, channel, w.weekday, w.start_minute, w.end_minute],
            ).map_err(db_err)?;
        }
        for m in &rules.mutes {
            self.conn()
                .execute(
                    "INSERT INTO notification_mutes (site_id, channel_id, starts_at, ends_at)
                 VALUES (?1, ?2, ?3, ?4)",
                    params![site, channel, stamp(m.from), m.until.map(stamp)],
                )
                .map_err(db_err)?;
        }
        Ok(())
    }
}
