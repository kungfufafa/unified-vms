Unified VMS for macOS (Apple Silicon and Intel, macOS 11+)
==========================================================

1. Open the .dmg and drag "Unified VMS" onto Applications.
2. Start Unified VMS from Applications or Launchpad.

GStreamer is included in the app; nothing else needs to be installed.

Builds made without the project's Apple Developer ID are not notarized. macOS then says the app
"is damaged" or "cannot be verified". Open it anyway with:
    xattr -dr com.apple.quarantine "/Applications/Unified VMS.app"

Data: ~/Library/Application Support/UnifiedVMS (set VMS_DATA_DIR to change it).
Device passwords are kept in the macOS Keychain, never in the database.
