# Waits for the main window of a running unified-vms process, checks it stays up, saves a
# screenshot and closes it. Prints one JSON line. Used by e2e/run.mjs on Windows.
param([int]$ProcessId, [string]$Screenshot, [int]$StaySeconds = 5)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class UvmsWindow {
  [StructLayout(LayoutKind.Sequential)] public struct Rect { public int Left, Top, Right, Bottom; }
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr window, out Rect rect);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr window);
  [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr window, IntPtr dc, uint flags);
}
'@

function Find-Window {
  $process = Get-Process -Id $ProcessId -ErrorAction SilentlyContinue
  if (-not $process) { return $null }
  $process.Refresh()
  if ($process.MainWindowHandle -eq [IntPtr]::Zero -or -not [UvmsWindow]::IsWindowVisible($process.MainWindowHandle)) { return $null }
  $process
}

$result = [ordered]@{ appeared = $false; stayed = $false; title = $null; width = 0; height = 0; colors = 0; closed = $false; waitedMs = 0 }
$clock = [Diagnostics.Stopwatch]::StartNew()
$process = $null
while ($clock.Elapsed.TotalSeconds -lt 90 -and -not $process) {
  if (-not (Get-Process -Id $ProcessId -ErrorAction SilentlyContinue)) { break }
  $process = Find-Window
  if (-not $process) { Start-Sleep -Milliseconds 250 }
}
$result.waitedMs = [int]$clock.Elapsed.TotalMilliseconds
if ($process) {
  $result.appeared = $true
  $result.title = $process.MainWindowTitle
  $handle = $process.MainWindowHandle
  Start-Sleep -Seconds $StaySeconds
  $again = Find-Window
  $result.stayed = [bool]($again -and $again.MainWindowHandle -eq $handle)
  $rect = New-Object UvmsWindow+Rect
  [void][UvmsWindow]::GetWindowRect($handle, [ref]$rect)
  $result.width = $rect.Right - $rect.Left
  $result.height = $rect.Bottom - $rect.Top
  if ($result.width -gt 0 -and $result.height -gt 0) {
    $bitmap = New-Object Drawing.Bitmap $result.width, $result.height
    $graphics = [Drawing.Graphics]::FromImage($bitmap)
    $dc = $graphics.GetHdc()
    # PW_RENDERFULLCONTENT captures DirectX content even when other windows cover it.
    [void][UvmsWindow]::PrintWindow($handle, $dc, 2)
    $graphics.ReleaseHdc($dc)
    $graphics.Dispose()
    $seen = @{}
    for ($x = 0; $x -lt $bitmap.Width; $x += [Math]::Max(1, [int]($bitmap.Width / 40))) {
      for ($y = 0; $y -lt $bitmap.Height; $y += [Math]::Max(1, [int]($bitmap.Height / 40))) { $seen[$bitmap.GetPixel($x, $y).ToArgb()] = $true }
    }
    $result.colors = $seen.Count
    $bitmap.Save($Screenshot, [Drawing.Imaging.ImageFormat]::Png)
    $bitmap.Dispose()
  }
  [void]$process.CloseMainWindow()
  $result.closed = $process.WaitForExit(20000)
}
$result | ConvertTo-Json -Compress
