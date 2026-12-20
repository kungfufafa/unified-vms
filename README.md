# Unified VMS

A desktop video management system for Hikvision, Dahua, EZVIZ and Imou cameras, NVRs and DVRs across
several sites. It shows live video, searches and plays recordings on Hikvision and Dahua recorders,
and exports clips as MP4. Built in Rust with GPUI, GStreamer and SQLite.

Product requirements: PRD/TDS v1.0 (`Unified_VMS_PRD_TDS_v1.0.md`, not in this repository).
Architecture decisions are in [`docs/adr`](docs/adr), brand support in
[`docs/COMPATIBILITY.md`](docs/COMPATIBILITY.md) and test evidence in
[`docs/VERIFICATION.md`](docs/VERIFICATION.md). Pre-release: nothing has been verified on real
devices yet.

## Layout
```
apps/desktop            GPUI client (binary `unified-vms`)
apps/gateway            Browser and mobile client (binary `unified-vms-gateway`)
crates/vms-domain       canonical model, invariants, RBAC, errors and device problems
crates/vms-application  use cases: auth, RBAC, audit, device test/add/edit, live, recordings, setup file
crates/vms-vendors      Hikvision ISAPI, Dahua CGI, EZVIZ and generic RTSP adapters, Digest HTTP client, RTSP check
crates/vms-media        GStreamer live/playback sessions, reconnect, bounded frame slot
crates/vms-recording    MP4 clip export (remux, SHA-256 sidecar)
crates/vms-storage      SQLite schema, migrations, repositories, hash-chained audit log, setup import
crates/vms-security     zeroized secrets, OS password stores, Argon2id, setup file encryption
crates/vms-diagnostics  empty placeholder
tools/vms-simulator     test fixture: RTSP server with synthetic cameras and a mock Hikvision recorder
```

## Download
Prebuilt Windows, macOS and Linux packages are on the [Releases](https://github.com/kungfufafa/unified-vms/releases)
page; setup steps per platform are in [`docs/INSTALL.md`](docs/INSTALL.md). Maintainers publish a release by
pushing a `v*` tag, which runs `.github/workflows/release.yml`.

## Web & Mobile Gateway

Start the gateway on a computer that can reach your cameras, with the same GStreamer
prerequisites as the desktop app:

```sh
cargo run -p unified-vms-gateway -- --listen 0.0.0.0:8080
```

On the gateway computer, first open `http://127.0.0.1:8080` to create the administrator.
Then open `http://<gateway-computer-LAN-IP>:8080` on a phone or laptop on the same network,
sign in, create a site, and add devices. Use the live wall to
filter cameras, take snapshots, and use PTZ, live alarms, recording search, and MP4 export where
the device supports them. Talk uses the browser's microphone and requires HTTPS or localhost.
Local and serial connections use the existing vendor adapters: Imou uses the device serial
and safety code; a compatible LAN camera can also be added with its Generic RTSP path.
Hikvision and EZVIZ serial connections require the corresponding vendor API domain and token.
The 3×3 wall refreshes short live previews rather than keeping nine MJPEG connections open, so
the browser always has connections available for controls.

Use plain HTTP only on a trusted LAN: passwords, sessions and camera video are not encrypted.
For ongoing access, initialize the first account on loopback before exposing the gateway, and use
an HTTPS reverse proxy that preserves the Host header, does not buffer MJPEG, and forwards to the
loopback gateway started with `--secure-cookies` (which disables first-run setup). A browser can install the web app over HTTPS
where supported. Do not expose the HTTP listener to the public internet.

Without `--listen` (or `VMS_GATEWAY_LISTEN`), the gateway only listens on `127.0.0.1:8080`.
It uses the normal Unified VMS data directory and platform password store unless overridden by
`--data-dir` or `VMS_DATA_DIR`. For a trial without a persistent password store, use a
separate data directory and add `--ephemeral-secrets`: the catalog persists, but saved device
credentials are lost on restart.

The React frontend is embedded in the gateway binary, so building the Rust workspace does not
require Node.js. After editing `apps/gateway/web`, run `npm ci && npm run build` there and commit
the generated `apps/gateway/assets/{index.html,app.js,app.css}` alongside the source.

### Connect the GPUI desktop app

The desktop defaults to standalone mode. To use a gateway instead, launch it with the
gateway's origin and sign in with a **server** account:

```sh
UVMS_GATEWAY_URL=https://vms.example.internal cargo run -p unified-vms
```

In PowerShell, set `$env:UVMS_GATEWAY_URL = 'https://vms.example.internal'` before launching.
For a same-computer trial, `http://127.0.0.1:8080` is also accepted. Other hosts require HTTPS
with a trusted certificate. Unset the variable and restart to return to standalone mode.

Web (including mobile browsers) and remote desktop share the gateway catalog and permissions.
Desktop can view the server's sites, devices and channels, watch live video and alarms, control
PTZ, take snapshots, and search and play recordings where the account and device support it.
Video travels through the gateway (MJPEG, without audio); the desktop does not need direct access
to the cameras or their passwords. Remote desktop does not administer the catalog, users or
workstation, or offer two-way talk, MP4 export, or saved layouts. Permissions grant access to
supported operations, not identical feature sets on every client. Use the gateway web app for
its supported administration and export controls, or standalone desktop for local operations.
Gateway playback runs at normal speed for up to one hour per request; jump or select another
point on the timeline to start a new playback request. Live and playback need the GStreamer
`souphttpsrc`, `multipartdemux`, and `jpegdec` elements.

## Quick start with a real device
1. Start Unified VMS and create the first account with **Create administrator**. It becomes the
   system owner. To bring the setup from another computer, choose "Moving from another computer?
   Import a setup file" on that screen instead (see below).
2. Have the device's IP address and password ready. For EZVIZ, the password is the verification code:
   the 6 capital letters on the camera label.
3. On "Add your first recorder or camera", pick the brand: Hikvision (also HiLook and HiWatch), Dahua
   or EZVIZ for a local connection, or Imou to connect by serial number. Later devices are added with **Add device** at the bottom of the sidebar.
4. Enter the address and password and click **Connect**. The app tests the device before it saves
   anything: the web API (Hikvision and Dahua) and the video port. Ports other than the defaults go
   under **Advanced**.
5. On **Review**, check the device name, pick a site or create one with **New site** (site name and
   time zone), and save. With "Show the cameras on screen" on, the new cameras go on screen.

| | Hikvision | Dahua | EZVIZ |
|---|---|---|---|
| Address | From SADP or the device's network settings | From ConfigTool or the device's network settings | From SADP or your router's device list |
| Sign-in | Username (usually `admin`) and the password set at activation | Username and the password set at initialization | Verification code; the username is always `admin` |
| Web port | 80, or 443 with **Use HTTPS**; not 8000 (SDK port) | 80, or 443 with **Use HTTPS**; not 37777 or 37778 (SDK ports) | None |
| Video port (RTSP) | 554 | 554 | 554 |
| On the device | Activated; web and RTSP authentication set to digest | Initialized; CGI on under Network › Basic services; Extra stream 1 on for the sub stream | RTSP turned on through LAN Live View in the EZVIZ app; Video encryption off |

### Connect by serial number

**Dahua and Imou** connect the way SmartPSS and DMSS do: the serial number (SN) on the label and the
device's own username and password. Choose **Add device**, pick **Imou** (it opens the serial number
form directly) or **Dahua → Connect by serial number**. Choose **Scan QR from photo…** to fill the
SN from a label photo, or type it. JPEG, PNG and WebP are supported, plus HEIC on macOS.

An Imou camera has no username or password to type. Its form asks for the SN and the safety code on
the label, and a label photo fills in both, since the label's QR holds the two. The app signs in as
`admin` with that code. If you set a device password in the Imou Life app, type it in place of the
safety code.

The device must be online with P2P turned on. The app finds it through Dahua's P2P service
(Easy4IP), opens a P2P session to it, directly or through the service's relay, and carries the
device's video and web ports over that session, so live view works as on the local network.
Recorders with the web API (CGI) also offer recording search, playback and export. Cameras without
it (most Imou cameras) offer live view, the pan and tilt pad when the camera moves, and talk through
this computer's microphone. No port forwarding, cloud project or access token is needed.

Dahua does not publish this protocol. The implementation follows the open-source reverse-engineering
work [dh-p2p](https://github.com/khoanguyen-3fc/dh-p2p) (MIT). So far it was tried on one recorder
(a Dahua XVR): sign-in and reading the device details worked; live video and recordings over P2P
are not yet confirmed on screen. The app tries a direct path to the device and uses Dahua's relay
when the two networks let none through, which is slower. Lost packets are sent again.

**Hikvision and EZVIZ** serial connections use the vendor's cloud API: pick the brand, select
**Connect by serial number**, then enter the regional API domain and a vendor-issued cloud access
token. The wizard lists the channels available to that account. Opening a tile requests a fresh
HTTPS live stream. Use **Edit connection** to replace an expired token.

| Brand | Cloud setup for live view |
|---|---|
| Hikvision | Enroll the device in [Hik-Connect Team](https://tpp.hikvision.com/products/HC-Integration). Use the regional `areaDomain` and `accessToken` returned by the Team OpenAPI. The channel must allow HLS. |
| EZVIZ | Use the regional domain and an [EZVIZ Open Platform](https://open.ys7.com/help/en/534) access token authorized for that device and HLS live view. |

Passwords and tokens go in the operating system's password store. Hikvision and EZVIZ cloud connections support live video only. Select a camera with recording support in the live grid to open its single-camera view and recording controls. Choose **Back to live** to return to the same grid.

Wrong passwords can lock you out. Hikvision devices block this computer after a few wrong passwords
(5 on many models), usually for 30 minutes, and wrong tries in the device's web page count too.
Dahua locks the account after a few wrong passwords (usually 5), for every app and recorder that
uses it. The connection test sends a password at most once per request and never retries it; after a
rejection, **Connect** stays off until the username or password changes. Once a device refuses the
saved password or reports a lock, live view, playback, clip export and recording search stop sending
it to that device until it is typed again in **Edit connection** or, after a lock, a
**Check connection** passes. A password changed on the device usually reaches it once or twice
before that. Each restart of the app sends the refused password once more. No password goes to a
device that offers only Basic sign-in. If a tile says:
- "Wrong username or password": find out the device's current password and type it in **Edit
  connection** (**Check connection** opens it). Each wrong password you try uses one of the device's
  few tries. If you're sure the saved password is right, the device may have locked this computer or
  the account: wait about 30 minutes, then type it again.
- "The device has blocked this computer": wait until the block ends (**Check connection** shows the
  minutes left), then click **Check connection**. The cameras play again.
- "This account isn't allowed to do that" on some cameras: give the account live view or playback of
  those cameras on the device, or use an admin account. Then click **Check connection** and open the
  cameras again.

Operators ask an administrator. After you change a password on a device, update it in the app with
**Edit connection** right away. More in [Lockouts](docs/COMPATIBILITY.md#lockouts).

Leave **Use HTTPS** off unless the device has a certificate from a public certificate authority. The
app doesn't use the operating system's certificate store, and self-signed device certificates fail.

Each device row in the sidebar has **Check connection**, **Edit connection** and **Remove device**.
Sites have **Edit site**, and **Remove site** once they have no devices. EZVIZ connections support live view.
Details per brand, the ports, the required device settings and the error messages are in
[`docs/COMPATIBILITY.md`](docs/COMPATIBILITY.md).

## Move a setup to another computer
**Setup file** in the top bar (administrators) opens "Move setup to another computer".
- **Export this setup** saves sites, devices, cameras, groups and layouts to an encrypted `.uvms` file.
  System owners can include device passwords (on by default) and user accounts (off by default). The
  dialog shows a generated passphrase: copy it before you click **Export…**, because it isn't shown
  again and can't be recovered, and you need it to import. Export asks for your account password.
- **Import a setup file** on the other computer, or on a new install from the first-run screen. The
  preview shows what will be added, updated and skipped before anything is written.
- Send the passphrase another way than the file, and delete the file after the other computer is set
  up. Anyone with both has the device passwords.

File format, merge rules and threat model: [`docs/adr/0003-setup-file.md`](docs/adr/0003-setup-file.md).

## Data and passwords
- Database: `vms.sqlite3` in `%LOCALAPPDATA%\UnifiedVMS` (Windows), `~/Library/Application
  Support/UnifiedVMS` (macOS) or `$XDG_DATA_HOME/UnifiedVMS`, else `~/.local/share/UnifiedVMS`
  (Linux). Set `VMS_DATA_DIR` to use another folder. Clip exports go to its `exports` folder.
- Device passwords are kept in the OS password store, never in SQLite: Windows Credential Manager
  (generic credentials named `unified-vms/device/<id>`), the macOS Keychain or the Linux Secret
  Service (service `unified-vms`). On Linux, GNOME Keyring or KWallet must be running and unlocked.
  Without a working store the app shows "This computer can't save device passwords" and can't add
  devices.
- **Remember me** and **Auto sign-in** on the sign-in screen store your local sign-in credentials
  in the same OS password store (`unified-vms/auth/remembered`), never in SQLite. Manual **Sign out**
  keeps them pre-filled without signing back in automatically.
- To recover from a forgotten password or start fresh, click **Forgot password? Reset this
  computer…** on the sign-in screen (or **Reset this computer…** under **Settings** for system
  owners), choose **Yes** when prompted during Windows uninstall, or run
  `unified-vms --reset-local-data`. All local accounts, catalog data and saved credentials are
  erased; exported MP4 clips in `exports` are kept.

## Build
Rust 1.92 or newer and GStreamer 1.24 or newer with its development files.

- Windows: install the GStreamer MSVC x86_64 **runtime and development** packages, load the
  environment with `. scripts/env.ps1` (PowerShell) or `source scripts/env.sh` (Git Bash), then run
  `cargo build --release -p unified-vms`.
- macOS: `brew install gstreamer pkgconf`, then `cargo build --release -p unified-vms`. With the
  official GStreamer framework packages instead, set
  `PKG_CONFIG_PATH=/Library/Frameworks/GStreamer.framework/Versions/1.0/lib/pkgconfig`.
- Linux (Debian, Ubuntu): install the packages the release workflow uses (`pkg-config
  libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev libxkbcommon-dev libxkbcommon-x11-dev
  libwayland-dev libx11-dev libx11-xcb-dev libxcb1-dev libfontconfig1-dev libfreetype6-dev libssl-dev
  libzstd-dev`) and the runtime plugins (`gstreamer1.0-plugins-base gstreamer1.0-plugins-good
  gstreamer1.0-plugins-bad gstreamer1.0-libav`), then run `cargo build --release -p unified-vms`.
  Running it also needs a Vulkan driver.

## Development

### Simulator
`tools/vms-simulator` is a test fixture. It is not part of the app or its releases, and the app reads
no `VMS_SIM_*` variables. It serves synthetic H.264 cameras over RTSP and, when `VMS_SIM_USER` and
`VMS_SIM_PASSWORD` are both set, a mock Hikvision recorder (ISAPI) on 127.0.0.1. It needs the
GStreamer RTSP server library and the `x264enc` element: `libgstrtspserver-1.0-dev` and
`gstreamer1.0-plugins-ugly` on Debian and Ubuntu; Homebrew's `gstreamer` has both.

1. Start it with a throwaway password (it ends up in your shell history):
   ```
   VMS_SIM_USER=admin VMS_SIM_PASSWORD=… cargo run -p vms-simulator
   ```
   It serves 4 cameras on RTSP port 8554 (`/chN/main`, `/chN/sub`, `/Streaming/Channels/N01`,
   `/Streaming/Channels/N02`) and the mock recorder on `http://127.0.0.1:8580`. Options: `--cameras
   N`, `--port N` (RTSP), `--isapi-port N`, `--listen ADDR`, `--width W`, `--height H`.
2. Start the app with `cargo run -p unified-vms` and add the simulator in one of two ways:
   - As **Hikvision**: address 127.0.0.1, username `admin`, the password above; under **Advanced**,
     Web port (HTTP) 8580 and Video port (RTSP) 8554. Review shows "VMS Simulator NVR" (model
     SIM-NVR) with cameras "Sim Camera 01" to "Sim Camera 04". Recording search finds two
     recordings with a gap; playback shows the live test pattern.
   - As **EZVIZ**: IP address 127.0.0.1, the password above as the verification code; under
     **Advanced**, Video port (RTSP) 8554. The check finds `/ch1/main` and `/ch1/sub`.

Passing against the simulator says nothing about real devices. It never locks out, never answers 403,
and offers one digest variant per port (MD5 with qop=auth on the web port). Lockouts, 403 answers and
other digest variants need the hardware checklist in [`docs/VERIFICATION.md`](docs/VERIFICATION.md).

## Error reporting (Sentry)
Errors, panics, traces and logs go to the `unified-vms` project in Sentry, tagged with the OS,
architecture and release. Release builds get the DSN from the `SENTRY_DSN` repository variable at
build time; for a local run, export `SENTRY_DSN` yourself. Without a DSN nothing is sent. Users can
opt out with `VMS_TELEMETRY=0` or `DO_NOT_TRACK=1`. No default PII is sent: the hostname is
replaced, the home directory shows as `~` and credentials in URIs are redacted
(`apps/desktop/src/telemetry.rs`). With the `SENTRY_AUTH_TOKEN` secret set, the release workflow
uploads debug symbols so stack traces show file and line.

## Checks
```
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```
The simulator and export tests need the GStreamer RTSP server library and `x264enc` (see
[Simulator](#simulator)).
