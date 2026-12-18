Unified VMS for Windows (x86_64)
================================

Installer (`unified-vms-*-windows-x86_64-setup.exe`):
  Run the setup executable to install into %LOCALAPPDATA%\Programs\Unified VMS
  (no administrator prompt required) with Start Menu and optional Desktop shortcuts
  and standard Windows uninstall support. New releases update in place via
  Help / status bar -> "Update & Restart" without losing cameras or passwords.

Portable zip (`unified-vms-*-windows-x86_64.zip`):
  Extract anywhere writable and run bin\unified-vms.exe. The GStreamer runtime and
  plugins are included in both packages.

Requirements: Windows 10 or 11 (or Server 2019+), Direct3D 11 graphics.

Data: %LOCALAPPDATA%\UnifiedVMS (set VMS_DATA_DIR to change it).
Device passwords are kept in Windows Credential Manager, never in the database.

First start: click "Create administrator" (it becomes the system owner), then
add your first recorder or camera; its site is created on the Review step.
Moving from another computer? Choose "Import a setup file" on that screen.
Diagnostics: bin\gst-inspect-1.0.exe lists the bundled GStreamer plugins.
