Unified VMS for macOS
=====================

1. Install GStreamer with Homebrew:    brew install gstreamer
2. Move "Unified VMS.app" to /Applications.
3. The app is not notarized. Before the first start, run:
       xattr -dr com.apple.quarantine "/Applications/Unified VMS.app"
   then open it normally.

Data: ~/Library/Application Support/UnifiedVMS (set VMS_DATA_DIR to change it).
Device passwords are kept in the macOS Keychain, never in the database.
