$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing, System.Windows.Forms
Add-Type @'
using System; using System.Runtime.InteropServices;
public static class U {
  [DllImport("user32.dll")] public static extern void keybd_event(byte vk, byte scan, uint flags, UIntPtr extra);
  [DllImport("user32.dll")] public static extern void mouse_event(uint flags, int x, int y, uint data, UIntPtr extra);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int w, int t, uint flags);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [StructLayout(LayoutKind.Sequential)] public struct R { public int L, T, Rt, B; }
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out R r);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
}
'@
New-Item -ItemType Directory -Force shots | Out-Null
$config = "$env:APPDATA\saw-auto-clicker\config.toml"
New-Item -ItemType Directory -Force (Split-Path $config) | Out-Null
$script:failed = $false
function Shot($n) {
  $b = [Windows.Forms.Screen]::PrimaryScreen.Bounds
  $i = New-Object Drawing.Bitmap $b.Width, $b.Height
  [Drawing.Graphics]::FromImage($i).CopyFromScreen(0, 0, 0, 0, $i.Size)
  $i.Save("$pwd\shots\$n.png")
}
# Positions are those of the window at 238,206 in the first run, moved to the top.
function Start-App($toml) {
  Set-Content $config $toml
  $script:p = Start-Process target\debug\saw-app.exe -PassThru
  for ($i = 0; $i -lt 60; $i++) { Start-Sleep -Milliseconds 500; $p.Refresh(); if ($p.MainWindowHandle -ne 0) { break } }
  for ($i = 0; $i -lt 20; $i++) {
    Start-Sleep 1; $p.Refresh(); $h = $p.MainWindowHandle
    [U]::SetWindowPos($h, [IntPtr]::Zero, 238, 0, 0, 0, 1) | Out-Null
    [U]::SetForegroundWindow($h) | Out-Null
    Start-Sleep 1
    $r = New-Object U+R; [U]::GetWindowRect($h, [ref]$r) | Out-Null
    if ($r.T -eq 0 -and $r.B -gt 500 -and [U]::GetForegroundWindow() -eq $h) { break }
  }
  "started: title '$($p.MainWindowTitle)' top $($r.T) bottom $($r.B) foreground $([U]::GetForegroundWindow() -eq $h) after $i"
}
function Stop-App { $p.Kill(); $p.WaitForExit(); Start-Sleep 1 }
function Click($x, $y) {
  [U]::SetCursorPos($x, $y - 206) | Out-Null; Start-Sleep -Milliseconds 200
  [U]::mouse_event(2, 0, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 80
  [U]::mouse_event(4, 0, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 400
}
function ClickKey { Click 660 458 }
function Press($vk, $scan, $ext) {
  [U]::keybd_event($vk, $scan, $ext, [UIntPtr]::Zero); Start-Sleep -Milliseconds 40
  [U]::keybd_event($vk, $scan, $ext + 2, [UIntPtr]::Zero); Start-Sleep -Milliseconds 500
}
function Saved($line, $what) {
  $text = Get-Content $config
  if ($text -contains $line) { "ok: $what" } else { "FAILED: $what; saved: $($text -join ' / ')"; $script:failed = $true }
}
$base = "cps = 10`nbuttons = `"key`"`nheld_key = `"E`"`napps = [`"game.exe`"]`n"

Start-App $base
ClickKey; Shot '1-waiting'
Press 0xA2 0x1D 0; Shot '2-left-ctrl'; Saved 'held_key = "Left Ctrl"' 'Left Ctrl'
Press 0x51 0x10 0; Saved 'held_key = "Left Ctrl"' 'a key pressed after the choice changes nothing'
Click 660 716; Shot '3-hotkey-list'; Press 0x1B 0x01 0
foreach ($k in @(
  @('Right Ctrl', 0xA3, 0x1D, 1), @('Left Shift', 0xA0, 0x2A, 0), @('Space', 0x20, 0x39, 0), @('Tab', 0x09, 0x0F, 0),
  @('Enter', 0x0D, 0x1C, 0), @('Left Alt', 0xA4, 0x38, 0), @('Key 20', 0x14, 0x3A, 0), @('Key 186', 0xBA, 0x27, 0),
  @('Key 103', 0x67, 0x47, 0), @('Key 27', 0x1B, 0x01, 0), @('Left Win', 0x5B, 0x5B, 1))) {
  ClickKey; Press $k[1] $k[2] $k[3]
  Saved "held_key = `"$($k[0])`"" $k[0]
  Shot "4-$($k[0])"
}
Press 0x1B 0x01 0; Start-Sleep 1
Stop-App

Start-App $base
ClickKey; Shot '5a-one-click'; ClickKey; Shot '5b-two-clicks'; Press 0x51 0x10 0; Shot '5c-q'; Saved 'held_key = "E"' 'a second click cancels'
ClickKey; Click 655 307; Press 0x31 0x02 0; Press 0x35 0x06 0; Press 0x0D 0x1C 0; Shot '5-typed-speed'
Saved 'held_key = "E"' 'typing a speed instead cancels'
Stop-App

Start-App ($base + "hotkey = `"Ctrl+Alt+F8`"`n")
ClickKey; Press 0xA2 0x1D 0; Shot '6-refused'
Saved 'held_key = "E"' 'Ctrl is refused beside Ctrl+Alt+F8'
Stop-App

Start-App ($base.Replace('"E"', '"Left Ctrl"') + "hotkey = `"F8`"`n")
Click 454 716; Start-Sleep 2; Shot '7-loaded'
Saved 'hotkey = "F8"' "the hotkey's Ctrl can't be chosen"
Stop-App
if ($script:failed) { exit 1 }
