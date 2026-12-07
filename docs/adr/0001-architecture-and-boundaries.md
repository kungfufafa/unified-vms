# ADR 0001 — Workspace layout and responsibility boundaries

Status: accepted (PR-01); amended for spec v2 (password stores, `vms-recording`, the simulator as a
test fixture, setup file in [ADR 0003](0003-setup-file.md))

## Context
The PRD (§7) requires a modular client where vendor quirks, media, storage, security and UI do not leak
into each other, and where physical devices (NVR/DVR/IPC) are distinct from logical channels (cameras).

## Decision
| Crate | Owns | Must not |
|---|---|---|
| `vms-domain` | Canonical types (Site, Area, Device, Channel, Capability, TimeRange, RecordingSpan, SessionState, RBAC), invariants, `VmsError` | Do I/O |
| `vms-storage` | SQLite (WAL, FK on), embedded migrations, repositories, append-only hash-chained audit | Store secrets (only `credential_ref`) |
| `vms-security` | `SecretString` (zeroized, prints `***`), `SecretStore` (Windows Credential Manager, macOS Keychain, Linux Secret Service; memory for tests), Argon2id, setup file encryption | Log secrets |
| `vms-vendors` | `VendorAdapter` per vendor: probe, capabilities, live/playback descriptors, recording search | Embed credentials in URIs |
| `vms-media` | GStreamer pipelines, bounded latest-frame slot, stall detection, reconnect backoff | Know vendors |
| `vms-recording` | MP4 clip export: remux of a playback stream, SHA-256 and metadata sidecar, `*.partial` until done | Write credentials into files or sidecars |
| `vms-application` | Use cases: auth, RBAC checks, audit, orchestration of adapters + secrets + storage, device tests, setup file export and import | Render UI |
| `apps/desktop` | GPUI shell; talks only to `vms-application` and consumes `vms-media` frames | Build URIs or touch credentials |
| `tools/vms-simulator` | Test fixture: loopback RTSP server with synthetic cameras, optional Digest auth and a mock Hikvision ISAPI recorder | Ship in production or appear in the app |

## Consequences
- Credentials travel as `StreamDescriptor { uri, username, password }` and are applied as `rtspsrc`
  `user-id`/`user-pw` properties, so URIs in logs, SQLite and diagnostics never contain secrets.
- Unsupported features return `VmsError::UnsupportedCapability { capability, reason }`; the UI shows the
  reason instead of hiding or faking the feature (e.g. EZVIZ cloud playback, generic RTSP recordings).
- Media decoding happens on worker threads; the UI thread only uploads the newest frame per tile
  (frames that arrive faster than the UI renders are dropped and counted, never queued).
