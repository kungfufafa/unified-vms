Unified VMS for Linux (x86_64, glibc 2.35+)
==========================================

1. Install GStreamer and the graphics libraries. Debian/Ubuntu:
       sudo apt install gstreamer1.0-plugins-base gstreamer1.0-plugins-good \
         gstreamer1.0-plugins-bad gstreamer1.0-libav libxkbcommon-x11-0 \
         libvulkan1 mesa-vulkan-drivers
   Fedora:
       sudo dnf install gstreamer1-plugins-base gstreamer1-plugins-good \
         gstreamer1-plugins-bad-free gstreamer1-libav libxkbcommon-x11 \
         vulkan-loader mesa-vulkan-drivers
2. Run ./unified-vms. To add it to the application menu:
       install -Dm755 unified-vms ~/.local/bin/unified-vms
       install -Dm644 unified-vms.desktop ~/.local/share/applications/unified-vms.desktop
       install -Dm644 unified-vms.png ~/.local/share/icons/hicolor/512x512/apps/unified-vms.png

A Vulkan-capable GPU driver is required. Device passwords are kept in a local
AES-256-GCM encrypted vault (`0600` owner-only permissions) inside the data directory.
Data: $XDG_DATA_HOME/UnifiedVMS or ~/.local/share/UnifiedVMS.
