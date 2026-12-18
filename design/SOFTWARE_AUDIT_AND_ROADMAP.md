# Unified VMS — Software Engineering Audit, Curation & 3-Way Parity Blueprint

**Scope of Audit:** 3-way technical comparison and product curation across:
1. **Static Design Kit:** [build.py](design/build.py) (`2,591` LoC) & Figma `v4.0 Studio Handoff` (`41` pure 1-state screens · `1` Project Cover · `8` Sections & Chapter Headers · `41` Story Placards · `29` Local Variables · `10` Text/Effect Styles · `5` Guided Flows · `300` hotspots on `1` unified page · `file_version_id: 2434223422506003508`)
2. **Interactive Target Prototype:** [prototype.html](design/prototype.html) (`2,669` LoC · verified `0` browser errors via `verify_fixes.mjs`)
3. **Production Rust Workspace:** `crates/` (`8` core crates) + `apps/desktop/src/` (`28` Rust modules)

---

## 1. Executive Architecture Assessment

| Layer | Readiness | Assessment |
|---|---|---|
| **Domain, Security, Media, Vendors & Storage (`crates/vms-*`)** | **~95%** | Strong clean architecture. Argon2id + AES-256-GCM `.uvms`, OS keyring (`vms-security`), hash-chained SQLite audit log (`vms-storage`), RBAC ceilings (`vms-domain`), multi-vendor RTSP/ISAPI/CGI/Easy4IP/DHIP/Cloud adapters (`vms-vendors`), circuit breakers & lockout guards (`vms-media`) already exist and are heavily tested. **Zero backend rewrite needed.** |
| **Desktop GPUI Frontend (`apps/desktop/src/*.rs`)** | **~60%** | Functional wiring exists across 28 modules, but suffers from legacy multi-bar layout chrome (~112 px vertical video loss), Light-first slate-blue theme tokens, rounded `2–6 px` radii, accidental click/playback/grid friction, and several concrete UI bugs documented in §2. |
| **Target UI Specification (`prototype.html` + `Figma v4.0`)** | **~99%** | Complete visual & interaction contract validated with `122/122` WCAG `>= 4.5:1` pairs, Factory `core-v2` sharp `0 px` geometry, bounded telemetry, centralized live-tool teardown, pure 1-screen-per-state isolation (`41` screens), and Figma Local Variables/Styles (`29` variables, `10` styles). Requires **5 curation decisions (§3)** for final Rust implementation parity. |

---

## 2. Five Confirmed Production Bugs & Parity Defects in `apps/desktop/src/`

These defects are directly observable in the current Rust frontend and should be resolved in **Milestone 0**:

1. **Literal Code Leak in Updater UI (`apps/desktop/src/update_ui.rs:633`) — P0**
   - *Observed:* `format!("{} downloaded and verified (SHA-256 colors().ok)", release.tag)`
   - *Impact:* Displays raw Rust token `"colors().ok"` instead of `"verified"` or hash summary to end users after downloading an update.
2. **MP4 Export Reads Seek Origin Instead of Playhead (`apps/desktop/src/recording.rs:684, 1425`) — P0**
   - *Observed:* `clip_range(span.range, self.rec.mark, self.rec.clip_secs)` uses `self.rec.mark` instead of the advancing playback cursor `self.rec.position.or(self.rec.mark)` (while `"Play this time on all cameras"` already reads `self.rec.position` at line `528`).
   - *Impact:* Watching playback for several minutes and hitting Export clips from the stale initial seek point instead of what the operator is currently looking at.
3. **RBAC Table Omits `Snapshot` & Visual Ceilings (`apps/desktop/src/users.rs:25–30`) — P0**
   - *Observed:* `SITE_ACTIONS` defines only 4 actions (`ViewLive`, `ViewRecording`, `Export`, `Ptz`). `Action::Snapshot` cannot be toggled in UI, and higher-role actions (`Export`, `Ptz`) are not visually locked/capped for `Operator`.
4. **Audit Chain Verification Missing from UI & AppService (`apps/desktop/src/users.rs:33–91`, `crates/vms-storage/src/audit.rs:169`) — P1**
   - *Observed:* `Database::verify_audit_chain()` is implemented and tested in `vms-storage`, yet `vms-application` exposes only `audit_events(limit)` (`lib.rs:367`) and `render_audit()` displays an unsearchable plain list without chain verification, failed-only/date filters, expandable hash detail, or CSV export.
5. **Legacy `"Fix"` Lock Label & `"Create administrator"` Copy (`apps/desktop/src/grid.rs:670,694,917,967`, `apps/desktop/src/login.rs:138`) — P1**
   - *Observed:* `grid.rs` labels locked Locations/Layouts `"Fix"` / `"locked (Fix)"` instead of `"Locked"`, and `login.rs:138` labels the first-run button `"Create administrator"` even though line `305` creates `Role::SystemOwner`.

*Note on working tree:* `apps/desktop/src/{assets.rs, organize.rs, sidebar.rs, theme.rs}` already contain uncommitted partial refactors (`nav_item` removed in `theme.rs`, deleted `map-pin.svg` removed from `assets.rs`). Treat those edits as part of the Milestone 0/1 migration base.

---

## 3. Five Curated Decisions (`Figma v4.0` vs `prototype.html` → Production Rules)

| # | Decision | Divergence / Parity Status | Curated Rule for Production Rust App |
|---|---|---|---|
| 1 | **[HARDEN — Security] Zero Data Leakage Pre-Auth** | `prototype.html` `signin` (`2103–2156`) renders active camera names (`Lobi Utama`, `Resepsionis`), site names, and per-user RBAC site grants (`Kantor Pusat, Cabang Kroya`) before login. `Figma v4.0` separates clean Sign-In (`02.3`, neutral daemon telemetry) from Session Expired (`02.4`) over a dimmed 3×3 wall. | **In `login.rs`:** Keep the Factory editorial split stage (`44 px` topbar + `548 px` form + Codex artwork / neutral host status) on initial sign-in. Expose **zero** camera names, site names, or RBAC site grants prior to authentication. Only session-expiry overlay (already in memory for a signed-in desktop process) may sit over an existing dimmed wall. |
| 2 | **[ALIGNED IN v4.0 — UX] Single Paste Field for `.uvms` Passphrase** | Previously split 5-box input in `v3.x`; both `Figma v4.0` (`02.2`) and `prototype.html` (`2072`) now standardize on 1 paste-friendly monospace input + 5-segment gauge + Crockford Base32 (`I/L/O/U`) validation hint. | **In `setup_transfer.rs`:** Implement the single paste-friendly monospace input paired with a 5-segment live progress bar so operators can paste a 25-char passphrase cleanly without multi-box focus glitches. |
| 3 | **[CUT IN RUST — De-bloat] Trim Demo Triggers; Route System Hub via Menu/Gear** | `prototype.html:1800–1819` includes demo-only preview triggers (`Preview session expiry`, `First-run preview`, `Simulate locked keyring`) and auth topbar mode tabs. `Figma v4.0` exposes a clean unobstructed `07.3 System settings` reached via left-rail Gear or top-right Account Menu (`03.8`). | **In `root.rs` / `sidebar.rs`:** Omit demo preview buttons and auth mode tabs. Expose `.uvms` transfer, `Software update`, `Theme`, `Keyring`, and `Keyboard shortcuts (?)` cleanly from the System / Account entry points without adding demo clutter. |
| 4 | **[ALIGNED IN v4.0 — Design Kit] Expose Inspector Toggle on `03.3` Live Wall** | Previously omitted `insp=False` on empty/wall frames; `Figma v4.0` now sets `insp=False` on `03.3` (`Live Wall 3x3 Dark`) so topbar `panel-right` is visible and wired (`03.3 -> 03.5`), while `03.2` isolates the restricted Operator Empty state. | Always keep the Inspector toggle in the `48 px` topbar (default collapsed on `3×3` / `4×4`, auto-open on `<= 2×2` or `1×1`, hidden during Playback). |
| 5 | **[HARMONIZE — Tokens & Copy] Dark-First Factory Sharp System** | `theme.rs` defaults to Light, slate-blue accent (`0x2563eb`), `2/4/6 px` rounded radii, `32 px` controls, and `"Create administrator"` / `"Fix"`. Spec uses Warm Carbon Dark `#0C0B0A`/`#121110`, `#FF5A00` Blaze Orange, `0 px` corners, `30/26 px` controls. | Update `theme.rs` (`ThemeMode::Dark` default, `RADIUS_* = 0.`, Warm Carbon + Blaze Orange tokens, `CONTROL_H = 30.`, `ROW_H = 28.`), add 10 new SVG icon assets to `apps/desktop/assets/icons/`, and standardize copy (`System owner`, `Locked` / `Editing`). |

---

## 4. Eight-Domain (`F1`–`F8`) 3-Way Parity Matrix

| Domain | Backend (`crates/vms-*`) | Current GPUI (`apps/desktop/src/*.rs`) | Target (`Figma v4.0` & `prototype.html`) | Required Engineering Deltas |
|---|---|---|---|---|
| **F1 · Auth & Bootstrap** | Complete (`Role::SystemOwner`, Argon2id, keyring check) | Centered `400 px` box (`login.rs`), missing Keyring persistent badge styling & says `"Create administrator"` | Editorial split stage (`02.1`–`02.2`) + Codex art, live strength bar, clean Sign In (`02.3`), Session Expired scrim (`02.4`), Keyring unavailable card (`02.5`) | Refactor `login.rs` to split stage (respecting Curated Rule #1), add password rules gauge, `02.5` keyring banner & `.uvms` entry link parity |
| **F2 · Live Wall & Views** | Complete (`ActiveView`, `GridSize`, `Layout`, `Group`, `TalkSession`) | Triple chrome stack, click/double-click coupling risk, `"Fix"` lock label (`grid.rs`), no right inspector or `Cmd+K` | `52 px` rail + `48 px` single topbar + `272 px` Smart Drawer (`Sites/Issues/Healthy/Views`), `300 px` Right Inspector (`03.5`), non-destructive `1×1` + `Cmd+K` (`03.7`), `Account/Shortcuts` (`03.8`), `Locked/Editing`, centralized `reset_live_tools()` | Consolidate `sidebar.rs` + `grid.rs`, add `Cmd+K` palette & right inspector (`live_tools.rs` / `tile.rs`), unify `reset_live_tools()` on navigation/view switch |
| **F3 · Playback & MP4 Export** | Complete (`seek_range`, `vms-recording` exporter + SHA-256) | Replaces live view height or uses `rec.mark` in `clip_range` (`recording.rs:684`) | `320 px` dock under wall (`live` \| `single` \| `sync`), playhead `rec.position` (`04.1`), shared Sync bar (`04.2`), 8 thumbs w/ loading/fail/gap, topbar Export progress pill (`04.3`) | Fix `recording.rs:684` (`rec.position`), convert playback dock to clean under-wall mode preserving live context, add topbar export pill & row lock guard |
| **F4 · Devices & Fleet Hub** | Complete (7 vendor probes, SADP/ONVIF, `AuthRefusal`, `Breaker`, SmartPSS) | Device list embedded in sidebar (`sidebar.rs`), wizard + rules exist (`device_wizard.rs`, `device_rules.rs`, `device_tools.rs`) | Dedicated `Page::Fleet` Hub (`05.1`), non-modal `412 px` Attention Drawer (`03.4`), shared cross-surface Lockout Shield (`05.5`), 3-step Wizard & inline editors (`05.2–05.8`) | Split device management out of `sidebar.rs` into `Page::Fleet` + `AttentionDrawer`, wire shared `Refusals` shield across batch checks & playback |
| **F5 · Events & Alarms** | Complete (`alarm` listener, search across channels) | Basic `Page::Events` (`events.rs`, `alarms.rs`), lacks persistent global pill & 3-card non-blocking stack | Persistent Topbar Alarm Pill (`Alarms · 2 NVR` + unseen count) + popover + max-3 toast stack (`06.1`), live alarms watch (`06.2`), Events `Last 1h/6h/24h` auto-search w/ Cancel (`06.3`) | Add global alarm pill to `root.rs`/`sidebar.rs`, 3-toast overlay layer, and auto-search + cancel button in `events.rs` |
| **F6 · Users & RBAC** | Complete (8 `Action`s, `Role` ceilings, `percam` grants) | `users.rs` 4-col matrix missing `Snapshot`, no visual ceiling lock (`SITE_ACTIONS`) | Master-detail split (`07.1`), 5-col table incl. `Snapshot` + disabled ceiling columns + `SystemOwner` protection banner | Update `users.rs` to 5 columns + lock above-ceiling checkboxes + explicit owner protection notice |
| **F7 · Audit Trail** | `verify_audit_chain()` exists in `vms-storage/src/audit.rs:169` | `render_audit()` prints plain list (`users.rs:33`) | Search, `Today/7d/30d/All` range, `Failed only`, `UTC/Local`, `Verify chain` badge, `Export CSV`, expandable JSON + `prev_hash`/`hash` drawer (`07.2`) | Expose `AppService::verify_audit_chain()` in `vms-application`, upgrade `render_audit()` in `users.rs` + CSV export |
| **F8 · System, `.uvms` & Updater** | `.uvms` crypto & `updater.rs` ready | `setup_transfer.rs` modal + `update_ui.rs` literal `"colors().ok"` bug (`update_ui.rs:633`) | Clean System Settings (`07.3`), single-box `.uvms` Export (`07.4`), Import dry-run & demotion preview (`07.5`), Updater + Export restart guard (`07.6`), Type-to-Confirm (`07.7`) | Fix `update_ui.rs:633`, harmonize single-box `.uvms` passphrase UI & export guard inside `setup_transfer.rs` / `update_ui.rs` |

---

## 5. Phased Implementation Roadmap (`Milestone 0` → `Milestone 4`)

- **Milestone 0 — P0 Bugfixes & Factory Design Tokens (1–2 Days):**
  Fix `update_ui.rs:633`, `recording.rs:684,1425`, `users.rs:25`, `grid.rs` `"Fix"` -> `"Locked"`, and `login.rs:138`; migrate `theme.rs` to Dark-first `#0C0B0A`/`#FF5A00`/`0 px` radii/`30 px` controls; add missing Lucide SVGs (`activity`, `shield-alert`, `shield-check`, `command`, `maximize-2`, `minimize-2`, `panel-left-*`, `panel-right`, `sliders-horizontal`, `history`, `film`).
- **Milestone 1 — App Shell, Auth Split Stage & Smart Drawer (3–4 Days):**
  Implement `52 px` Left Rail, `48 px` Single Workspace Bar (with Bounded Fleet Pulse), collapsible `272 px` Smart Drawer (`Sites | Issues | Healthy | Views`), Top-Right System Popover Menu (cutting standalone `Page::Settings`), and hardened `login.rs` split stage.
- **Milestone 2 — Live Tile Ergonomics, Non-Destructive Maximize & Under-Wall Playback (4–5 Days):**
  Separate click-select vs double-click `1×1` focus, centralize `reset_live_tools()` across all navigation/view/removal handlers, wire hover/selected `7`-action Tile HUD + 12 tile visual states, and refine under-wall `320 px` Playback + Sync bar + Topbar Export Pill.
- **Milestone 3 — Fleet Hub, Attention Drawer, Right Inspector & `Cmd+K` Palette (3–4 Days):**
  Build `Page::Fleet` hub + `412 px` non-modal Fleet Attention Drawer, collapsible `300 px` Right Camera Inspector (`W`), `Cmd+K` fuzzy quick jump across cameras/devices/sites/actions, and unified cross-surface Lockout Shield.
- **Milestone 4 — Alarms Stack, 5-Col RBAC, Audit Chain Verifier & QA (2–3 Days):**
  Add topbar Alarm Watch pill + max-3 non-blocking toast stack, Events auto-search w/ Cancel, 5-col `Snapshot` RBAC table, `AppService::verify_audit_chain()` + CSV export, and end-to-end GPUI manual/automated test parity pass.
