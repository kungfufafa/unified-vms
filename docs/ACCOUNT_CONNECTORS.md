# Consumer account connectors

This page records what Unified VMS can do with an existing Hik-Connect, EZVIZ, Imou Life or DMSS account, how it does it, and what the evidence is. Evidence was gathered on 2026-12-21 and 2026-12-22. No real account was used.

## Status

| Account | Sign-in in Unified VMS | Developer registration needed | Reason |
|---|---|---|---|
| EZVIZ | Experimental, off by default | No | The account service evaluates the owner's own username and password without an app key |
| Hik-Connect | Experimental, off by default | No | Same service family at Hik-Connect addresses |
| Imou Life | Not offered | Only for the documented server route | The keyless OAuth route is documented for AI assistants, not for a VMS backend |
| DMSS | Not offered | Yes, for a documented route | The app's own login encrypts the password with a key taken from Dahua's client |

"Experimental" means that sign-in, the camera list, import and video are finished and pass their tests against a synthetic account service and a synthetic relay. Nobody has confirmed them with a real account yet. The evidence flags in the connector stay "untested" until somebody does. [BLOCKERS.md](BLOCKERS.md) says what is needed for that.

## Turning on a trial

An administrator who may manage devices everywhere turns a trial on per vendor. In the desktop app and the web app, open **Add device**, choose **Connect an existing account**, then **Try EZVIZ sign-in** or **Try Hik-Connect sign-in**.

Nothing is sent to a vendor before that. Turning the trial off stops sync and closes video that runs through the account. Linked accounts and imported cameras stay in the catalog. Unlinking an account still signs it out at the vendor while the trial is off, so no session is left behind. Both changes are written to the audit log as `vendor_account.trial`.

Read the vendor's terms before you turn a trial on. See [Terms](#terms).

## How EZVIZ and Hik-Connect sign-in works

The connector is `crates/vms-vendors/src/accounts/ezviz_family.rs`.

1. The person types the account's username and password. The password goes over HTTPS to the vendor's account service and is not stored.
2. The service may answer that the account belongs to another region. The connector follows that only to a fixed list of vendor domains, at most twice.
3. The service may ask for a one-time code by SMS or email, or show a picture with characters. The person answers it. The connector never reads or solves a picture.
4. The session goes to the operating system's password store. SQLite keeps a masked label, a fingerprint of the account id and the camera list. The fingerprint is keyed with the installation id below, so the database file alone does not show which account it is.
5. Cameras the person chooses are imported as `ezviz_account` or `hik_connect_account` devices. Their video comes [through the account](#video-through-the-account).

The service sees a random installation id, the terminal name "Unified VMS" and a service number for the app family. It sees no app key, secret or signature, because the service does not ask for one. The installation id is made at the first sign-in on this computer and kept in the operating system's password store. A backup of the database does not contain it.

| Situation | What the person sees |
|---|---|
| Wrong password or unknown account | The vendor rejected the username or password |
| Code or picture wrong | The same step again, marked as wrong |
| Too many attempts | The vendor blocked sign-in for now |
| Account signed in on too many devices | Remove a device in the vendor's app |
| Vendor ends the session | Sign in again. Sync, import and video stop until then |

Accounts created with Google, Facebook or Apple have no password of their own and cannot sign in here. [Home Assistant's EZVIZ page](https://www.home-assistant.io/integrations/ezviz/) states the same limit. Set a password in the vendor's app first, if it offers that.

### Video through the account

A camera sends its video to the vendor's relay. The app asks the account service for one stream, connects to the relay it names and turns the answer into a loopback stream that the normal player opens. The code is in `crates/vms-vendors/src/relay/`.

- Whoever may watch the camera in Unified VMS may start its video. Only the application uses the vendor session. The person watching never receives it.
- Several players of one camera share one relay connection. It ends ten seconds after the last one leaves.
- An encrypted camera needs its verification code. The code stays on the computer that runs the app or gateway, where it opens the picture. It is never sent to the vendor.
- After a failure the app waits before it asks the vendor again. The wait starts at 5 seconds and doubles up to 60. A changed verification code ends the wait.
- The tile says why there is no video, for example an offline camera, a missing or wrong code, or an ended vendor session.
- Unlinking the account, turning the trial off or a camera that leaves the account ends its video at once. That also holds while the video is still starting.
- The app connects only to relays on public addresses. It stops when a stream sends more setup data than a video format can need.

[COMPATIBILITY.md](COMPATIBILITY.md#cloud-video-through-an-account) lists what the synthetic relay proves and what only a real camera can.

### Evidence that no developer key is needed

These requests were sent with a generic client name and a made-up address, `nobody@example.invalid`.

| Request | Answer | Meaning |
|---|---|---|
| `GET /v3/users/publickey` on `api.hik-connect.com`, `apiisgp.hik-connect.com`, `apiieu.ezvizlife.com` and `apiisgp.ezvizlife.com` | HTTP 200 | The service is reachable without registration, in Singapore too |
| `POST /v3/users/login/v5` with a client type and an installation id | Code 1226 | The credentials were evaluated and refused |
| The same request without a client type | Code 400 | A client type number is required. It is not a secret |

A refused made-up account proves that the route evaluates credentials. It does not prove that a real account lists cameras or plays video.

## Imou Life

Three routes exist. None fits this product today. [BLOCKERS.md](BLOCKERS.md#b3-imou-life-has-no-route-that-fits-the-plan) lists your options.

**Official OAuth for assistants.** `https://mcp-sg.imoulife.com/.well-known/oauth-authorization-server` answers HTTP 200 and offers dynamic client registration, PKCE and device authorization. No developer account is needed. The tools cover the device list, details and a snapshot. They do not include live video. [Imou's guide](https://open.imoulife.com/book/zh/07-solutions/02.ai-assistant-mcp.html) says that self-built backends, batch jobs and multi-tenant systems should use OpenAPI and not depend on MCP. A VMS is such a backend, so using this route needs Imou's agreement.

**OpenAPI.** It needs a developer project with an App ID and App Secret. Two forms exist.

- The owner uses a project on their own account. [Home Assistant's Imou integration](https://www.home-assistant.io/integrations/imou/), part of Home Assistant since version 2026.7, works this way. Each App ID includes 30,000 free requests a month. Imou's team says that [live streams and snapshots use the same quota](https://community.home-assistant.io/t/core-imou-integration-home-assistant-2026-9-setup-checklist-server-regions-and-entity-reference/1025419).
- One project serves many owners. [Imou's OAuth guide](https://open.imoulife.com/book/03-guides/01.account-auth/02.oauth-user-devices.html) has the owner confirm on Imou's own page. The server then gets a token for the chosen cameras and an RTSP address for each stream. The project's secret has to stay on a server.

Both break the promise that Easy Connect needs no developer registration.

**The phone app's sign-in.** The [community bridge](https://github.com/home-assistant-plugins/imou-life) uses it, and its video path carries service credentials from the vendor's client. The implementation plan rules that out in section 4.3.

Since 2026-12-01 Imou also lets owners block other clients. [Its notice](https://www.imou.com/en/isrc/39) describes the switch under **Me › Settings › Account and Security › Third-Party Client Authorization**.

## DMSS

[`Loic760/DMSS-HACS`](https://github.com/Loic760/DMSS-HACS) (commit `18a6781`, 2026-10-31, no licence file) shows that a DMSS account can sign in without registration. Its request encrypts the password with a fixed AES key and initialization vector taken from Dahua's client. Section 4.3 of the implementation plan forbids application keys taken from a vendor's client, so this route is not implemented.

Dahua points third-party platforms to [DoLynk Developer](https://www.dahuasecurity.com/my/products/software/dolynk-cloud/doylnk-product/eco), which needs registration. Its page describes a free account and a company check of one to two business days. It does not mention a way for the owner of a DMSS account to grant access. See [your options](BLOCKERS.md#b4-dmss-sign-in-needs-a-key-from-dahuas-client).

## Projects reviewed

| Project | Licence | Reviewed | Used for |
|---|---|---|---|
| [`RenierM26/pyEzvizApi`](https://github.com/RenierM26/pyEzvizApi) | Apache-2.0 | `081696a`, 2026-12-20 | Request and answer shapes of the EZVIZ account service |
| [Home Assistant core, EZVIZ](https://github.com/home-assistant/core) | Apache-2.0 | Pins `pyezvizapi==2.6.0` | Sign-in limits, 2FA behaviour, local RTSP requirements |
| [`cristianojmiranda/hikcloudstream`](https://github.com/cristianojmiranda/hikcloudstream) | Apache-2.0 | `bf16010` | Video relay framing |
| [`guilhermekollet/cloud-cam-viewer`](https://github.com/guilhermekollet/cloud-cam-viewer) | MIT, parts Apache-2.0 | Reports a live Hik-Connect test on 2026-11-03 | Cross-check of the relay |
| [`itsluminous/HikViewer`](https://github.com/itsluminous/HikViewer) | MIT | `263b96f`, 2026-12-07 | Cross-check of the camera list |
| [`tomasbedrich/hikconnect`](https://github.com/tomasbedrich/hikconnect) and [its Home Assistant integration](https://github.com/tomasbedrich/home-assistant-hikconnect) | AGPL-3.0 | Active in December 2026, integration 3.5.3 | Facts only. No code was copied, because of the licence |
| [`home-assistant-plugins/imou-life`](https://github.com/home-assistant-plugins/imou-life) | See repository | December 2026 | Imou assessment above |
| [Home Assistant core, Imou](https://www.home-assistant.io/integrations/imou/) | Apache-2.0 | Documentation, integration since 2026.7 | Shows that the official route asks each user for an App ID and App Secret |
| [Home Assistant ONVIF](https://www.home-assistant.io/integrations/onvif/) | Apache-2.0 | Documentation | Local route, already supported here |

Earlier versions of the progress record said the Hik-Connect integration was no longer maintained. That was wrong.

## Terms

The [EZVIZ app terms](https://www.ezviz.com/legal/terms-of-service-app), updated 2025-08-27, allow personal, non-commercial use. Section 8 forbids reverse engineering except where the law forbids that restriction. Section 10 forbids circumventing technical measures. No clause that names third-party clients was found, but sections 19 to 27 were only read in summary.

The [Hik-Connect terms](https://www.hik-connect.com/views/terms/termsofservice.html), updated 2024-11-09, are close to the same. Section 10 limits the licence to personal, non-commercial use. Section 11 forbids reverse engineering with the same exception, and commercial exploitation. Section 14 forbids circumventing technical measures and letting another person sign in as you. No clause about third-party clients, bots or interfaces was found on the whole page. [BLOCKERS.md](BLOCKERS.md#b2-vendor-terms-need-your-decision) compares both.

This is a reading by engineers, not legal advice. A business that wants to rely on these accounts should ask the vendor for permission in writing.

## Known limits

- Recordings, PTZ and talk do not work through an account. Use the device's own address for those.
- Encrypted cameras need their verification code. It is the 6 capital letters on the label, or the video encryption password set in the vendor's app. Add it under **Edit connection** in the desktop app or **Edit device** in the web app.
- The vendor can change or close this service at any time.
- A camera that sends H.265 with readable headers but encrypts the pictures between key pictures is not recognized as encrypted. Its picture breaks up.
- Whether a camera is owned or shared is shown as unknown, because no field for it has been verified.

## What proves a connector

Section 1.3 of the implementation plan sets the bar. For each vendor and region, somebody with an authorized account has to confirm sign-in, a second factor, the camera list, a first video frame on the local network and from another network, session renewal and unlinking. Case S1 of `vms-doctor` covers all of it except the import and the VMS roles, which are cases A1 to A8. [HARDWARE_VALIDATION.md](HARDWARE_VALIDATION.md) has the steps. After that, change the connector's `ConnectorEvidence` values from `Untested` to `Proven`, and the trial switch disappears.
