# Hardware validation

`vms-doctor` tests your own cameras and recorders with the same connection code the app uses.
It walks you through each test case, tells you what to expect at every step and writes evidence
that is safe to share. You do not need to read or change the source code.

What the tool never writes down: passwords, verification codes, safety codes, usernames, device
addresses, full serial numbers and stream links. Passwords are typed at a hidden prompt. They are
never given on the command line or in an environment variable. After a refused password the run
stops. The tool sends the password once, never retries and never tries another brand's sign-in.

## What to prepare

- A computer with Windows 10 or 11, macOS 11 or newer, or Linux. Put it on the network the case
  asks for.
- For each device: its brand and model, its address (IP address or host name), its web port and
  video (RTSP) port, the username and the password. The [brand sections](#troubleshooting-by-brand)
  say which password each brand expects.
- For P2P cases (D2 and I1): the serial number from the device label instead of the address.
- For a recorder: how many cameras it has.
- A test device and a test password you can change afterwards. Case N2 sends a wrong password on
  purpose. Use a device whose lock you can clear.
- For case S1: the username and password of your EZVIZ or Hik-Connect app, the phone or mailbox that
  gets its codes, and the verification code from the label of the camera you will play.
- A phone with cellular data for G1, A8, A9 and the phone part of I1.
- About seven minutes for each device case. The steady playback step lasts five minutes by default.

D2 and I1 connect by serial number through a P2P service. They need a computer with its own
authorized P2P service profile, read from the OS secret store at start when
`UVMS_ENABLE_LEGACY_P2P=1` is set. A standard installation has none, and the tool never includes
one. If Dahua or Imou issued one to you, `vms-doctor p2p-profile` stores it. Do not use one copied
from another program. Without it, these cases are recorded as not run before the tool asks for a
serial number or password. See
[Existing P2P installations](COMPATIBILITY.md#existing-p2p-installations).

## Install and start

Build `vms-doctor` from this repository. It needs Rust 1.92 or newer and GStreamer with
development files, including the RTSP server library for the built-in simulator.

### Windows

1. Install the GStreamer MSVC x86_64 runtime and development packages from
   <https://gstreamer.freedesktop.org/download/>.
2. Open PowerShell in the repository folder and run:

   ```powershell
   . .\scripts\env.ps1
   cargo build --release --locked -p vms-doctor
   .\target\release\vms-doctor.exe --simulate
   ```

Start the tool from the same window, so it finds GStreamer. Use Windows Terminal, PowerShell or
Command Prompt. If the tool says "Input is not a terminal, so typed passwords cannot be hidden",
your password would show on screen. Quit with `q` and start it from one of those windows.

### macOS

1. Install the GStreamer runtime and development packages (the universal `.pkg` files) from
   <https://gstreamer.freedesktop.org/download/>, then run `brew install pkgconf`.
2. In Terminal, in the repository folder:

   ```sh
   export PKG_CONFIG_PATH=/Library/Frameworks/GStreamer.framework/Versions/1.0/lib/pkgconfig
   cargo build --release --locked -p vms-doctor
   ./target/release/vms-doctor --simulate
   ```

### Linux

On Debian or Ubuntu:

```sh
sudo apt install pkg-config libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev \
  libgstrtspserver-1.0-dev gstreamer1.0-plugins-base gstreamer1.0-plugins-good \
  gstreamer1.0-plugins-bad gstreamer1.0-plugins-ugly gstreamer1.0-libav
cargo build --release --locked -p vms-doctor
./target/release/vms-doctor --simulate
```

### Commands

| Command | What it does |
|---|---|
| `vms-doctor` | Lists the cases with their status and runs the one you pick. |
| `vms-doctor --simulate` | The same, against a simulator on this computer. |
| `vms-doctor checklist` | Prints the cases still open on hardware and what each expects. |
| `vms-doctor export` | Checks every evidence file and packs them into one file to share. |
| `vms-doctor p2p-profile` | Keeps a P2P service identity that Dahua or Imou issued to you in this computer's secret store. `--remove` deletes it. |
| `--folder DIR` | Uses another evidence folder. The default is `hardware-evidence` in the current folder. |

### Try it with the simulator first

`vms-doctor --simulate` starts a simulated recorder on this computer only. It prints the sign-in
to use: username `admin`, password `sim-pass-123`. For S1 it also runs a synthetic account service
and prints its account and code. All of it is synthetic and belongs to no real device or account.
Accept the suggested address and ports by pressing Enter.

The simulator answers like a Hikvision or Dahua recorder and serves RTSP video. H1, D1, E1, E2,
I2 with RTSP, N2 and S1 run against it. ONVIF is not simulated. P2P cases report not run unless this
computer has a P2P service profile. Every simulated record is stamped `simulated: true`. A
simulated run never closes a case and is listed apart in the summary.

## Walkthrough: case H1 on a Hikvision recorder

H1 checks a Hikvision recorder on the local network with ONVIF turned off.

1. Connect this computer to the recorder's network. Find the recorder's address in SADP or in its
   network settings. The factory default is 192.168.1.64.
2. Start `vms-doctor`. It lists all cases with their status. Type `H1` and press Enter.
3. The tool shows what to prepare and the expected result:
   "Recorder found, channel count matches, a picture shows, a restart works."
4. Answer the questions. Press Enter to accept a value in brackets.
   - Network between this computer and the device: same local network.
   - Address: the recorder's IP address.
   - Web port: 80, unless you changed it. Port 8000 is not the web port.
   - Video (RTSP) port: 554.
   - Username: usually `admin`.
   - Device password: the one set when the recorder was activated. Nothing shows while you type.
   - How many channels you expect: the number of cameras on the recorder.
   - Channel to play: a channel with a working camera.
   - Minutes of steady playback: 5.
5. The tool runs each step and prints the time, what it checks and the result:

   ```text
   [10:08:30] Step 4 of 11: The device accepts the password (one sign-in)
     PASS in 0.0 s. The device accepted the password.

   [10:08:30] Step 8 of 11: A first picture is decoded
     PASS in 0.4 s. 640x360 after 0.4 s.
   ```

   A failed step says what to do next for this brand:

   ```text
   [10:08:48] Step 4 of 4: The device accepts the password (one sign-in)
     FAIL after 0.1 s. device rejected credentials
     Next: Use the device password set at activation, not the Hik-Connect account password. ...
     The device refused the password. Sign-ins sent with it: 1. The run stops here. ...
   ```

6. When the steps are done, the tool asks you to check one thing in the app: open **Add device**,
   search the network and see whether the recorder appears. Answer `p` (pass), `f` (fail) or `n`
   (not run). Add a note if useful.
7. The tool saves the record and updates `summary.md`. The result is pass only when every step and
   check passed.

### The device steps

| Step | What it checks | It passes when |
|---|---|---|
| P2P service | P2P cases only: this computer has a P2P service profile. | A profile is loaded. Otherwise the case is recorded as not run. |
| The address answers | A connection to the web port, then the video port, within 3 s each. | Something answers. |
| Web port | The web port accepts a connection. EZVIZ and plain RTSP skip it. | The port is open. |
| Video port | The RTSP port accepts a connection. | The port is open. |
| Sign in | One sign-in with your password. | The device accepts it. A refusal ends the run. |
| Device identity | Kind, model and firmware. The serial number is kept only as a tag. | The device answers. |
| Channel list | The channels found against the number you expect. | The numbers match. |
| Stream description | The video port describes a stream to this account. | The description arrives. |
| First picture | Time to the first decoded picture, and its size. | A picture arrives within 15 s (25 s over P2P). |
| Steady playback | Pictures, gaps of 2 s or more, and reconnects over five minutes. | Pictures arrive with no gap and no reconnect. |
| Reconnect | Stops the video and opens it again. | A picture comes back. |
| Restart | Starts again from nothing: a new sign-in, the channel list and a picture. | The same channel count and a picture. |

A wrong channel count, unsteady playback or a failed reconnect does not stop the run, so you still
see the later steps. A closed video port does not stop Hikvision or Dahua, which sign in on the web
port. Any other failure stops the run. A refused password always stops it. The record notes how
many sign-ins the run sent.

## Walkthrough: case S1 on your EZVIZ or Hik-Connect account

S1 signs in to your existing app account and plays one of its cameras from anywhere. It needs no
developer registration, no VPN and no open port. No real account has proven this sign-in yet, so
your run is the evidence that decides whether the app may offer it. Read
[Vendor accounts](ACCOUNT_CONNECTORS.md) first. It says what the sign-in does and why the
vendor's terms are a decision for you as the account owner.

1. Sign in to the vendor's own app once with the same username and password. This rules out a wrong
   password before the vendor counts one.
2. Connect this computer to any network. To prove remote video, use a phone hotspot.
3. Start `vms-doctor`, type `S1` and pick EZVIZ or Hik-Connect. Type `yes` to sign in.
4. Type the account, the password (hidden) and the number of cameras the app shows.
5. Answer the vendor's checks. A one-time code arrives by email or phone. For an image check, the
   tool names a file to open. Press Enter without an answer to stop.
6. Pick a camera that is online. If its video is encrypted, which is the default on most EZVIZ
   cameras, type the verification code from its label. The tool sends that code nowhere. It only
   decrypts the picture on this computer.
7. Look at the signed-in devices in the vendor's app and answer the check.

| Step | It passes when |
|---|---|
| The vendor accepts the account | The sign-in succeeds, with your answers to the vendor's checks. |
| Camera list | The number of cameras matches what the app shows. |
| Renewal | The session is renewed without the password and lists the same cameras. |
| First picture, playback, reconnect | As in the [device steps](#the-device-steps), through the vendor's relay. |
| Sign out | The vendor no longer accepts the session. This step runs even when an earlier one failed. |

The tool sends the password once, and once more with each code, because the vendor asks for both
together. After a refusal it stops. If a step fails with an unexpected response, the console shows
the vendor's answer number, such as `code=1015`. Copy that number into the note. It holds nothing
private and it is what a fix needs.

The record keeps the service, its region, camera counts, times and results. It never holds the
account name, camera names, codes or the session.

## Case checklist

Device cases connect to the device. Guided cases run in the app. The tool shows each instruction
and the expected result, and records your answer and note. Account cases A1 to A10 count as passed
only once Hik-Connect, DMSS, EZVIZ and Imou Life each passed. EZVIZ and Hik-Connect have a sign-in
in the app once an administrator turns on its trial. DMSS and Imou Life have none yet, so record
them as not run.

| Case | What it tests | How | Expected result |
|---|---|---|---|
| H1 | Hikvision recorder on the local network, ONVIF off | Device | Recorder found, channel count matches, a picture shows, a restart works. |
| D1 | Dahua recorder on the local network without internet | Device | CGI and RTSP work, the channel list and a picture show. |
| D2 | Dahua by serial number from a cellular network | Device, P2P | A picture, five minutes of live video and a reconnect. Direct or relay noted if known. |
| E1 | EZVIZ with RTSP on, then off | Device | A picture while RTSP is on. With RTSP off the app explains it and never asks for a token. |
| E2 | EZVIZ with a faulty stream description | Device | The media failure is told apart from a sign-in failure. Diagnostics hold no address or code. |
| I1 | Imou by QR label and serial number from another network | Device, P2P | Safety code and a changed password are tested separately. A picture shows. |
| I2 | Imou on the local network through ONVIF or RTSP | Device | Live video without internet, or the model's limit written down. |
| G1 | Hikvision and EZVIZ through a branch gateway over HTTPS | Guided, each brand | Search works on the branch network and video plays from outside without VPN. |
| N1 | QR label outside the local network without a gateway | Guided | The reason and the next step show before any password is asked for. |
| N2 | Wrong password on a test device | Device | One sign-in, no automatic retry and no switch to another adapter. |
| N3 | Changed address, duplicate, cancel and double save | Guided | No password goes to a new address, no duplicate and no late result. |
| S1 | Existing EZVIZ or Hik-Connect account, signed in by this tool | Account, each service | Sign-in, the full camera list, a renewed session, a picture through the vendor's relay, a reconnect and a sign-out that ends the session. |
| A1 | Existing account without VPN or developer project | Guided, each account | Allowed devices show without any API key, API domain or token field. |
| A2 | Expired, cancelled or interrupted one-time code | Guided, each account | The site stays chosen, old requests are refused and no account is linked twice. |
| A3 | Second account, shared device and multichannel recorder | Guided, each account | The first account stays active, access stays separate and no channel goes missing. |
| A4 | Bulk import with offline, duplicate, partial failure and retry | Guided, each account | The summary is accurate and no camera is added twice. |
| A5 | Cloud list works but local video is out of reach | Guided, each account | The app offers a gateway or help for the device and shows no false live status. |
| A6 | Imou remote permission off, then turned on by the owner | Guided, each account | The app explains the permission and retries only when asked, without resending the password on its own. |
| A7 | Session ends, permission revoked, account unlinked or site access changed | Guided, each account | Linked sessions stop, streams without permission close, other connections stay. |
| A8 | Account linked on the web, then opened on the phone and remote desktop | Guided, each account | Access through the same gateway follows the VMS role without a new vendor login. |
| A9 | Phone camera refused, gallery picked or serial typed | Guided, each account | All three keep the site and no photo is stored on the server. |
| A10 | Two users sign in to a vendor at the same time | Guided, each account | Callbacks cannot be swapped and no secret appears in logs or caches. |

`vms-doctor checklist` prints the cases still open. A case status reads `open`, `last run fail`,
`passed` or, for cases that need every brand, which brands are still needed.

## Troubleshooting by brand

Every wrong password counts toward the device's lock, including tries in a browser or another app.
After one refusal, find the right password before you run again.

### Hikvision (also HiLook and HiWatch)

- Service: the web API (ISAPI) on the web port, 80 by default, and RTSP on 554. Port 8000 is the SDK
  port, not the web port. ONVIF is not needed.
- Password: the device password set at activation. It is not the Hik-Connect account password.
  There is no factory password. Activate the device first.
- Common refusals:
  - "Wrong username or password": check the password with whoever activated the device.
  - Unsupported sign-in: set web and RTSP authentication to digest under Configuration › System ›
    Security. No password is sent to a device that only offers basic sign-in.
  - HTTPS only: the tool uses plain HTTP. Turn on HTTP for the local network, or test HTTPS in the
    app, which can pin the certificate.
- Lockout: Hikvision blocks this computer's address after a few wrong passwords, often 5 or 7, for
  about 30 minutes. Other computers can still sign in. Wait for the lock to end before you try again.

### EZVIZ

- Service: local RTSP on 554. There is no web port. Turn RTSP on in the EZVIZ app: Profile ›
  Settings › LAN Live View, tap Start scanning, pick the camera, then Local service settings.
  Firmware updates can turn it off again. Turn off Video encryption (Image encryption on some
  models) under the camera's Privacy settings.
- Password: the verification code, 6 capital letters on the camera label. If you set an encryption
  password, use that. Cameras on an EZVIZ recorder use the recorder's password. The username is
  always `admin`, so the tool does not ask for it.
- Common refusals:
  - The video port is closed or silent: RTSP is off in the EZVIZ app.
  - "The verification code was rejected": check the label, or the encryption password you set.
  - Battery cameras and doorbells usually cannot stream on the local network.
- Lockout: EZVIZ documents none. Treat every wrong code as a try anyway.

### Dahua

- Service: CGI on the web port, 80 by default, and RTSP on 554. Turn CGI on under Network › Basic
  services. Ports 37777 and 37778 are SDK ports, not the web port.
- Password: the device password set at initialization. It is not the DMSS account password.
- Common refusals:
  - "This does not answer like a Dahua device, or CGI is off": turn on CGI, check the web port.
  - Access denied: use an admin account or one with live view rights.
  - Serial number cases need a P2P service profile on this computer. Without it the case is
    recorded as not run, not as a device failure.
- Lockout: Dahua locks the account after a few wrong passwords, usually 5, for every app that uses
  it. A locked Dahua account reads like a wrong password. Wait about 30 minutes before you try again.

### Imou

- Service: P2P by serial number with a P2P service profile, or ONVIF or RTSP on the local network if
  the model offers it. In case I2, pick ONVIF or Generic RTSP. For Generic RTSP the tool asks for
  the stream path, for example
  `/cam/realmonitor?channel=1&subtype=0` on many models. Check the camera's manual.
- Password: the device password. Older cameras use the safety code on the label until the password
  is changed in Imou Life. Case I1 tests both on their own.
- Common refusals:
  - Access denied: the owner opens Imou Life › Me › Settings › Account and Security › Third-Party
    Client Authorization and turns the camera on.
  - No local video: some models offer neither ONVIF nor RTSP. Write the model and that limit in the
    note of case I2.
- Lockout: treat every wrong password or safety code as a try toward a lock.

## Testing on a phone

`vms-doctor` runs on a computer. Phone cases run in the app on the phone, and you record the
results in `vms-doctor` as a guided case.

1. Set up the gateway with an HTTPS address. See [Remote access](REMOTE_ACCESS.md). A phone only
   allows camera access for label scanning on HTTPS.
2. For a cellular test, turn off Wi-Fi on the phone and do not use a VPN.
3. Open the gateway address on the phone and add it to the home screen if you test the phone app.
4. Follow each instruction the tool shows for the case. At the client question, pick "phone app"
   or "web". At the network question, pick "cellular" or the network you used.
5. Answer each check with `p`, `f` or `n` and add a short note.

## Collecting and sharing evidence

Each run writes two things to the evidence folder:

- `<time>-<case>.json`: the record of one run. It holds the commit of the build, the operating
  system and client, brand, model, firmware, method, network, channels found and expected, first
  picture time and size, the playback result, reconnect and restart results, the number of
  sign-ins, each step's result and problem, your answers and notes, and the result. A P2P case also
  records how far the connection got, whether it was direct or relayed, and lost packets. An S1 case
  records the video format, whether it was encrypted, and how the relay ended the stream.
- `summary.md`: the status of every case and one table row per run. Hardware runs and simulated
  runs are in separate tables.

A record has no field for a password, code, username, address, full serial number or stream link.
A serial number is stored only as a tag: a hash of the serial and a random salt kept in
`.device-salt` in the evidence folder. The same device gets the same tag in one folder, so runs can
be matched. Tags from different folders cannot be compared. Notes pass a filter that replaces
addresses, links, emails, long numbers and serial-like text, and the password and serial you used.
The tool shows "Saved as:" when it changed a note.

To share:

```sh
vms-doctor export
```

The export checks every file again with the same filter. It refuses, and writes nothing, if any
text still holds an address, a link, an email or a long number, if a record has an unknown field,
or if the folder holds a file the tool did not write. It names the file and the reason. Remove that
file or run the case again, then export again. A successful export writes one file to
`hardware-evidence/exports/`. It leaves the salt behind. Share that file.

Do not edit files in the evidence folder by hand.

## Do not commit credentials or evidence

- Never put a password, verification code, safety code or token into a note, a file name or a
  commit.
- Do not commit the evidence folder. `hardware-evidence/` is ignored by git in this repository. If
  you use `--folder`, pick a folder outside the repository.
- Share only the exported file, and only with people who should see your device models and results.
- Change test passwords after testing if anyone else watched you type them.
