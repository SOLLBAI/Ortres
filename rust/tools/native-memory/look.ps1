# The private memory of the app, the size of its window, and a picture of it, as proof of what was
# measured. Only for the runner: it captures the screen.
param([int]$Id, [string]$Picture)
$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Drawing
Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class Look {
  [StructLayout(LayoutKind.Sequential)] public struct Rect { public int Left, Top, Right, Bottom; }
  [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr window, out Rect rect);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr window, out Rect rect);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr window);
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
}
"@
[void][Look]::SetProcessDPIAware()
$process = Get-Process -Id $Id
$window = $process.MainWindowHandle
if ($window -eq [IntPtr]::Zero) { throw "The app has no window" }
$privateBytes = $process.PrivateMemorySize64
$client = New-Object Look+Rect
[void][Look]::GetClientRect($window, [ref]$client)
$frame = New-Object Look+Rect
[void][Look]::GetWindowRect($window, [ref]$frame)
[void][Look]::SetForegroundWindow($window)
Start-Sleep -Seconds 2
$width = $frame.Right - $frame.Left
$height = $frame.Bottom - $frame.Top
$bitmap = New-Object System.Drawing.Bitmap $width, $height
$graphics = [System.Drawing.Graphics]::FromImage($bitmap)
$graphics.CopyFromScreen($frame.Left, $frame.Top, 0, 0, $bitmap.Size)
$bitmap.Save($Picture)
@{ privateBytes = $privateBytes; width = $client.Right; height = $client.Bottom } | ConvertTo-Json -Compress
