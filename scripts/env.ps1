# Dot-source in PowerShell: `. .\scripts\env.ps1`
$gst = 'C:\Program Files\gstreamer\1.0\msvc_x86_64'
$env:GSTREAMER_1_0_ROOT_MSVC_X86_64 = "$gst\"
$env:PKG_CONFIG = "$gst\bin\pkg-config.exe"
$env:PKG_CONFIG_PATH = "$gst\lib\pkgconfig"
$env:PATH = "$gst\bin;$env:PATH"
