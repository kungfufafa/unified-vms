# Source this in Git Bash on Windows: `source scripts/env.sh`
# Points the gstreamer-rs build at the official MSVC GStreamer runtime+devel install.
GST_ROOT_UNIX="/c/Program Files/gstreamer/1.0/msvc_x86_64"
export GSTREAMER_1_0_ROOT_MSVC_X86_64='C:\Program Files\gstreamer\1.0\msvc_x86_64\'
export PKG_CONFIG="$GST_ROOT_UNIX/bin/pkg-config.exe"
export PKG_CONFIG_PATH='C:\Program Files\gstreamer\1.0\msvc_x86_64\lib\pkgconfig'
export PATH="$GST_ROOT_UNIX/bin:$PATH"
