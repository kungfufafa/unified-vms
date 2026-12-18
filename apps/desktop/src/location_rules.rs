//! Pure rules for fixed location grids, pagination, ordering and cross-brand filtering.
use vms_domain::{ChannelId, GridSize, GroupId, LayoutId, Vendor};

/// What the camera grid is currently showing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ActiveView {
    /// Ad-hoc view: clicking cameras in the sidebar places them into the selected/free tile.
    #[default]
    Free,
    /// Fixed location (`CameraGroup`): shows its cross-brand cameras in order across pages.
    Group {
        id: GroupId,
        page: usize,
        locked: bool,
    },
    /// Saved slot layout.
    Layout { id: LayoutId, locked: bool },
}

/// Which filter mode the collapsible smart drawer shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DrawerTab {
    #[default]
    Sites,
    Issues,
    Healthy,
    Views,
}

/// Whether the active view is locked (`Fix`), preventing accidental tile changes.
pub fn is_locked(view: &ActiveView) -> bool {
    matches!(
        view,
        ActiveView::Group { locked: true, .. } | ActiveView::Layout { locked: true, .. }
    )
}

/// Smallest grid that fits `n` cameras, capped at 4×4 (`GridSize::Sixteen`).
pub fn grid_for_location(n: usize) -> GridSize {
    GridSize::ALL
        .into_iter()
        .find(|g| g.cells() >= n)
        .unwrap_or(GridSize::Sixteen)
}

/// Number of pages needed to show `total_members` cameras on a grid of `cells` tiles.
pub fn page_count(total_members: usize, cells: usize) -> usize {
    if cells == 0 || total_members == 0 {
        1
    } else {
        total_members.div_ceil(cells)
    }
}

/// Slots for `page` of `members` on `grid` (clamped to valid pages), padded with `None`.
pub fn page_slots(
    members: &[ChannelId],
    grid: GridSize,
    page: usize,
) -> (usize, Vec<Option<ChannelId>>) {
    let cells = grid.cells();
    let pages = page_count(members.len(), cells);
    let clamped = page.min(pages - 1);
    let start = clamped * cells;
    let mut slots = vec![None; cells];
    for (slot, ch) in slots.iter_mut().zip(members.iter().skip(start).take(cells)) {
        *slot = Some(ch.clone());
    }
    (clamped, slots)
}

/// Finds `(page, tile_index)` of `channel` in `members` for `grid`.
pub fn locate_member(
    members: &[ChannelId],
    channel: &ChannelId,
    grid: GridSize,
) -> Option<(usize, usize)> {
    let pos = members.iter().position(|c| c == channel)?;
    let cells = grid.cells();
    Some((pos / cells, pos % cells))
}

/// Moves the member at `index` by `delta` (`-1` or `+1`), returning the new index if moved.
pub fn move_member(members: &mut [ChannelId], index: usize, delta: isize) -> Option<usize> {
    if index >= members.len() {
        return None;
    }
    let target = index.checked_add_signed(delta)?;
    if target >= members.len() {
        return None;
    }
    members.swap(index, target);
    Some(target)
}

/// Toggles `channel` in `members`: removes if present (`false`), appends if absent (`true`).
pub fn toggle_member(members: &mut Vec<ChannelId>, channel: ChannelId) -> bool {
    if let Some(pos) = members.iter().position(|c| c == &channel) {
        members.remove(pos);
        false
    } else {
        members.push(channel);
        true
    }
}

/// If all `device_channels` are already in `members`, removes them all (`false`); otherwise
/// appends every missing channel in order (`true`).
pub fn toggle_device_members(members: &mut Vec<ChannelId>, device_channels: &[ChannelId]) -> bool {
    if device_channels.is_empty() {
        return false;
    }
    let all_present = device_channels.iter().all(|c| members.contains(c));
    if all_present {
        members.retain(|c| !device_channels.contains(c));
        false
    } else {
        for ch in device_channels {
            if !members.contains(ch) {
                members.push(ch.clone());
            }
        }
        true
    }
}

/// Whether a camera matches the location picker's text query and optional brand filter.
pub fn camera_matches_filter(
    query: &str,
    vendor_filter: Option<Vendor>,
    channel_name: &str,
    device_name: &str,
    vendor: Vendor,
) -> bool {
    if vendor_filter.is_some_and(|v| v != vendor) {
        return false;
    }
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return true;
    }
    channel_name.to_lowercase().contains(&q)
        || device_name.to_lowercase().contains(&q)
        || vendor.label().to_lowercase().contains(&q)
}

/// Human-readable summary of a location's camera count, grid size, and pages.
pub fn location_summary(count: usize) -> String {
    if count == 0 {
        return "No cameras selected".to_string();
    }
    let grid = grid_for_location(count);
    let cols = grid.columns();
    let pages = page_count(count, grid.cells());
    let cam = if count == 1 { "camera" } else { "cameras" };
    if pages > 1 {
        format!("{count} {cam} · {cols}×{cols} grid · {pages} pages")
    } else {
        format!("{count} {cam} · {cols}×{cols} grid")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_for_location_picks_smallest_fit_up_to_16() {
        assert_eq!(grid_for_location(0), GridSize::One);
        assert_eq!(grid_for_location(1), GridSize::One);
        assert_eq!(grid_for_location(2), GridSize::Four);
        assert_eq!(grid_for_location(4), GridSize::Four);
        assert_eq!(grid_for_location(5), GridSize::Nine);
        assert_eq!(grid_for_location(9), GridSize::Nine);
        assert_eq!(grid_for_location(10), GridSize::Sixteen);
        assert_eq!(grid_for_location(16), GridSize::Sixteen);
        assert_eq!(grid_for_location(24), GridSize::Sixteen);
    }

    #[test]
    fn page_count_and_slots_clamp_and_pad() {
        let ids: Vec<_> = (0..18).map(|_| ChannelId::new()).collect();
        assert_eq!(page_count(0, 4), 1);
        assert_eq!(page_count(16, 16), 1);
        assert_eq!(page_count(17, 16), 2);

        let (p0, s0) = page_slots(&ids, GridSize::Sixteen, 0);
        assert_eq!(p0, 0);
        assert_eq!(s0.len(), 16);
        assert_eq!(s0[0], Some(ids[0].clone()));
        assert_eq!(s0[15], Some(ids[15].clone()));

        let (p1, s1) = page_slots(&ids, GridSize::Sixteen, 5);
        assert_eq!(p1, 1);
        assert_eq!(s1[0], Some(ids[16].clone()));
        assert_eq!(s1[1], Some(ids[17].clone()));
        assert_eq!(s1[2], None);
    }

    #[test]
    fn locate_and_move_members() {
        let ids: Vec<_> = (0..5).map(|_| ChannelId::new()).collect();
        assert_eq!(locate_member(&ids, &ids[4], GridSize::Four), Some((1, 0)));
        assert_eq!(locate_member(&ids, &ids[4], GridSize::Nine), Some((0, 4)));
        assert_eq!(locate_member(&ids, &ChannelId::new(), GridSize::Four), None);

        let mut list = ids[..3].to_vec();
        assert_eq!(move_member(&mut list, 0, -1), None);
        assert_eq!(move_member(&mut list, 2, 1), None);
        assert_eq!(move_member(&mut list, 1, -1), Some(0));
        assert_eq!(list, vec![ids[1].clone(), ids[0].clone(), ids[2].clone()]);
    }

    #[test]
    fn toggle_single_and_whole_device_members() {
        let a = ChannelId::new();
        let b = ChannelId::new();
        let c = ChannelId::new();
        let mut members = vec![a.clone()];
        assert!(toggle_member(&mut members, b.clone()));
        assert_eq!(members, vec![a.clone(), b.clone()]);
        assert!(!toggle_member(&mut members, a.clone()));
        assert_eq!(members, vec![b.clone()]);

        // Device has [a, b, c]; b is already in members -> adds a and c without duplicating b.
        assert!(toggle_device_members(
            &mut members,
            &[a.clone(), b.clone(), c.clone()]
        ));
        assert_eq!(members, vec![b.clone(), a.clone(), c.clone()]);
        // Now all are present -> removes all three.
        assert!(!toggle_device_members(&mut members, &[a, b, c]));
        assert!(members.is_empty());
    }

    #[test]
    fn filter_and_summary_cover_cross_brand_cases() {
        assert!(camera_matches_filter(
            "dahua",
            None,
            "Parkir Timur",
            "NVR B",
            Vendor::Dahua
        ));
        assert!(!camera_matches_filter(
            "parkir",
            Some(Vendor::Hikvision),
            "Parkir Timur",
            "NVR B",
            Vendor::Dahua
        ));
        assert!(camera_matches_filter(
            "parkir",
            Some(Vendor::Dahua),
            "Parkir Timur",
            "NVR B",
            Vendor::Dahua
        ));
        assert_eq!(location_summary(0), "No cameras selected");
        assert_eq!(location_summary(1), "1 camera · 1×1 grid");
        assert_eq!(location_summary(4), "4 cameras · 2×2 grid");
        assert_eq!(location_summary(12), "12 cameras · 4×4 grid");
        assert_eq!(location_summary(20), "20 cameras · 4×4 grid · 2 pages");
    }

    #[test]
    fn lock_state_follows_active_view() {
        assert!(!is_locked(&ActiveView::Free));
        assert!(is_locked(&ActiveView::Group {
            id: GroupId::new(),
            page: 0,
            locked: true,
        }));
        assert!(!is_locked(&ActiveView::Group {
            id: GroupId::new(),
            page: 0,
            locked: false,
        }));
        assert!(is_locked(&ActiveView::Layout {
            id: LayoutId::new(),
            locked: true,
        }));
        assert!(!is_locked(&ActiveView::Layout {
            id: LayoutId::new(),
            locked: false,
        }));
    }
}
