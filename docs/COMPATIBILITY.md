# Vendor compatibility matrix

Legend: **Impl** = implemented and covered by fixture/unit tests; **Sim** = verified end-to-end against
the synthetic RTSP simulator; **HW** = verified on real hardware; **Unsupported** = returns a typed
`UnsupportedCapability` error with a reason.

No real Dahua, Hikvision or EZVIZ device was available in the development environment, so **no row is
hardware-verified yet**. Hardware evidence is required before pilot gate G1 (PRD §11).

| Capability | Dahua (CGI) | Hikvision (ISAPI) | EZVIZ (local) | Generic RTSP |
|---|---|---|---|---|
| Device probe (model/firmware/serial) | Impl (`magicBox.cgi`) | Impl (`/ISAPI/System/deviceInfo`) | Static capability declaration (no local API) | Static declaration; live path checked on first play |
| Channel enumeration | Impl (`ChannelTitle`) | Impl (`InputProxy/channels`, `Video/inputs`) | Channel 1 (multi-channel via manual channels) | Manual channels with path overrides |
| Live main/sub stream | Impl (`/cam/realmonitor`) | Impl (`/Streaming/Channels/N01|N02`) | Impl (`/h264/chN/main|sub/av_stream`) | Impl + **Sim** |
| Digest auth (HTTP) | Impl | Impl | n/a | n/a |
| RTSP auth (Digest) | Impl | Impl | Impl | Impl + **Sim** |
| Recording search | Impl (`mediaFileFind.cgi`, paged, finder always destroyed) | Impl (`ContentMgmt/search`, ≤20 pages × 100) | Unsupported (needs EZVIZ Open Platform cloud) | Unsupported |
| Timeline playback | Impl (`/cam/playback`) | Impl (`/Streaming/tracks`) | Unsupported (cloud) | Unsupported |
| Clock / timezone offset | Impl (`getCurrentTime`) | Impl (`/ISAPI/System/time`) | Not available | Not available |
| PTZ detection | Impl (capability flag only) | Impl (capability flag only) | Not detected | Not detected |
| HTTPS | Verified TLS only; plain-HTTP Basic auth is refused | same | n/a | n/a |

Notes
- Recording times are sent to devices in device-local time using the probed clock offset and site
  timezone; all storage and UI calculations use UTC half-open ranges `[start, end)`.
- EZVIZ recordings live on the device SD card / cloud and are only reachable through the EZVIZ Open
  Platform API, which needs an AppKey/Secret that is not configured. This is reported in the UI.
