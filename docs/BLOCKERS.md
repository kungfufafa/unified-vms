# Open blockers

This page lists what still stands between Easy Connect and a certified release, checked on 2026-12-22. Every entry needs something that does not exist in this repository or on the development computer. Each one gives the exact reason, the evidence, what was tried, what else is possible and what you need to do.

| # | Blocker | What it needs |
|---|---|---|
| [B1](#b1-no-ezviz-or-hik-connect-account-has-been-tried) | EZVIZ and Hik-Connect sign-in is unproven | One authorized account for each service |
| [B2](#b2-vendor-terms-need-your-decision) | The vendor terms limit how the accounts may be used | Your decision, or the vendor's written permission |
| [B3](#b3-imou-life-has-no-route-that-fits-the-plan) | Imou Life sign-in is not offered | An answer from Imou, or a change to the plan |
| [B4](#b4-dmss-sign-in-needs-a-key-from-dahuas-client) | DMSS sign-in is not offered | A change to the plan, or a DoLynk developer company account |
| [B5](#b5-p2p-by-serial-number-needs-a-service-identity) | Dahua and Imou P2P does not start on a standard installation | A service identity issued to you by Dahua or Imou |
| [B6](#b6-no-real-camera-or-recorder-has-been-tested) | No camera or recorder has been tested | Your devices |
| [B7](#b7-no-physical-phone-has-been-tested) | No phone has been tested | An Android phone and an iPhone |
| [B8](#b8-macos-and-linux-were-not-built) | macOS and Linux were checked but not built or tested | Permission to open a draft pull request, or such a computer |

Nothing here asks you to put a password, code or key into the repository. `vms-doctor` asks for them at a hidden prompt and writes evidence without them.

## B1. No EZVIZ or Hik-Connect account has been tried

**Reason.** The account services answer only for accounts that exist. Nobody has provided one, and none may be invented or borrowed. The code is complete, so this is the only thing missing for these two services.

**Evidence.** The live services refuse a made-up account with code 1226, without asking for an app key. See [the requests](ACCOUNT_CONNECTORS.md#evidence-that-no-developer-key-is-needed). Sign-in, codes, picture checks, the camera list, renewal, unlinking and video pass against a synthetic service and relay in `tools/vms-simulator/tests/account_service.rs`, `tests/account_video.rs` and `tests/relay.rs`. They pass in a browser in `apps/gateway/web/e2e/trial.spec.ts`.

**Tried.** Five open-source clients were compared for request and answer shapes. The relay simulator was written apart from the client, so a mistake in one is not repeated in the other.

**Still possible without an account.** Nothing that would raise the evidence level.

**You do.**

1. Read [B2](#b2-vendor-terms-need-your-decision) and decide.
2. Run `vms-doctor` and choose case `S1`. It takes about ten minutes for each service. Follow [the walkthrough](HARDWARE_VALIDATION.md#walkthrough-case-s1-on-your-ezviz-or-hik-connect-account).
3. Run `vms-doctor export` and share the file. If a step failed with a number such as `code=1015`, that number is what a fix needs.

## B2. Vendor terms need your decision

**Reason.** Both services allow personal, non-commercial use. Unified VMS is also meant for businesses. Whether your use is covered is a legal question that code cannot answer.

**Evidence.**

| Term | [EZVIZ app terms](https://www.ezviz.com/legal/terms-of-service-app), updated 2025-08-27 | [Hik-Connect terms](https://www.hik-connect.com/views/terms/termsofservice.html), updated 2024-11-09 |
|---|---|---|
| Personal, non-commercial use only | Section 7 | Section 10 |
| No commercial exploitation or service bureau | Section 8 | Section 11 (ii) and (vii) |
| Account may not be transferred, password stays confidential | Section 5 | Section 6. Section 14 also forbids letting another person sign in as you |
| No reverse engineering, except where the law forbids that restriction | Section 8 (vi) | Section 11 (vi) |
| No circumvention of technical measures | Section 10 | Section 14 |
| A clause that names third-party clients, bots or interfaces | None found. Sections 19 to 27 were read in summary only | None found in the whole page |

**Tried.** Both pages were read. The connector uses no vendor key, solves no picture check and turns off no protection. The trial is off until an administrator turns it on, and the app says that the vendor's terms apply.

**Still possible.** Keep the trials off and connect the cameras on their own network or through a site gateway. That needs no vendor account.

**You do.** For your own home cameras, decide whether you accept the terms as written. For a business, ask the vendor in writing whether an owner may use their account in a third-party VMS. This page is a reading by engineers and not legal advice.

## B3. Imou Life has no route that fits the plan

**Reason.** Three routes exist, and each one meets a rule.

| Route | Why it is not used |
|---|---|
| Imou's OAuth for AI assistants (MCP) | It needs no registration, but Imou's guide sends self-built backends, batch jobs and multi-tenant systems to OpenAPI. It has no live video |
| Imou OpenAPI | It needs an App ID and App Secret from a developer project. Easy Connect promises no developer registration, and section 4.3 of the plan rules out a hidden project |
| The phone app's own sign-in, as the community bridge does it | Its video path carries service credentials from the vendor's client. Section 4.3 rules that out |

**Evidence.** [Imou's MCP guide](https://open.imoulife.com/book/zh/07-solutions/02.ai-assistant-mcp.html) states the scope. [Imou's OAuth guide](https://open.imoulife.com/book/03-guides/01.account-auth/02.oauth-user-devices.html) describes the project keys, an owner consent page and RTSP addresses for the consented cameras. [Home Assistant's Imou integration](https://www.home-assistant.io/integrations/imou/) asks each user for an App ID and App Secret and gives 30,000 free requests a month for each App ID. [Imou's own checklist](https://community.home-assistant.io/t/core-imou-integration-home-assistant-2026-9-setup-checklist-server-regions-and-entity-reference/1025419) says cloud streams and snapshots use that quota.

**Tried.** The OAuth metadata was read from `mcp-sg.imoulife.com`. It offers dynamic registration and device authorization without a developer account. No client was registered, because the guide excludes this kind of product.

**Still possible.** With your agreement, a connector for OpenAPI can be built. Its keys would live in the gateway's secret store, and each owner would confirm on Imou's page. This is the only documented route with live video.

**You do.** Choose one.

- Ask `service.global@imou.com` this question. "May a locally installed VMS, run by the camera owner, use the MCP OAuth sign-in to list the owner's cameras, and is live video planned for it?" A yes in writing opens the first route for the camera list.
- Accept a developer project for Imou only. Sign in at [open.imoulife.com](https://open.imoulife.com), open **Control board**, then **App Information**, and tell us that you have an App ID. Do not send the secret.
- Keep Imou on ONVIF or RTSP on the local network. That works today on models that offer it.

## B4. DMSS sign-in needs a key from Dahua's client

**Reason.** The DMSS app encrypts the password with an AES key and initialization vector that are fixed in Dahua's client. A request without them is not understood. Section 4.3 of the plan forbids keys taken from a vendor's client, and so does your instruction not to extract application secrets.

**Evidence.** [`Loic760/DMSS-HACS`](https://github.com/Loic760/DMSS-HACS) at commit `18a6781` contains the constants. It has no licence file, so its code could not be used either. Dahua's [DoLynk Developer page](https://www.dahuasecurity.com/products/software/dolynk-cloud/doylnk-product/eco) is the documented route for other platforms. It describes a free developer account, a company check of one to two business days and cloud live video. It does not say that the owner of a DMSS account can grant access to a third-party app.

**Tried.** The page and Dahua's DMSS documentation were searched for a consumer grant like OAuth. None was found.

**Still possible.** A DoLynk connector, if you register as a company and Dahua confirms that owners can grant access to their DMSS devices.

**You do.** Choose one.

- Register at [open.dolynkcloud.com](https://open.dolynkcloud.com/) as a company and ask support this question. "Can the owner of a DMSS account authorize our application to list and play their devices, without moving the devices to another account?" Share the answer, not the keys.
- Keep Dahua on CGI, ONVIF and RTSP on the local network or through a site gateway. That works today in tests.

## B5. P2P by serial number needs a service identity

**Reason.** Dahua's Easy4IP service answers only requests signed with a service username, a key and a second key for device details. Earlier builds of Unified VMS carried the ones of another client. Section 4.3 of the plan rules that out, so they were removed.

**Effect on existing users.** An installation that reaches a Dahua or Imou device by serial number only loses that connection when it updates. The saved device and password stay. [COMPATIBILITY.md](COMPATIBILITY.md#existing-p2p-installations) explains how to prepare.

**Evidence.** `load_p2p_profile` in `crates/vms-vendors/src/p2p.rs` reads the identity from the operating system's secret store. The test `an_unprovisioned_host_opens_no_tunnel` proves that nothing starts without it. Public projects that speak this protocol carry fixed keys and name no way to get your own. No page by Dahua or Imou that issues such an identity was found.

**Tried.** The transport itself was audited and hardened. It passes on loopback with lost, repeated and reordered packets, a refused password, a lost session and a fallback to the relay. See [P2P_AUDIT.md](P2P_AUDIT.md).

**Still possible.** A [site gateway](REMOTE_ACCESS.md) gives remote access without P2P and without open camera ports.

**You do.** Ask your Dahua or Imou partner contact whether they issue a P2P service identity for third-party software. If they give you one:

1. Run `vms-doctor p2p-profile`. It asks for the three values at hidden prompts and keeps them in the operating system's secret store.
2. Start the app or gateway with `UVMS_ENABLE_LEGACY_P2P=1`.
3. Run cases `D2` and `I1` in `vms-doctor`.

Do not use keys copied from another program.

## B6. No real camera or recorder has been tested

**Reason.** The development computer has no camera or recorder on its network. The simulator answers as the documentation says a device answers. It cannot show how a certain firmware behaves.

**Evidence.** Every record so far is stamped `simulated: true`. A simulated run never closes a case.

**Tried.** Hikvision ISAPI, Dahua CGI, EZVIZ local RTSP, ONVIF and generic RTSP run against the simulator, with a decoded picture, reconnects, wrong passwords and stopped devices.

**Still possible without a device.** Nothing that would raise the evidence level.

**You do.** Run these cases with `vms-doctor`. Each takes about seven minutes.

| You own | Cases |
|---|---|
| A Hikvision recorder or camera | `H1`, and `N2` on a device you can unlock |
| A Dahua recorder or camera | `D1` |
| An EZVIZ camera | `E1`, `E2` and `S1` |
| An Imou camera | `I2` |
| A Hik-Connect account | `S1` |

[HARDWARE_VALIDATION.md](HARDWARE_VALIDATION.md) has the steps, the expected results and help for each brand.

## B7. No physical phone has been tested

**Reason.** Playwright runs desktop engines with a phone's size, touch and user agent. Its WebKit on Windows has no camera and no H.264 Media Source. A real iPhone has both.

**Evidence.** The browser suite labels these runs `emulation`. See [what it does not prove](../apps/gateway/web/e2e/README.md#what-it-does-not-prove).

**Tried.** Every web flow runs on Android Chrome emulation and iOS WebKit emulation, including label photos, a refused camera, account sign-in and live video. The scan with a live camera runs on Chrome with a film as the camera. WebKit skips it, because it cannot do that.

The same flows also ran in Android's own Chrome 145 on the Android 17 emulator. That found three faults that desktop emulation had missed, and they are fixed. The run is labelled `virtual phone`. See [how to repeat it](../apps/gateway/web/e2e/README.md#run-it-on-the-android-emulator).

**Still possible without a phone.** Nothing for the iPhone, because Apple's simulator needs a Mac. An emulator cannot prove a real camera, a mobile network or a certain phone model.

**You do.** Give the gateway an HTTPS address with [Tailscale Serve or another option](REMOTE_ACCESS.md), because phones allow the camera only on HTTPS. Then run the guided cases `A8`, `A9` and `G1` with the phone in your hand. See [Testing on a phone](HARDWARE_VALIDATION.md#testing-on-a-phone).

## B8. macOS and Linux were not built

**Reason.** The work ran on Windows. The computer has no WSL, Docker or Mac. The project's CI builds the libraries and the gateway on Ubuntu, but it runs only for a pull request or a push to `main`. You asked for no push without your approval. No CI job runs the macOS desktop tests. Only the release workflow builds for macOS.

**Evidence.** `.github/workflows/ci.yml` runs on `ubuntu-24.04` and `windows-2022`. `.github/workflows/release.yml` adds `macos-15`.

**Tried.** CI's own lint step ran here for Linux and for macOS on Apple silicon, with every library, the gateway, the tools and all tests, and no warning. That step checks the code and links nothing, so no test ran. The desktop app was left out, as in CI on Ubuntu, because its graphics libraries need the target system.

**You do.** Approve a branch and a draft pull request, without a merge or release. CI then checks Linux. For macOS, run `cargo test --locked --workspace` on a Mac.
