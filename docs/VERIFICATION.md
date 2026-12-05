# Verification log

Environment: Windows Server 2022 VM, Rust 1.100.1, GStreamer 1.28.9 MSVC x86_64, GPUI 0.2.2 rendering on
"Microsoft Basic Render Driver" (an NVIDIA T4 is present but has no driver, so everything is CPU).
No physical cameras, NVRs or DVRs are reachable from this VM.

## Automated (`cargo test --workspace`, all passing)
| Crate | Tests | What they prove |
|---|---|---|
| vms-domain | 20 | Device/channel invariants, host & RTSP-path validation (rejects schemes, `@`, credential params), half-open ranges, reconnect backoff, RBAC scopes |
| vms-storage | 10 | Migrations, FK enforcement, repositories, audit hash chain, audit rows cannot be updated/deleted |
| vms-security | 7 | Argon2id hashing, password policy, `***` redaction, zeroizing secret types, Credential Manager round-trip |
| vms-vendors | 10 | Dahua/Hikvision parsers and URI builders, device-local time conversion, typed `UnsupportedCapability` for EZVIZ/generic recordings |
| vms-application | 4 | Bootstrap/login audit, password never in SQLite/audit, credential deleted with device, operator site scoping |
| vms-media | 5 | Synthetic playback produces frames, unreachable RTSP → `Reconnecting` with backoff, independent sessions |
| vms-simulator (`tests/live_rtsp.rs`) | 1 | RTSP Digest auth main+sub stream play through `vms-media`; wrong password → `AuthFailed`, other sessions unaffected |

`cargo fmt --all --check` and `cargo clippy --workspace --all-targets` are clean (only "unused workspace
dependency" notices for crates reserved for later milestones).

## Manual GUI run against `vms-simulator` (synthetic only)
- First run shows administrator bootstrap; password field is masked and copy/cut are disabled.
- Restart → normal sign-in (state persisted in SQLite); status bar shows `secrets: Windows Credential Manager`.
- "Add simulator site" creates site *Simulator Lab (Asia/Jakarta)*, a generic RTSP device and 4 channels.
- 2×2 grid: 4 tiles `Playing · 426x240 · 15 fps` on sub-streams.
- 1×1 grid: switches to main stream `Playing · 1280x720 · 25 fps`.
- Recording search on a generic RTSP channel shows "Recording search not supported for this camera:
  generic RTSP sources expose no recording API" and the attempt is audited as `failed`.
- Audit panel lists `auth.login`, `channel.save`, `recording.search` entries.

## Not verified (blocked on hardware or configuration)
- Any Dahua, Hikvision or EZVIZ device: probe, channel discovery, live, recording search, playback.
- Real NVR/DVR timeline playback and seeking; export of real recordings.
- EZVIZ cloud (Open Platform) features: no AppKey/Secret.
- GPU decode/render and the PRD 16-tile performance target: no NVIDIA driver installed.
- Pilot gates G0–G2 (PRD §11) require hardware evidence.

## Recording export (PR-04, part 1)

| Check | Evidence | Status |
|---|---|---|
| RTSP H.264 → MP4 remux, no re-encode | `crates/vms-recording/tests/export.rs::exports_hashed_mp4_with_sidecar` (simulator source, `ftyp` header checked) | Verified (synthetic, Windows + Linux CI) |
| SHA-256 of output matches sidecar JSON | same test | Verified |
| Failed export leaves no `.partial`/output files | `unreachable_source_leaves_no_files` | Verified |
| `Export` permission, job lifecycle persisted, audit `recording.export` | `vms-application` test `export_without_playback_capability_fails_and_is_persisted` | Verified (failure path) |
| Interrupted exports marked failed on restart | `Database::fail_interrupted_exports` called at desktop startup | Implemented, storage-tested |
| Hikvision adapter against mock ISAPI recorder (Digest): probe → 2 channels, search → 2 spans with gap, replay URI `/Streaming/tracks/101?starttime=…` on RTSP simulator (Digest) → MP4 export Completed with SHA-256 | `tools/vms-simulator/tests/isapi_recorder.rs` (`vms_simulator::isapi` mock) | Verified (synthetic only) |
| Timeline seek: click position → `seek_range` (rest of containing recording, or next recording after a gap) → replay from that instant | `vms-domain` test `seek_range_inside_gap_and_after`; desktop timeline has 200 click slices | Unit-verified; GUI seek not yet exercised |
| Desktop "Simulator Lab" also registers `vms-simulator NVR` (Hikvision, mock ISAPI on 127.0.0.1:8580) when `VMS_SIM_USER`/`VMS_SIM_PASSWORD` are set | `apps/desktop/src/sidebar.rs`, `tools/vms-simulator/src/main.rs` | Builds; GUI not yet exercised |
| Wrong device password is rejected by the mock and probe fails | `isapi_mock_rejects_wrong_password` | Verified (synthetic only) |
| Export of real NVR/DVR playback (Dahua/Hikvision) | Needs hardware | **Blocked: no device** |

Exports are written to `%LOCALAPPDATA%\UnifiedVMS\exports\` (or `$VMS_DATA_DIR/exports`) with a
`<name>.json` sidecar holding the metadata, byte size and SHA-256. No credentials are written.

## Locations, groups and layouts (PR-05, part 1)

| Check | Evidence | Status |
|---|---|---|
| Renamed camera, group membership/order and the user's last grid survive an app restart (PRD §8.1 #2) | `vms-application` test `names_groups_and_last_view_survive_restart` (file-backed SQLite reopened) | Verified |
| Groups: `ManageDevice` on the group's site to create/edit/delete; members hidden unless the user may see them | `layouts_and_groups_respect_grants` | Verified |
| Layouts: shared (no owner) need `ManageDevice`; personal ones only their owner; ownership cannot be changed or taken over | same test; migration `0002_layout_owner.sql` | Verified |
| Desktop: camera search, channel editor (label + main/sub RTSP path for generic RTSP), group create/add/remove/open, save/open/delete layouts, last view restored after sign-in | `apps/desktop/src/organize.rs`, `sidebar.rs` | Builds and launches; GUI flows not yet exercised |
| Users & permissions: list users, edit role / disabled / grants (replaces all), audited `user.update`; only a system owner can assign or edit system owners; admins cannot change their own role or disable themselves; usernames immutable | `vms-application` test `user_access_is_managed_with_guards_and_audit` | Verified |
| Desktop Users panel: create user, role picker, disable, per-site Live/Rec/Export/PTZ grants | `apps/desktop/src/users.rs` | Builds and launches; GUI flows not yet exercised |
