# Source this in Git Bash on Windows: `source scripts/env.sh`
# Points the gstreamer-rs build at the official MSVC GStreamer runtime+devel install,
# looking in the same places as env.ps1.
GST_ROOT_UNIX="/c/Program Files/gstreamer/1.0/msvc_x86_64"
for candidate in \
    "$GST_ROOT_UNIX" \
    "$(cygpath -u "${LOCALAPPDATA:-C:\\}")/gstreamer/1.0/msvc_x86_64" \
    "/c/gstreamer/1.0/msvc_x86_64"; do
    if [ -d "$candidate/lib/pkgconfig" ]; then
        GST_ROOT_UNIX="$candidate"
        break
    fi
done
unset candidate
GST_ROOT_WIN="$(cygpath -w "$GST_ROOT_UNIX")"
export GSTREAMER_1_0_ROOT_MSVC_X86_64="$GST_ROOT_WIN\\"
export PKG_CONFIG="$GST_ROOT_UNIX/bin/pkg-config.exe"
export PKG_CONFIG_PATH="$GST_ROOT_WIN\\lib\\pkgconfig"
export PATH="$GST_ROOT_UNIX/bin:$PATH"
unset GST_ROOT_WIN
