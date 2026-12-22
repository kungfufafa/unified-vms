# Brand compatibility

What works with each brand, what the connection test checks, which ports and device settings each
brand needs, and what is still missing.

Legend:
- **Impl**: implemented and covered by unit tests against in-process mock devices.
- **Sim**: also passes an automated end-to-end test against `tools/vms-simulator`, through
  `vms-application` or the media pipeline. The simulator is a test fixture, not a device: an RTSP server with synthetic cameras and a mock
  Hikvision recorder with selected Dahua CGI responses. The fixture exercises specific
  responses. It cannot establish a camera firmware's lockout or access policy.
- **HW**: verified on real hardware.
- **Requires integration**: needs the EZVIZ Open Platform (cloud) with an AppKey and secret, which
  isn't configured. The app shows "requires EZVIZ Open Platform (cloud) integration, not configured".
- **Unsupported**: the app says why instead of trying.

No row is HW yet. Hardware evidence is required before pilot gate G1 (PRD §11). The checklist is in
[`VERIFICATION.md`](VERIFICATION.md#hardware-checklist).

## Easy Connect v2

| Brand | Account import | Local connection | Remote access |
|---|---|---|---|
| Hikvision, HiLook, HiWatch | Hik-Connect Personal, experimental, off until an administrator turns it on | SADP, ONVIF discovery, IP, ISAPI and RTSP | Site gateway, or the linked account (Sim) |
| Dahua | DMSS unavailable | ONVIF discovery or IP, CGI and RTSP | Site gateway or a provisioned legacy P2P host |
| EZVIZ | EZVIZ account, experimental, off until an administrator turns it on | IP and local RTSP when enabled | Site gateway, or the linked account (Sim) |
| Imou | Imou Life unavailable | ONVIF or RTSP if available on that model | Site gateway or a provisioned legacy P2P host |

[Account connectors](ACCOUNT_CONNECTORS.md) explains each account and its limits, and
[Open blockers](BLOCKERS.md) lists what is still needed. No real account has been tried. A gateway needs a reachable HTTPS address and a network route
to the camera. QR and serial entry never grant access or open ports. SADP may report
a longer identifier than the label. A known brand must also match. If a photo contains
different serial numbers, crop it to one device. Select an address yourself when there is no exact match.

### Cloud video through an account

EZVIZ and Hik-Connect cloud video comes from the vendor's relay (VTM). It is proven against a
synthetic relay only (`tools/vms-simulator/src/vtm.rs`), which was written apart from the client.

| Tested on loopback | Only a real camera and relay can prove |
|---|---|
| The stream request and one redirect with its stream key | The URL parameters the relay accepts |
| Refusals for an offline camera (6106) and a camera without a free session (6103) | Other result codes |
| MPEG-PS and RTP with H.264 and H.265 from GStreamer's encoders. MPEG-TS in unit tests | Which container and encryption layout each model uses |
| Encrypted video with the right, a wrong and a missing code | Whether encrypted video contains start codes |
| A relay that stalls or disconnects, keepalives, two players on one relay, lost data and malformed input | Long sessions on poor networks, and relays that encrypt their own channel |

The check that tells decrypted H.265 from noise is weak. A wrong code passes it about 6 times in
100, and the picture is then garbage instead of an error.

### Existing P2P installations

**Check before upgrading.** Earlier builds included a third-party client's Easy4IP
credentials. This build no longer includes them. It preserves your saved records and
device passwords. A standard installation cannot reconnect to a serial-only device
through that service. Set up a local connection or a site gateway first.

The experimental transport remains for hosts with their own authorized service profile.
The host reads it from the OS secret store at startup only with
`UVMS_ENABLE_LEGACY_P2P=1`. The service identity and device-info credential use
separate `unified-vms/auth/easy4ip-service` and `unified-vms/auth/easy4ip-info`
entries. `vms-doctor p2p-profile` stores an identity that Dahua or Imou issued to you, and
`vms-doctor p2p-profile --remove` deletes it. The wizard never requests those credentials.
The [P2P audit](P2P_AUDIT.md) lists what is implemented and what is unproven. The simulator checks the transport
on loopback. A previous build reached a DH-XVR1A08 relay and read device information.
That did not demonstrate live video or verify the current build on hardware.

For supported devices, the owner may need to enable **Me → Settings → Account and Security →
Third-Party Client Authorization** for that camera in Imou Life. See the
[Imou notice](https://www.imou.com/en/isrc/39). Network and password errors can also block video.

## Device functions

| Capability | Hikvision (ISAPI) | Dahua (CGI) | EZVIZ (local RTSP) | Generic RTSP |
|---|---|---|---|---|
| Add with a connection test (nothing saved until it passes) | Impl + Sim | Impl + Sim | Impl + Sim | Impl + Sim |
| Web API check | Impl + Sim (`/ISAPI/System/deviceInfo`) | Impl + Sim (`magicBox.cgi?action=getDeviceType`) | n/a (no local web API) | n/a |
| Live video check (RTSP OPTIONS and DESCRIBE) | Impl + Sim (main and sub of the first camera) | Impl + Sim (first named channel) | Impl + Sim (stream path search) | Impl + Sim (explicit paths) |
| Decoded preview before save | Sim | Sim, single camera | Sim | Sim |
| Check connection, edit connection, remove device | Impl; Sim for check and remove | Impl | Impl | Impl |
| Name, model, firmware, serial, kind | Impl + Sim (the simulator reports no serial) | Impl | None: an IP camera named by you | None |
| Camera list | Impl + Sim for NVRs (`InputProxy/channels`); Impl for DVRs and cameras | Impl (`ChannelTitle`) | Channel 1 | Channel 1, path set by hand |
| Live main and sub stream | Impl + Sim (`/Streaming/Channels/{N}01`, `{N}02`) | Impl (`/cam/realmonitor?channel=N&subtype=0`, `1`) | Impl + Sim (paths found by the check) | Impl + Sim (paths set per camera) |
| Sub stream off: cameras use the main stream | Impl | Impl | Impl | n/a |
| HTTP sign-in | Impl + Sim: Digest MD5 and MD5-sess (RFC 2617); the simulator offers MD5 with qop=auth only | Impl: same | n/a | n/a |
| RTSP sign-in | Impl + Sim: Digest MD5 in the form GStreamer's rtspsrc 1.28 sends (RFC 2069) | Impl: same | Impl + Sim: same | Impl + Sim |
| SHA-256 digest, Basic-only RTSP, Basic over plain HTTP | Unsupported: the check stops before any password is sent | Unsupported: same | Unsupported: same | No check |
| Lockout awareness | Impl: one try per request; reads `lockStatus`, `unlockTime` and `retryLoginTime` from the 401 body | Impl: one try per request; a lock isn't recognized yet | Impl: one try per path | n/a |
| Lockout guard for live view, playback, clip export and recording search | Impl + Sim: one stream at a time checks the password; once refused, it isn't sent to the device again until it changes or a check passes; a camera, recording or search the account may not use fails alone; a device that offers only Basic gets no password (see [Lockouts](#lockouts)) | Impl: same | Impl + Sim: same (no search) | Impl + Sim: same (no search) |
| Wrong brand detection | Impl: a Dahua realm (`Login to …`) is caught before the password is sent | None | None | None |
| Recording search | Impl + Sim (`POST /ISAPI/ContentMgmt/search`, at most 20 pages of 100; the simulator returns one page) | Impl (`mediaFileFind.cgi`, at most 50 pages of 100, finder always destroyed) | Requires integration | Unsupported |
| Timeline playback | Impl + Sim (`/Streaming/tracks/{N}01?starttime=…&endtime=…`, UTC; the simulator ignores the times) | Impl (`/cam/playback`, device-local time) | Requires integration | Unsupported |
| MP4 clip export | Impl + Sim | Impl | Requires integration | Unsupported |
| Device clock offset | Impl + Sim (`/ISAPI/System/time`) | Impl (`global.cgi?action=getCurrentTime`) | Not available | Not available |
| PTZ | Impl, not tried on a device: a pad on the tile sends short moves (`PUT /ISAPI/PTZCtrl/channels/{N}/continuous`, then zeros to stop) | Impl, not tried on a device (`ptz.cgi?action=start` then `action=stop` with the same code), also over P2P. An Imou camera has no `ptz.cgi`: it is moved by remote call (`ptz.start`, `ptz.stop` over DHIP on its web port). Tried on one Imou pan and tilt camera: it reported pan or tilt and took the moves | Requires integration | Unsupported |
| Device restart | Impl, not tried on a device (`PUT /ISAPI/System/reboot`) | Impl, not tried on a device (`magicBox.cgi?action=reboot`), also over P2P | Not available | Not available |
| Pause and resume in playback | Impl: the pipeline pauses and the device is asked to hold the stream; not tried on a device | Impl: same | Requires integration | Unsupported |
| Sound in live view | Impl: one tile at a time, when the stream carries audio; not tried on a device | Impl: same | Impl: same | Impl: same |
| Snapshot of a tile | Impl: the frame as the tile plays it, saved as JPEG | Impl | Impl | Impl |
| Events | Impl: the Events page lists motion, alarm and event recordings found by recording search | Impl: same | Requires integration | Unsupported |
| Live alarms | Impl, not tried on a device: switched on from the Events page, one open `GET /ISAPI/Event/notification/alertStream` per device; motion, line crossing, intrusion, alarm input, covered camera and video loss show as a banner and in a list | Impl, not tried on a device (`eventManager.cgi?action=attach`, sign of life every 5 s); not over P2P | Requires integration | Unsupported |
| Set device clock | Impl, not tried on a device: `PUT /ISAPI/System/time` with `timeMode manual`, keeping the time zone, so the device stops following its NTP server | Impl, not tried on a device (`global.cgi?action=setCurrentTime`), also over P2P | Not available | Not available |
| Playback speed and step | Impl, not tried on a device: ½×, 1×, 2×, 4× by a rate seek (a device may refuse, the app says so); Step plays a quarter second while paused, not exactly one frame | Impl: same | Requires integration | Impl: same |
| Play one time on all cameras | Impl: every tile of the view plays the same time; each tile then runs on its own clock, with no resync | Impl: same | Requires integration | Impl: same |
| Main stream and digital zoom per tile | Impl: HD/SD switch and 2×/4× zoom of the picture as received | Impl | Impl | Impl |
| Talk to a device | Impl, not tried on a device: a Talk button on the tile sends this computer's microphone as G.711 for at most 2 minutes (`TwoWayAudio/channels/{id}/open`, `audioData`, `close`). It is the device's own audio output: on a recorder, the recorder's speaker. Plain HTTP only | Impl, not tried on a device (`audio.cgi?action=postAudio`, G.711A); plain HTTP only, not over P2P. An Imou camera is talked to over P2P on its video port (ONVIF audio backchannel, G.711 as RTP). Tried on one Imou camera: the line opened and the talk was heard at the camera; the camera closes a second line asked for while one is open | Requires integration | Unsupported |
| HTTPS | Certificate validation and explicit pinning | Same | n/a | n/a |
| LAN discovery | Impl, not tried on a device: answers to the SADP search (UDP 37020) and to ONVIF WS-Discovery (UDP 3702) | Impl, not tried on a device: ONVIF WS-Discovery only, so ONVIF must be on; no ConfigTool search | ONVIF WS-Discovery when the camera answers it | Found, but the brand has to be picked by hand |
| Setup file (export and import, with passwords) | Impl + Sim | Impl | Impl | Impl |

## What the connection test checks
**Connect** in the add and edit dialogs runs `AppService::test_device`. It writes nothing except a
`device.test` audit row (`vendor=… host=… result=ok` or the problem code). **Check connection** on a
saved device runs the same test with the saved password (`probe_device`) and also saves what it
found: new cameras, model, firmware, clock offset and capabilities. It never removes cameras.

Easy Connect can then decode one frame from a selected channel. A successful RTSP
description or a readable QR label alone does not prove playback. The preview audit
records the channel index and outcome. Closing a preview releases its temporary stream.
ONVIF was tested against a simulator with an unavailable first source and a working
second source. The browser also rendered live H.264 from the loopback gateway.

Hikvision and Dahua:
1. Every HTTP request goes out first without a password. The device's challenge decides how to sign
   in.
2. Before any password is sent, the test stops on a Hikvision 401 body that reports a lock, on a Dahua
   realm (`Login to …`) when Hikvision was chosen, on Digest that offers only SHA-256 or `auth-int`,
   and on Basic over plain HTTP. Redirects are never followed.
3. A request carries the password at most once. A rejection is never retried.
4. The first call must work: `GET /ISAPI/System/deviceInfo` (Hikvision) or
   `GET /cgi-bin/magicBox.cgi?action=getDeviceType` (Dahua).
5. Optional calls follow: camera list, clock, recordings, PTZ and, on Dahua, version, serial, name and
   device class. The first one refused for the account (401 or 403) adds the warning "This account
   can't see everything on the device. Use an admin account for full access" and stops the rest. After
   a 401, no other request carries the password, the video check included. A lock reported on any call
   ends the test.
6. The live video check: one TCP connection to the video port, OPTIONS without a password, then
   DESCRIBE of the first camera's main stream and then its sub stream. Digest is answered the way
   GStreamer's rtspsrc 1.28 answers it, so a passed check means live view can sign in. A recorder
   without cameras gets no video check.

EZVIZ has no local web API. Its test is the stream path search described below.

Each HTTP request and the whole video check have 8 seconds (`DEFAULT_HTTP_TIMEOUT`).

For Hikvision and Dahua, problems on the video port don't fail the test. They become warnings on the
Review step:

| Video check result | Warning |
|---|---|
| Port refused | "Video port {p} refused the connection. Live video won't work until the RTSP port is right" |
| No answer | "Video port {p} didn't answer. If the device is reached through a router, forward that port too" |
| Password rejected, account locked or 403 | "This account can't watch live video. Give it live view permission on the device, or use an admin account" |
| Basic only, or Digest without MD5 | "Set RTSP authentication to digest on the device" |
| 453 or 503 | "The device is busy. It may have reached its limit of video connections" |
| Sub stream not found (Hikvision) | "The sub stream is off. Cameras use the main stream" |
| Sub stream not found (Dahua) | "The sub stream is off. Cameras use the main stream. Turn on Extra stream 1 on the device" |
| Main stream not found | None: an empty recorder channel |
| Anything else | "Live video couldn't be checked: {detail}" |

When the video check rejected the password, couldn't sign in or couldn't reach the video port, the
Review step turns off "Show the cameras on screen" and says why. After **Edit connection**, the same
result stops the device's tiles with "Live video didn't pass the check", except that when only the
checked camera refused the account, the tiles that were showing video keep playing.

## What the app says when the test fails
| Device answer | Title |
|---|---|
| No answer, no route or timeout | "Can't reach {host}" |
| Name lookup fails | "Can't find {host}" |
| Web port refuses the connection | "{host} refused the connection on port {http_port}" |
| TLS fails | "Couldn't set up HTTPS with the device" |
| 401 after the password (Hikvision, Dahua) | "Wrong username or password", plus "{n} tries left before the device blocks this computer." when Hikvision says how many |
| 401 after the code (EZVIZ) | "The verification code was rejected" |
| Hikvision 401 body with `lockStatus` lock | "The device has blocked this computer", with the minutes from `unlockTime` |
| 403 | "This account isn't allowed to do that" |
| 404, 501, a Hikvision 403 with `subStatusCode` notSupport or invalidOperation, or an answer that isn't HTTP | "This doesn't look like a Hikvision device" or "This doesn't look like a Dahua device, or CGI is off" |
| Dahua realm when Hikvision was chosen | "This looks like a Dahua device" |
| Redirect | "The device only accepts HTTPS" |
| A sign-in method the app can't answer | "The device asks for a sign-in method this app doesn't support" |
| Video port refuses the connection (EZVIZ) | "Local video (RTSP) is off" |
| Video port connects but doesn't answer (EZVIZ) | "The video port didn't answer" |
| An answer that isn't RTSP (EZVIZ) | "The camera didn't answer as expected" |
| No stream path found (EZVIZ) | "No local video stream found" |
| 453 or 503 (EZVIZ) | "The device is busy" |
| Check connection on a device without a saved password | "No saved password for this device" |
| The OS password store fails | "Can't use this computer's password store" |

Each title comes with help text and a details line. The details line is redacted and never holds a
password.

## Ports and device settings

### Hikvision (also HiLook and HiWatch)
- Address: the IP address shown in SADP or in the device's network settings. Factory default
  192.168.1.64.
- Username: usually `admin`. Password: the one set when the device was activated.
- Web port (HTTP) 80, or 443 with **Use HTTPS**. Port 8000 is the SDK port, not the web port.
- Video port (RTSP) 554.
- On the device:
  - It must be activated. There is no factory password.
  - Web and RTSP authentication: digest. Where the firmware offers a digest algorithm, choose MD5.
  - If the device redirects to HTTPS, enable **Use HTTPS** and verify its certificate.
  - Use the admin account, or an account with remote live view (and playback for recordings).
- Add the recorder, not each camera behind it. Its cameras come with it.

### Dahua
- Address: the IP address shown in ConfigTool or in the device's network settings. Factory default
  192.168.1.108.
- Username and the password set when the device was initialized.
- Web port (HTTP) 80, or 443 with **Use HTTPS**. Ports 37777 and 37778 are Dahua's SDK ports, not the
  web port.
- Video port (RTSP) 554.
- On the device:
  - It must be initialized.
  - CGI must be on, under Network › Basic services.
  - Extra stream 1 must be on for the sub stream. Without it the cameras use the main stream.
  - Use an admin account, or one with live view rights.

### EZVIZ
- Address: the IP address shown in SADP or in your router's device list. Reserve it in the router so
  it doesn't change.
- Username: always `admin`; the app fills it in. Password: the verification code, 6 capital letters
  on the camera label. If you set an encryption password, use that. Cameras connected to an EZVIZ
  recorder use the recorder's password.
- Video port (RTSP) 554. There is no web port: the app stores the video port as the device's web port
  too.
- In the EZVIZ app:
  1. Put the camera on the same network as this computer.
  2. Go to Profile › Settings › LAN Live View and tap Start scanning. Pick the camera, open its
     settings › Local service settings and turn on RTSP. Firmware updates can turn it off again.
  3. In the camera's settings › Privacy settings, turn off Video encryption (Image encryption on some
     models).
- Battery cameras and doorbells usually can't stream on the local network.
- Live view only. Recordings on the camera's memory card or in the cloud need the EZVIZ Open Platform.

### Generic RTSP

Use **Manual connection** for a known stream. Desktop accepts an RTSP URL without
embedded credentials. Web accepts a hostname, main path and optional substream path.
Use the separate username and password fields. A generic stream does not enumerate
the other channels on a recorder.

### HTTPS

If a device uses a private or self-signed certificate, choose **Inspect HTTPS
certificate** in desktop setup or the classic web form. Confirm the SHA-256
fingerprint with the administrator through a trusted channel before accepting it.
Pins apply to the host and port. Stop on an unexpected change. Confirm the replacement
independently before resetting a pin. A device pin does not establish trust in the gateway.

## EZVIZ stream path search
- One RTSP connection with one 8-second deadline.
- Main stream paths, in order: the saved path (on Check connection), then `/ch1/main`,
  `/Streaming/Channels/101` and `/h264/ch1/main/av_stream`.
- Sub stream paths, in order: the saved sub path, the sub path that pairs with the main path found,
  then `/ch1/sub`, `/Streaming/Channels/102` and `/h264/ch1/sub/av_stream`.
- The search moves on only when the camera says a path doesn't exist (400, 404, 451 or 454). Anything
  else stops it: a refused port, no answer, a rejected code or a sign-in method the app can't answer.
- The code goes out at most once per path. If the camera rejects it before it ever worked, nothing
  more is sent. After the code worked once, a refusal for another path counts as "not found" for that
  path.
- No main path found: "No local video stream found". No sub path found: the camera uses the main
  stream, with the warning "The sub stream is off. The camera uses the main stream".
- The paths found are saved with the camera. Cameras without saved paths use
  `/h264/ch1/main/av_stream` and `/h264/ch1/sub/av_stream`.
- Not checked on hardware: whether EZVIZ answers 401 or 404 for a path it doesn't have, and whether
  such answers count toward any lockout. One check can ask several paths, each at most once.

## Lockouts
- Hikvision blocks this computer's IP address after a few wrong passwords. The number of tries and the
  lock time are device settings (Illegal login lock). Defaults differ by model and firmware; 5 or 7
  tries and 30 minutes are common. Wrong tries in the device's web page from this computer count too.
  Other computers can still sign in.
- Dahua locks the account after a few wrong passwords (usually 5), for every app and recorder that
  uses it. The app can't yet tell a locked Dahua account from a wrong password: both show "Wrong
  username or password".
- EZVIZ documents no lockout.

What the app does: a connection test sends the password at most once per request and never retries
it, and it stops before sending it when Hikvision reports a lock, the device asks for a sign-in
method the app can't answer, or the brand is wrong. After a rejection, **Connect** stays off until
the username or password changes, and the dialog counts the wrong passwords this computer sent to
that address and username while the app runs ("{n} wrong passwords from this computer", then a
lockout line). A saved password is only sent to the address it was saved for. Once a device refuses
the saved password or reports a lock, live view, playback, clip export and recording search stop
sending it to that device, also across sign-outs, until it is typed again in **Edit connection** or,
after a lock, a **Check connection** passes. A password changed on the device usually reaches it
once or twice before that. Restarting the app forgets the hold: the next start sends the saved
password once more. A device that offers only Basic sign-in gets no password. How this works:
[ADR 0002](adr/0002-live-media-pipeline.md#sign-in-guard).

| A tile or the recordings panel says | What it means | What to do |
|---|---|---|
| "Wrong username or password · Use Edit connection to change it" (EZVIZ: "The verification code was rejected · …") | The device refused the saved password, and the app stopped sending it there | Find out the device's current password and type it in **Edit connection** (**Check connection** opens it). Each wrong password you try uses one of the device's tries. If you're sure the saved password is right, the device may have locked this computer or the account (a Dahua lock, or a lock only video met, reads like this): wait about 30 minutes, then type it again |
| "The device has blocked this computer" | Hikvision reported a lock to a check or a search | Wait until the lock ends (**Check connection** shows the minutes left), then click **Check connection**: the cameras play again |
| "This account isn't allowed to do that" on some cameras (EZVIZ: "No local video stream found") | The device takes the password but won't show this account that camera or recording; the other cameras keep playing | Give the account live view (or playback) of the camera on the device, or use an admin account. Then click **Check connection** and open the camera again |
| "Search failed: the account may not search this camera's recordings" | The same for a recording search; nothing is held back | Give the account playback of the camera on the device |
| "The device asks for a sign-in method this app doesn't support" | The video port offers only Basic sign-in; no password was sent | Set RTSP authentication to digest on the device, then click **Check connection** |
| "Live video didn't pass the check" | An edit's live video check failed, so the tiles stopped instead of sending the password again. When only the checked camera refused the account, the tiles that were showing video keep playing | Fix what the check reported, then click **Check connection**: the tiles open again once its live video check passes |

Operators can't check or edit devices: their tiles say "· Ask an administrator to update it", and a
lock stays held back until an administrator checks the device or the app restarts. After you change a
password on a device, update it in the app with **Edit connection** right away.

Not covered: GStreamer adds the password to a request after the app's last look at it. A device that
accepts Digest and asks for Basic later in the same stream (in practice, someone tampering with the
network) would get the password once in clear text.

## Known gaps
These are follow-ups, not part of the current release:
- SHA-256 digest sign-in.
- LAN discovery by Dahua's own search (ConfigTool), for devices with ONVIF switched off.
- Talk: only G.711 devices, no echo cancelling (sound in live view of the same camera can feed back),
  and not over HTTPS or P2P.
- Live alarms: no notification from the operating system (only inside the app window), the watch is
  switched on per sign-in and isn't remembered, and devices added while it runs are watched after it
  is switched off and on again.
- Exact single-frame step and frame-accurate sync between cameras in playback.
- Hikvision hybrid DVRs that number IP channels from 33: IP cameras whose numbers collide with analog
  inputs aren't shown ("Some IP cameras on this recorder can't be shown yet").
- Dahua: empty `ChannelTitle` slots are listed as cameras named "Channel N".
- EZVIZ recorders and multi-lens cameras: only channel 1 is used.

## Notes
- All storage and UI calculations use UTC half-open ranges `[start, end)`. When a Hikvision or Dahua
  device is added or checked, the app reads its clock and keeps the offset from this computer's clock.
- Hikvision search and playback times are sent as UTC (`…Z`), moved by that offset. Whether firmware
  reads them as UTC or as local time is not verified on hardware.
- Dahua search and playback times are sent as the device's local wall-clock time, worked out from the
  same clock reading.
- EZVIZ recordings live on the camera's memory card or in the EZVIZ cloud. They are only reachable
  through the EZVIZ Open Platform API, which needs an AppKey and secret that aren't configured. The
  app says so instead of offering search.
