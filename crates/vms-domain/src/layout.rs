use crate::{
    ChannelId, GroupId, LayoutId, SiteId, UserId, VmsError, VmsResult, model::require_name,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GridSize {
    One,
    Four,
    Nine,
}

impl GridSize {
    pub const ALL: [GridSize; 3] = [Self::One, Self::Four, Self::Nine];

    pub fn cells(self) -> usize {
        match self {
            Self::One => 1,
            Self::Four => 4,
            Self::Nine => 9,
        }
    }

    pub fn columns(self) -> usize {
        match self {
            Self::One => 1,
            Self::Four => 2,
            Self::Nine => 3,
        }
    }

    pub fn from_cells(n: usize) -> Option<Self> {
        Self::ALL.into_iter().find(|g| g.cells() == n)
    }
}

/// A saved live-view layout: tile slots -> channels.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedLayout {
    pub id: LayoutId,
    pub name: String,
    pub site_id: Option<SiteId>,
    pub grid: GridSize,
    /// `None` for shared layouts; `Some` for a user's personal layout.
    pub owner: Option<UserId>,
    slots: Vec<Option<ChannelId>>,
}

impl SavedLayout {
    pub fn new(
        name: impl Into<String>,
        site_id: Option<SiteId>,
        grid: GridSize,
    ) -> VmsResult<Self> {
        let name = name.into().trim().to_string();
        require_name("layout name", &name)?;
        Ok(Self {
            id: LayoutId::new(),
            name,
            site_id,
            grid,
            owner: None,
            slots: vec![None; grid.cells()],
        })
    }

    pub fn from_parts(
        id: LayoutId,
        name: String,
        site_id: Option<SiteId>,
        grid: GridSize,
        owner: Option<UserId>,
        mut slots: Vec<Option<ChannelId>>,
    ) -> Self {
        slots.resize(grid.cells(), None);
        Self {
            id,
            name,
            site_id,
            grid,
            owner,
            slots,
        }
    }

    pub fn slots(&self) -> &[Option<ChannelId>] {
        &self.slots
    }

    pub fn set_slot(&mut self, index: usize, channel: Option<ChannelId>) -> VmsResult<()> {
        let slot = self
            .slots
            .get_mut(index)
            .ok_or_else(|| VmsError::Validation(format!("slot {index} outside grid")))?;
        *slot = channel;
        Ok(())
    }

    /// Change grid size, keeping existing assignments in order (overflow is dropped).
    pub fn resize(&mut self, grid: GridSize) {
        self.grid = grid;
        self.slots.resize(grid.cells(), None);
    }

    /// Fill slots in order from `channels`, replacing current assignments.
    pub fn fill(&mut self, channels: impl IntoIterator<Item = ChannelId>) {
        let mut it = channels.into_iter();
        for slot in &mut self.slots {
            *slot = it.next();
        }
    }
}

/// User-curated camera group with ordered, many-to-many membership.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CameraGroup {
    pub id: GroupId,
    pub name: String,
    pub site_id: Option<SiteId>,
    pub members: Vec<ChannelId>,
}

impl CameraGroup {
    pub fn new(name: impl Into<String>, site_id: Option<SiteId>) -> VmsResult<Self> {
        let name = name.into().trim().to_string();
        require_name("group name", &name)?;
        Ok(Self {
            id: GroupId::new(),
            name,
            site_id,
            members: Vec::new(),
        })
    }

    pub fn add(&mut self, channel: ChannelId) {
        if !self.members.contains(&channel) {
            self.members.push(channel);
        }
    }

    pub fn remove(&mut self, channel: &ChannelId) {
        self.members.retain(|c| c != channel);
    }

    /// Move member at `from` to position `to`.
    pub fn reorder(&mut self, from: usize, to: usize) -> VmsResult<()> {
        if from >= self.members.len() || to >= self.members.len() {
            return Err(VmsError::Validation("member position out of range".into()));
        }
        let c = self.members.remove(from);
        self.members.insert(to, c);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_resize_keeps_order() {
        let mut l = SavedLayout::new("Lobby", None, GridSize::Four).unwrap();
        let ids: Vec<_> = (0..4).map(|_| ChannelId::new()).collect();
        l.fill(ids.clone());
        l.resize(GridSize::Nine);
        assert_eq!(l.slots().len(), 9);
        assert_eq!(l.slots()[3], Some(ids[3].clone()));
        assert_eq!(l.slots()[4], None);
        l.resize(GridSize::One);
        assert_eq!(l.slots(), &[Some(ids[0].clone())]);
        assert!(l.set_slot(1, None).is_err());
    }

    #[test]
    fn group_membership_is_unique_and_reorderable() {
        let mut g = CameraGroup::new("Cabang A", None).unwrap();
        let a = ChannelId::new();
        let b = ChannelId::new();
        g.add(a.clone());
        g.add(b.clone());
        g.add(a.clone());
        assert_eq!(g.members, vec![a.clone(), b.clone()]);
        g.reorder(1, 0).unwrap();
        assert_eq!(g.members, vec![b, a]);
    }
}
