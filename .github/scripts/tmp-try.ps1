$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, System.Drawing, System.Windows.Forms
Add-Type @'
using System; using System.Runtime.InteropServices;
public static class U {
  [DllImport("user32.dll")] public static extern void keybd_event(byte vk, byte scan, uint flags, UIntPtr extra);
  [DllImport("user32.dll")] public static extern void mouse_event(uint flags, int x, int y, uint data, UIntPtr extra);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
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
function Texts {
  $all = $script:win.FindAll('Descendants', [Windows.Automation.Condition]::TrueCondition)
  @($all | ForEach-Object { $_.Current } | Where-Object { $_.Name })
}
function Start-App($toml) {
  Set-Content $config $toml
  $script:p = Start-Process target\debug\saw-app.exe -PassThru
  for ($i = 0; $i -lt 60; $i++) { Start-Sleep -Milliseconds 500; $p.Refresh(); if ($p.MainWindowHandle -ne 0) { break } }
  [U]::SetForegroundWindow($p.MainWindowHandle) | Out-Null
  $script:win = [Windows.Automation.AutomationElement]::FromHandle($p.MainWindowHandle)
  Texts | Out-Null
  Start-Sleep 3
}
function Stop-App { $p.Kill(); $p.WaitForExit(); Start-Sleep 1 }
function Click($name) {
  $e = Texts | Where-Object { $_.Name -eq $name } | Select-Object -Last 1
  if (!$e) { throw "no '$name' among: $((Texts | ForEach-Object Name) -join ' | ')" }
  $r = $e.BoundingRectangle
  [U]::SetCursorPos($r.X + $r.Width / 2, $r.Y + $r.Height / 2) | Out-Null
  Start-Sleep -Milliseconds 200
  [U]::mouse_event(2, 0, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 80
  [U]::mouse_event(4, 0, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 500
}
function Press($vk, $scan, $ext) {
  [U]::keybd_event($vk, $scan, $ext, [UIntPtr]::Zero); Start-Sleep -Milliseconds 80
  [U]::keybd_event($vk, $scan, $ext + 2, [UIntPtr]::Zero); Start-Sleep -Milliseconds 700
}
function Expect($what, $ok) {
  if ($ok) { "ok: $what" } else { "FAILED: $what; shown: $((Texts | ForEach-Object Name) -join ' | ')"; $script:failed = $true }
}
function Shows($text) { [bool](Texts | Where-Object { $_.Name -like $text }) }
$base = "cps = 10`nbuttons = `"key`"`nheld_key = `"E`"`napps = [`"game.exe`"]`n"

Start-App $base
Shot '1-start'
Click 'E'; Shot '2-waiting'; Expect 'waits for a key' (Shows 'Press a key*')
$last = 'E'
foreach ($k in @(
  @('Left Ctrl', 0xA2, 0x1D, 0, 'Left Ctrl'), @('Right Ctrl', 0xA3, 0x1D, 1, 'Right Ctrl'),
  @('Right Shift', 0xA1, 0x36, 1, 'Right Shift'), @('Space', 0x20, 0x39, 0, 'Space'),
  @('Tab', 0x09, 0x0F, 0, 'Tab'), @('Enter', 0x0D, 0x1C, 0, 'Enter'), @('Left Alt', 0xA4, 0x38, 0, 'Left Alt'),
  @('Caps Lock', 0x14, 0x3A, 0, 'Key 20'), @(';', 0xBA, 0x27, 0, 'Key 186'), @('Esc', 0x1B, 0x01, 0, 'Key 27'))) {
  if (!(Shows 'Press a key*')) { Click $last }
  Press $k[1] $k[2] $k[3]
  Expect "$($k[0]) is shown" (Shows $k[0])
  Expect "$($k[0]) ended the wait" (!(Shows 'Press a key*'))
  $saved = Select-String '^held_key' $config | ForEach-Object Line
  Expect "$($k[0]) is saved: $saved" ($saved -eq "held_key = `"$($k[4])`"")
  if ($k[0] -in 'Left Ctrl', ';') { Shot "3-$($k[2])" }
  $last = (Texts | Where-Object { $_.Name -like $k[0] } | Select-Object -Last 1).Name
  if (!$last) { break }
}
Click $last; Click ((Texts | Where-Object { $_.Name -like 'Press a key*' }).Name)
Expect 'a second click cancels' (Shows $last)
Stop-App

Start-App ($base + "hotkey = `"Ctrl+Alt+F8`"`n")
Click 'E'; Press 0xA2 0x1D 0; Shot '4-refused'
Expect 'Ctrl is refused beside Ctrl+Alt+F8' (Shows '*Change the toggle hotkey first*')
Expect 'E stays' ((Get-Content $config -Raw) -match 'held_key = "E"')
Stop-App

Start-App ($base.Replace('"E"', '"Left Ctrl"') + "hotkey = `"F8`"`n")
Shot '5-loaded'
Click 'Ctrl'
Expect "the hotkey's Ctrl can't be chosen" ((Get-Content $config -Raw) -match 'hotkey = "F8"')
Stop-App
if ($script:failed) { exit 1 }
