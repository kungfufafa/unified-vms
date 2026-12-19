# Dot-source in PowerShell: `. .\scripts\env.ps1`
$candidates = @(
    'C:\Program Files\gstreamer\1.0\msvc_x86_64',
    (Join-Path $env:LOCALAPPDATA 'gstreamer\1.0\msvc_x86_64'),
    'C:\gstreamer\1.0\msvc_x86_64'
)
$gst = $candidates | Where-Object { Test-Path (Join-Path $_ 'lib\pkgconfig') } | Select-Object -First 1
if (-not $gst) {
    $gst = $candidates[0]
}
$env:GSTREAMER_1_0_ROOT_MSVC_X86_64 = "$gst\"
$env:PKG_CONFIG = "$gst\bin\pkg-config.exe"
$env:PKG_CONFIG_PATH = "$gst\lib\pkgconfig"
$env:PATH = "$gst\bin;$env:PATH"
