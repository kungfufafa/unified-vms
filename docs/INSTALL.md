## Install

| Platform | Download | Setup |
| --- | --- | --- |
| Windows 10/11 x86_64 | `unified-vms-*-windows-x86_64.zip` | Unzip, run `bin\unified-vms.exe`. GStreamer is included. |
| macOS 13+ (Apple Silicon / Intel) | `unified-vms-*-macos-arm64.zip` / `*-macos-x86_64.zip` | `brew install gstreamer`, move `Unified VMS.app` to Applications, run `xattr -dr com.apple.quarantine "/Applications/Unified VMS.app"` once (the app is not notarized). |
| Linux x86_64 (glibc 2.35+) | `unified-vms-*-linux-x86_64.tar.gz` | Install GStreamer base/good/bad/libav plugins, `libxkbcommon-x11`, a Vulkan driver and a Secret Service keyring (see `README.txt`), then run `./unified-vms`. |

On first start, create the System Owner account, then add a site and your devices. Device passwords
are kept in the OS keyring (Credential Manager, Keychain or Secret Service), never in the database.
`SHA256SUMS.txt` lists the checksum of every download.

## Status

Pre-release. Tested end to end only against the bundled synthetic RTSP simulator and mock Hikvision
recorder on Windows. Dahua, Hikvision and EZVIZ hardware, GPU decoding and the 16-camera target are
not yet verified; macOS and Linux builds are compiled in CI but not yet tested interactively.
