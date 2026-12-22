# Verification log

Evidence uses the levels of [`COMPATIBILITY.md`](COMPATIBILITY.md): **Impl** (unit tests against
in-process mock devices), **Sim** (automated tests against `tools/vms-simulator`) and **HW** (real
hardware). Nothing has been verified on real hardware yet. Pilot gate G1 (PRD §11) needs the hardware
checklist below.

## Easy Connect v2

See the [execution record](EASY_CONNECT_PROGRESS.md) for the exact baseline, test
counts, vendor evidence and remaining checks. Run `cargo test --locked --workspace`
with GStreamer available. To repeat the focused checks run
`cargo test --locked --workspace -- easy_connect remote_desktop_uses_gateway an_ezviz_camera`.
The simulator serves loopback video, recorder metadata and management requests.
These tests decode a frame before saving. They exercise the selected channel,
including a second ONVIF source while the first is unavailable, check isolation
between sessions, cancel a pending device, import once and read saved video.
Synthetic P2P tests cover protocol behavior and listener cleanup. The [P2P audit](P2P_AUDIT.md)
lists each function with its test. Live service
checks require separate authorization and a [provisioned host](COMPATIBILITY.md#existing-p2p-installations).
The opt-in applies to the ignored hardware tests too. Run one hardware scenario
at a time. Some tests move a camera or use its speaker. Keep the relevant device
and owner present. The transport trace reports packet counters and lengths only.

To run every browser and desktop check in one command, use `npm run e2e` in
`apps/gateway/web`. It starts its own simulators, runs Chrome, Edge and WebKit headless with
desktop and phone layouts, then the GPUI cases and the real window. The report in
`e2e/report/summary.md` labels every row as headless, emulation or real window. The same browser tests also run in
Android's own Chrome on a running Android emulator, labelled virtual phone. See
[the end-to-end guide](../apps/gateway/web/e2e/README.md) for setup and for what it does not prove.

To test your own cameras, recorders and accounts, use `vms-doctor`. See
[Hardware validation](HARDWARE_VALIDATION.md).

For the client tests, run `npm ci` and `npm run build` in `apps/gateway/web`.
The build runs TypeScript and the Node test suite and regenerates the embedded
assets. Rebuild the gateway before testing a browser. On desktop run
`cargo test --locked -p unified-vms --bin unified-vms -- qa_tests::` to exercise
headless GPUI windows, including the keyboard workflow for a synthetic account.

Run `cargo test --locked --workspace -- cancelled_probe easy_connect_cancelled_attempt easy_connect_test_answer_lost`
to check cancellation. The HTTP and RTSP fixtures hold a sign-in challenge while
the operator stops a test. Check that the device receives no credentials after
Stop, the old ticket cannot preview or save, and a later test can complete.
On the browser, repeat with **Stop testing** during a slow response, then close
the tab during another test. Verify that the cancel request carries only the
attempt ID while the ticket is unknown. With a disconnected network the gateway
must expire abandoned results. Never record cookies or tickets in evidence.
Run `cargo test --locked -p unified-vms --bin unified-vms -- qa_account_lists_stay_separate easy_connect_account_challenges`
to check two sites and the four provider fixtures on desktop. The first test starts
with no sites and creates both from the wizard. The second uses a gateway on
loopback and checks that another authorized session can open a linked camera
list but cannot use the original session's one-time code.
On Windows repeat with `cargo test --locked -p unified-vms --bin unified-vms -- qa_tests:: site_default_survives --test-threads=1`.
This also checks the new-site time zone after the first window thread exits.
Run `cargo test --locked -p vms-media -- camera::tests` to check aspect ratio and
camera source release with GStreamer test video.

The same lab can be used by hand. It is available only in the desktop test binary via
`cargo test --locked -p unified-vms --bin unified-vms -- --ignored --exact gateway::tests::easy_connect_browser_lab --nocapture`.
It prints one JSON line with its addresses and synthetic sign-ins.
Use a new local test identity and the synthetic providers in the test fixture.
Never enter a real vendor login. The production gateway has no simulated provider.

For A9, open the lab on `127.0.0.1` in a fresh Chromium tab. Choose **Scan a QR
code**, select or create a site and choose **Hikvision**. Run
[`qrScanner.browser.js`](../apps/gateway/web/qrScanner.browser.js) as a DevTools
snippet in that tab. The script supplies a canvas stream and controls when the
camera and QR detector answer. It returns six passing cases or throws on the
first failure. Check the real decoder separately with a synthetic QR image.
After a denial, **Choose a photo** and typing the serial should still work.
Confirm the chosen site survives and no image or full serial is stored in the tab.

For A10, run `cargo test --locked -p vms-application --lib a10_`. The tests
hold a vendor response or a credential write until the same operator has signed
out and back in. The old login must not create a link, import cameras or trigger
a second vendor call after a stale list. An already rotated credential belongs
to the shared account. The new login must still be able to sync it.

Use this lab to repeat the mobile recovery checks at 375 × 667. Pick two allowed
cameras, scroll the list and reload the same tab. Confirm both selections and the
scroll position return. Verify that restricted cameras remain unavailable. Check
that tab storage contains no sign-in data, codes, stream URLs or connection tickets.
Test a two-channel recorder, change the password while the picture loads and confirm
the old preview cannot be saved. Repeat after changing the address and port. Check
that the gateway rejects a save without a picture unless the operator explicitly
accepts unverified video. Save inventory on an empty wall, reload the tab and check
that no new video request starts until you select **Show new cameras**. Add a camera
while two others are playing. Both should continue until you choose another view.
Try a photo of two different vendor labels. It must ask
for a crop. Run the [field checks](EASY_CONNECT_PROGRESS.md#remaining-field-checks)
separately from the simulated scenarios.

On an authorized installation, record the model, firmware, region, client and
network for each run. Verify the discovery network shown by the wizard. Test a
wrong password once, stop on rejection and check the device sign-in history.
Choose a working channel, verify a moving picture after save, restart and
reconnect after a network interruption. Repeat through a trusted HTTPS site
gateway from a cellular network. Test camera permission denial, a photo from
the gallery, cancel and resume on Android Chrome and iOS Safari. Check the
catalog and host credential store after cancellation. Redact label images,
account details, serials, codes and signed links from evidence. Real account
validation requires a permitted login mechanism and consent for each vendor.

## Offline 16-tile decode benchmark (Sim)

See [16-tile decode benchmark](DECODE_BENCHMARK.md) for setup, run instructions and sample
results. This isolates decoder and frame delivery costs; it does not test desktop rendering.

## Gateway desktop client (Sim)

`cargo test -p unified-vms gateway::tests` starts a real gateway on a loopback port and
a simulated Hikvision recorder. It exercises desktop sign-in, scoped catalog visibility,
server-side denials, and decoded live and recording playback from the gateway. For a manual
check, set `UVMS_GATEWAY_URL` per the README and sign in with both an administrator and a
limited operator. Confirm that the operator's visible cameras and enabled controls match the
configured grants, then unset the variable and sign in to the separate standalone workspace.

## Gateway HTTPS, RTSP, and mobile Web Push

Ran the gateway with `--secure-cookies` behind a local HTTPS reverse proxy in the Linux VM.
HTTPS login returned a Secure cookie. The gateway returned HTTP 200 for live MJPEG and JPEG
snapshots from both `rtsp://demo.kerberos.io:8554/stream` (public H.264) and a local MediaMTX
stream fed by FFmpeg. The verification client checked the JPEG markers for both responses.

In Chrome with a mobile-width viewport, started alarm watching and enabled Push notifications.
The mock Hikvision recorder connected and emitted alarms. Chrome received the encrypted push
via FCM and displayed a system notification; the mobile panel showed the alarm row and toast.
VM evidence: `/home/ubuntu/evidence/mobile-alarm-controls.png`, `mobile-alarm-toast.png`,
`chrome-received-notification.png`, `https-public-final.log`, and `https-mediamtx-final.log`
(all in the same evidence directory). This was not a physical mobile device or recorder test.

## Automated tests (spec v2)
Run on 2026-12-07 on macOS 27.2 (arm64) with rustc 1.99.1 and GStreamer 1.28.9 from Homebrew:

```
cargo test --offline --workspace
```

All 477 tests passed (476 unit/integration and 1 doc-test). CI runs `cargo test --workspace --exclude unified-vms` on Linux and
`cargo test -p vms-security -p vms-media -p vms-vendors -p unified-vms` on Windows.

| Crate | Tests | What they prove |
|---|---|---|
| vms-domain | 39 | Problem codes are stable; errors map to problems; names reject control, bidi and zero-width characters; hosts are at most 253 characters; RTSP paths reject whitespace, control characters and credentials; camera numbers are 1 to 512; time zones accept IANA names and WIB, WITA, WIT; half-open time ranges, seek and timeline; RBAC; layout and group checks; reconnect backoff |
| vms-vendors | 97 | HTTP: the first request carries no password, a password goes out at most once, a reported lock and a Dahua realm stop before the password, SHA-256 and Basic over HTTP send nothing, digest is chosen after a Basic challenge, statuses and transport errors are classified (name lookup failures on every OS; Windows codes only on Windows). RTSP: OPTIONS then DESCRIBE on one connection, digest byte for byte like rtspsrc, one try per path, stale nonce, status table, one deadline for silent and slow devices, malformed answers and unsafe paths refused. Hikvision: identity, NVR and DVR camera lists, low-privilege warning, a lock on a later call ends the probe, sub stream off, empty recorder, the checked main stream reported once it was described after a challenge, the sign-in for searches reads device information with the password at most once. Dahua: device class, Extra stream off, a wrong password costs one attempt, CGI off, the sign-in for searches reads the device type with the password at most once, and a refused or failed search skips `close`/`destroy` cleanup. EZVIZ: path search over one connection, a rejected code stops at once, transport failures end the search, saved paths first and replaced when gone, the main path found reported. Device text cleaned; implausible clocks dropped |
| vms-security | 30 | Setup file: round trip, wrong passphrase, every header byte authenticated, tampered ciphertext or tag, truncation, Argon2 caps checked before allocation, a fresh salt and nonce per file, export parameters, canonical passphrase, generated passphrase format, passphrase rules. Password hashes outside the caps refused without running Argon2; the password store check; passphrases redacted |
| vms-storage | 46 | Transactions commit or roll back as a whole; constraint failures told apart; the audit log is append-only and its chain verifies (including 1 doc-test); migration v3 preserves existing layouts and slots while allowing 4×4 (16-tile) layouts. Import: a setup moves to an empty database row for row; a taken site name gets "(2)" or merges; a device at an address in use is skipped; a saved password stays only while the address stays; a credential reference in the file is never used; existing accounts stay as they are; global grants dropped; "Last view" never touched; a stale plan refused; a first-run import refused once an account exists; a failed import leaves nothing behind |
| vms-application | 62 | A connection test saves nothing but its audit row; a saved password is only sent to its own address; adding saves the site, device, cameras and password together and undoes all of it on failure; an update keeps, replaces or removes the password; removal survives a failing password store. A password a check saw refused stays off searches (nothing is sent) until a check passes; `search_recordings_with_attempts` marks accepted searches and reports exact wrong-password attempts (`0`, `1`, or `2`); an edit lifts a refusal only with new connection values or a passing check, whatever its video sign-in found (the camera it checked refused, or Basic only). Export needs the account password and a passphrase, and the system owner for secrets; a first-run import of accounts needs an administrator from the file and signs it in; a signed-in import keeps saved passwords unless asked; a changed address drops the saved password; crafted files are refused without repeating what they hold; a store that forgets on restart takes no passwords; only whoever opened a file can import it; passwords, passphrases and hashes never reach the database, audit details or Debug output |
| vms-media | 73 | 61 unit tests and 12 against a scripted RTSP device (a local TCP server that answers as scripted and counts the requests carrying credentials). An RTSP 401 is an authentication failure; a 403 is a permanent access failure that refuses nothing; statuses count only in rtspsrc's own form; a test pattern plays; an unreachable source reconnects, then stops; sessions are isolated; Debug never prints credentials; `stop_in_background` signals stop without blocking. Guard: OPTIONS then DESCRIBE pass; a repeated credentialed request is cancelled and nothing follows it; a device that closes the connection after a challenge gets each method once more; Basic is cancelled before and after the stream description; nothing else is guarded after it; real requests are read for method and scheme. Breaker: one session checks the password while the others wait until they stop; a check held for 20 s is taken over by one waiting session; a session sees what was refused after it was let in; a rejection fails the others without signing in and stays until cleared; another password is another key; clearing lifts one device only; refusals from checks and searches count for video; sessions go at once on a proof only while it is fresh (10 s) and a session that got it runs; a stream is its path and query without the time range (and without Hikvision `/Streaming/tracks/` `name`/`size` clip params); a refusal on a stream that worked counts for the device, and a session on such a stream checks first; a refusal on a stream that never worked is re-proved on the stream that worked last (also one a connection check described), and the re-proof holds the check and decides every refusal before it (and a stopped rejection skips re-proof); other failures hand over to the next session. Pre-check: a Basic-only device is found without a password; Digest and open devices proceed; DESCRIBE goes again on a new connection when the device closed it, and without an answer the password stays back; a stopped pre-check opens no TCP socket; closing after a challenge is noticed; refused and silent ports and a stop end it. Scripted device: Basic-only devices send 0 credentialed requests; a camera the account may not open fails alone and sends the password once, also when opened 11 s after another camera; a 403 camera is an access problem; a device that closes the connection after each challenge reads the right password once and a wrong one once; a password changed while a camera plays reaches the device twice, and the sessions count both; one changed while a recording plays reaches it once over five clicks on the timeline (both Hikvision `name`/`size` and Dahua `/cam/playback`); 9 tiles with a wrong password, the link silent for 25 s, send it once; stopping 9 silent tiles via `stop_in_background` returns in microseconds; tiles stopped 20, 40 and 60 ms after the refusal still hold the password back |
| vms-recording | 3 | An MP4 export gets a SHA-256 sidecar; an unreachable source leaves no files; a refused password fails the export, and through a proxy that counts credentialed requests: one credentialed request, the next export doesn't connect, and the password is held back |
| vms-simulator | 18 | A Hikvision recorder (the mock) is tested, added and plays live video with the saved password, and checks again with the same cameras; an EZVIZ camera is found on its video port alone (`/ch1/main`, `/ch1/sub`); a wrong password costs one sign-in attempt; a saved password stays with its address and is deleted with its device; RTSP digest live view and rejection through `vms-media`; recording search and MP4 export from the mock (the replay ends after 3 s, so the test asserts the export takes under 10 s; it took about 4 s here); a setup file brings a recorder and its password to a new computer. Lockout (`lockout.rs`, 11 tests), through a proxy that counts credentialed requests: 9 tiles with a wrong password send it once in total and all end offline with an authentication failure within 1 s, a later tile doesn't connect, and after clearing one more try goes out; a 3×3 grid (9 tiles) with the right password opens and plays; a password changed on the device after the tiles closed reaches it once from 9 tiles; a password a connection check saw refused stays off the device; an edit that keeps a refused password keeps it off; a passing connection check lets video sign in again; a recorder whose video sign-in refuses camera 1 (401, then 403) while its web sign-in accepts the account: the test and Check connection pass with a warning and hold nothing back, camera 1 fails alone even when opened first, and camera 2 plays and its recordings can be searched; after a check that got the main stream described, a camera the account may not watch fails alone even when it opens first; a search the account may not run fails alone after one sign-in, holding nothing back, a passing search lets a restricted search fail alone without prior video proof, and a password changed on the device reaches it twice (`attempts=2`), then never again (`attempts=0`) |
| unified-vms (desktop) | 109 | The desktop rules outside the GUI. Addresses, ports, the SDK port warning, duplicates and Edit's save rule (the saved password stays only with the same connection). Wrong passwords counted per host and username, across sign-outs. Holding back after a refusal: a search's or an export's refusal counted accurately until a check passes; a lock and Basic held but not counted; only the device's own answer changes what is held, so a lock stays a lock, also on the device row after a check that couldn't reach the device. Check connection opens Edit after a refused password and checks a lock again; Save changes without a new password checks a locked device again; tiles of a locked device show the lock. A check that passes lifts the hold whatever its live video check found; it reopens refused tiles, and the tiles an edit's failed live check stopped when its own live check passed. An edit whose check found only the checked camera barred to the account reopens the tiles that showed video. A camera the account may not watch says so (EZVIZ: no local stream) and isn't tried again on the main stream. Checks after an import skip refused passwords and check locks. Fixed location grids: `grid_for_location` up to 4×4 (16 tiles), page clamping and `page_slots`, `locate_member`, `move_member`, `toggle_member` / `toggle_device_members`, cross-brand `camera_matches_filter`, and `is_locked` state. Dropping a `Tile` with a silent session returns without blocking the UI thread; `RecState::clear_results` keeps in-flight per-device search guards. In-app updater: SemVer parsing/ordering, release selection across `v0.*` prerelease tags while skipping `-rc` tags, `SHA256SUMS.txt` parsing, HTTPS + trusted-host URL validation, archive path-traversal rejection, `codesign` team ID parsing, platform install target classification, and `tiny_http` mock-server check, download, SHA-256 verification, mismatch, and cancellation. Copy for every problem and brand; setup file reading and atomic writes; text input offsets and masking; telemetry scrubbing |

## The simulator is a test fixture
`tools/vms-simulator` serves synthetic H.264 cameras over RTSP and, when `VMS_SIM_USER` and
`VMS_SIM_PASSWORD` are set, a mock Hikvision recorder (ISAPI) on 127.0.0.1. It is not part of the app
or its releases, and the app no longer offers a simulator site.

What it covers: the Hikvision NVR path (device information, camera list, clock, recording tracks,
search with two recordings and a gap), HTTP Digest MD5 with qop=auth, RTSP Digest through GStreamer's
RTSP server, live view, playback and MP4 export, and the EZVIZ path search on `/ch1/main`.

What it doesn't cover: lockouts, 403 answers, lock or retry bodies, other digest variants (SHA-256,
MD5-sess, no qop), Basic sign-in, HTTPS, DVR and camera branches, serial numbers, PTZ, paged search,
device clocks that aren't UTC, every Dahua path and the EZVIZ fallback paths. Its playback ignores the
requested time and plays the endless live main stream, unless a test sets `SimConfig.replay_secs`:
then a replay ends after that many seconds. Passing against it says nothing about real devices.

## Hardware checklist
Run these with real devices before pilot gate G1. Each case says what to do, what to record and what
the app should show. Results go in the table at the end.

How to record:
- Capture the traffic with Wireshark or `tcpdump` on this computer. HTTP and RTSP are plain text, so
  the capture shows every status, `WWW-Authenticate` header and body.
- Use a throwaway password on test devices and change it afterwards. A capture of a digest exchange
  lets anyone who has it guess the password offline.
- Don't use logs made with `RUST_LOG=trace` as evidence. At that level the HTTP library writes every
  request byte to the console, `Authorization` headers included.
- Note the brand, model, firmware version and date of each device.

### 1. Wrong password (Hikvision, Dahua)
- Do: click Connect once with a wrong password.
- Record: method, path and status of every request; every `WWW-Authenticate` header (realm, nonce,
  qop, algorithm); the 401 body (Hikvision: `retryLoginTime`, `lockStatus`, `unlockTime`); the
  device's failed-login count or log after the click.
- Expect: "Wrong username or password", with "{n} tries left before the device blocks this
  computer." when Hikvision reports tries. The device logs exactly one failed sign-in.

### 2. Wrong verification code (EZVIZ)
- Do: Connect once with a wrong code.
- Record: status and headers of OPTIONS and DESCRIBE.
- Expect: "The verification code was rejected". One DESCRIBE carries the code.

### 3. Locked computer (Hikvision)
- Do: enter wrong passwords in the device's web page from this computer until it blocks. Then
  Connect with the right password. With the device already added (right password saved), also
  search its recordings during the block, then open a camera; click **Check connection** during the
  block and again after it ended; and do the same signed in as an operator. During another block,
  unplug the device's network cable, click **Check connection**, plug it back in and open a camera.
- Record: the 401 body (`lockStatus`, `unlockTime`) before any password is sent; what RTSP answers
  while locked; how long the block lasts; whether another computer can still sign in; whether a
  capture shows a password during the block.
- Expect: "The device has blocked this computer" with the minutes left. If the device reports the
  lock in its first answer, no password is sent. During the block the row, the recordings panel and
  the tiles say "The device has blocked this computer"; **Check connection** checks again (it doesn't
  open **Edit connection**) and shows the minutes left. After the block, **Check connection** turns
  the row green, the tiles play again without opening the cameras by hand and **Search** works.
  An operator can't check a device: the cameras stay held back until an administrator checks the
  device or the app restarts. The check made while the cable was out says the device can't be
  reached; the camera opened after it, the row and the recordings panel still say "The device has
  blocked this computer", and **Check connection** checks again.

### 4. Locked account (Dahua)
- Do: enter wrong passwords in the device's web page until the account locks. Then Connect with the
  right password.
- Record: HTTP status, headers and body of every request (does anything say "locked"?); the RTSP
  answer for the same account; how long the lock lasts; whether a recorder that pulls this camera
  loses video.
- Expect today: "Wrong username or password", because the app can't recognize a Dahua lock yet. The
  capture shows what the app would need.

### 5. Empty recorder channel (Hikvision NVR, Dahua NVR)
- Do: leave one camera slot empty or unplug one camera, then Connect and add the recorder.
- Record: how the camera list shows the empty slot (Hikvision `InputProxy/channels`, Dahua
  `ChannelTitle`); the RTSP status when that channel's video is asked for (404, 454, 503 or
  something else; open its tile when it is listed).
- Expect: Hikvision lists only connected cameras; Dahua lists empty slots as "Channel N" (known gap). A
  recorder without any camera shows "This recorder has no cameras yet. Add them on the recorder, then
  use Check connection".

### 6. Unknown RTSP path
- Do: Connect to an EZVIZ model that lacks `/ch1/main`, and to a Hikvision camera with its sub
  stream turned off.
- Record: the status for paths the device doesn't have (EZVIZ `/ch1/main`, Hikvision
  `/Streaming/Channels/102`), before and after the password was accepted (401, 404 or 454), and
  whether those answers count as failed sign-ins on the device.
- Expect: EZVIZ moves on to the next path and saves the one that answers; when none answers, "No
  local video stream found". Hikvision shows the warning "The sub stream is off. Cameras use the main
  stream".

### 7. Low-privilege account (Hikvision, Dahua)
- Do: create a device account with live view only and Connect with it.
- Record: which endpoints answer 401 and which 403, and their bodies (Hikvision `subStatusCode`:
  `lowPrivilege`, `notSupport` or `invalidOperation`).
- Expect: the warning "This account can't see everything on the device. Use an admin account for full
  access". After a 403 the live video check still runs; after a 401 it doesn't.

### 8. Dahua with Extra stream 1 off
- Do: turn off Extra stream 1 for the first channel, then Connect.
- Record: the RTSP status of DESCRIBE for `/cam/realmonitor?channel=1&subtype=1`.
- Expect: the warning "The sub stream is off. Cameras use the main stream. Turn on Extra stream 1 on
  the device", and 4- and 9-tile grids play the main stream.

### 9. EZVIZ with video encryption on
- Do: turn on Video encryption (Image encryption on some models) in the EZVIZ app, then Connect and
  open the camera.
- Record: whether DESCRIBE succeeds, the SDP (codec lines), and what the tile shows.
- Expect: unknown. Record what happens so the app can say so.

### 10. A camera the account may not watch (Hikvision NVR, Dahua NVR)
- Do: give a device account live view on some cameras only (for example 1 to 4) and save the
  recorder with it. Open camera 1 and wait until it plays. Open a 2×2 grid with cameras 1, 2, 3 and
  5, then camera 5 alone in a 1×1 grid. Click **Check connection** and open camera 5 again. Then
  restart the app and open camera 5 before any other camera.
- Record: the RTSP answer to camera 5's DESCRIBE with the password (401 with a challenge, 403 or
  something else); how many credentialed DESCRIBE requests each open sends, per stream (sub stream
  in the grid, main stream alone), and those of the re-proof on a camera that played; the failed
  sign-ins the device logs per open, and whether they count toward its lock.
- Expect: camera 5 shows "Offline · This account isn't allowed to do that" and its sub stream isn't
  tried again on the main stream; cameras 1 to 3 keep playing, the device row doesn't turn red and
  **Search** works. After a 401, each stream of camera 5 gets the password once, plus at most one
  DESCRIBE of a camera that played, which the device accepts; then camera 5 fails at once until
  **Check connection** passes, and sends it once more when opened after that. After a 403 nothing
  is held back and each open sends it once.
  Known limit, after a 401: camera 5 opened right after the restart, before any camera played or a
  check ran, holds the password back from the whole device ("Wrong username or password") until the
  password is typed again in **Edit connection**.

### 11. A device that closes the connection after a challenge
- Do: find a device that closes the TCP connection after an RTSP 401 (some older DVRs and RTSP
  proxies do, with or without `Connection: close`). Open a camera with the right password. Then
  change the password on the device, keep the old one in the app and open the camera again.
- Record: whether the device closes the connection after each challenge; whether it accepts the
  request rtspsrc sends again on a new connection (or binds its nonce to the first connection); how
  many requests with credentials the capture shows and how many failed sign-ins the device logs for
  the old password.
- Expect: the right password plays; the old one ends with "Offline · Wrong username or password ·
  Use Edit connection to change it" and one failed sign-in on the device. If the right password is
  refused too, the device ties the nonce to the connection: note it.

### 12. A device that stays silent
- Do: open 9 cameras of one recorder, change the recorder's password on the device (not in the app),
  then cut the recorder off for more than a minute (unplug its network cable or block it in the
  router) and connect it again.
- Record: the DESCRIBE requests that carry the old password once the recorder answers again, and the
  failed sign-ins it logs.
- Expect: one, two at most (a tile whose sign-in hangs for 20 seconds is taken over by one other
  tile); every tile ends with "Offline · Wrong username or password · Use Edit connection to change
  it".

### Also worth recording
- Hikvision with forced HTTPS: the redirect status and `Location`. Expect "The device only accepts
  HTTPS".
- Hikvision with the digest algorithm set to SHA-256, and RTSP authentication set to Basic: the
  challenges. Expect "The device asks for a sign-in method this app doesn't support" with no password
  sent, and the warning "Set RTSP authentication to digest on the device".
- Dahua with CGI off: the status of `magicBox.cgi`. Expect "This doesn't look like a Dahua device, or
  CGI is off".
- A Dahua device added as Hikvision: the realm. Expect "This looks like a Dahua device".
- A Hikvision hybrid DVR with analog and IP cameras: the ids in both camera lists.
- Recording search and playback on Hikvision and Dahua: whether the times requested match the
  recordings shown, with the device's time zone set to something other than UTC.
- Many tiles from one device: when it answers 453 or 503. Expect "The device is busy".
- A password changed on the device but not in the app: restart the app, then open 4 or 9 of its
  cameras at once. Record how many DESCRIBE requests carry the old password and how many failed
  sign-ins the device logs. Expect one for the whole device; every tile shows "Offline · Wrong
  username or password · Use Edit connection to change it", the device row turns red and **Check
  connection** opens **Edit connection** (see [Lockouts](COMPATIBILITY.md#lockouts)). Without the
  restart, when other cameras of the device played earlier with the old password, expect two: the
  first refused camera's own sign-in and one DESCRIBE of a camera that played. Every tile shows the
  same, and **Edit connection** says "2 wrong passwords from this computer".
- The same with the tiles playing when the password changes, then a network drop or a device restart:
  expect one failed sign-in when the tiles reconnect, two at most when a sign-in hangs for 20 seconds
  (see case 12).
- An edit whose live video check fails (RTSP authentication set to Basic, say): the device's tiles
  stop with "Live video didn't pass the check". Fix the device and click **Check connection**:
  expect the tiles to play live again without opening the cameras by hand.
- An edit of a recorder saved with an account that may not watch camera 1 (the camera the check
  opens), with cameras 2 to 4 playing: change the password on the device and type the new one in
  **Edit connection**. Expect the warning "This account can't watch live video…", cameras 2 to 4 to
  play on, and a tile of camera 1 to stop with "Live video didn't pass the check".
- RTSP authentication set to Basic, a camera opened by hand: expect "Offline · The device asks for a
  sign-in method this app doesn't support" and no Authorization header in a capture. Then set it to
  digest and click **Check connection**: expect the row to turn green and the tile to play again
  without opening the camera by hand.
- After the refused tiles above, open **Edit connection** and try one more wrong password. Expect "2
  wrong passwords from this computer" and the lockout line, and the device's log to show 2 failed
  sign-ins.
- With the device's tiles refused, search its recordings and export a clip. Expect **Search** and
  clip export off with "Wrong username or password · Use Edit connection to change it" (operators:
  "· Ask an administrator to update it"), and no request with the old password in a capture. Sign out
  and in again: the row is still red and **Check connection** still opens **Edit connection**.

### Results
| # | Device (brand, model, firmware) | Date | Result | Notes |
|---|---|---|---|---|
| | | | Not run | |

## History (before spec v2)
The sections below are kept as they were recorded. They ran on a Windows Server 2022 VM with Rust
1.100.1, GStreamer 1.28.9 MSVC x86_64 and GPUI 0.2.2 on the "Microsoft Basic Render Driver" (an NVIDIA
T4 was present without a driver, so everything ran on the CPU). No cameras, NVRs or DVRs were
reachable. Since then the "Add simulator site" button and the "Simulator Lab" site are gone, and the
test `isapi_mock_rejects_wrong_password` was replaced by
`a_wrong_password_is_rejected_after_one_sign_in_attempt`.

### Automated tests at the time (`cargo test --workspace`, all passing)
| Crate | Tests | What they prove |
|---|---|---|
| vms-domain | 20 | Device/channel invariants, host & RTSP-path validation (rejects schemes, `@`, credential params), half-open ranges, reconnect backoff, RBAC scopes |
| vms-storage | 10 | Migrations, FK enforcement, repositories, audit hash chain, audit rows cannot be updated/deleted |
| vms-security | 7 | Argon2id hashing, password policy, `***` redaction, zeroizing secret types, Credential Manager round-trip |
| vms-vendors | 10 | Dahua/Hikvision parsers and URI builders, device-local time conversion, typed `UnsupportedCapability` for EZVIZ/generic recordings |
| vms-application | 4 | Bootstrap/login audit, password never in SQLite/audit, credential deleted with device, operator site scoping |
| vms-media | 5 | Synthetic playback produces frames, unreachable RTSP → `Reconnecting` with backoff, independent sessions |
| vms-simulator (`tests/live_rtsp.rs`) | 1 | RTSP Digest auth main+sub stream play through `vms-media`; wrong password → `AuthFailed`, other sessions unaffected |

`cargo fmt --all --check` and `cargo clippy --workspace --all-targets` were clean (only "unused
workspace dependency" notices for crates reserved for later milestones).

### Manual GUI run against `vms-simulator` (synthetic only)
- First run shows administrator bootstrap; password field is masked and copy/cut are disabled.
- Restart → normal sign-in (state persisted in SQLite); status bar shows `secrets: Windows Credential Manager`.
- "Add simulator site" creates site *Simulator Lab (Asia/Jakarta)*, a generic RTSP device and 4 channels. (Removed in spec v2.)
- 2×2 grid: 4 tiles `Playing · 426x240 · 15 fps` on sub-streams.
- 1×1 grid: switches to main stream `Playing · 1280x720 · 25 fps`.
- Recording search on a generic RTSP channel shows "Recording search not supported for this camera:
  generic RTSP sources expose no recording API" and the attempt is audited as `failed`.
- Audit panel lists `auth.login`, `channel.save`, `recording.search` entries.

### Recording export (PR-04, part 1)

| Check | Evidence | Status |
|---|---|---|
| RTSP H.264 → MP4 remux, no re-encode | `crates/vms-recording/tests/export.rs::exports_hashed_mp4_with_sidecar` (simulator source, `ftyp` header checked) | Verified (synthetic, Windows + Linux CI) |
| SHA-256 of output matches sidecar JSON | same test | Verified |
| Failed export leaves no `.partial`/output files | `unreachable_source_leaves_no_files` | Verified |
| `Export` permission, job lifecycle persisted, audit `recording.export` | `vms-application` test `export_without_playback_capability_fails_and_is_persisted` | Verified (failure path) |
| Interrupted exports marked failed on restart | `Database::fail_interrupted_exports` called at desktop startup | Implemented, storage-tested |
| Hikvision adapter against mock ISAPI recorder (Digest): probe → 2 channels, search → 2 spans with gap, replay URI `/Streaming/tracks/101?starttime=…` on RTSP simulator (Digest) → MP4 export Completed with SHA-256 | `tools/vms-simulator/tests/isapi_recorder.rs` (`vms_simulator::isapi` mock) | Verified (synthetic only) |
| Timeline seek: click position → `seek_range` (rest of containing recording, or next recording after a gap) → replay from that instant | `vms-domain` test `seek_range_inside_gap_and_after`; desktop timeline has 200 click slices | Unit-verified; GUI seek not yet exercised |
| Desktop "Simulator Lab" also registers `vms-simulator NVR` (Hikvision, mock ISAPI on 127.0.0.1:8580) when `VMS_SIM_USER`/`VMS_SIM_PASSWORD` are set | `apps/desktop/src/sidebar.rs`, `tools/vms-simulator/src/main.rs` | Removed in spec v2: the desktop reads no `VMS_SIM_*` variables |
| Wrong device password is rejected by the mock and probe fails | `isapi_mock_rejects_wrong_password` | Replaced by `tools/vms-simulator/tests/devices.rs::a_wrong_password_is_rejected_after_one_sign_in_attempt` |
| Export of real NVR/DVR playback (Dahua/Hikvision) | Needs hardware | **Blocked: no device** |

Exports are written to `%LOCALAPPDATA%\UnifiedVMS\exports\` (or `$VMS_DATA_DIR/exports`) with a
`<name>.json` sidecar holding the metadata, byte size and SHA-256. No credentials are written.

### Locations, groups and layouts (PR-05, part 1)

| Check | Evidence | Status |
|---|---|---|
| Renamed camera, group membership/order and the user's last grid survive an app restart (PRD §8.1 #2) | `vms-application` test `names_groups_and_last_view_survive_restart` (file-backed SQLite reopened) | Verified |
| Groups: `ManageDevice` on the group's site to create/edit/delete; members hidden unless the user may see them | `layouts_and_groups_respect_grants` | Verified |
| Layouts: shared (no owner) need `ManageDevice`; personal ones only their owner; ownership cannot be changed or taken over | same test; migration `0002_layout_owner.sql` | Verified |
| Desktop: camera search, channel editor (label + main/sub RTSP path for generic RTSP), group create/add/remove/open, save/open/delete layouts, last view restored after sign-in | `apps/desktop/src/organize.rs`, `sidebar.rs` | Builds and launches; GUI flows not yet exercised |
| Users & permissions: list users, edit role / disabled / grants (replaces all), audited `user.update`; only a system owner can assign or edit system owners; admins cannot change their own role or disable themselves; usernames immutable | `vms-application` test `user_access_is_managed_with_guards_and_audit` | Verified |
| Desktop Users panel: create user, role picker, disable, per-site Live/Rec/Export/PTZ grants | `apps/desktop/src/users.rs` | Builds and launches; GUI flows not yet exercised |

### Desktop GUI run against `vms-simulator` (Windows, synthetic only)

Driven by hand at `e602adb` with a fresh `VMS_DATA_DIR`. This is not hardware evidence.

| Check | Status |
|---|---|
| First run creates a System Owner; sign-in | Passed |
| 4 live synthetic tiles; 1/4/9 grid; live/connecting/offline counters (auth failure on one source → 1 offline) | Passed |
| Camera search; rename; `?token=` and `;password=` paths rejected; valid path change restarts the tile | Passed |
| Groups create/add/remove/open in order/delete; layouts personal + shared save/open/delete; `Last view` name rejected | Passed |
| Relaunch restores last grid, camera name and group order | Passed |
| Live-only Operator: sees only the granted site, no Users panel, cannot write groups/shared layouts; admin cannot disable self or change own role | Passed |
| Recording search shows two spans and a gap; span click plays from that time; gap click plays from the next span | Passed (requested times checked in the audit log) |
| Export | **Failed**: the Export button captured the whole span (up to 6 h) in real time, so no MP4 finished |
| Other findings | One click logged two playback events; playback tiles counted as live; stale `Last view` error after a valid save; unsaved group/layout names kept after sign-out |

Fixes in the follow-up PR, not yet re-run in the GUI:

- Export takes a marked clip: start = last seek/play time inside the span (else span start), length 30 s / 1 m / 5 m / 15 m, clamped to the span. One export at a time, with **Cancel export**. Desktop unit test `clip_starts_at_mark_inside_span_and_is_clamped`.
- The application rejects exports longer than `MAX_EXPORT` (1 h) before starting (`export_longer_than_cap_is_rejected_before_starting`).
- Timeline slices stop click propagation, so one click opens one playback.
- Top bar counts playback tiles separately (`N playback`).
- Successful group/layout saves replace the status message; sign-out clears search, group/layout names, the shared toggle and recording state, and cancels a running export.

## Not verified
- Any Hikvision, Dahua or EZVIZ device: the hardware checklist above. In particular, from cases 10
  to 12, the assumptions the lockout guard rests on: that a camera the account may not watch answers
  401 or 403 (and whether each try counts toward the device's lock), that a device closing the
  connection after a challenge accepts rtspsrc's request sent again on a new connection, and how many
  old passwords reach a device that was silent for more than 20 seconds. They were checked only
  against the simulator and the scripted test device.
- The spec v2 desktop flows (device wizard, device and site actions, setup file dialogs) in the GUI,
  including how the desktop follows the lockout guard: wrong passwords counted from video, searches
  and exports, searches and exports held back, refused tiles reopened after a passing check, a lock
  checked again and its tiles reopened once it ended, tiles stopped by a failed live check reopened,
  a refused camera's sub stream not tried on the main stream, and tiles reopened after an import
  changed their device. Only the rules behind them have unit tests.
- Real NVR and DVR playback, seeking and export of real recordings.
- EZVIZ cloud (Open Platform) features: no AppKey or secret.
- GPU decoding and the PRD 16-tile performance target.
- macOS and Linux builds beyond compiling and the automated tests.
- Pilot gates G0 to G2 (PRD §11).
