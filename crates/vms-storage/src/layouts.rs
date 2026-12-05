use crate::{Database, db_err, ts};
use chrono::Utc;
use rusqlite::{OptionalExtension, params};
use vms_domain::*;

impl Database {
    pub fn save_layout(&mut self, layout: &SavedLayout) -> VmsResult<()> {
        let tx = self.conn_mut().transaction().map_err(db_err)?;
        tx.execute(
            "INSERT INTO layouts (id, name, site_id, grid_cells, updated_at, owner_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(id) DO UPDATE SET name = excluded.name, site_id = excluded.site_id,
               grid_cells = excluded.grid_cells, updated_at = excluded.updated_at,
               owner_id = excluded.owner_id",
            params![
                layout.id.as_str(),
                layout.name,
                layout.site_id.as_ref().map(|s| s.as_str()),
                layout.grid.cells() as i64,
                ts(Utc::now()),
                layout.owner.as_ref().map(|u| u.as_str()),
            ],
        )
        .map_err(db_err)?;
        tx.execute(
            "DELETE FROM layout_slots WHERE layout_id = ?1",
            [layout.id.as_str()],
        )
        .map_err(db_err)?;
        for (slot, channel) in layout.slots().iter().enumerate() {
            tx.execute(
                "INSERT INTO layout_slots (layout_id, slot, channel_id) VALUES (?1, ?2, ?3)",
                params![
                    layout.id.as_str(),
                    slot as i64,
                    channel.as_ref().map(|c| c.as_str())
                ],
            )
            .map_err(db_err)?;
        }
        tx.commit().map_err(db_err)
    }

    pub fn layouts(&self) -> VmsResult<Vec<SavedLayout>> {
        let ids: Vec<String> = {
            let mut s = self
                .conn()
                .prepare("SELECT id FROM layouts ORDER BY name")
                .map_err(db_err)?;
            s.query_map([], |r| r.get(0))
                .map_err(db_err)?
                .collect::<Result<_, _>>()
                .map_err(db_err)?
        };
        ids.into_iter()
            .map(|id| self.layout(&LayoutId::from_raw(id)))
            .collect()
    }

    pub fn layout(&self, id: &LayoutId) -> VmsResult<SavedLayout> {
        type Head = (String, Option<String>, i64, Option<String>);
        let head: Option<Head> = self
            .conn()
            .query_row(
                "SELECT name, site_id, grid_cells, owner_id FROM layouts WHERE id = ?1",
                [id.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .map_err(db_err)?;
        let (name, site, cells, owner) = head.ok_or_else(|| VmsError::not_found("layout", id))?;
        let grid = GridSize::from_cells(cells as usize)
            .ok_or_else(|| VmsError::Storage(format!("invalid grid size {cells}")))?;
        let mut slots = vec![None; grid.cells()];
        let mut s = self
            .conn()
            .prepare("SELECT slot, channel_id FROM layout_slots WHERE layout_id = ?1")
            .map_err(db_err)?;
        let rows = s
            .query_map([id.as_str()], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
            })
            .map_err(db_err)?;
        for row in rows {
            let (slot, channel) = row.map_err(db_err)?;
            if let Some(cell) = slots.get_mut(slot as usize) {
                *cell = channel.map(ChannelId::from_raw);
            }
        }
        Ok(SavedLayout::from_parts(
            id.clone(),
            name,
            site.map(SiteId::from_raw),
            grid,
            owner.map(UserId::from_raw),
            slots,
        ))
    }

    pub fn delete_layout(&self, id: &LayoutId) -> VmsResult<()> {
        self.conn()
            .execute("DELETE FROM layouts WHERE id = ?1", [id.as_str()])
            .map_err(db_err)?;
        Ok(())
    }

    pub fn save_group(&mut self, group: &CameraGroup) -> VmsResult<()> {
        let tx = self.conn_mut().transaction().map_err(db_err)?;
        tx.execute(
            "INSERT INTO camera_groups (id, name, site_id) VALUES (?1, ?2, ?3)
             ON CONFLICT(id) DO UPDATE SET name = excluded.name, site_id = excluded.site_id",
            params![
                group.id.as_str(),
                group.name,
                group.site_id.as_ref().map(|s| s.as_str())
            ],
        )
        .map_err(db_err)?;
        tx.execute(
            "DELETE FROM group_members WHERE group_id = ?1",
            [group.id.as_str()],
        )
        .map_err(db_err)?;
        for (pos, c) in group.members.iter().enumerate() {
            tx.execute(
                "INSERT INTO group_members (group_id, channel_id, position) VALUES (?1, ?2, ?3)",
                params![group.id.as_str(), c.as_str(), pos as i64],
            )
            .map_err(db_err)?;
        }
        tx.commit().map_err(db_err)
    }

    pub fn groups(&self) -> VmsResult<Vec<CameraGroup>> {
        let mut s = self
            .conn()
            .prepare("SELECT id, name, site_id FROM camera_groups ORDER BY name")
            .map_err(db_err)?;
        let heads: Vec<(String, String, Option<String>)> = s
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(db_err)?
            .collect::<Result<_, _>>()
            .map_err(db_err)?;
        let mut m = self
            .conn()
            .prepare("SELECT channel_id FROM group_members WHERE group_id = ?1 ORDER BY position")
            .map_err(db_err)?;
        heads
            .into_iter()
            .map(|(id, name, site)| {
                let members = m
                    .query_map([&id], |r| Ok(ChannelId::from_raw(r.get::<_, String>(0)?)))
                    .map_err(db_err)?
                    .collect::<Result<_, _>>()
                    .map_err(db_err)?;
                Ok(CameraGroup {
                    id: GroupId::from_raw(id),
                    name,
                    site_id: site.map(SiteId::from_raw),
                    members,
                })
            })
            .collect()
    }

    pub fn delete_group(&self, id: &GroupId) -> VmsResult<()> {
        self.conn()
            .execute("DELETE FROM camera_groups WHERE id = ?1", [id.as_str()])
            .map_err(db_err)?;
        Ok(())
    }
}
