# Unified VMS — Shared UI Overhaul Grounding Specification

This document is the single source of truth for the total UI overhaul of **Unified VMS** (Rust/GPUI desktop application + Figma design kit). Every prototype, mockup frame, and flow diagram MUST respect the actual Rust domain rules, capability boundaries, RBAC rules, and UX bug fixes documented here.

## 1. Core Design Pillars

The overhaul re-architects the entire application around three user-mandated pillars:
1. **Mudah digunakan (Effortless & Intuitive)**
   - Separate **Click = Select tile** from **Double-click = Non-destructive 1x1 Maximize** and explicit **Playback button** (eliminates accidental viewport hijacking).
   - Non-destructive grid switching: temporarily focusing 1x1 keeps cameras in slots 2..16 preserved in memory so returning to 2x2 / 3x3 / 4x4 restores them.
   - Replace confusing `"Fix"` view-lock label with crystal-clear `"Locked"` / `"Editing"` (plus explicit `"Save"` / `"Discard"` for layouts).
   - Unified confirmation modals for ALL destructive actions (Site, Device, Location, Saved Layout, Device Restart, Set Clock).
   - Consistent range-click behavior across Playback & Events, inline form validation errors, and clean keyboard shortcuts (`Cmd/Ctrl+K`, `1/4/9/6` grids, `Space` play/pause, `Esc` exit focus/modal).
2. **Nyaman (24/7 Operator Visual Comfort)**
   - **Dark-first control room ergonomics** with full **Light theme parity** (both meeting WCAG >= 4.5:1 contrast; video canvas always dark `#090B0E`/`#101216`).
   - Reclaim **~112px vertical video area** by collapsing triple stacked bars (App Nav + Health/Grid Bar + View Bar + Bottom Status Bar) into **1 unified top workspace bar + slim left icon rail** (plus optional collapsible camera/location drawer).
   - Clean, quiet video tiles: minimal corner status badge at rest; full 9-button HUD toolbar reveals cleanly on hover or tile selection without overlapping names on 3x3 / 4x4 grids.
   - Calm-when-healthy philosophy: neutral/subtle green when online; high-chroma amber/coral reserved strictly for actionable problems, alarms, or active Talk.
3. **Ga perlu khawatir terhadap banyak device (Zero Anxiety at Scale: 10–100+ Devices)**
   - Always-visible **Fleet Health Pulse** pill in the top bar (e.g., `62 cams · 5/10 OK · 5 attention`).
   - **1-click Fleet Attention Drawer**: surfaces *only* problematic devices (Offline, Wrong Password, Locked with countdown timer, Missing Password, Weak RTSP / Basic-only Auth, P2P Relay degraded) with immediate **Check**, **Fix Connection**, or **Enter Password** buttons—zero hunting across 5 sites.
   - **Dedicated Devices & Fleet Health Hub**: filterable/searchable device table/cards across all sites with Vendor, Transport (`LAN`, `P2P Direct`, `P2P Relay`, `Cloud`), Camera count, Clock Offset, Capabilities badges, and **Batch Check Connections**.
   - **Instant Jump (`Cmd/Ctrl+K`)**: fuzzy command palette across 60–200+ cameras, devices, sites, locations, layouts, and actions.
   - **Low-friction onboarding at scale**: LAN Discovery (SADP + ONVIF), SmartPSS XML sequential batch queue (`N of M` + Skip), Imou QR label photo auto-fill (`SN + Safety Code`), and `.uvms` encrypted migration with post-import batch verification (up to 64 devices).

---

## 2. Exhaustive 8-Domain Feature Map (`F1`–`F8`)

### F1 · Auth & First-Run Bootstrap (`login.rs`, `setup_transfer.rs`)
- **States**:
  1. `FirstRunBootstrap`: When `app.needs_bootstrap()` is true, create the initial `Role::SystemOwner` (`IT / System owner`). Fields: `Username`, `Display name` (audit log hint), `Password` (live rules check: `>= 10 chars` + `3 of 4 classes: lowercase, uppercase, digit, symbol`), `Repeat password`. Includes `"Import a setup file"` entry path.
  2. `FirstRunImport`: Import `.uvms` file -> dry-run preview -> if importing accounts, requires `"Admin proof"` (username + password of an admin in the file) -> signs directly into Main Shell; if no accounts imported, returns to Bootstrap with notice `"Setup imported. Create the first account to finish"`.
  3. `StandardSignIn`: `Username`, `Password` (with eye reveal), inline validation errors (fix silent focus on empty submit), forgot password note (`"Ask the system owner to reset it"`).
  4. `SessionExpired`: Amber notice banner (`"Your session ended. Sign in again to continue."`).
  5. `SecretsStoreUnavailable`: After admin login, background `app.secrets_ok()` check fails -> persistent amber badge `"Passwords can't be saved"` + Linux keyring help (`GNOME Keyring` / `KWallet`) + disables password-saving actions in Device Wizard & Setup Import.
- **UX Fixes**: Remove awkward global update pill from login bottom bar (show clean app version only); always show inline error message when submitting empty credentials.

### F2 · Live Monitoring Wall & Views (`sidebar.rs`, `grid.rs`, `tile.rs`, `live_tools.rs`, `organize.rs`, `location_rules.rs`)
- **Empty States**:
  - Admin (`manage_device`): Centered onboarding card with 4 brand cards (`Hikvision`, `Dahua`, `EZVIZ`, `Imou`), LAN Scan / SmartPSS entry, and `"Import a setup file"`.
  - Operator / Supervisor: Calm empty note `"No cameras yet — Ask an administrator to give you access to cameras"`.
- **View Modes (`ActiveView`)**:
  - `Free`: Ad-hoc grid (`1x1`, `2x2`, `3x3`, `4x4`). Clicking a sidebar camera assigns it to the selected/next free slot. Drag-and-drop onto any slot supported in Figma/new concept.
  - `Location (CameraGroup)`: Cross-brand curated ordered list of cameras, auto-sized grid up to `4x4` with **multi-page pagination (`1/N`)** and **10-second Patrol Tour** toggle (auto-pauses when Playback or any modal is open). Mixed-brand tag shown on tile ONLY when location mixes brands (`mixed` rule).
  - `SavedLayout`: Fixed slot grid (`Personal` owned by user, or `Shared` created by admin).
  - **Lock Mode (`Locked` vs `Editing`)**: Replaces confusing `"Fix"` label. Locked prevents accidental slot overwrites; unlocked `Location` allows tile reorder/remove; unlocked `SavedLayout` exposes explicit `"Save"` and `"Discard"` buttons.
- **Tile Interaction & HUD (`tile.rs`, `grid.rs`, `live_tools.rs`)**:
  - **Click tile** = Select tile (focus ring; enables quick camera assignment without interrupting video).
  - **Double-click tile** = Non-destructive 1x1 Maximize (retains all slots 2..16 in `Free` view; Esc or Minimize restores previous grid).
  - **Tile HUD (clean corner status at rest; full toolbar on hover/select)**:
    - Top-left: Status dot + Camera name (`device · camera` disambiguation when duplicate names appear on screen) + Stream (`Main`/`Sub`) + Brand pill (only in mixed-brand location).
    - Bottom-left: Monospace `W×H · N fps` when playing, or clear problem/status line.
    - Top-right HUD actions (permission & capability gated): `Playback`, `PTZ` (`can_ptz` + capability), `HD/SD` (`force_main` in multi-tile), `Digital Zoom` (`1x -> 2x -> 4x -> 1x` + drag/D-pad pan), `Audio` (single-tile active at a time, works in live AND playback), `Two-Way Talk` (`!https && talk_supported(vendor)`, 2-minute live countdown badge), `Snapshot JPEG` (audit-logged, toast with `"Open folder"`), Reorder `</>` (unlocked Location), Close/Remove `×`.
  - **Floating Overlays**: Bottom-right **PTZ D-pad + Zoom +/-** (`500ms` nudge, reset `ptz_tile`/`audio_tile` on view/page switch!); bottom-center **Digital Zoom Pan Pad** (positioned cleanly so it never collides with bottom-left stats or PTZ pad).
- **12 Tile Visual States**:
  1. Empty Slot (Locked vs Unlocked-Selected)
  2. Live Playing (`#4CC38A` dot, FPS/res)
  3. Connecting (`#D6A23E` dot)
  4. Reconnecting (`#D6A23E` dot + transport reason)
  5. Stalled (`#D6A23E` dot)
  6. Offline (`#FF777D` dot + reason)
  7. Wrong Password Held (`#FF777D` dot + `"Use Edit connection"` for Admin / `"Ask admin"` for Operator)
  8. Device Locked Out (`#FF777D` dot + remaining minutes countdown)
  9. Basic Auth Unsupported (`#FF777D` dot + `"Set RTSP auth to Digest"`)
  10. Recordings-Only (`#8E96A4` dot + no ViewLive permission, Playback shortcut stays active)
  11. PTZ + 2-Way Talk Active (2:00 timer pill in danger red)
  12. Digital Zoom 2x/4x Active (`2×`/`4×` pill + pan controls)

### F3 · Playback, Timeline & MP4 Export (`recording.rs`)
- **Entry**: Explicit `"Playback"` icon on tile HUD or `"Play"` action from Events page. Can run as **Integrated Bottom Playback Drawer** (keeps camera context) or **Expanded Focus Mode**, plus **Multi-Camera Sync Playback**.
- **Search Controls**:
  - Range quick pills: `Last 1h`, `Last 6h`, `Last 24h` (immediate search) + `Date` **popover calendar** (does NOT auto-search Today when merely opening the calendar; future dates dimmed).
  - Camera timezone notice (`Times in Asia/Jakarta` / device TZ) + Prev/Next searchable camera switchers.
  - Refusal guard: disables Refresh and hides Export when device password is held back for credentials/lock.
  - Empty result (`No recordings in this range`) uses neutral info styling, distinct from amber/red failure notices.
- **Transport & Sync Playback Fix**:
  - Controls: `Pause/Resume`, `-1m`, `-10s`, `+10s`, `+1m`, `Step 250ms` (when paused), speed selector (`0.5×`, `1×`, `2×`, `4×` with warning notice if device refuses rate seek), Audio mute/unmute toggle, and `"Play this time on all cameras"`.
  - **Sync Multi-Cam Mode**: Displays a dedicated **Sync Playback Transport Bar** on top of the grid (`Playing recordings at HH:MM:SS` + Pause/Resume + Jumps + `Back to live`).
  - **Critical Fix**: Both `"Play this time on all cameras"` and `"Export clip"` read **`rec.position`** (live playhead), NOT `rec.mark` (seek origin).
- **Timeline & Thumbnails**:
  - 8-frame **Thumbnail Strip** with explicit loading shimmer vs failed vs gap states (non-footage slots disabled).
  - Interactive scrubbable **24h/Window Timeline** with zoom (`1×`, `4×`, `12×`), hover timestamp preview tooltip, and clickable **Kind Filter Pills** (`Continuous`, `Motion`, `Alarm`, `Event`, `Manual`, `Other`).
- **MP4 Export Queue**:
  - Clip length presets (`30s`, `1m`, `5m`, `15m`) or custom range from playhead `rec.position`, destination path (`~/Movies/Unified VMS` with `Open` & `Change…` folder picker), and per-row `"Play"` / `"Export"` buttons in the `"Recordings found"` table.
  - **Active Export Progress Banner/Pill**: shows elapsed / target duration, progress bar, Cancel button, and completion toast `"Exported <file>.mp4 · sha256 <16hex>"` with `"Open folder"` action. Row export buttons show disabled/busy state while an export runs.

### F4 · Devices, Fleet Health & Sites (`device_wizard.rs`, `device_rules.rs`, `device_tools.rs`, `label_qr.rs`, `smartpss.rs`, `problem_text.rs`, `dialog.rs`)
- **Scale-First Fleet & Devices Hub**:
  - Filter by Site, Health (`All`, `Needs Attention`, `Offline`, `Auth/Locked`, `Connected`), Brand, Transport (`Local`, `P2P`, `Cloud`), or text search.
  - Batch action: `"Check all connections"` / `"Check failed (N)"` with sequential progress indicator.
  - Per-device card/row shows: Name, Site + TZ, Brand + Model + Firmware + Serial, Transport badge (`Local LAN`, `P2P Direct`, `P2P Relay`, `Cloud API`), Camera count, Clock Offset (`+0.2s`), Capability chips (`Live`, `Rec`, `Export`, `PTZ`, `Talk`, `Alarms`), Health pill, and quick buttons (`Check`, `Edit`, `Tools`, `Remove`).
- **7 Connection Modes in 3-Step Add Device Wizard (`Brand -> Connect -> Review`)**:
  1. `Hikvision Local` (`IP/Host`, `Username`, `Password`, Advanced: HTTP `80`, RTSP `554`, `Use HTTPS` public CA only; SDK port `8000` warning; `"Connect by serial number"` link).
  2. `Hikvision Cloud (Hik-Connect Team)` (`Serial number` + `Scan QR from photo…`, `Regional API domain` `*.hikcentralconnect.com`, `Cloud access token`).
  3. `Dahua Local` (`IP/Host`, `Username`, `Password`, Advanced: HTTP `80`, RTSP `554`, `Use HTTPS`; SDK port `37777/37778` warning; `"Connect by serial number"` link).
  4. `Dahua P2P (Easy4IP)` (`Serial number` + `Scan QR from photo…`, `Username`, `Password` — no Advanced ports).
  5. `EZVIZ Local` (`Before you connect` 3-step LAN Live View & disable Video Encryption checklist, `IP/Host`, `Verification code` 6-char, NO username field fixed `admin`, Advanced: RTSP `554` only; `"Connect by serial number"` link).
  6. `EZVIZ Cloud` (`Serial number` + `Scan QR from photo…`, `Regional API domain` `*.ezvizlife.com`, `Cloud access token`).
  7. `Imou P2P` (`Serial number` + `Scan QR from photo…`, `Safety code` — username hidden unless non-`admin` saved, QR auto-fills BOTH `SN` and `SC` for Imou labels!).
  *(Legacy `Generic RTSP` appears in catalog/devices list with Remove + per-camera RTSP path edit only; no Add/Edit connection wizard.)*
- **LAN Discovery & SmartPSS Batch Import**:
  - Bottom of Step 1 (`Brand`): `"Find on this network"` (3s SADP UDP `37020` + ONVIF WS-Discovery UDP `3702`, clickable rows prefilling Step 2, tagging `"Already added"` or `"Brand not recognized"`).
  - `"Import SmartPSS XML…"` (`<= 1 MiB`, `<DeviceManager>` XML): queues unadded Dahua Local/P2P devices step-by-step (`Device 2 of 6: CS BABAKAN`) with `"Skip"` button and password focus (encrypted SmartPSS passwords are never read).
- **Lockout Shield & Recovery**:
  - Test-before-save (`app.test_device`); zero credentials sent again on 401/lockout/Basic-HTTP/wrong-brand.
  - Wrong password disables `"Connect"` / `"Save changes"` until username or password changes, tracks `"{n} wrong passwords from this computer"`, warns at `n >= 2` (Hikvision IP block ~30m / Dahua account lock across apps), and shows Hikvision `tries_left` or `unlock_in_s` minutes remaining.
  - `Edit Connection` preserves saved password if blank (only if address & username unchanged), offers `"Save anyway"` ONLY on `Unreachable` / `NameNotFound` / `RtspTimeout`, and includes `Set Clock` & `Restart Device` (for `Hikvision`, `Dahua`, `DahuaEasy4ip`, `Imou`) with explicit 2-step confirmation banners.
- **Camera & Site Management**:
  - **Camera Edit Drawer/Modal** (replaces awkward inline `#tree` box): accessible from both Devices tab AND Locations tab; edits camera label and optional RTSP main/sub path overrides (rejecting embedded credentials/tokens).
  - **Site CRUD**: Add Site (in Review step or Fleet Hub), Edit Site (`name` + `IANA timezone`), Remove Site (only when `0 devices`, with confirmation modal).

### F5 · Events & Live Alarms (`alarms.rs`, `events.rs`)
- **Global Top Bar Alarm Pill**: Persistent `Watch Alarms` toggle + active device count + unseen counter badge + quick drawer popover showing latest live alarms (`Motion`, `Line crossing`, `Intrusion`, `Alarm input`, `Camera covered`, `Video lost`) without hiding behind the Events page.
- **Stacked Non-Blocking Toast Queue**: Up to 3 compact alarm cards in bottom-right or non-overlapping top-right corner (`View live`, `Play clip`, `Dismiss`) so new alarms never overwrite unread ones or cover the Grid switcher.
- **Events Page**:
  - Live Alarms section: Start/Stop watching (`Hikvision` local & `Dahua` local), amber down-device notices (`retry every 60s`), clickable alarm rows (up to 100, deduplicated within 60s) -> jumps to Live view AND selects/highlights the tile.
  - Recorded Events section: `Last 1h / 6h / 24h` pills **auto-search on click** (matching Playback), camera/site & event-kind filters, live `"Searching X/Y cameras..."` progress with **Cancel** button, partial failure warning (`1 camera couldn't be searched`), up to 500 newest-first rows -> clicks into Playback at that exact span.

### F6 · Users & RBAC (`users.rs`, `permission.rs`)
- **4 Personas**:
  - `Operator`: `ViewLive`, `ViewRecording`, `Snapshot` (site-scoped grants).
  - `Supervisor`: + `Export`, `Ptz` (site-scoped grants).
  - `Administrator`: Implicit global on all 8 actions EXCEPT cannot create/edit `SystemOwner` and cannot export passwords/accounts in `.uvms`.
  - `IT / System owner`: Full implicit global + `.uvms` password/account export + `SystemOwner` management.
- **UI Improvements**:
  - Master-detail split (`User list` with `"You"` / `"Disabled"` / role badges + `User editor` / `New user` modal).
  - Per-site permissions table explicitly includes **`Snapshot`** alongside `Live`, `Recordings`, `Export`, `PTZ`, visually disables/caps columns above the selected role's ceiling (so admins aren't misled by ticking Export on an Operator), and displays kept `per-camera grants` count badge.
  - Self-edit locks Role & Disabled controls; `SystemOwner` role option disabled for non-`SystemOwner` admins.

### F7 · Audit Trail & Tamper-Evident Chain (`users.rs`, `audit.rs`)
- **Exposes `verify_audit_chain()`**: Prominent status badge `"SHA-256 Chain Verified (N events)"` (or alert if chain broken).
- **Controls**: Search (user, action, target), Time range (`Today`, `7 days`, `30 days`, `All`), Outcome filter (`All`, `Failed only`), `Refresh` button, **`Export CSV`** button, local timezone toggle, and expandable row detail drawer showing full redacted `detail`, `prev_hash`, and `hash`.

### F8 · System, Migration & Software Updater (`setup_transfer.rs`, `update_ui.rs`, `updater.rs`)
- **Unified Account & System Menu** (top-right user pill):
  - Current user + Role + Theme switch (`Dark` / `Light`) + Keyboard Shortcuts (`?`).
  - `Setup file (.uvms)` -> Export / Import chooser.
  - `Software update` -> version status badge (`v0.1.4 available` / `Up to date`).
  - `Sign out`.
- **Setup Transfer (`.uvms`, Argon2id + AES-256-GCM, 32 MiB cap)**:
  - *Export*: `Include device passwords` & `Include user accounts` (`SystemOwner` only), auto 25-char Crockford Base32 passphrase (`XXXXX-...`) with Copy + `"Use my own passphrase"` (16–256 chars), `"Your account password"` authorization, replace-file confirm, `"Setup saved"` summary with `sha256` + `"Show in folder"`.
  - *Import*: Dry-run preview showing version, counts, `sha256`, missing-password notice, site name collisions (Rename vs Merge checkbox), device address changes & skipped duplicates, opt-in `"Use file's passwords for existing devices"`, account import list (`SystemOwner` demoted to `Administrator` flag, already-here untouched), post-import result + **`"Check connections (N)"`** sequential runner (up to 64 non-loopback hosts).
- **Software Updater**:
  - Release notes (`What's Changed`), SHA-256 verification status (FIX literal `colors().ok` bug -> `"SHA-256 verified"`), macOS `.app` codesign / Windows portable ZIP / Linux binary auto-swap or Manual Download fallback (`Reveal in folder` / `Open installer`), download progress bar + Cancel, and **active clip-export restart guard** warning.

---

## 3. Brand / Access-Method Capability Matrix (Truth Table)

| Brand & Mode | Transport | Live & Sub | Rec Search & Replay | MP4 Export | PTZ | 2-Way Talk | Live Alarms | Device Tools | Onboarding Input |
|---|---|---|---|---|---|---|---|---|---|
| **Hikvision Local** (`Hikvision`) | HTTP ISAPI + RTSP | Yes (Main+Sub) | Yes (UTC + offset) | Yes | Yes (ISAPI) | Yes (HTTP G.711, no HTTPS) | Yes (alertStream) | Clock + Reboot | IP, User, Pass, HTTP/RTSP/HTTPS + SADP/ONVIF |
| **Dahua Local** (`Dahua`) | HTTP CGI + RTSP | Yes (Main+Sub) | Yes (Device local) | Yes | Yes (`ptz.cgi`) | Yes (HTTP G.711A, no HTTPS) | Yes (eventManager) | Clock + Reboot | IP, User, Pass, HTTP/RTSP/HTTPS + ONVIF |
| **Dahua P2P SN** (`DahuaEasy4ip`) | Easy4IP UDP Tunnel (Direct/Relay) | Yes (Main+Sub) | Yes (over P2P CGI) | Yes | Yes (over P2P) | No | No | Clock + Reboot (P2P) | SN (+QR / SmartPSS XML), User, Pass |
| **Imou P2P SN** (`Imou`) | Easy4IP UDP Tunnel + DHIP | Yes (Main+Sub) | No (unless CGI) | No | Yes (DHIP `ptz.start`) | Yes (ONVIF backchannel) | No | Clock + Reboot | SN + Safety Code (QR fills BOTH!) |
| **EZVIZ Local** (`Ezviz`) | RTSP LAN only | Yes (Path search) | No (`RequiresIntegration`) | No | No | No | No | No | IP + 6-char Verification Code (User fixed `admin`) |
| **Hik-Connect Team** (`HikConnect`) | HTTPS OpenAPI -> HLS | Yes | No | No | No | No | No | No | SN (+QR), Regional Domain, Access Token |
| **EZVIZ Cloud** (`EzvizCloud`) | HTTPS OpenAPI -> HLS | Yes | No | No | No | No | No | No | SN (+QR), Regional Domain, Access Token |
| **Generic RTSP** (`GenericRtsp`) | RTSP manual path | Yes (Manual paths) | No | No | No | No | No | No | Legacy catalog only (Remove + Camera RTSP path edit) |

---

## 4. Multi-Site, Multi-Device Demo Dataset (62 Cameras / 10 Devices / 5 Sites)

Standardized fleet dataset used consistently across the design kit, flows, and interactive prototype (**62 cameras across 10 devices and 5 sites**, with 5 healthy devices, 1 degraded P2P Relay device, and 4 unavailable devices; 6 active connection modes are seeded in the live fleet, while **EZVIZ Cloud** is exercised in the Add Device Wizard, Fleet filters, and capability truth table):

- **Site 1: `Kantor Pusat` (`Asia/Jakarta`)**
  1. `NVR Gedung A` · Hikvision Local NVR (`DS-7632NXI-K2`, `192.168.1.64`, 20 cams) -> **Connected** (`+0.1s` clock offset)
  2. `NVR Parkir Timur` · Dahua Local NVR (`DHI-NVR4216-4KS2`, `192.168.1.108`, 12 cams) -> **Connected** (`-0.3s` clock offset)
  3. `Hik-Connect Gerbang Barat` · Hik-Connect Team Cloud (`DS-2CD2143G2-I`, SN `FB8815523`, 1 cam) -> **Connected (Cloud HLS)**
- **Site 2: `Cabang Kroya` (`Asia/Jakarta`)**
  4. `CS KROYA` · Dahua P2P DVR (`DH-XVR1A08`, SN `7C0031EPAZ00112`, 8 cams `CAM 1`..`CAM 8`) -> **Connected (P2P Direct)**
- **Site 3: `Cabang Babakan` (`Asia/Jakarta`)**
  5. `CS BABAKAN` · Dahua P2P DVR (`DH-XVR1B10`, SN `7C0031EPAZ00286`, 6 cams) -> **Offline (Unreachable over P2P)**
- **Site 4: `Cabang Patrol` (`Asia/Jakarta`)**
  6. `CS PATROL` · Dahua P2P DVR (`DH-XVR1A08`, SN `8E0194KPAZ00901`, 8 cams incl. `Teras` reconnecting) -> **Connected (Warning: P2P Relay, 480 ms)**
  7. `NVR Gudang Patrol` · Hikvision Local NVR (`DS-7608NXI-K1`, `10.20.4.15`, 4 cams) -> **Locked Out (`18m` remaining)**
- **Site 5: `Gudang Tuparev` (`Asia/Jakarta`)**
  8. `Imou Gang Belakang` · Imou P2P (`IPC-S42FP (Ranger)`, SN `9K01A2BPAG00417`, 1 cam) -> **Connected (PTZ + Talk)**
  9. `Imou Gang Depan` · Imou P2P (`IPC-S42FP (Ranger)`, SN `9K01A2BPAG00499`, 1 cam) -> **No password (`PasswordMissing`)**
  10. `EZVIZ Pintu Gudang` · EZVIZ Local Wi-Fi (`CS-C3TN`, `192.168.88.42`, 1 cam) -> **Wrong verification code (`CredentialsRejected · 2 tries`)**

Total = `20 + 12 + 1 + 8 + 6 + 8 + 4 + 1 + 1 + 1 = 62` cameras across `10` devices and `5` sites (`5/10` healthy devices, `1` degraded P2P Relay, `4` unavailable; `49` live cameras vs `50` on connected devices because `Teras` simulates `Reconnecting`).

- **Curated Locations (`CameraGroup`)**:
  - `TUPAREV` (3 cams mixed-brand: `Imou Gang Belakang` [Imou], `Imou Gang Depan` [Imou], `CAM 4 · CS KROYA` [Dahua P2P])
  - `KASIR & PINTU` (10 cams across Hikvision & Dahua)
  - `KELILING MALAM` (20 cams -> auto 4x4 grid, `Page 1/2`, supports `10s Patrol Tour`)

---

## 5. Exact Icon Inventory (`apps/desktop/assets/icons/`)

Available SVG files on disk (48 files — **NOTE: `map-pin.svg` was deleted and MUST NOT be read from disk**):
`arrow-down.svg`, `arrow-left-right.svg`, `arrow-left.svg`, `arrow-right.svg`, `arrow-up.svg`, `bell.svg`, `camera.svg`, `check.svg`, `chevron-down.svg`, `chevron-left.svg`, `chevron-right.svg`, `circle-alert.svg`, `copy.svg`, `download.svg`, `eye-off.svg`, `eye.svg`, `folder-open.svg`, `grid-2x2.svg`, `grid-3x3.svg`, `grid-4x4.svg`, `info.svg`, `key-round.svg`, `loader-circle.svg`, `lock-open.svg`, `lock.svg`, `log-out.svg`, `mic.svg`, `minus.svg`, `moon.svg`, `move.svg`, `pause.svg`, `pencil.svg`, `play.svg`, `plus.svg`, `refresh-cw.svg`, `scroll-text.svg`, `server.svg`, `settings-2.svg`, `square.svg`, `sun.svg`, `trash-2.svg`, `triangle-alert.svg`, `users.svg`, `video.svg`, `volume-2.svg`, `volume-x.svg`, `x.svg`, `zoom-in.svg`

New Lucide icons needed for the overhaul (render via clean inline SVG constants in `design/build.py` & `prototype.html`, never breaking disk reads):
- `activity` / `pulse` (Fleet Health Pulse)
- `shield-alert` / `shield-check` (Lockout Shield & Audit Hash-Chain Integrity)
- `command` (Quick Jump `Cmd+K`)
- `maximize-2` / `minimize-2` (Non-destructive 1x1 focus)
- `panel-left-close` / `panel-left-open` (Collapsible camera drawer)
- `film` / `history` (Playback mode button on tile HUD)
- `sliders-horizontal` (Filters)
- `file-spreadsheet` (CSV Audit export)
