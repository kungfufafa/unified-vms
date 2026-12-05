Unified VMS for Windows (x86_64)
================================

Run bin\unified-vms.exe. No other installation is needed: the GStreamer
runtime and the plugins the app uses are included.

Requirements: Windows 10 or 11 (or Server 2019+), Direct3D 11 graphics.

Data: %LOCALAPPDATA%\UnifiedVMS (set VMS_DATA_DIR to change it).
Device passwords are kept in Windows Credential Manager, never in the database.

First start: create the System Owner account, then add a site and your devices.
Diagnostics: bin\gst-inspect-1.0.exe lists the bundled GStreamer plugins.
