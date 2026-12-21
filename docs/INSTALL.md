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

## First start

Create the first account with **Create administrator**. It becomes the system owner. To bring the
setup from another computer, choose "Moving from another computer? Import a setup file" on that
screen instead.

## Add a device

For Imou, choose **Add device → Imou**, then use **Scan QR from photo…** with a photo of the
camera's label: it fills in the serial number (SN) and the safety code, and no username or password
is asked. Both can be typed too; if you set a device password in the Imou Life app, type it in place
of the safety code. Dahua devices connect with **Connect by serial number**, the SN and the device's
own username and password, as in SmartPSS or DMSS. Hikvision and EZVIZ offer **Connect by serial number**
for their cloud services, with a regional API domain and access token.

For a local network connection, use the device's IP address and password. The app tests the
connection before saving it.

1. Pick the brand: Hikvision (also HiLook and HiWatch), Dahua or EZVIZ. Later devices are added with
   **Add device** at the bottom of the sidebar.
2. Enter the IP address and password and click **Connect**. For EZVIZ, enter the verification code:
   the 6 capital letters on the camera label. Ports other than 80 (web) and 554 (video) go under
   **Advanced**.
3. Check the device name, pick or create a site, and save.

Before you connect:
- Hikvision: the device is activated, and web and RTSP authentication are set to digest.
- Dahua: the device is initialized, CGI is on under Network › Basic services, and Extra stream 1 is on.
- EZVIZ: the camera is on the same network. In the EZVIZ app, go to Profile › Settings › LAN Live View,
  tap Start scanning, pick the camera, open its settings › Local service settings and turn on RTSP.
  Turn off Video encryption under Privacy settings. EZVIZ cameras are live view only.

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
