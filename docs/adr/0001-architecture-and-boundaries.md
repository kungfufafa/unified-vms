# ADR 0001 — Workspace layout and responsibility boundaries

Status: accepted (PR-01)

## Context
The PRD (§7) requires a modular client where vendor quirks, media, storage, security and UI do not leak
into each other, and where physical devices (NVR/DVR/IPC) are distinct from logical channels (cameras).

## Decision
| Crate | Owns | Must not |
|---|---|---|
| `vms-domain` | Canonical types (Site, Area, Device, Channel, Capability, TimeRange, RecordingSpan, SessionState, RBAC), invariants, `VmsError` | Do I/O |
| `vms-storage` | SQLite (WAL, FK on), embedded migrations, repositories, append-only hash-chained audit | Store secrets (only `credential_ref`) |
| `vms-security` | `SecretString` (zeroized, prints `***`), `SecretStore` (Windows Credential Manager / memory), Argon2id | Log secrets |
| `vms-vendors` | `VendorAdapter` per vendor: probe, capabilities, live/playback descriptors, recording search | Embed credentials in URIs |
| `vms-media` | GStreamer pipelines, bounded latest-frame slot, stall detection, reconnect backoff | Know vendors |
| `vms-application` | Use cases: auth, RBAC checks, audit, orchestration of adapters + secrets + storage | Render UI |
| `apps/desktop` | GPUI shell; talks only to `vms-application` and consumes `vms-media` frames | Build URIs or touch credentials |
| `tools/vms-simulator` | Loopback RTSP server with synthetic cameras and optional Digest auth | Ship in production |

## Consequences
- Credentials travel as `StreamDescriptor { uri, username, password }` and are applied as `rtspsrc`
  `user-id`/`user-pw` properties, so URIs in logs, SQLite and diagnostics never contain secrets.
- Unsupported features return `VmsError::UnsupportedCapability { capability, reason }`; the UI shows the
  reason instead of hiding or faking the feature (e.g. EZVIZ cloud playback, generic RTSP recordings).
- Media decoding happens on worker threads; the UI thread only uploads the newest frame per tile
  (frames that arrive faster than the UI renders are dropped and counted, never queued).
