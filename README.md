# Unified VMS

Unified VMS lets you watch security cameras from different brands and locations in one place.
Use it to see what's happening now, find an earlier event on a compatible recorder, or save
part of a recording as a video file.

It's for camera operators who need a single live screen and administrators who set up cameras,
sites, and who can access them. Start with the desktop app for one workstation, or run the
optional gateway to share access through a browser on a computer or phone.

## Get started

1. **Download and install.** Get the desktop app for Windows, macOS, or Linux from
   [GitHub Releases](https://github.com/kungfufafa/unified-vms/releases).
   The [installation guide](docs/INSTALL.md#install) tells you which file to choose and what Linux needs.
2. **Open the app.** Select **Create administrator** to create the owner account. If you're moving
   from another computer, choose **Import a setup file** instead.
3. **Add a camera or recorder.** Choose the brand, enter the device's address and credentials (or
   use a serial number where supported), then select **Connect**. Review the device, choose or
   create a site, and save. Follow the [device setup guide](docs/INSTALL.md#add-a-device) if you
   don't know what to enter.
4. **Start watching.** Open cameras in the live grid. Select a camera on a compatible recorder
   to [find and play earlier footage](docs/INSTALL.md#playback) or export a clip as MP4.

You can save desktop layouts for later, steer cameras that support pan, tilt, and zoom, and
give operators access to just the sites or cameras they need.

## What works with my cameras?

- **Hikvision (including HiLook and HiWatch) and Dahua:** live view, plus recording search,
  playback, and MP4 export on compatible recorders.
- **EZVIZ and Imou:** live view. EZVIZ supports local setup or a vendor cloud connection; Imou
  can connect using the serial number and safety code on its label.
- **Other cameras:** the gateway supports a generic RTSP video stream if you know the stream path.

Features vary by model, connection type, and client. See the [compatibility guide](docs/COMPATIBILITY.md)
for model and connection details, required settings, and limitations. The project is in pre-release:
automated tests and simulated cameras do not replace [real-device verification](docs/VERIFICATION.md#hardware-checklist).

## Browser and phone access (optional)

Have an administrator run the gateway on a computer that can reach the cameras. Install the
[GStreamer prerequisites below](#build-from-source), then run:

```sh
cargo run --locked -p unified-vms-gateway
```

With the default settings, open <http://127.0.0.1:8080> **on that computer** and create the first
administrator if the gateway has no accounts yet. Create a site and add devices in the web app.
The gateway uses the normal local data folder by default; pass `-- --data-dir ./gateway-data`
to the command above for a separate catalog.
For access from another computer or phone, follow the [gateway remote access guide](docs/REMOTE_ACCESS.md)
to use Tailscale Serve, Cloudflare Tunnel, or the gateway's built-in TLS without configuring a
separate reverse proxy. Do not expose the plain HTTP listener to the public internet.

On a supported browser, open **Events & Live Alarms**, select **Watch for alarms**, then enable
**Push notifications** and grant browser permission. Notifications can arrive with the app closed
while that gateway session is still watching. They stop when watching stops, the last alarm
watcher exits, the gateway restarts, or you sign out or reach the 12-hour session limit. After
signing in again, start watching and re-enable Push notifications. The normal secret store
keeps the gateway's VAPID key across restarts; `--ephemeral-secrets` generates a fresh key for
each process. On iOS, add the web app to the Home Screen before enabling notifications.

Alarm watching also saves recorder alarms in SQLite. In desktop **Events & Live Alarms**,
use **Alarm history** to filter the saved alarms, acknowledge one, or play the camera's
recording from 30 seconds before to 30 seconds after it. History stays available after
watching stops. Administrators can select a site or camera and open **Notification rules**:
weekly windows use the site's time zone, and a mute on either scope suppresses notifications
without removing events from history. Web Push still requires each user's active subscription.

Gateway clients can query `POST /api/alarms/history` with `filter`, `limit` and the returned
`next` value as `cursor`; acknowledge with `POST /api/alarms/acknowledge` and `{"id": "..."}`.
`POST /api/alarms/notification-rules` reads a target's rules; `PUT` replaces them. Its
`target` is `{"kind":"site","id":"..."}` or `{"kind":"channel","id":"..."}`, and the new
`rules` contains `schedule` windows and `mutes` intervals.

To use the desktop app as a gateway client, set `UVMS_GATEWAY_URL` to the gateway's HTTPS address
(`http://127.0.0.1:8080` also works on the same computer), then launch the app and sign in with a
gateway account. The browser and connected desktop use the same catalog and permissions. Use the
web app to manage the shared setup or export clips; connected desktop is for viewing and camera controls.

## Common questions

- **The camera won't connect.** Check the [brand settings and ports](docs/COMPATIBILITY.md#ports-and-device-settings).
  If a password is rejected, check the password before trying again; repeated attempts can
  [lock the device or account](docs/COMPATIBILITY.md#lockouts).
- **Where is my setup saved?** The app keeps its catalog in a local SQLite database. Device passwords
  are stored [separately](docs/INSTALL.md#device-passwords). Set `VMS_DATA_DIR` to use a different data folder.
- **Can I move my setup?** An administrator can export an encrypted `.uvms` file and import it on
  the new computer. Keep the passphrase separate from the file; see the
  [transfer guide](docs/INSTALL.md#move-to-another-computer).

## Export diagnostics for support

As a system owner or administrator, open **System Settings → Diagnostics → Download diagnostics**.
The JSON bundle contains the service version and platform, device counts by vendor and type, and
up to 512 recent application log entries. Logs include timestamps, severity, source locations (Rust
module and line number), and fixed event codes where available. The bundle does not include log messages,
credentials, device addresses or names, filesystem paths, or camera footage.

In gateway mode (browser or desktop), the download describes the gateway, not the client.
API clients can send an authenticated `POST /api/diagnostics/export` to download the same file.

## Build from source

Use Rust 1.92 or newer and GStreamer with development files. The
[release workflow](.github/workflows/release.yml) lists the platform-specific build dependencies;
for Windows load [`scripts/env.ps1`](scripts/env.ps1) in PowerShell or source
[`scripts/env.sh`](scripts/env.sh) in Git Bash before running Cargo. For Linux runtime requirements,
see the [installation guide](docs/INSTALL.md#install).

```sh
cargo build --release --locked -p unified-vms
cargo run --locked -p unified-vms
```

The desktop client uses GPUI. Both it and the gateway use `vms-application` for device and account
operations, with rules in `vms-domain`. The other crates handle vendor connections (`vms-vendors`),
video and clip export (`vms-media`, `vms-recording`), and data and credentials
(`vms-storage`, `vms-security`). See the [architecture decisions](docs/adr) for more detail.

The gateway embeds its React frontend, so Rust builds don't need Node.js. If you edit
[`apps/gateway/web`](apps/gateway/web), run `npm ci && npm run build` there and include the regenerated
`index.html`, `app.js`, `telemetry.js`, `app.css`, and `sw.js` in [`apps/gateway/assets`](apps/gateway/assets).

Gateway Sentry reporting is off by default. Set `SENTRY_DSN` in the gateway process environment
to report panics, HTTP 5xx errors, repeated live stream reconnects, and sampled request traces.
To enable browser error reporting and sampled API traces, set `SENTRY_BROWSER_DSN` to a public
HTTPS Sentry DSN (no password, query, or fragment). The gateway serves only the browser DSN
and public metadata to the UI at runtime; it never serves `SENTRY_DSN`. Set `VMS_TELEMETRY=0`
or `DO_NOT_TRACK=1` on the gateway to disable both.

The gateway automatically checks local cameras and recorders for TCP reachability on their
configured video or management ports. Serial-only cloud/P2P devices are not checked. Continuous
outages and their recoveries appear in Events & Live Alarms for users with live access. Enable
Push notifications there to receive them while the gateway session is active; recorder alarm
watching is not required. Administrators can change the 5-minute offline threshold, 30-second
check interval, and 5-minute cooldown in System Settings → Device health alerts. Cooldown
suppresses repeat outage notifications without delaying recovery for an already reported outage.

Before submitting a change, run `cargo fmt --all --check` and use the [CI workflow](.github/workflows/ci.yml)
for your platform's lint and test commands. The [verification guide](docs/VERIFICATION.md) covers
the simulator, automated test evidence, and the hardware checklist.

**License:** The workspace is marked `UNLICENSED` in [`Cargo.toml`](Cargo.toml).
