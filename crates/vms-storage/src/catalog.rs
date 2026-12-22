use crate::{Database, bad_value, db_err, fk_err, parse_ts, restrict_err, ts, unique_err};
use rusqlite::{OptionalExtension, Row, params};
use vms_domain::*;

const DEVICE_COLS: &str = "id, site_id, name, vendor, kind, host, http_port, rtsp_port, https, \
     model, firmware, serial, credential_ref, timezone, clock_offset_ms, last_probed_at";
const CHANNEL_COLS: &str = "id, device_id, channel_index, name, area_id, sort_order, enabled, \
     live_path_override, sub_path_override, onvif_source_token";

fn site_row(r: &Row) -> rusqlite::Result<Site> {
    Ok(Site {
        id: SiteId::from_raw(r.get::<_, String>(0)?),
        name: r.get(1)?,
        timezone: r.get(2)?,
        sort_order: r.get(3)?,
        latitude: r.get(4)?,
        longitude: r.get(5)?,
    })
}

fn area_row(r: &Row) -> rusqlite::Result<Area> {
    Ok(Area {
        id: AreaId::from_raw(r.get::<_, String>(0)?),
        site_id: SiteId::from_raw(r.get::<_, String>(1)?),
        parent_id: r.get::<_, Option<String>>(2)?.map(AreaId::from_raw),
        name: r.get(3)?,
        sort_order: r.get(4)?,
    })
}

fn device_row(r: &Row) -> rusqlite::Result<Device> {
    let vendor: String = r.get(3)?;
    let kind: String = r.get(4)?;
    Ok(Device {
        id: DeviceId::from_raw(r.get::<_, String>(0)?),
        site_id: SiteId::from_raw(r.get::<_, String>(1)?),
        name: r.get(2)?,
        vendor: Vendor::parse(&vendor).ok_or_else(|| bad_value("vendor", &vendor))?,
        kind: DeviceKind::parse(&kind).ok_or_else(|| bad_value("device kind", &kind))?,
        host: r.get(5)?,
        http_port: r.get(6)?,
        rtsp_port: r.get(7)?,
        https: r.get(8)?,
        model: r.get(9)?,
        firmware: r.get(10)?,
        serial: r.get(11)?,
        credential_ref: r.get::<_, Option<String>>(12)?.map(CredentialRef::from_raw),
        timezone: r.get(13)?,
        clock_offset_ms: r.get(14)?,
        last_probed_at: r
            .get::<_, Option<String>>(15)?
            .map(|s| parse_ts(&s))
            .transpose()?,
    })
}

fn channel_row(r: &Row) -> rusqlite::Result<Channel> {
    Ok(Channel {
        id: ChannelId::from_raw(r.get::<_, String>(0)?),
        device_id: DeviceId::from_raw(r.get::<_, String>(1)?),
        index: r.get(2)?,
        name: r.get(3)?,
        area_id: r.get::<_, Option<String>>(4)?.map(AreaId::from_raw),
        sort_order: r.get(5)?,
        enabled: r.get(6)?,
        live_path_override: r.get(7)?,
        sub_path_override: r.get(8)?,
        onvif_source_token: r.get(9)?,
    })
}

impl Database {
    pub fn upsert_site(&self, site: &Site) -> VmsResult<()> {
        site.validate()?;
        self.conn()
            .execute(
                "INSERT INTO sites (id, name, timezone, sort_order, latitude, longitude)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(id) DO UPDATE SET name = excluded.name,
                   timezone = excluded.timezone, sort_order = excluded.sort_order,
                   latitude = excluded.latitude, longitude = excluded.longitude",
                params![
                    site.id.as_str(),
                    site.name,
                    site.timezone,
                    site.sort_order,
                    site.latitude,
                    site.longitude
                ],
            )
            .map_err(|e| unique_err(e, "a site with this name already exists"))?;
        Ok(())
    }

    pub fn sites(&self) -> VmsResult<Vec<Site>> {
        let mut s = self
            .conn()
            .prepare("SELECT id, name, timezone, sort_order, latitude, longitude FROM sites ORDER BY sort_order, name")
            .map_err(db_err)?;
        s.query_map([], site_row)
            .map_err(db_err)?
            .collect::<Result<_, _>>()
            .map_err(db_err)
    }

    pub fn site(&self, id: &SiteId) -> VmsResult<Site> {
        self.conn()
            .query_row(
                "SELECT id, name, timezone, sort_order, latitude, longitude FROM sites WHERE id = ?1",
                [id.as_str()],
                site_row,
            )
            .optional()
            .map_err(db_err)?
            .ok_or_else(|| VmsError::not_found("site", id))
    }

    /// Fails if devices still belong to the site (RESTRICT) so cameras are never orphaned.
    pub fn delete_site(&self, id: &SiteId) -> VmsResult<()> {
        let has_accounts: bool = self
            .conn()
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM vendor_accounts WHERE site_id = ?1)",
                [id.as_str()],
                |r| r.get(0),
            )
            .map_err(db_err)?;
        if has_accounts {
            return Err(VmsError::Validation(
                "unlink the site's vendor accounts before deleting it".into(),
            ));
        }
        self.conn()
            .execute("DELETE FROM sites WHERE id = ?1", [id.as_str()])
            .map_err(|e| restrict_err(e, "remove the site's devices before deleting it"))?;
        Ok(())
    }

    /// Gives a site a placeholder name no one can type (names can't hold control
    /// characters), so an import can hand its old name to another site in the same
    /// transaction without breaking the unique-name rule.
    pub(crate) fn park_site_name(&self, id: &SiteId) -> VmsResult<()> {
        self.conn()
            .execute(
                "UPDATE sites SET name = ?2 WHERE id = ?1",
                params![id.as_str(), format!("\u{1}{id}")],
            )
            .map_err(db_err)?;
        Ok(())
    }

    pub fn upsert_area(&self, area: &Area) -> VmsResult<()> {
        self.conn()
            .execute(
                "INSERT INTO areas (id, site_id, parent_id, name, sort_order)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(id) DO UPDATE SET parent_id = excluded.parent_id,
                   name = excluded.name, sort_order = excluded.sort_order",
                params![
                    area.id.as_str(),
                    area.site_id.as_str(),
                    area.parent_id.as_ref().map(|p| p.as_str()),
                    area.name,
                    area.sort_order
                ],
            )
            .map_err(fk_err)?;
        Ok(())
    }

    /// Every area of every site.
    pub(crate) fn all_areas(&self) -> VmsResult<Vec<Area>> {
        let mut s = self
            .conn()
            .prepare(
                "SELECT id, site_id, parent_id, name, sort_order FROM areas
                 ORDER BY site_id, sort_order, name, id",
            )
            .map_err(db_err)?;
        s.query_map([], area_row)
            .map_err(db_err)?
            .collect::<Result<_, _>>()
            .map_err(db_err)
    }

    pub fn areas(&self, site: &SiteId) -> VmsResult<Vec<Area>> {
        let mut s = self
            .conn()
            .prepare(
                "SELECT id, site_id, parent_id, name, sort_order FROM areas
                 WHERE site_id = ?1 ORDER BY sort_order, name",
            )
            .map_err(db_err)?;
        s.query_map([site.as_str()], area_row)
            .map_err(db_err)?
            .collect::<Result<_, _>>()
            .map_err(db_err)
    }

    pub fn upsert_device(&self, d: &Device) -> VmsResult<()> {
        d.validate()?;
        let sql = format!(
            "INSERT INTO devices ({DEVICE_COLS}) VALUES
             (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
             ON CONFLICT(id) DO UPDATE SET site_id = excluded.site_id, name = excluded.name,
               vendor = excluded.vendor, kind = excluded.kind, host = excluded.host,
               http_port = excluded.http_port, rtsp_port = excluded.rtsp_port,
               https = excluded.https, model = excluded.model, firmware = excluded.firmware,
               serial = excluded.serial, credential_ref = excluded.credential_ref,
               timezone = excluded.timezone, clock_offset_ms = excluded.clock_offset_ms,
               last_probed_at = excluded.last_probed_at"
        );
        self.conn()
            .execute(
                &sql,
                params![
                    d.id.as_str(),
                    d.site_id.as_str(),
                    d.name,
                    d.vendor.as_str(),
                    d.kind.as_str(),
                    d.host,
                    d.http_port,
                    d.rtsp_port,
                    d.https,
                    d.model,
                    d.firmware,
                    d.serial,
                    d.credential_ref.as_ref().map(|c| c.as_str()),
                    d.timezone,
                    d.clock_offset_ms,
                    d.last_probed_at.map(ts),
                ],
            )
            .map_err(|e| unique_err(e, "a device with this host and port already exists"))?;
        Ok(())
    }

    pub fn devices(&self, site: Option<&SiteId>) -> VmsResult<Vec<Device>> {
        let sql = format!(
            "SELECT {DEVICE_COLS} FROM devices WHERE (?1 IS NULL OR site_id = ?1)
             ORDER BY name, id"
        );
        let mut s = self.conn().prepare(&sql).map_err(db_err)?;
        s.query_map([site.map(|s| s.as_str())], device_row)
            .map_err(db_err)?
            .collect::<Result<_, _>>()
            .map_err(db_err)
    }

    pub fn device(&self, id: &DeviceId) -> VmsResult<Device> {
        let sql = format!("SELECT {DEVICE_COLS} FROM devices WHERE id = ?1");
        self.conn()
            .query_row(&sql, [id.as_str()], device_row)
            .optional()
            .map_err(db_err)?
            .ok_or_else(|| VmsError::not_found("device", id))
    }

    /// Deletes the device with its channels and capability evidence.
    pub fn delete_device(&self, id: &DeviceId) -> VmsResult<()> {
        self.conn()
            .execute("DELETE FROM devices WHERE id = ?1", [id.as_str()])
            .map_err(db_err)?;
        Ok(())
    }

    pub fn upsert_channel(&self, c: &Channel) -> VmsResult<()> {
        c.validate()?;
        let sql = format!(
            "INSERT INTO channels ({CHANNEL_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(id) DO UPDATE SET name = excluded.name, area_id = excluded.area_id,
               sort_order = excluded.sort_order, enabled = excluded.enabled,
               live_path_override = excluded.live_path_override,
               sub_path_override = excluded.sub_path_override"
        );
        self.conn()
            .execute(
                &sql,
                params![
                    c.id.as_str(),
                    c.device_id.as_str(),
                    c.index,
                    c.name,
                    c.area_id.as_ref().map(|a| a.as_str()),
                    c.sort_order,
                    c.enabled,
                    c.live_path_override,
                    c.sub_path_override,
                    c.onvif_source_token,
                ],
            )
            .map_err(|e| unique_err(e, "this device already has that channel number"))?;
        Ok(())
    }

    pub fn channels(&self, device: &DeviceId) -> VmsResult<Vec<Channel>> {
        let sql = format!(
            "SELECT {CHANNEL_COLS} FROM channels WHERE device_id = ?1 ORDER BY channel_index"
        );
        let mut s = self.conn().prepare(&sql).map_err(db_err)?;
        s.query_map([device.as_str()], channel_row)
            .map_err(db_err)?
            .collect::<Result<_, _>>()
            .map_err(db_err)
    }

    pub fn channel(&self, id: &ChannelId) -> VmsResult<Channel> {
        let sql = format!("SELECT {CHANNEL_COLS} FROM channels WHERE id = ?1");
        self.conn()
            .query_row(&sql, [id.as_str()], channel_row)
            .optional()
            .map_err(db_err)?
            .ok_or_else(|| VmsError::not_found("channel", id))
    }

    /// Every channel of every device.
    pub(crate) fn all_channels(&self) -> VmsResult<Vec<Channel>> {
        let sql = format!("SELECT {CHANNEL_COLS} FROM channels ORDER BY device_id, channel_index");
        let mut s = self.conn().prepare(&sql).map_err(db_err)?;
        s.query_map([], channel_row)
            .map_err(db_err)?
            .collect::<Result<_, _>>()
            .map_err(db_err)
    }

    /// Channels whose name, device name or site name contains `query` (case-insensitive).
    pub fn search_channels(&self, query: &str) -> VmsResult<Vec<Channel>> {
        let cols = CHANNEL_COLS
            .split(", ")
            .map(|c| format!("c.{}", c.trim()))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT {cols} FROM channels c JOIN devices d ON d.id = c.device_id
             JOIN sites s ON s.id = d.site_id
             WHERE c.name LIKE ?1 ESCAPE '!' OR d.name LIKE ?1 ESCAPE '!'
                OR s.name LIKE ?1 ESCAPE '!'
             ORDER BY s.sort_order, s.name, d.name, c.channel_index"
        );
        let escaped = query
            .trim()
            .replace('!', "!!")
            .replace('%', "!%")
            .replace('_', "!_");
        let mut s = self.conn().prepare(&sql).map_err(db_err)?;
        s.query_map([format!("%{escaped}%")], channel_row)
            .map_err(db_err)?
            .collect::<Result<_, _>>()
            .map_err(db_err)
    }

    /// Replace all capability evidence for a device with a fresh probe result.
    ///
    /// Opens its own transaction. Inside a [`Database::write`] closure, run only the `*_in`
    /// helpers (here [`Database::replace_capabilities_in`]) and plain statements.
    pub fn replace_capabilities(
        &mut self,
        device: &DeviceId,
        set: &CapabilitySet,
    ) -> VmsResult<()> {
        self.write(|db| db.replace_capabilities_in(device, set))
    }

    /// [`Database::replace_capabilities`] for use inside [`Database::write`]; fails outside
    /// a transaction.
    pub fn replace_capabilities_in(&self, device: &DeviceId, set: &CapabilitySet) -> VmsResult<()> {
        self.replace_records_in(device, set.records())
    }

    /// Replaces the device's capability records with `records`, inside a transaction.
    pub(crate) fn replace_records_in(
        &self,
        device: &DeviceId,
        records: &[CapabilityRecord],
    ) -> VmsResult<()> {
        self.require_write("replace_capabilities_in")?;
        self.conn()
            .execute(
                "DELETE FROM capabilities WHERE device_id = ?1",
                [device.as_str()],
            )
            .map_err(db_err)?;
        for r in records {
            self.conn()
                .execute(
                    "INSERT OR REPLACE INTO capabilities
                     (device_id, kind, channel_index, status, evidence, firmware, probed_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![
                        device.as_str(),
                        r.kind.as_str(),
                        r.channel_index.unwrap_or(0),
                        r.status.as_str(),
                        r.evidence,
                        r.firmware,
                        ts(r.probed_at),
                    ],
                )
                .map_err(fk_err)?;
        }
        Ok(())
    }

    pub fn capabilities(&self, device: &DeviceId) -> VmsResult<CapabilitySet> {
        let mut s = self
            .conn()
            .prepare(
                "SELECT kind, channel_index, status, evidence, firmware, probed_at
                 FROM capabilities WHERE device_id = ?1 ORDER BY kind, channel_index",
            )
            .map_err(db_err)?;
        let records = s
            .query_map([device.as_str()], |r| {
                let kind: String = r.get(0)?;
                let idx: u32 = r.get(1)?;
                let status: String = r.get(2)?;
                Ok(CapabilityRecord {
                    kind: CapabilityKind::parse(&kind)
                        .ok_or_else(|| bad_value("capability", &kind))?,
                    status: CapabilityStatus::parse(&status)
                        .ok_or_else(|| bad_value("capability status", &status))?,
                    channel_index: (idx > 0).then_some(idx),
                    evidence: r.get(3)?,
                    firmware: r.get(4)?,
                    probed_at: parse_ts(&r.get::<_, String>(5)?)?,
                })
            })
            .map_err(db_err)?
            .collect::<Result<_, _>>()
            .map_err(db_err)?;
        Ok(CapabilitySet::new(records))
    }
}
