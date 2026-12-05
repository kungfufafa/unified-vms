# Unified VMS

One application. All cameras. Every location.

A desktop Video Management System in Rust (GPUI + GStreamer + SQLite) that unifies Dahua, Hikvision,
EZVIZ and generic RTSP devices across sites. Product requirements: `Unified_VMS_PRD_TDS_v1.0.md`
(PRD/TDS v1.0). Architecture decisions live in [`docs/adr`](docs/adr), vendor support in
[`docs/COMPATIBILITY.md`](docs/COMPATIBILITY.md) and test evidence in [`docs/VERIFICATION.md`](docs/VERIFICATION.md).

## Layout
```
apps/desktop          GPUI client (binary `unified-vms`)
crates/vms-domain     canonical model, invariants, RBAC, errors
crates/vms-application use cases: auth, RBAC, audit, device/channel/live/recording orchestration
crates/vms-vendors    Dahua CGI, Hikvision ISAPI, EZVIZ, generic RTSP adapters + Digest HTTP client
crates/vms-media      GStreamer live/playback sessions, reconnect, bounded frame slot
crates/vms-storage    SQLite schema, migrations, repositories, hash-chained audit log
crates/vms-security   zeroized secrets, Windows Credential Manager store, Argon2id
tools/vms-simulator   loopback RTSP server with synthetic cameras (optional Digest auth)
```

## Download
Prebuilt Windows, macOS and Linux packages are on the [Releases](https://github.com/kungfufafa/unified-vms/releases)
page; setup steps per platform are in [`docs/INSTALL.md`](docs/INSTALL.md). Maintainers publish a release by
pushing a `v*` tag, which runs `.github/workflows/release.yml`.

## Build (Windows)
1. Install Rust 1.92+ and GStreamer 1.24+ MSVC x86_64 **runtime and development** packages.
2. Load the environment: `. scripts/env.ps1` (PowerShell) or `source scripts/env.sh` (Git Bash).
3. `cargo build --release -p unified-vms`

Data is stored in `%LOCALAPPDATA%\UnifiedVMS\vms.sqlite3` (override with `VMS_DATA_DIR`). Device
passwords are stored in the OS keyring (Windows Credential Manager, macOS Keychain or Linux Secret
Service) under service `unified-vms`, never in SQLite.

## Try it without cameras
```
cargo run -p vms-simulator -- --cameras 4          # rtsp://127.0.0.1:8554/chN/main|sub
cargo run -p unified-vms
```
Create the first administrator, click **Add simulator site**, then click cameras to fill the grid.
To exercise RTSP Digest auth, set `VMS_SIM_USER` / `VMS_SIM_PASSWORD` for both processes.

## Checks
```
cargo fmt --all --check
cargo clippy --workspace --all-targets
cargo test --workspace
```
