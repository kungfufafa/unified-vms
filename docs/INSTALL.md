## Install

| Platform | Download | Setup |
| --- | --- | --- |
| Windows 10/11 x86_64 | `unified-vms-*-windows-x86_64-setup.exe` | Run the installer (installs to `%LOCALAPPDATA%\Programs\Unified VMS` with Start Menu shortcut, bundled GStreamer, and 1-click **Update & Restart**; a portable `unified-vms-*-windows-x86_64.zip` is also published). |
| macOS 11+ (Apple Silicon and Intel) | `unified-vms-*-macos-universal.dmg` | Open the .dmg and drag Unified VMS onto Applications. GStreamer is included. |
| Linux x86_64 (glibc 2.35+) | `unified-vms-*-linux-x86_64.tar.gz` | Install GStreamer base/good/bad/libav plugins, `libxkbcommon-x11`, and a Vulkan driver (see `README.txt`), then run `./unified-vms`. |

`SHA256SUMS.txt` lists the checksum of every download.

For the optional browser and phone gateway, see [Remote access](REMOTE_ACCESS.md).

## Updates

Unified VMS checks GitHub Releases in the background a few seconds after startup (staying silent when the computer is offline). You can also check manually at any time by clicking the version in the bottom-right status bar, or click **Update** in the top bar when a new version is found.

Downloads are verified against `SHA256SUMS.txt` (and macOS code-signature checks) before replacing the app and restarting. Cameras, locations, layouts, and saved passwords stay intact across updates. On air-gapped computers, set `VMS_UPDATE_DISABLE=1` to skip automatic checks.

## Before upgrading an existing installation

Back up the data directory and retain a protected setup export from the current
version. Stop the application or service before copying the directory. Opening
the catalog applies SQLite schema v10. Older builds reject a v10 database and a
setup file created with a newer schema. Keep the earlier backup for a binary
rollback. Device secrets stay in the platform credential store.

If you rely on serial-only Dahua or Imou P2P, test another route before upgrading.
See [existing P2P installations](COMPATIBILITY.md#existing-p2p-installations).
To go back to the previous wizard on this version, use **Settings → Add device →
Classic** on desktop or **Settings → Device setup → Use the classic form** in
the browser. This only changes the form. It leaves the catalog and access rules intact.

## First start

Create the first account with **Create administrator**. It becomes the system owner. To bring the
setup from another computer, choose "Moving from another computer? Import a setup file" on that
screen instead.

## Add a device

Sign in to Unified VMS as an administrator. On the web, create a site first.
For a remote location, use a [reachable HTTPS gateway](REMOTE_ACCESS.md) at the site.
Discovery runs on the gateway's network, even when you use your phone. Local desktop
searches the PC's network. You do not need to expose a camera port.
Windows reads the suggested site time zone once per app session. When the
workstation time zone changes, restart the app for a new suggestion or select
the site's own time zone during setup.

1. Choose **Add device**. Search the network or enter the camera's address.
   If the camera is on a different VLAN, multicast discovery can return an empty list.
   Use its reachable address instead.
2. To identify a camera, select its brand and scan a label or type its serial number.
   On a phone, allow camera access on HTTPS or choose a photo. Desktop can use
   a local camera for up to 20 seconds or read a photo. Images are processed on
   the client. If the photo contains two different serial numbers, crop it to
   one device or type the number. A different reported brand rules out a match.
3. Confirm the destination address and brand before sending any credentials.
   Use the recorder or camera password. For EZVIZ, use the verification code on the label.
   For Imou, use the current device password if you changed the safety code.
   Select ONVIF or RTSP only if the camera offers that service.
4. Check the name, site, and channels. Preview one channel. If a recorder's first camera
   is offline, try another. A channel list alone does not prove that video works.
5. Save the device and open a camera in Live View. A recorder keeps its full channel list.
   Cancel before saving to discard the check. An unused gateway check expires after five minutes.

For bulk setup, select devices in discovery and confirm each destination. Only share
credentials across devices you administer with the same login. If a device rejects
the login, verify the credentials before retrying. Desktop checks the first camera on
each recorder in sequence. To check a different camera, add the recorder individually.
In the browser, preview one camera per recorder on the review screen.
You can explicitly save inventory without a picture. Video still needs a separate check.
After guided setup in a browser, select **Open live view** for a checked camera.
The free wall keeps new cameras off screen until you choose one in the drawer or
select **Show new cameras**. This choice applies to the current tab. A new browser
session uses the usual wall behavior.

In the same browser tab, a setup draft can restore the step, site, local targets,
ports and HTTPS setting for up to 30 minutes. Changing the destination clears the
typed password. Re-enter passwords, custom stream paths and labels when prompted.
An expired test requires a new check. Do not put credentials in a device name or address.

**Vendor accounts.** Sign-in with an existing EZVIZ or Hik-Connect account is experimental and
off. An administrator can turn it on per vendor after reading the vendor's terms. Read
[Account connectors](ACCOUNT_CONNECTORS.md) first. DMSS and Imou Life show the available
alternatives.
Do not paste an account password or a cloud token into the device password field.
Existing cloud records keep their regional domain and token. See the
[compatibility guide](COMPATIBILITY.md#easy-connect-v2) before upgrading a P2P installation.

Before you connect:
- Hikvision: the device is activated, and web and RTSP authentication are set to digest.
- Dahua: the device is initialized, CGI is on under Network › Basic services, and Extra stream 1 is on.
- EZVIZ: the camera is on the same network. In the EZVIZ app, go to Profile › Settings › LAN Live View,
  tap Start scanning, pick the camera, open its settings › Local service settings and turn on RTSP.
  Check whether your model supports local video with its current security settings.

Wrong passwords can lock you out. Hikvision devices block this computer after a few wrong passwords
(5 on many models), usually for 30 minutes. Dahua locks the account after a few wrong passwords
(usually 5), for every app and recorder that uses it. A click on **Connect** with a wrong password
costs one try, and the test never retries it. Once a device refuses the saved password or reports a
lock, live view, playback, clip export and recording search stop sending it to that device until it
is typed again in **Edit connection** or, after a lock, a **Check connection** passes. A password
changed on the device usually reaches it once or twice before that. Each restart of the app sends
the refused password once more. No password goes to a device that offers only Basic sign-in. If a
tile says:
- "Wrong username or password": find out the device's current password and type it in **Edit
  connection** (**Check connection** opens it). Each wrong password you try uses one of the device's
  few tries. If you're sure the saved password is right, the device may have locked this computer or
  the account: wait about 30 minutes, then type it again.
- "The device has blocked this computer": wait until the block ends (**Check connection** shows the
  minutes left), then click **Check connection**. The cameras play again.
- "This account isn't allowed to do that" on some cameras: give the account live view or playback of
  those cameras on the device, or use an admin account. Then click **Check connection** and open the
  cameras again.

Operators ask an administrator. After you change a password on a device, update it in the app right
away with **Edit connection**.

To change or remove a device later, use **Check connection**, **Edit connection** or **Remove device**
on its row in the sidebar. Removing a device keeps its recordings on the device.

## Playback

Select a camera that supports recording search in the live grid. Its video fills the viewing area
while you search and play recordings. Choose **Back to live** to return to your grid.

## Move to another computer

Click **Setup file** in the top bar and choose **Export this setup**. The dialog shows a passphrase.
Copy it before you click **Export…**: it isn't shown again, you need it to import, and it can't be
recovered. The app then saves an encrypted file. On the other computer, choose **Import a setup
file**. Send the passphrase another way than the file, and delete the file once the other computer is
set up.

## Device passwords

Device passwords are kept out of the SQLite database: on macOS and Linux they are stored in a local AES-256-GCM encrypted vault (`credentials.vault` with `0600` owner-only permissions inside the app data directory), and on Windows in Windows Credential Manager. No OS keyring prompts are required. If the app data directory is unreadable or unwritable, the app shows "This computer can't save device passwords" and blocks adding devices.

## Status

Pre-release. Not yet tested with real Hikvision, Dahua or EZVIZ devices, GPU decoding or the
16-camera target. macOS and Linux builds are compiled in CI but not yet tested interactively. Brand
details and known gaps:
https://github.com/kungfufafa/unified-vms/blob/main/docs/COMPATIBILITY.md
