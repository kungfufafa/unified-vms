# Easy Connect v2 execution record

Scope follows the [implementation plan](Unified_VMS_Implementation_Plan_Easy_Connect.md). The supplied file matches SHA-256 `F637EE92C57F811F00CB36DCA46A54943105CA8E48E37430778477373165C06F`. The checkout and remote HEAD were both `387b6bda587f6e109231a8ba3de34e37c125e7fd`. No local changes preceded the audit. The checkout had no AGENTS.md or CONTRIBUTING.md. README, CI, the architecture decisions and the existing verification guide apply.

## Continuation, 2026-12-22

This section replaces older statements further down where they differ. The engineering work that needs no account, camera or phone is finished. What is left needs you or a vendor, and [Open blockers](BLOCKERS.md) lists each item with the action it needs. The work is in [pull request #27](https://github.com/kungfufafa/unified-vms/pull/27). Nothing here has run against a real vendor account, relay, P2P service, camera or phone.

### Corrections to the first run

| Earlier statement | What the evidence shows |
|---|---|
| Hik-Connect and EZVIZ account login is blocked because the open-source clients rely on client-specific identities | Wrong. The account service evaluates a username and password without an app key, secret or signature. It needs a client type number and an installation id made on this computer. See [Account connectors](ACCOUNT_CONNECTORS.md) |
| The Hik-Connect community integration is no longer maintained | Wrong. It released version 3.5.3 in December 2026 |
| Imou Life and DMSS are blocked | Still true for this client, now with exact reasons. Imou documents its keyless OAuth for assistants, not for backends. The DMSS route needs a key taken from Dahua's client |

### Work items

| Priority | Work | State |
|---|---|---|
| 1 | EZVIZ and Hik-Connect sign-in, codes, picture check, camera list, renewal, unlinking | Implemented. Tested against a synthetic account service only |
| 1 | Trial switch per vendor, off by default, in the domain, application, desktop and web | Implemented |
| 1 | Video through the account's relay, also encrypted, with recovery and waits after failures | Implemented. Tested against a synthetic relay only |
| 2 | P2P audit, lifecycle, errors, diagnostics and reconnection | Done. [P2P_AUDIT.md](P2P_AUDIT.md) gives a status to every function |
| 3 | Automated tests for desktop, desktop web, phone layout, Android Chrome emulation and iOS WebKit emulation | Done. One command, `npm run e2e`, see [the guide](../apps/gateway/web/e2e/README.md) |
| 3 | The same tests in Android's own Chrome on the Android emulator | Done. Runs when named |
| 4 | Hardware validation workflow and connection doctor | Done. [HARDWARE_VALIDATION.md](HARDWARE_VALIDATION.md) and `vms-doctor` |
| 5 | Evidence per remaining blocker | Done. [BLOCKERS.md](BLOCKERS.md) |

### P2P

The audit found lost, repeated and late packets that ended a connection or moved it to the relay for good. It also found refused passwords that were sent again. Each fix has a loopback test. The list is in [Fixed in this audit](P2P_AUDIT.md#fixed-in-this-audit).

The service keys of another client are gone from the source. An installation that reaches a device by serial number only loses that connection when it updates. `vms-doctor p2p-profile` stores a service identity that belongs to you, if Dahua or Imou issues one. See [B5](BLOCKERS.md#b5-p2p-by-serial-number-needs-a-service-identity).

### Independent review

A separate agent read the change without the author's conclusions. All eight findings were valid and are fixed.

| Finding | Fix |
|---|---|
| A stream could fill the memory with setup data | Limits per part and in total |
| A session renewed while its account was unlinked stayed open at the vendor | It is signed out |
| A sign-in that finished after the trial was turned off left a session open | It is signed out |
| Video that was still starting survived the loss of its camera | It ends before the first picture |
| The P2P service could send the app to an address inside the network | Public addresses only |
| The relay's address filter missed IPv4 addresses inside IPv6 ones | The filter checks the inner address and is shared with P2P |
| The database named the linked account to anyone who guessed its id | The fingerprint is keyed with a secret that stays in the operating system's store |
| Camera lists had a limit per page and none in total | 32 MiB for the whole list |

One suggestion was not followed. P2P still takes datagrams from any sender, because a device in the same network can answer from its local address. [P2P_AUDIT.md](P2P_AUDIT.md#open-gaps) explains it.

### Found on the Android emulator

Desktop emulation had shown none of these faults.

- The bar above Android's keyboard moved the guided setup and covered part of its main button. The page now shrinks with the keyboard, so the button stays visible.
- The web app asked the gateway for its state once at the start. When that request failed or got no answer, the page stayed on "Connecting to gateway", and an installed app has no reload button. It now asks again until the gateway answers.
- The same page then said "Session ended" above the error, although nobody had signed in. That box now appears only when a session did end.

The emulator needed care too. Version 37.2.12 crashed in its own video decoder, and its first hour after a start was too busy for reliable runs. [The guide](../apps/gateway/web/e2e/README.md#run-it-on-the-android-emulator) has the settings that worked.

### A gateway fault behind rare timeouts

One browser run failed because the page got no answer to its first request within 15 seconds. The cause was in `tiny_http` 0.12.0, the gateway's HTTP library. When several connections arrived together, one idle thread was counted for more than one of them. The extra connection got no answer until another one closed. Browsers open several connections at once and keep them open, so any page of the gateway could hang this way, and older builds have the same fault.

| Check | Before | After |
|---|---|---|
| `connections_opened_together_are_all_answered`, 1,600 connections in each run | Failed in 2 of 3 runs, with 2 connections unanswered each time | Passed in 8 of 8 runs |

The library's own source still has the fault and has had no commit since May 2023. The project now carries a copy with one changed line in `third_party/tiny_http`, next to the copy of `xattr` it already had. [third_party/README.md](../third_party/README.md) says when to drop it.

### Final results of the continuation

All of this ran on Windows on 2026-12-22 against simulators on the same computer.

| Check | Result |
|---|---|
| `cargo test --locked --workspace` | 935 passed, 0 failed, 7 ignored. Six of those need the internet and a device, and one is the interactive lab |
| `npm run e2e` | 98 passed, 0 failed, 2 skipped. Desktop web 26, Android Chrome emulation 27, iOS WebKit emulation 26, Edge with H.264 3, desktop app 16 including the real window |
| Android's own Chrome 145 on the Android 17 emulator | 27 passed, 0 failed. The simulator lab did not stop in time afterwards, so the command itself ended with an error. This run came before the `tiny_http` fix and was not repeated after it |
| Web unit tests and type check | 69 passed, 0 failed |
| Format and lint on Windows | Clean |
| Lint for Linux and macOS, without the desktop app | Clean. Nothing was linked or run there |

The two skipped tests are the phone layout on the desktop size and the live scan on WebKit, which cannot play a film as its camera. The reports are in `target/easy-connect/continuation/`. That folder is build output, so copy what you want to keep.

### Build environment

GStreamer 1.28.9 is installed per user under `%LOCALAPPDATA%\gstreamer\1.0\msvc_x86_64` on this computer, not under Program Files. `scripts/env.sh` now looks in both places, like `scripts/env.ps1`.

## Milestones, first run

| Stage | Work | Evidence and open items |
|---|---|---|
| Audit | Complete | Windows, Rust 1.99.1, GStreamer 1.28.9. Locked metadata and fmt passed. Web typecheck and 13 baseline tests passed. Workspace results below. |
| 1 | Implemented, account login blocked | Shared policy and discovery. Initial application and vendor run passed 222 tests. After the service profile change 223 passed and six live checks were ignored. |
| 2A | Tested with synthetic providers | SQLite v9, per-provider authorization, account panel, OTP, sync, refresh, import, unlink and login isolation. No production provider has passed the regional gate. |
| 2B | GPUI tests passed | Guided and classic paths, local and remote preview, multi-select and import. A headless GPUI test exercises region selection, Tab, OTP and consent. |
| 3 | Local and simulated tests passed | Photo and typed labels, local camera capture, exact serial matches, P2P service gate. Physical cameras and relays remain unverified. |
| 4 | Browser and mobile simulation | Session-bound gateway operations. The embedded build passed 67 web tests. Chromium also passed the six repeatable scanner checks below. |
| 5 | Windows checks passed, field tests open | 809 Rust tests and 67 web tests passed. See the final results and remaining hardware checks below. |

## Audit and design

The desktop wizard had Brand, Connect and Review. It already used generation numbers and checked the form before accepting results. Discovery existed on both backends. It combined SADP and ONVIF by address and discarded the serial number. The label parser selected a cloud adapter even for local setup. Cloud adapters require regional tokens. The device probe reported RTSP DESCRIBE, which supplies no image. The gateway probed again on save. The application already guards duplicate saves, credential rollback, certificates and RBAC. Keep those checks.

The gateway owns short-lived pending tests within the signed-in session. The application chooses supported transports and decodes a frame for one probed channel without saving the device. Retain the gateway preview limit and reuse a test for import. This avoids a second probe with the same password. Preserve legacy configurations and explicit advanced access. No router changes.

## Account evidence for Indonesia

No authorized accounts were provided. No sign-in, OTP, inventory, shared-camera permission, refresh, revocation or remote video has been verified for any of the four services in this installation. A working consumer app alone does not qualify for section 1.3.

| Service | Basis for decision | Alternative to account import |
|---|---|---|
| Hik-Connect | [Team OpenAPI](https://tpp.hikvision.com/products/HC-Integration) requires a project key and secret. The personal account service does not, see [Account connectors](ACCOUNT_CONNECTORS.md). No real account has been tried here. | SADP, IP, ISAPI and RTSP on the camera LAN or a reachable gateway |
| DMSS | [DMSS](https://dahuawiki.com/DMSS/Add_Dahua_Device_via_P2P) and [SmartPSS Lite](https://www.dahuawiki.com/SmartPSS_Lite/SmartPSS_Lite_P2P_Setup) document device credentials for P2P. Neither supplies an account grant for listing devices in this client. | LAN, CGI and RTSP or experimental device P2P |
| EZVIZ | [Home Assistant](https://www.home-assistant.io/integrations/ezviz/) and [pyEzvizApi](https://github.com/RenierM26/pyEzvizApi/blob/main/docs/python-api.md) describe regional login and verification. Inventory and local RTSP have separate prerequisites. No authorized regional test has passed here. | Local RTSP with the device verification code, directly or through a gateway |
| Imou Life | [Official integration](https://github.com/Imou-OpenPlatform/Imou-Home-Assistant) requires AppId and AppSecret. The [community bridge](https://github.com/home-assistant-plugins/imou-life) reports challenges. [Device authorization](https://www.imou.com/en/isrc/39) can also be required. | Experimental device P2P, or ONVIF or RTSP where enabled |

## Client status

### Service authorization

The EZVIZ [desktop](https://open.ys7.com/doc/en/pc/page2.html) and [Android](https://open.ys7.com/help/en/492) SDKs require an app key. [Imou OpenAPI](https://open.imoulife.com/book/03-guides/01.account-auth/02.oauth-user-devices.html) requires project credentials even when the owner consents. [Imou's MCP guide](https://open.imoulife.com/book/zh/07-solutions/02.ai-assistant-mcp.html) describes keyless OAuth for conversational agents. Its FAQ directs custom backends, batch operations and multi-tenant applications to OpenAPI. It does not establish authorization for the VMS gateway or a live video route.

[DMSS sign-in](https://www.dahuawiki.com/DMSS/Login_to_Dahua_Account) covers the vendor app. Dahua directs third-party platforms to [DoLynk Developer](https://www.dahuasecurity.com/my/products/software/dolynk-cloud/doylnk-product/eco). We found no public DMSS consumer grant for this client. The [Hik-Connect library](https://github.com/tomasbedrich/hikconnect/blob/master/hikconnect/api.py) and [EZVIZ client](https://github.com/RenierM26/pyEzvizApi/blob/main/pyezvizapi/constants.py) send a client type number. The first run took that for a client identity. The number is not a secret, and the continuation above uses it with Unified VMS's own name and installation id.

The baseline Easy4IP adapter embedded another client's service credentials. The new build removes those credentials. It reads existing P2P records but cannot start P2P on an unprovisioned host. Keep this limitation separate from the account block. Tests supply a synthetic service on loopback. Standard onboarding uses device-network methods and requires no service credentials.

### Evidence by function

This table describes real services in the Indonesian region. Blocked means no permitted sign-in method exists for this client. Untested means no authorized run took place. No column infers an account capability from direct device access.

| Vendor account | Login | OTP or consent | List and sync | Refresh and unlink | Local frame through account | Remote frame through account |
|---|---|---|---|---|---|---|
| Hik-Connect Personal | Untested | Untested | Untested | Untested | Untested | Untested |
| DMSS | Blocked | Untested | Untested | Untested | Untested | Untested |
| EZVIZ | Untested | Untested | Untested | Untested | Untested | Untested |
| Imou Life | Blocked | Untested | Untested | Untested | Untested | Untested |

The references in section 8 of the plan informed the manual fallback, local search, scan and photo options, separate device password and channel review. Some manuals and portal pages could only be checked through indexed text or alternative documentation. They provide no field evidence. For each vendor, require a permitted client authorization method, a controlled regional test account, a real enumeration and a separate first-frame test before enabling the corresponding capability. No vendor browser redirect, OAuth exchange or cloud video endpoint is enabled.

### Account tests

The account services and gateway passed 29 focused tests in `target/easy-connect/account-api.log`. They included migration from v8, per-vendor availability, regional checks, challenge expiry, two accounts listing the same camera, partial and concurrent import, withdrawal, refresh, unlink and a restart with temporary secrets. The desktop integration test in `target/easy-connect/account-remote.log` used a real loopback gateway and four synthetic providers. It rejected a code from the wrong session and a replay, automatically listed five channels, imported three eligible channels on consent, re-imported idempotently and disconnected. Production has no provider approved for account login. The browser lab is an ignored test inside the desktop test binary, with isolated temporary storage and loopback video.

### Platform matrix

| Client | Account import | Direct video proof |
|---|---|---|
| GPUI local | Four synthetic providers and two sites from an empty catalog. Keyboard sign-in, OTP and consent. Production gated. | ISAPI recorder, discovery selection, cancellation, decoded preview and one camera opened in the grid. |
| GPUI remote | Remote site creation and four synthetic providers through a loopback gateway. Production gated. | Desktop received a decoded JPEG, cancelled, retested and saved through the gateway. |
| Web | Four synthetic accounts open in the same gateway, 1366 × 850. Production gated. | Chromium, 1320 × 878. Created a site and tested a two-channel recorder on loopback. A decoded JPEG enabled Save. |
| Mobile PWA | Synthetic OTP, four providers, account switching, filtered selection, bulk import, sync and unlink. Production gated. | Chromium viewport 375 × 667. Previewed the second channel, saved and opened it in H.264. Physical phones pending. |

## Verification

Before changes, `cargo test --locked --workspace` passed 696 tests with six ignored hardware or network checks. GIO reported a missing optional giolibproxy module. The baseline logs and decision trail are local in `target/easy-connect/`.

Browser evidence in that directory includes `preview-channel-2.png`, `mobile-preview.png`, `mobile-live.png` and `browser-playback.json`. On an isolated loopback gateway with temporary secrets the browser reported 7,558 video frames after 302.9 seconds. The 375 × 667 viewport had no horizontal overflow. The source was GStreamer test video, with Digest authentication on the simulator. These artifacts represent a test build. The later web build with account panels passed 56 tests including blocked sign-in, OTP, selection, partial results, QR photos, recovery and refusal handling.

The focused pass `cargo test --locked --workspace -- easy_connect remote_desktop_uses_gateway` covered five tests. The gateway test decoded the unsaved JPEG, confirmed an empty catalog, rejected another session's ticket and a changed host, saved once, and opened the saved MJPEG stream. Reusing the ticket returned 410. The audit had one probe per explicit test. The P2P-only run passed 11 synthetic tests, including listener cleanup, and ignored six external tests. These checks did not exercise a real camera or phone.

The next seven focused tests passed, including real H.264 decoding from the simulator for ISAPI, CGI, EZVIZ, generic RTSP and the second ONVIF source while the first was unavailable. The two-recorder test confirmed one explicit probe and two imported channels per recorder. See `target/easy-connect/onvif-cgi.log`.

Eight focused checks in `target/easy-connect/late-result.log` passed. The desktop test holds back the first gateway response until after a new test, rejects the late response and saves the new result. Cancelling one P2P draft no longer closes another draft of the same serial. The account panel uses opaque camera choices bound to their account and requires explicit consent to import inventory before video is proven.

The hardware cases H1, D1, D2, E1, E2, I1, I2, G1, N1 to N3 and regional A1 to A10 in the plan remain open for real devices. Record firmware, network, first frame, five minutes of playback, restart and reconnect for each method. Keep passwords, labels, serials and session data out of evidence.

### Integrated review

The first full run caught a 30 px Advanced button. The existing 40 px minimum now passes. The Imou instructions depend on host P2P availability. A 1280 × 720 test source retains its aspect ratio inside the scanner’s 800 × 600 square-pixel plane. Choosing a region or site now returns keyboard focus to the first login field. The GPUI test entered a synthetic OTP and imported three eligible channels only after explicit consent. See `whole.log`, `review-fixes.log`, `local-panel4.log` and `full-retest.log` under `target/easy-connect`.

The interactive loopback lab is excluded from unattended test runs. It was run separately with synthetic providers. The 412 px mobile viewport completed verification, listed five cameras, selected three eligible cameras, imported them, synced and unlinked the account. The local QR photo picker read a synthetic label. The regular Gateway build at 375 px displayed account alternatives without sign-in fields. Manual Imou serial entry showed ONVIF and RTSP when P2P was unavailable. The full serial was absent from web storage.

A second lab run linked two synthetic accounts from the same provider. Switching accounts reset the selection. Searching by camera, recorder and channel retains selections outside the filter. Opaque recorder IDs prevent grouping unrelated recorders with identical names. The production build restored the site and address after a tab reload with an empty password. The local evidence includes `two-accounts-sim.png`, `mobile-serial.png` and `mobile-resume.png`.

The cleanup tests in `secret-cleanup.log` check that a credential reference cannot point to another account or a camera. Injecting a deletion failure disables the session and reports a failed unlink. Sync and refresh stop. A retry removes the credential and the account. Imported devices with their own access remain. Setup exports do not transfer vendor sessions. A v9 database or v9 setup file cannot be opened with the older v8 build. Follow [the upgrade notes](INSTALL.md#before-upgrading-an-existing-installation) and verify a separate route before replacing a serial-only P2P installation.

An intermittent Windows fixture failure in `workspace-verified.log` reached the relay twice. The transport trace showed a missing setup packet near the short UDP receive timeout. The loopback fixture now wakes its listeners explicitly at shutdown and joins them. The unchanged one-request assertion then passed in 35 separate processes in `ptcp-stability.log`. The service trace omits paths, bodies and payload samples. This is loopback evidence only.

### Source and verification artifacts

The change set covers 85 files against `387b6bd`. It includes 17 desktop files, 7 gateway and embedded asset files, 19 web files, 31 Rust library files, 3 simulator files, 5 documents, the workspace lockfile, README and the macOS camera permission declaration. The only added dependency declarations are for tests. Run `git diff --name-only 387b6bd` and `git ls-files --others --exclude-standard` to include untracked additions. Local logs, screenshots, the file list and decision record are under `target/easy-connect/` and are not source files. Copy any required evidence before cleaning Cargo output.

### Final local verification

The goal is **partially complete**. The direct paths work with the simulator. No production account connector, real P2P stream or real camera has been certified. No release was published.

| Windows check | Result | Evidence under `target/easy-connect/` |
|---|---|---|
| Locked metadata, `cargo fmt --all -- --check`, `git diff --check` | Passed | `metadata-cancel.log`, `reformat-cancel.log` and `check-cancel.log` |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | Passed | `relint-cancel.log` |
| `cargo test --locked --workspace` | 809 passed, 0 failed, 7 ignored. Includes 221 desktop and 60 gateway library tests | `mirror-workspace.log` |
| Vendor and application crates in the workspace run | 152 vendor tests passed with six external checks excluded. 104 application tests passed | `mirror-workspace.log` |
| GPUI QA and Windows regression in one process, one test thread | 15 GPUI cases and one time zone regression passed. These are also part of the workspace suite | `gpui-cancel.log` |
| TypeScript, Node and Vite | 67 passed, 0 failed. Embedded JS and CSS rebuilt | `mirror.log` |
| Interactive browser lab | Passed separately. This is the seventh ignored workspace test | `lab.out`, `restore-lab.log`, `timing-lab.log`, `wall-lab.log`, `qr-regression.log` and `ui.html` |
| `cargo build --locked --workspace` | Passed, development profile. Eight known test markers were absent from the desktop and gateway executables and web bundle. The gateway contains the exact rebuilt JS bundle | `build-cancel.log`, `fixture-isolation.json` |

The first Clippy pass caught a simulator caller missing the cancellation signal. The corrected caller passed Clippy and the full workspace suite. The Windows environment reported an optional GIO proxy module load warning, a future Rust compatibility notice for `proc-macro-error2` and a Vite chunk warning above 500 kB. No Windows installer, release signing, macOS or Linux build was produced. The sequential GPUI run reproduced a Windows access violation in the WinRT Calendar factory. Windows now caches the workstation time zone used to suggest a default for new sites. The per-site setting remains editable. The initial 11 GPUI checks and the time-zone thread regression passed in a single process with one test thread. The time-zone regression also passed on its own. See `gpui-sequential.log`, `gpui-zone.log` and `new-zone-only.log`.

### Follow-up regression checks

**First site and account switching.** An empty desktop catalog had no way to link an account before adding a device. In the provider lab the account panel can now create the first site or add another one. It uses the existing time zone and name checks. The remote client takes the site ID from the gateway. The headless GPUI test at 1280 × 900 checked Back, an empty name, a duplicate, two sites, all four synthetic account lists and zero devices saved before import. The loopback gateway test opened the same lists across clients, including an OTP challenge that could only be used by its issuing session. See `gpui-site-red.log`, `gpui-two-sites.log`, `gpui-cancel.log` and `mirror-workspace.log`.

**A9, camera and gallery.** Five failures in `qr-matrix-red.json` included a live track after Stop, an obsolete camera replacing the new one, a late QR result, a photo replacing manual entry and a failed video start leaving capture active. Each scan now owns its result. Leaving the page stops the camera. In incognito Chromium at 390 × 844, all ten scanner scenarios passed with synthetic permissions, a canvas stream and local image decoding. The site survived the transition to the IP form with the password empty. During the gallery test the browser made zero connection requests. See `qr-matrix-green.json`, `mobile-gallery-verified.png` and `qr-fixed.log`. The [repeatable browser script](../apps/gateway/web/qrScanner.browser.js) separately passed its six cases in `qr-regression.json` and `qr-regression.log`. See [the lab instructions](VERIFICATION.md#easy-connect-v2). Android, iOS and a physical camera remain open.

**A10, operator sessions.** Delayed sign-in, OTP and code verification succeeded incorrectly after the same user signed back in. Another three failures occurred during a credential write, import and expiry handling. See `relogin-red.log` and `account-sync-red.log`. An internal login identity now survives a grant refresh but changes on each new login. A late sign-in cannot change the catalog. The service removes unused credentials and ends abandoned vendor sessions without signing out a session already used by the linked account. If a vendor has rotated a shared credential, the service keeps the replacement and cancels the old operator's request. The ten synthetic A10 cases passed in `account-final.log`. The loopback desktop test also checks that cancelling removes the pending code and unlinking closes the vendor session.

An address pasted into the manual form could put an entire stream URL into tab storage. The restored form also dropped custom ports and HTTPS. Two synthetic tests reproduced this in `draft-red.log`. A GPUI keyboard test reproduced a password surviving an address edit in `target-change-red.log`. The wizard now clears typed secrets on destination changes. Gateway device errors keep the rejection type and retry information across the HTTP boundary. The remote desktop, error format and keyboard checks passed in `target-change-check.log`.

Desktop discovery imports now check the first channel of each recorder before saving. An unavailable picture needs explicit inventory consent. A refused login pauses the queue and clears the password. The operator can open one checked channel from a saved row. A camera chosen in the account panel now starts the check on its listed channel. The six checks in `bulk-check3.log` passed, including a simulated wrong password, unreachable video, consent, image decoding and GPUI opening only channel 2. These are loopback tests.

The original picker lost its selection on reload (`resume-red.log`). Incognito Chromium at 375 × 667 restored two selections out of five and the scroll position of 285 px. Two restricted rows stayed unavailable. No password, OTP or test ticket appeared in the draft. Changing the password during a test or the username after a decoded frame cancelled the old ticket. One rejected sign-in cleared the password and stopped until an explicit retry. That retry saved one recorder and opened Live View. The browser reported 4,817 simulated frames in 192.67 seconds. See `browser-recovery.json`, `mobile-picks-resumed.png` and `restore-lab.log`.

Desktop and web both accepted the selected brand's label in a photo with a different device from another brand. Both now reject the mixed photo. Repeated copies of the same serial and download links are allowed. A different known brand disqualifies a discovery match. See `mixed-desktop-red.log`, `mixed-web-red.log`, `workspace-wall.log` and `web-wall.log`.

A direct save returned HTTP 201 without a frame or consent in `consent-red.log`. The gateway now serializes preview and save for the same ticket. It requires a decoded picture or explicit `inventory_only`, otherwise it returns 400. The guided clients send consent only for unverified inventory. The classic desktop form explains the missing preview. The gateway and remote desktop tests exercised both outcomes.

The previous web wall opened two streams behind the inventory summary. The free wall now holds back newly saved channels in that tab until the operator selects one or chooses **Show new cameras**. Existing streams stay on screen. In Chromium at 375 × 667, the saved inventory and a reload both had zero stream requests. Explicit display opened two 160 × 106 streams. A separate RTSP save left both playing and the new camera opened on request. See `wall-proof.json`, `mobile-inventory.png` and `mobile-wall-focus.png`. Only opaque VMS channel IDs and the VMS user ID are kept for this purpose. If session storage is disabled, the selection lasts only until reload.

### Cancellation before the test reply

The 390 × 844 Chromium lab reproduced two distinct failures on loopback. With the reply withheld from the wizard, **Stop testing** returned to the form but the unseen ticket still produced a JPEG (HTTP 200). In a second run the simulator held the first ISAPI response while the browser aborted the real request. The simulator then received five authenticated requests. Only 31 of 32 draft slots remained available. These were synthetic credentials and an isolated test catalog. See `abort-preview-red.json`, `abort-flight-red.json` and `slow-red.log`.

The client can now cancel by a random attempt ID while the server-issued ticket is still unknown. Each session has its own limit of 32 tests including those in progress. The gateway remembers up to 32 cancellations that arrive before the corresponding test for up to one minute. Only the server ticket can preview or save. Dropping the dialog, changing connection details or logging out cancels the current desktop check. An earlier result cannot discard a new attempt. **Stop after this device** lets the current bulk item finish.

Cancellation is cooperative. A request already on the wire can finish or time out. A device can still count credentials already sent. A completely disconnected client may fail to deliver cancellation, so the gateway also expires unsaved checks after five minutes. See `probe-signin-red.log`, `probe-signin-green.log`, `gpui-signin-red.log`, `gpui-stop-check.log`, `pagehide-red.log` and `pagehide-green.log`.

After the change, three withheld replies gave HTTP 204 for cancellation and HTTP 410 for preview. The delayed ISAPI fixture saw one unauthenticated request and no credentials. The first capacity run stopped at an RTSP 502. With 80 ms between probes the follow-up admitted 31 checks alongside one valid preview, then all 32 after that preview was released. A fresh test decoded a 160 × 106 image and enabled Save. This was a local test build with synthetic video. Its JavaScript matched the main build byte for byte. See `abort-preview-copy.json`, `abort-flight-copy.json`, `slow-copy.log`, `copy-slot-recheck.json`, `abort-retry-copy.json` and `cancel-copy.log`.

### Browser timing on loopback

**Camera lists.** The ignored browser lab used the embedded bundle, four in-memory providers and a new local test user. Incognito Chromium at 390 × 844 completed ten link and unlink cycles per provider. Each list showed exactly the expected camera count and allowed selections. The lab checked tab and local storage for the synthetic username, password and code. None appeared. For the first list, the test sampled the account panel on animation frames until the camera choices appeared and the busy flag cleared. The first column of times starts at the last submit. The code prompt was timed separately. These readings include browser scheduling. The observed variation up to 985 ms on loopback and the different test inventories make them unsuitable for ranking vendors.

| Test provider | Listed / selectable | First lists | Median to list (ms) | Median to code prompt (ms) | Median to reopen (ms) |
|---|---:|---:|---:|---:|---:|
| Hik-Connect | 5 / 3 | 10/10 | 344.5 | 294 | 19.5 |
| DMSS | 2 / 2 | 10/10 | 288.5 | No code in fixture | 26 |
| EZVIZ | 2 / 1 | 10/10 | 51.5 | 530.5 | 24.5 |
| Imou Life | 1 / 1 | 10/10 | 404 | No code in fixture | 23.5 |

With all four accounts linked at once, each mobile run took two actions from Add connection to open another account's camera list. All 40 runs passed. This separate measurement used a DOM observer from the first click through the selected, idle list. It excludes paint and user think time. The same four lists opened at 1366 × 850. No horizontal overflow appeared in either viewport. Select all included three eligible cameras and left the two restricted rows unchecked. See `pwa-accounts.log`, `account-list-40.json`, `reopen-40.json`, `web-accounts.json`, `mobile-four-sim.png` and `web-choose-sim.png`. Neither table measures a live vendor service. No account-based video was tested.

**Direct device preview.**

In incognito Chromium at 375 × 667 on Windows, the test clicked **Test connection** and clicked **Show preview** as soon as it became available. Timing ended when the browser decoded the JPEG with nonzero dimensions and enabled Save. The browser checked the UI every 16 ms. There were ten sequential attempts per route, including the first. The source was a local GStreamer test stream. The test used synthetic ISAPI, CGI and ONVIF metadata, a numeric loopback address and no RTSP password. The CGI and ONVIF replies came from the local `sim-metadata.cjs` helper. These numbers include a test and preview. They exclude human input time and cannot establish physical LAN, cellular, relay or vendor performance. See `browser-50.json` in the evidence directory. This timing run preceded the final status wording and wall changes.

| Simulated route | Pictures | Median ms | Maximum ms | Timeouts |
|---|---:|---:|---:|---:|
| Hikvision ISAPI and RTSP | 10/10 | 314.5 | 583 | 0 |
| Dahua CGI and RTSP | 10/10 | 395 | 559 | 0 |
| EZVIZ local RTSP | 10/10 | 368 | 511 | 0 |
| ONVIF and RTSP | 10/10 | 381 | 582 | 0 |
| Generic RTSP | 10/10 | 265.5 | 627 | 0 |

### Mirrored QR photos

Desktop retries undecodable symbols with the grid transposed. A synthetic reflected label failed before the fix and passed afterwards. A second normal label with a different serial correctly stops import. All 10 desktop QR tests passed. See desktop-mirror-before.log, desktop-mirror.log, mirror-clippy.log and mirror-build.log under target/easy-connect. No webcam was opened.

The browser fallback recovered the original serial from mirrored synthetic photos at QR versions 2, 7 and 15 after the version 2 case initially returned no result. The workspace build passed with the new bundle. Chromium screenshots predate this decoder change. See `mirror.log`.

### Remaining field checks

1. Test H1, D1, E1, E2 and I2 with authorized devices. Start offline where supported, enable only the required service, compare the channel list, inspect the picture, restart and reconnect. Verify a changed certificate independently before approving a replacement.
2. Run D2 and I1 only with a legitimate host service profile and device authorization. Check the current device password and any third-party access grant. A relay handshake alone does not demonstrate video.
3. Run G1 through an existing [HTTPS site gateway](REMOTE_ACCESS.md) on cellular data. Keep the camera ports private. Repeat N1 to N3 on a controlled network, including cancellation, duplicate saves, refusal and changed address.
4. Run A1 to A10 after establishing a permitted grant per provider and region. Include two accounts, shared cameras, code expiry, credential rotation, session revocation, and denial of access after role changes.
5. Test a physical webcam, Android Chrome and iOS Safari, including permission denial, switching apps and returning to the installed PWA. The browser decoder may miss highly tilted or Kanji-mode labels. Use a straight photo or type the serial in those cases. The current run did not exercise macOS or Linux.
