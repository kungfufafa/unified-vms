# Easy Connect end-to-end checks

`npm run e2e` runs every Easy Connect check in one unattended command. It runs against loopback simulators only. No request leaves the machine. Nothing runs on a physical phone or camera.

## Before the first run

Install once, from `apps/gateway/web`.

```sh
npm ci
npx playwright install chromium webkit
```

The run also needs these.

- The Rust toolchain. The harness builds `unified-vms` with `cargo --locked`.
- The GStreamer 1.x MSVC runtime and development files. The harness looks in `GSTREAMER_1_0_ROOT_MSVC_X86_64`, then `%LOCALAPPDATA%\gstreamer\1.0\msvc_x86_64`, then `C:\Program Files\gstreamer\1.0\msvc_x86_64`.
- Microsoft Edge, installed, for the `edge-h264` project.
- Windows, for the real window step. On other systems that row is skipped with a reason.

The lab serves the web client compiled into the binary from `apps/gateway/assets`. After a change under `src`, run `npm run build` before `npm run e2e`.

On a shared build machine, set `CARGO_BUILD_JOBS=4` first.

## Run everything

```sh
npm run e2e
```

Exit code 0 means every row passed, or was skipped with a reason. The report goes to `e2e/report`, which git ignores.

- `summary.md` and `summary.json` hold one row per scenario and project, with result, duration and evidence. The evidence is `headless`, `emulation`, `virtual phone`, `real window` or `physical device`. No row is a physical device.
- `playwright.json` is the raw Playwright result. `results/` holds screenshots of failed tests.
- `lab.log`, `desktop-gpui.log` and `desktop-window.log` hold process output. `desktop-window.png` is the real window.

The report folder is cleared at the start of every run.

## Run one part

```sh
npm run e2e -- --project=ios-webkit-emulation
npm run e2e -- --project=web-desktop,android-chrome-emulation
npm run e2e -- --project=desktop-app
npm run e2e -- --project=web-desktop -g "account lifecycle"
```

`--project` can repeat. `desktop-app` selects the desktop step. Every other argument goes to `playwright test`. Running `playwright test` directly fails on purpose, because the tests need the addresses of a running lab.

## Run it on the Android emulator

This runs the same browser tests in Android's own Chrome. It is not part of `npm run e2e`, because it needs a running emulator.

1. In Android Studio, create a virtual phone with a Google Play image.
2. Start it. `-read-only` keeps the virtual phone as it was, because the tests change its settings. `-feature -HardwareDecoder` makes Android decode video itself. Version 37.2.12 of the emulator crashed when its own decoder played the live view.

   ```sh
   "$LOCALAPPDATA/Android/Sdk/emulator/emulator" -avd <name> -read-only -no-snapshot -feature -HardwareDecoder
   ```

3. Wait for the home screen. The first start can take seven minutes.
4. Run the tests.

   ```sh
   npm run e2e -- --project=android-emulator
   ```

The tests use the first running emulator and never a phone on a cable, because they close Chrome and clear all its cookies. They reach the gateway through `adb reverse`. If tests stop while they open Chrome, or `adb` no longer answers, start the emulator again. Set `ANDROID_HOME` if the SDK is not in `%LOCALAPPDATA%\Android\Sdk`.

## What it does

1. Builds the desktop test binary and starts the ignored test `gateway::tests::easy_connect_browser_lab`. The lab prints one JSON line with its addresses and synthetic logins. The harness hands it to Playwright in `UVMS_LAB` and never writes it to disk.
2. Every test asks the lab for its own gateway with an empty catalog and its own Hikvision ISAPI recorder simulator. The RTSP simulator is shared. Synthetic connectors stand in for Hik-Connect, DMSS, EZVIZ and Imou Life. The trial tests ask for a different gateway instead. It has the shipped EZVIZ and Hik-Connect connector, which talks to a synthetic account service and video relay on loopback.
3. Runs Playwright in the projects below. The lab stops afterwards, also when Playwright fails.
4. Runs the GPUI cases with `cargo test --locked -p unified-vms --bin unified-vms -- qa_tests:: --test-threads=1`.
5. Starts the real `unified-vms` executable with `VMS_DATA_DIR` set to a new temporary folder. It checks that the window appears, stays up for 5 seconds and closes on request. It takes a screenshot. It checks that the catalog was created in the temporary folder and that the operator's data folder did not change. Then it deletes the temporary folder.

Telemetry and the update check are off for the whole run.

| Project | Browser | Evidence |
|---|---|---|
| `web-desktop` | Chrome for Testing, new headless mode, 1366 × 850 | headless |
| `android-chrome-emulation` | Chrome for Testing with the Pixel 7 viewport, touch and user agent | emulation |
| `ios-webkit-emulation` | Playwright WebKit with the iPhone 15 viewport, touch and user agent | emulation |
| `android-emulator` | Android's own Chrome in the Android emulator, only when named | virtual phone |
| `edge-h264` | Installed Edge, headless, 1366 × 850, only the tests with live video | headless |
| `desktop-app` | GPUI test harness, then the real window | headless, real window |

Every browser test also fails when a password, one-time code or full serial number reaches localStorage, sessionStorage, a request URL, a page URL or the console. The live view test reads the transport the page chose. On `edge-h264` it must be H.264.

## What it does not prove

- Nothing runs on a physical device. The `emulation` projects are desktop engines with a phone viewport, touch and user agent. They do not prove how Android Chrome or iOS Safari behave.
- `android-emulator` proves Android's Chrome, its on-screen keyboard and its H.264 playback. It does not prove a phone's camera optics, because the scan test plays a film as the camera. It does not prove a mobile network or a certain phone model. Photos reach the page from the test and not through the phone's photo picker.
- The Windows build of WebKit has no camera API and no H.264 Media Source support. On `ios-webkit-emulation` the camera test checks the no-camera path, the live scan is skipped, and live view plays the MJPEG fallback. A real iPhone takes neither path.
- Device discovery answers come from the test, not from the network. SADP and ONVIF multicast are not exercised.
- The vendor accounts are synthetic. The trial tests run the shipped connector from the trial switch to live video, but against a stand-in for the service and its relay. No request reaches a vendor, so real sign-in, regions, rate limits and video formats are not tested.
- Only the Hikvision ISAPI simulator accepts a connection. Dahua, EZVIZ and Imou devices are checked up to the form. P2P is not tested.
- Video is a GStreamer test pattern. Real cameras, real bit rates and long streams are not covered.
- The real window step sees the first-run screen only. It does not sign in or click.
- `VMS_DATA_DIR` isolates the catalog. Remembered sign-ins live in Windows Credential Manager, which it does not isolate. The window step creates no account, so it writes nothing there.
