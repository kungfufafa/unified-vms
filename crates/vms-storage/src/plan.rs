//! Works out an import row by row against the rows already here, and the writes that carry
//! it out. See [`Database::plan_import`] for the rules.

use crate::import::{
    Change, Decision, DeviceAddress, DeviceChange, DevicePlan, IdMap, ImportInput, ImportPlan,
    ImportUser, PasswordPlan, PlanRow, SiteChange, SitePlan, SkipReason, UserPlan,
};
use crate::users::require_argon2;
use crate::{Database, db_err};
use rusqlite::Row;
use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use vms_domain::*;

/// A plan and the writes that carry it out.
pub(crate) struct Planned<'a> {
    pub(crate) plan: ImportPlan,
    pub(crate) work: Work<'a>,
}

/// The rows an import writes, in an order the foreign keys accept: sites, areas (parents
/// first), devices, channels, capabilities, accounts, grants, groups, layouts.
#[derive(Default)]
pub(crate) struct Work<'a> {
    /// Updated sites whose name changes. They get a placeholder name first, so sites can
    /// trade names in one import.
    parked_sites: Vec<SiteId>,
    /// Updated sites first, then new ones (which may take a name an update gave up).
    sites: Vec<Site>,
    areas: Vec<Area>,
    devices: Vec<Device>,
    channels: Vec<Channel>,
    capabilities: Vec<(DeviceId, &'a [CapabilityRecord])>,
    users: Vec<&'a ImportUser>,
    grants: Vec<(UserId, Vec<Grant>)>,
    groups: Vec<CameraGroup>,
    layouts: Vec<SavedLayout>,
}

impl Work<'_> {
    /// Writes the rows; runs inside the import's transaction.
    pub(crate) fn apply(&self, db: &Database) -> VmsResult<()> {
        for id in &self.parked_sites {
            db.park_site_name(id)?;
        }
        for site in &self.sites {
            db.upsert_site(site)?;
        }
        for area in &self.areas {
            db.upsert_area(area)?;
        }
        for device in &self.devices {
            db.upsert_device(device)?;
        }
        for channel in &self.channels {
            db.upsert_channel(channel)?;
        }
        for (device, records) in &self.capabilities {
            db.replace_records_in(device, records)?;
        }
        for account in &self.users {
            db.insert_user(&account.user, &account.password_hash)?;
        }
        for (user, grants) in &self.grants {
            db.set_grants_in(user, grants)?;
        }
        for group in &self.groups {
            db.save_group_in(group)?;
        }
        for layout in &self.layouts {
            db.save_layout_in(layout)?;
        }
        Ok(())
    }
}

/// A device address for matching: host with letter case folded, and web port.
type AddressKey = (String, u16);

fn address_key(device: &Device) -> AddressKey {
    (device.host.trim().to_lowercase(), device.http_port)
}

/// A local channel, as matching needs it.
struct LocalChannel {
    index: u32,
    name: String,
    onvif_source_token: Option<String>,
}

/// A local layout, as matching needs it.
struct LocalLayout {
    owner: Option<UserId>,
    name: String,
}

/// The rows here, as far as matching needs them. Lists are in a fixed order so ties always
/// break the same way.
struct Local {
    /// By id.
    sites: Vec<Site>,
    /// Site of each area.
    areas: HashMap<AreaId, SiteId>,
    devices: HashMap<DeviceId, Device>,
    /// Device ids by address, sorted.
    addresses: HashMap<AddressKey, Vec<DeviceId>>,
    channels: HashMap<ChannelId, LocalChannel>,
    /// Channel id by device and channel number.
    channel_numbers: HashMap<(DeviceId, u32), ChannelId>,
    channel_sources: HashMap<(DeviceId, String), ChannelId>,
    users: HashSet<UserId>,
    /// Account ids by username in ASCII lowercase, as SQLite's NOCASE compares them.
    usernames: HashMap<String, UserId>,
    /// Site of each group.
    groups: HashMap<GroupId, Option<SiteId>>,
    layouts: HashMap<LayoutId, LocalLayout>,
}

impl Database {
    /// Plans `input` against the rows here. `earlier` is the plan being applied: a row that
    /// needs a new id gets the one `earlier` gave it, so planning again gives the same plan.
    pub(crate) fn plan_in<'a>(
        &self,
        input: &'a ImportInput,
        earlier: Option<&ImportPlan>,
    ) -> VmsResult<Planned<'a>> {
        check_input(input)?;
        let mut planner = Planner {
            input,
            earlier,
            local: self.local()?,
            plan: ImportPlan::default(),
            work: Work::default(),
            created_users: HashSet::new(),
        };
        planner.sites();
        planner.areas();
        planner.devices();
        planner.channels()?;
        planner.capabilities();
        planner.users();
        planner.groups();
        planner.layouts();
        Ok(Planned {
            plan: planner.plan,
            work: planner.work,
        })
    }

    fn local(&self) -> VmsResult<Local> {
        let mut sites = self.sites()?;
        sites.sort_by(|a, b| a.id.cmp(&b.id));
        let areas = self
            .all_areas()?
            .into_iter()
            .map(|a| (a.id, a.site_id))
            .collect();
        let mut devices = HashMap::new();
        let mut addresses: HashMap<AddressKey, Vec<DeviceId>> = HashMap::new();
        for device in self.devices(None)? {
            addresses
                .entry(address_key(&device))
                .or_default()
                .push(device.id.clone());
            devices.insert(device.id.clone(), device);
        }
        for ids in addresses.values_mut() {
            ids.sort();
        }
        let mut channels = HashMap::new();
        let mut channel_numbers = HashMap::new();
        let mut channel_sources = HashMap::new();
        for c in self.all_channels()? {
            channel_numbers.insert((c.device_id.clone(), c.index), c.id.clone());
            if let Some(token) = &c.onvif_source_token {
                channel_sources.insert((c.device_id.clone(), token.clone()), c.id.clone());
            }
            let local = LocalChannel {
                index: c.index,
                name: c.name,
                onvif_source_token: c.onvif_source_token,
            };
            channels.insert(c.id, local);
        }
        let mut users = HashSet::new();
        let mut usernames = HashMap::new();
        for (id, username) in self.rows("SELECT id, username FROM users ORDER BY id", |r| {
            Ok((
                UserId::from_raw(r.get::<_, String>(0)?),
                r.get::<_, String>(1)?,
            ))
        })? {
            usernames.insert(username.to_ascii_lowercase(), id.clone());
            users.insert(id);
        }
        let groups = self
            .rows("SELECT id, site_id FROM camera_groups ORDER BY id", |r| {
                Ok((
                    GroupId::from_raw(r.get::<_, String>(0)?),
                    r.get::<_, Option<String>>(1)?.map(SiteId::from_raw),
                ))
            })?
            .into_iter()
            .collect();
        let layouts = self
            .rows("SELECT id, owner_id, name FROM layouts ORDER BY id", |r| {
                let layout = LocalLayout {
                    owner: r.get::<_, Option<String>>(1)?.map(UserId::from_raw),
                    name: r.get(2)?,
                };
                Ok((LayoutId::from_raw(r.get::<_, String>(0)?), layout))
            })?
            .into_iter()
            .collect();
        Ok(Local {
            sites,
            areas,
            devices,
            addresses,
            channels,
            channel_numbers,
            channel_sources,
            users,
            usernames,
            groups,
            layouts,
        })
    }

    /// The rows of a query without parameters, each mapped by `f`.
    fn rows<T>(
        &self,
        sql: &str,
        f: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
    ) -> VmsResult<Vec<T>> {
        let mut s = self.conn().prepare(sql).map_err(db_err)?;
        s.query_map([], f)
            .map_err(db_err)?
            .collect::<Result<_, _>>()
            .map_err(db_err)
    }
}

/// Refuses input the app should already have refused: rows that break the domain rules, ids
/// that aren't UUIDs or are listed twice in one list, password hashes that aren't Argon2.
fn check_input(input: &ImportInput) -> VmsResult<()> {
    let users = input.users.as_deref().unwrap_or_default();
    check_ids("site", input.sites.iter().map(|s| s.id.as_str()))?;
    check_ids("area", input.areas.iter().map(|a| a.id.as_str()))?;
    check_ids("device", input.devices.iter().map(|d| d.id.as_str()))?;
    check_ids("camera", input.channels.iter().map(|c| c.id.as_str()))?;
    check_ids("group", input.groups.iter().map(|g| g.id.as_str()))?;
    check_ids("layout", input.layouts.iter().map(|l| l.id.as_str()))?;
    check_ids("account", users.iter().map(|u| u.user.id.as_str()))?;
    for site in &input.sites {
        site.validate()?;
    }
    for area in &input.areas {
        area.validate()?;
    }
    for device in &input.devices {
        device.validate()?;
    }
    for channel in &input.channels {
        check_channel(channel)?;
    }
    for group in &input.groups {
        group.validate()?;
    }
    for layout in &input.layouts {
        layout.validate()?;
    }
    for account in users {
        account.user.validate()?;
        require_argon2(&account.password_hash)?;
    }
    Ok(())
}

/// Checks the ids of one list of the file: each is a UUID in the form ids parsed from a file
/// have (lowercase, hyphenated) and appears once. Device ids name keyring entries, so they
/// must never be anything else.
fn check_ids<'a>(what: &str, ids: impl Iterator<Item = &'a str>) -> VmsResult<()> {
    let mut seen = HashSet::new();
    for id in ids {
        // Every id type parses the same way.
        if !SiteId::parse(id).is_ok_and(|parsed| parsed.as_str() == id) {
            return Err(VmsError::Validation(format!("{what} id must be a UUID")));
        }
        if !seen.insert(id) {
            return Err(VmsError::Validation(format!(
                "the setup file lists the same {what} twice"
            )));
        }
    }
    Ok(())
}

/// Checks a channel of the file. A blank name is allowed: a camera that exists keeps its
/// name, a new one is called "Camera {n}".
fn check_channel(channel: &Channel) -> VmsResult<()> {
    if channel.name.trim().is_empty() {
        Channel {
            name: camera_name(channel.index),
            ..channel.clone()
        }
        .validate()
    } else {
        channel.validate()
    }
}

fn camera_name(index: u32) -> String {
    format!("Camera {index}")
}

/// Whether a layout is an account's auto-saved "Last view" (any letter case).
fn is_last_view(name: &str) -> bool {
    name.trim().eq_ignore_ascii_case(LAST_VIEW)
}

/// A name with its letter case folded, for comparing.
fn fold(name: &str) -> String {
    name.to_lowercase()
}

/// `name`, or `name` with " (2)", " (3)", ... when it's in `taken` (letter case ignored).
fn free_name(name: &str, taken: &HashSet<String>) -> String {
    let mut candidate = name.to_string();
    let mut n = 1;
    while taken.contains(&fold(&candidate)) {
        n += 1;
        candidate = numbered(name, n);
    }
    candidate
}

/// "{name} ({n})", with `name` shortened as needed to stay within the name length limit.
fn numbered(name: &str, n: usize) -> String {
    let suffix = format!(" ({n})");
    let mut keep = name.chars().count();
    loop {
        let base: String = name.chars().take(keep).collect();
        let candidate = format!("{}{suffix}", base.trim_end());
        if keep == 0 || validate_name(&candidate).is_ok() {
            return candidate;
        }
        keep -= 1;
    }
}

fn skip<Id, U>(reason: SkipReason) -> Decision<Id, U> {
    Decision::Skip { reason }
}

fn site_update(here: &Site, updated: &Site) -> Decision<SiteId, SiteChange> {
    Decision::Update {
        local_id: here.id.clone(),
        change: SiteChange {
            name: Change {
                old: here.name.clone(),
                new: updated.name.clone(),
            },
            timezone: Change {
                old: here.timezone.clone(),
                new: updated.timezone.clone(),
            },
            latitude: Change {
                old: here.latitude,
                new: updated.latitude,
            },
            longitude: Change {
                old: here.longitude,
                new: updated.longitude,
            },
        },
    }
}

/// The camera `file_id` becomes, counting it in `dropped` when it isn't imported.
fn camera(ids: &IdMap, dropped: &mut usize, file_id: &ChannelId) -> Option<ChannelId> {
    let id = ids.channels.get(file_id).cloned();
    if id.is_none() {
        *dropped += 1;
    }
    id
}

/// Orders areas so each comes after its parent, given each area's parent as an index into
/// the same list. Areas whose chain of parents goes round in a loop are marked.
fn parents_first(parents: &[Option<usize>]) -> (Vec<usize>, Vec<bool>) {
    #[derive(Clone, Copy)]
    enum Seen {
        No,
        OnPath,
        Done,
    }
    let mut seen = vec![Seen::No; parents.len()];
    let mut looped = vec![false; parents.len()];
    let mut order = Vec::with_capacity(parents.len());
    let mut path = Vec::new();
    for start in 0..parents.len() {
        let mut next = Some(start);
        while let Some(i) = next {
            match seen[i] {
                Seen::Done => break,
                Seen::OnPath => {
                    // Back at an area of this path: it and everything after it form a loop.
                    let at = path.iter().position(|&p| p == i).unwrap_or(0);
                    for &p in &path[at..] {
                        looped[p] = true;
                    }
                    break;
                }
                Seen::No => {
                    seen[i] = Seen::OnPath;
                    path.push(i);
                    next = parents[i];
                }
            }
        }
        // The path runs child to parent, so its reverse puts parents first.
        for &i in path.iter().rev() {
            seen[i] = Seen::Done;
            order.push(i);
        }
        path.clear();
    }
    (order, looped)
}

/// Hands out ids for rows whose own id belongs to an unrelated row here. When applying, a
/// row gets the id the plan being applied gave it while that id is still free, so planning
/// again gives the same plan.
struct Mint<'p, Id> {
    earlier: HashMap<&'p Id, &'p Id>,
    used: HashSet<Id>,
}

impl<'p, Id: Clone + Eq + Hash> Mint<'p, Id> {
    fn new(earlier: Option<&'p [PlanRow<Id>]>) -> Self {
        let earlier = earlier
            .unwrap_or_default()
            .iter()
            .filter_map(|row| match &row.decision {
                Decision::Create { id } if *id != row.file_id => Some((&row.file_id, id)),
                _ => None,
            })
            .collect();
        Self {
            earlier,
            used: HashSet::new(),
        }
    }

    /// A new id for the file row `file_id`, one that `taken` says no row here or in the
    /// file has.
    fn id(&mut self, file_id: &Id, taken: impl Fn(&Id) -> bool, fresh: fn() -> Id) -> Id {
        if let Some(&id) = self.earlier.get(file_id)
            && !taken(id)
            && self.used.insert(id.clone())
        {
            return id.clone();
        }
        loop {
            let id = fresh();
            if !taken(&id) && self.used.insert(id.clone()) {
                return id;
            }
        }
    }
}

struct Planner<'a, 'p> {
    input: &'a ImportInput,
    earlier: Option<&'p ImportPlan>,
    local: Local,
    plan: ImportPlan,
    work: Work<'a>,
    /// Accounts the import creates.
    created_users: HashSet<UserId>,
}

impl Planner<'_, '_> {
    /// Sites match by id and take the file's name and time zone. A site whose name another
    /// site has (letter case ignored) gets a number added, or merges into that local site
    /// when asked to, which keeps its name and takes the file's time zone. Only sites
    /// matched by id can change name, so names never clash.
    fn sites(&mut self) {
        let input = self.input;
        let by_id: HashMap<&SiteId, &Site> = self.local.sites.iter().map(|s| (&s.id, s)).collect();
        let in_file: HashSet<&SiteId> = input.sites.iter().map(|s| &s.id).collect();
        // Names in use after the import, letter case folded. A local site the file updates
        // by id takes the file's name, so its current name doesn't count.
        let mut taken: HashSet<String> = self
            .local
            .sites
            .iter()
            .filter(|s| !in_file.contains(&s.id))
            .map(|s| fold(&s.name))
            .collect();
        let mut rows: Vec<Option<SitePlan>> = vec![None; input.sites.len()];
        let mut updates = Vec::new();
        let mut creates = Vec::new();
        // Sites matched by id choose their names first, so a new site can't take them.
        for (row, file) in rows.iter_mut().zip(&input.sites) {
            let Some(&here) = by_id.get(&file.id) else {
                continue;
            };
            let name = free_name(&file.name, &taken);
            taken.insert(fold(&name));
            let updated = Site {
                name: name.clone(),
                timezone: file.timezone.clone(),
                latitude: file.latitude.or(here.latitude),
                longitude: file.longitude.or(here.longitude),
                ..here.clone()
            };
            *row = Some(SitePlan {
                file_id: file.id.clone(),
                file_name: file.name.clone(),
                decision: site_update(here, &updated),
                name,
                same_name: None,
            });
            updates.push(updated);
        }
        // Local sites a file site already claimed by name.
        let mut claimed: HashSet<&SiteId> = HashSet::new();
        for (row, file) in rows.iter_mut().zip(&input.sites) {
            if row.is_some() {
                continue;
            }
            let key = fold(&file.name);
            // The site a merge goes into; a name that matches exactly wins over one that
            // differs in letter case. Found the same way with or without merging, so the
            // preview can offer the merge.
            let same = self
                .local
                .sites
                .iter()
                .filter(|s| !in_file.contains(&s.id) && !claimed.contains(&s.id))
                .filter(|s| fold(&s.name) == key)
                .min_by(|a, b| {
                    (a.name != file.name, &a.name, &a.id).cmp(&(
                        b.name != file.name,
                        &b.name,
                        &b.id,
                    ))
                });
            if let Some(here) = same {
                claimed.insert(&here.id);
            }
            let (name, decision) = match same {
                // The site keeps its name here, which differs at most in letter case:
                // taking the file's spelling could clash with another site here.
                Some(here) if input.merge_sites_by_name => {
                    let updated = Site {
                        timezone: file.timezone.clone(),
                        latitude: file.latitude.or(here.latitude),
                        longitude: file.longitude.or(here.longitude),
                        ..here.clone()
                    };
                    let decision = site_update(here, &updated);
                    updates.push(updated);
                    (here.name.clone(), decision)
                }
                _ => {
                    let name = free_name(&file.name, &taken);
                    taken.insert(fold(&name));
                    creates.push(Site {
                        name: name.clone(),
                        ..file.clone()
                    });
                    (
                        name,
                        Decision::Create {
                            id: file.id.clone(),
                        },
                    )
                }
            };
            *row = Some(SitePlan {
                file_id: file.id.clone(),
                file_name: file.name.clone(),
                name,
                decision,
                same_name: same.map(|s| s.id.clone()),
            });
        }
        for row in rows.into_iter().flatten() {
            if let Some(id) = row.decision.final_id() {
                self.plan.ids.sites.insert(row.file_id.clone(), id.clone());
            }
            if let Decision::Update { local_id, change } = &row.decision
                && change.name.is_changed()
            {
                self.work.parked_sites.push(local_id.clone());
            }
            self.plan.sites.push(row);
        }
        updates.append(&mut creates);
        self.work.sites = updates;
    }

    /// Areas match by id when the local area is in the same site; otherwise they're new.
    /// An area comes only with its site and its parent, which must be in the same site.
    fn areas(&mut self) {
        let areas = &self.input.areas;
        let position: HashMap<&AreaId, usize> =
            areas.iter().enumerate().map(|(i, a)| (&a.id, i)).collect();
        let parents: Vec<Option<usize>> = areas
            .iter()
            .map(|a| a.parent_id.as_ref().and_then(|p| position.get(p).copied()))
            .collect();
        let (order, looped) = parents_first(&parents);
        let mut mint = Mint::new(self.earlier.map(|p| p.areas.as_slice()));
        let mut decided: Vec<Option<Decision<AreaId>>> = vec![None; areas.len()];
        for i in order {
            let area = &areas[i];
            let site = self.plan.ids.sites.get(&area.site_id).cloned();
            let parent = match (&area.parent_id, parents[i]) {
                (None, _) => Ok(None),
                (Some(_), None) => Err(SkipReason::MissingReference),
                // The file puts the parent in another site.
                (Some(_), Some(p)) if areas[p].site_id != area.site_id => {
                    Err(SkipReason::InvalidParent)
                }
                (Some(_), Some(p)) => match &decided[p] {
                    Some(parent) => parent
                        .final_id()
                        .map(|id| Some(id.clone()))
                        .ok_or(SkipReason::MissingReference),
                    // Only an area in a loop is seen before its parent.
                    None => Err(SkipReason::InvalidParent),
                },
            };
            let decision = match (&site, parent) {
                _ if looped[i] => skip(SkipReason::InvalidParent),
                (None, _) => skip(SkipReason::MissingReference),
                (_, Err(reason)) => skip(reason),
                (Some(site), Ok(parent_id)) => {
                    let decision = match self.local.areas.get(&area.id) {
                        Some(here) if here == site => Decision::Update {
                            local_id: area.id.clone(),
                            change: (),
                        },
                        Some(_) => Decision::Create {
                            id: mint.id(
                                &area.id,
                                |id| self.local.areas.contains_key(id) || position.contains_key(id),
                                AreaId::new,
                            ),
                        },
                        None => Decision::Create {
                            id: area.id.clone(),
                        },
                    };
                    if let Some(id) = decision.final_id() {
                        self.work.areas.push(Area {
                            id: id.clone(),
                            site_id: site.clone(),
                            parent_id,
                            ..area.clone()
                        });
                    }
                    decision
                }
            };
            decided[i] = Some(decision);
        }
        // `parents_first` puts every area in the order once, so none is left undecided.
        for (area, decision) in areas.iter().zip(decided) {
            let Some(decision) = decision else {
                continue;
            };
            if let Some(id) = decision.final_id() {
                self.plan.ids.areas.insert(area.id.clone(), id.clone());
            }
            self.plan.areas.push(PlanRow {
                file_id: area.id.clone(),
                name: area.name.clone(),
                decision,
            });
        }
    }

    /// Devices match by id and keep it. A device whose address (host in any letter case and
    /// web port) another device uses is skipped. The saved password follows
    /// [`PasswordPlan`]; the file's `credential_ref` is never used.
    fn devices(&mut self) {
        let input = self.input;
        // Addresses of the file devices accepted so far, with their names.
        let mut accepted: HashMap<AddressKey, &str> = HashMap::new();
        for file in &input.devices {
            let here = self.local.devices.get(&file.id);
            let key = address_key(file);
            let site = self.plan.ids.sites.get(&file.site_id).cloned();
            let clash = self
                .local
                .addresses
                .get(&key)
                .and_then(|ids| ids.iter().find(|id| **id != file.id))
                .and_then(|id| self.local.devices.get(id))
                .map(|other| other.name.as_str())
                .or_else(|| accepted.get(&key).copied());
            let decision = match (&site, clash, here) {
                (None, _, _) => skip(SkipReason::MissingReference),
                (_, Some(name), _) => skip(SkipReason::Conflict {
                    name: name.to_string(),
                }),
                (Some(site), None, Some(here)) => Decision::Update {
                    local_id: here.id.clone(),
                    change: DeviceChange {
                        name: Change {
                            old: here.name.clone(),
                            new: file.name.clone(),
                        },
                        site: Change {
                            old: here.site_id.clone(),
                            new: site.clone(),
                        },
                        address: Change {
                            old: DeviceAddress::of(here),
                            new: DeviceAddress::of(file),
                        },
                        local_password: here.credential_ref.is_some(),
                    },
                },
                (Some(_), None, None) => Decision::Create {
                    id: file.id.clone(),
                },
            };
            let password = match &decision {
                Decision::Skip { .. } => PasswordPlan::None,
                _ if input.with_password.contains(&file.id) => PasswordPlan::FromFile,
                Decision::Update { change, .. } if change.local_password => {
                    if change.moves() {
                        PasswordPlan::DropLocal
                    } else {
                        PasswordPlan::KeepLocal
                    }
                }
                _ => PasswordPlan::None,
            };
            if let (Some(id), Some(site)) = (decision.final_id(), site) {
                accepted.insert(key, &file.name);
                self.plan.ids.devices.insert(file.id.clone(), id.clone());
                self.work.devices.push(Device {
                    id: id.clone(),
                    site_id: site,
                    credential_ref: match password {
                        PasswordPlan::FromFile => Some(CredentialRef::for_device(id)),
                        PasswordPlan::KeepLocal => here.and_then(|h| h.credential_ref.clone()),
                        PasswordPlan::None | PasswordPlan::DropLocal => None,
                    },
                    clock_offset_ms: here.and_then(|h| h.clock_offset_ms),
                    last_probed_at: here.and_then(|h| h.last_probed_at),
                    ..file.clone()
                });
            }
            self.plan.devices.push(DevicePlan {
                file_id: file.id.clone(),
                name: file.name.clone(),
                address: DeviceAddress::of(file),
                decision,
                password,
            });
        }
    }

    /// Channels with a source token match by device and token, not by channel number.
    /// Other channels match by number. A file id that belongs to another camera gets a new id.
    fn channels(&mut self) -> VmsResult<()> {
        let input = self.input;
        let in_file: HashSet<&ChannelId> = input.channels.iter().map(|c| &c.id).collect();
        let mut mint = Mint::new(self.earlier.map(|p| p.channels.as_slice()));
        let mut numbers: HashSet<(DeviceId, u32)> = HashSet::new();
        let mut sources = HashSet::new();
        for file in &input.channels {
            let device = self.plan.ids.devices.get(&file.device_id).cloned();
            let mut index = file.index;
            let create = |mint: &mut Mint<ChannelId>| Decision::Create {
                id: if self.local.channels.contains_key(&file.id) {
                    mint.id(
                        &file.id,
                        |id| self.local.channels.contains_key(id) || in_file.contains(id),
                        ChannelId::new,
                    )
                } else {
                    file.id.clone()
                },
            };
            let token = file.onvif_source_token.as_ref();
            let decision = match &device {
                None => skip(SkipReason::MissingReference),
                Some(device) if let Some(token) = token => {
                    let key = (device.clone(), token.clone());
                    if !sources.insert(key.clone()) {
                        skip(SkipReason::Duplicate)
                    } else if let Some(id) = self.local.channel_sources.get(&key) {
                        index = self.local.channels[id].index;
                        Decision::Update {
                            local_id: id.clone(),
                            change: (),
                        }
                    } else {
                        let free = |index| {
                            let key = (device.clone(), index);
                            !self.local.channel_numbers.contains_key(&key)
                                && !numbers.contains(&key)
                        };
                        if !free(index) {
                            index = (1..=MAX_CHANNEL_INDEX)
                                .find(|&index| free(index))
                                .ok_or_else(|| {
                                    VmsError::Validation(
                                        "No free channel indexes for ONVIF sources".into(),
                                    )
                                })?;
                        }
                        numbers.insert((device.clone(), index));
                        create(&mut mint)
                    }
                }
                Some(device) if !numbers.insert((device.clone(), file.index)) => {
                    skip(SkipReason::Duplicate)
                }
                Some(device) => {
                    let same_number = self
                        .local
                        .channel_numbers
                        .get(&(device.clone(), file.index));
                    match same_number {
                        Some(local_id)
                            if self.local.channels[local_id].onvif_source_token.is_some() =>
                        {
                            skip(SkipReason::Duplicate)
                        }
                        Some(local_id) => Decision::Update {
                            local_id: local_id.clone(),
                            change: (),
                        },
                        None => create(&mut mint),
                    }
                }
            };
            if let (Some(id), Some(device)) = (decision.final_id().cloned(), device) {
                let area_id = file.area_id.as_ref().and_then(|area| {
                    let id = self.plan.ids.areas.get(area).cloned();
                    self.plan.dropped.channel_areas += usize::from(id.is_none());
                    id
                });
                let name = match &decision {
                    _ if !file.name.trim().is_empty() => file.name.clone(),
                    Decision::Update { local_id, .. } => self
                        .local
                        .channels
                        .get(local_id)
                        .map(|c| c.name.clone())
                        // Saving the camera checks its name again, and a name kept from
                        // before today's name rules would fail there.
                        .filter(|name| validate_name(name).is_ok())
                        .unwrap_or_else(|| camera_name(index)),
                    _ => camera_name(index),
                };
                self.plan.ids.channels.insert(file.id.clone(), id.clone());
                self.work.channels.push(Channel {
                    id,
                    device_id: device,
                    index,
                    name,
                    area_id,
                    ..file.clone()
                });
            }
            self.plan.channels.push(PlanRow {
                file_id: file.id.clone(),
                name: file.name.clone(),
                decision,
            });
        }
        Ok(())
    }

    /// Every device the import creates or updates gets exactly the file's records for it.
    fn capabilities(&mut self) {
        let input = self.input;
        for file in &input.devices {
            if let Some(id) = self.plan.ids.devices.get(&file.id) {
                let records = input
                    .capabilities
                    .get(&file.id)
                    .map_or(&[][..], Vec::as_slice);
                self.work.capabilities.push((id.clone(), records));
            }
        }
        self.plan.dropped.capabilities = input
            .capabilities
            .keys()
            .filter(|id| !self.plan.ids.devices.contains_key(*id))
            .count();
    }

    /// Accounts that exist here (same id, or same username in any letter case) are kept
    /// untouched; the others are created with their id from the file.
    fn users(&mut self) {
        let input = self.input;
        let Some(users) = &input.users else {
            return;
        };
        let mut new_usernames = HashSet::new();
        for file in users {
            let username = file.user.username.to_ascii_lowercase();
            let decision = if self.local.users.contains(&file.user.id) {
                skip(SkipReason::Kept {
                    local_id: file.user.id.clone(),
                })
            } else if let Some(local_id) = self.local.usernames.get(&username) {
                skip(SkipReason::Kept {
                    local_id: local_id.clone(),
                })
            } else if !new_usernames.insert(username) {
                skip(SkipReason::Duplicate)
            } else {
                Decision::Create {
                    id: file.user.id.clone(),
                }
            };
            let mut grants = 0;
            match &decision {
                Decision::Create { id } => {
                    let given = self.grants_of(file, id);
                    grants = given.len();
                    self.created_users.insert(id.clone());
                    self.plan.ids.users.insert(file.user.id.clone(), id.clone());
                    self.work.users.push(file);
                    self.work.grants.push((id.clone(), given));
                }
                Decision::Skip {
                    reason: SkipReason::Kept { local_id },
                } => {
                    self.plan
                        .ids
                        .users
                        .insert(file.user.id.clone(), local_id.clone());
                }
                _ => {}
            }
            self.plan.users.push(UserPlan {
                file_id: file.user.id.clone(),
                username: file.user.username.clone(),
                display_name: file.user.display_name.clone(),
                role: file.user.role,
                disabled: file.user.disabled,
                decision,
                grants,
            });
        }
    }

    /// The grants new account `id` gets, with sites and cameras moved to their ids after the
    /// import. Grants over everything, grants naming another account and grants on things
    /// not imported are dropped and counted.
    fn grants_of(&mut self, file: &ImportUser, id: &UserId) -> Vec<Grant> {
        let mut given: Vec<Grant> = Vec::new();
        // Repeats are dropped in one pass: an account may list thousands of grants.
        let mut seen: HashSet<Grant> = HashSet::new();
        for grant in &file.grants {
            let scope = match &grant.scope {
                _ if grant.user_id != file.user.id => None,
                Scope::Global => {
                    self.plan.dropped.global_grants += 1;
                    continue;
                }
                Scope::Site(site) => self.plan.ids.sites.get(site).cloned().map(Scope::Site),
                Scope::Channel(channel) => self
                    .plan
                    .ids
                    .channels
                    .get(channel)
                    .cloned()
                    .map(Scope::Channel),
            };
            let Some(scope) = scope else {
                self.plan.dropped.grants += 1;
                continue;
            };
            let grant = Grant {
                user_id: id.clone(),
                scope,
                action: grant.action,
            };
            if seen.insert(grant.clone()) {
                given.push(grant);
            }
        }
        given
    }

    /// The site after the import for an optional site reference: `Some(None)` for none,
    /// `None` when it names a site that isn't imported.
    fn optional_site(&self, site: Option<&SiteId>) -> Option<Option<SiteId>> {
        match site {
            None => Some(None),
            Some(site) => self.plan.ids.sites.get(site).map(|id| Some(id.clone())),
        }
    }

    /// Groups match by id when the local group has the same site; otherwise they're new.
    fn groups(&mut self) {
        let input = self.input;
        let in_file: HashSet<&GroupId> = input.groups.iter().map(|g| &g.id).collect();
        let mut mint = Mint::new(self.earlier.map(|p| p.groups.as_slice()));
        for file in &input.groups {
            let site = self.optional_site(file.site_id.as_ref());
            let decision = match &site {
                None => skip(SkipReason::MissingReference),
                Some(site) => match self.local.groups.get(&file.id) {
                    Some(here) if here == site => Decision::Update {
                        local_id: file.id.clone(),
                        change: (),
                    },
                    Some(_) => Decision::Create {
                        id: mint.id(
                            &file.id,
                            |id| self.local.groups.contains_key(id) || in_file.contains(id),
                            GroupId::new,
                        ),
                    },
                    None => Decision::Create {
                        id: file.id.clone(),
                    },
                },
            };
            if let (Some(id), Some(site_id)) = (decision.final_id().cloned(), site) {
                let members = file
                    .members
                    .iter()
                    .filter_map(|m| camera(&self.plan.ids, &mut self.plan.dropped.group_members, m))
                    .collect();
                self.plan.ids.groups.insert(file.id.clone(), id.clone());
                self.work.groups.push(CameraGroup {
                    id,
                    name: file.name.clone(),
                    site_id,
                    members,
                });
            }
            self.plan.groups.push(PlanRow {
                file_id: file.id.clone(),
                name: file.name.clone(),
                decision,
            });
        }
    }

    /// Layouts match by id when the local layout has the same owner and isn't a "Last
    /// view"; otherwise they're new. "Last view" layouts never come in, and personal
    /// layouts only with an account the import creates.
    fn layouts(&mut self) {
        let input = self.input;
        let in_file: HashSet<&LayoutId> = input.layouts.iter().map(|l| &l.id).collect();
        let mut mint = Mint::new(self.earlier.map(|p| p.layouts.as_slice()));
        for file in &input.layouts {
            let owner = match &file.owner {
                None => Some(None),
                Some(user) => self
                    .created_users
                    .contains(user)
                    .then(|| Some(user.clone())),
            };
            let site = self.optional_site(file.site_id.as_ref());
            let decision = match (&owner, &site) {
                _ if is_last_view(&file.name) => skip(SkipReason::LastView),
                (None, _) => skip(SkipReason::OwnerNotImported),
                (_, None) => skip(SkipReason::MissingReference),
                (Some(owner), Some(_)) => match self.local.layouts.get(&file.id) {
                    Some(here) if here.owner == *owner && !is_last_view(&here.name) => {
                        Decision::Update {
                            local_id: file.id.clone(),
                            change: (),
                        }
                    }
                    Some(_) => Decision::Create {
                        id: mint.id(
                            &file.id,
                            |id| self.local.layouts.contains_key(id) || in_file.contains(id),
                            LayoutId::new,
                        ),
                    },
                    None => Decision::Create {
                        id: file.id.clone(),
                    },
                },
            };
            if let (Some(id), Some(owner), Some(site)) = (decision.final_id().cloned(), owner, site)
            {
                let slots = file
                    .slots()
                    .iter()
                    .map(|slot| {
                        slot.as_ref().and_then(|c| {
                            camera(&self.plan.ids, &mut self.plan.dropped.layout_slots, c)
                        })
                    })
                    .collect();
                self.plan.ids.layouts.insert(file.id.clone(), id.clone());
                self.work.layouts.push(SavedLayout::from_parts(
                    id,
                    file.name.clone(),
                    site,
                    file.grid,
                    owner,
                    slots,
                ));
            }
            self.plan.layouts.push(PlanRow {
                file_id: file.id.clone(),
                name: file.name.clone(),
                decision,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbered_names_stay_within_the_limit() {
        assert_eq!(numbered("Shop", 2), "Shop (2)");
        let long = "x".repeat(120);
        let n = numbered(&long, 12);
        assert!(validate_name(&n).is_ok());
        assert!(n.ends_with("x (12)"));
        assert_eq!(n.chars().count(), 120);
        let mut taken = HashSet::from([fold("Shop"), fold("shop (2)")]);
        assert_eq!(free_name("SHOP", &taken), "SHOP (3)");
        taken.clear();
        assert_eq!(free_name("SHOP", &taken), "SHOP");
    }

    #[test]
    fn parents_come_first_and_loops_are_marked() {
        // 0 -> 1 -> none; 2 <-> 3; 4 -> 3; 5 -> 5.
        let parents = [Some(1), None, Some(3), Some(2), Some(3), Some(5)];
        let (order, looped) = parents_first(&parents);
        assert_eq!(order.len(), parents.len());
        let at = |i| order.iter().position(|&o| o == i).unwrap();
        assert!(at(1) < at(0));
        assert!(at(3) < at(4) && at(2) < at(4));
        assert_eq!(looped, [false, false, true, true, false, true]);
    }
}
