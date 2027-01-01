<#
Drives the real Rlex on Windows the way a user does, and saves proof. The Linux counterpart
is scripts/verify/rlex.

  up [-Exe PATH]        open Rlex (by default the installed one) with throwaway data
  doctor                is this instance worth driving? (read-only)
  tree [TEXT]           what's on screen: role, name, position (only names with TEXT; fails if none)
  click NAME [-Nth N]   press the element with this name (N counts from 1)
  type TEXT             type into whatever has the keyboard
  key KEYS              in SendKeys' notation: {ESC}, {ENTER}, ^f, {RIGHT}
  wait TEXT [-Gone] [-Timeout S]   until some element's name contains TEXT
  shot NAME             screenshot and tree, into the evidence folder
  data FILE             a file Rlex saved (settings.json, sharing.json, rlex.db)
  restart               close and reopen Rlex on the same data
  down                  close it and delete what `up` made; keeps the evidence

Windows gives every program the same data folder, %APPDATA%\rlex, so there's one instance at a
time, and `up` refuses when that folder already exists: it could be someone's library.
#>
param(
  [Parameter(Mandatory, Position = 0)]
  [ValidateSet('up', 'doctor', 'tree', 'click', 'type', 'key', 'wait', 'shot', 'data', 'restart', 'down')]
  [string] $Command,
  [Parameter(Position = 1)] [string] $Text = '',
  [string] $Exe = "$env:LOCALAPPDATA\Programs\Rlex\rlex.exe",
  [int] $Nth = 1,
  [switch] $Gone,
  [int] $Timeout = 20
)
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$run = "$env:TEMP\rlex-verify"
$data = "$env:APPDATA\rlex"
$evidence = "$env:USERPROFILE\rlex-evidence"

Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, System.Windows.Forms, System.Drawing
Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class Native {
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr window);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr window, int how);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern void keybd_event(byte key, byte scan, uint what, IntPtr extra);
  [DllImport("user32.dll")] public static extern void mouse_event(uint what, uint x, uint y, int data, IntPtr extra);
}
'@
# Before anything asks for a position: elements and the mouse then agree on what a pixel is.
[Native]::SetProcessDPIAware() | Out-Null

# Past any pipeline, which could swallow it.
function Stop-With($message) { [Console]::Error.WriteLine("rlex: $message"); exit 1 }

function Rlex {
  if (-not (Test-Path "$run\pid")) { return }
  Get-Process -Id (Get-Content "$run\pid") -ErrorAction SilentlyContinue | Where-Object ProcessName -eq 'rlex'
}

function Window {
  $p = Rlex
  if (-not $p) { Stop-With "it isn't running; start it with ``up``" }
  if ($p.MainWindowHandle -eq 0) { return }
  [Windows.Automation.AutomationElement]::FromHandle($p.MainWindowHandle)
}

function Elements {
  $window = Window
  if (-not $window) { return }
  $all = $window.FindAll([Windows.Automation.TreeScope]::Descendants, [Windows.Automation.Condition]::TrueCondition)
  foreach ($element in $all) {
    try { $now = $element.Current; $box = $now.BoundingRectangle } catch { continue }  # It left the screen.
    if (-not $now.Name -or $box.IsEmpty) { continue }
    [pscustomobject]@{
      Role = $now.ControlType.ProgrammaticName -replace '^ControlType\.', ''; Name = $now.Name; Element = $element
      X = [int]$box.X; Y = [int]$box.Y; Width = [int]$box.Width; Height = [int]$box.Height
    }
  }
}

function Wait-For($check, $seconds, $what) {
  $end = (Get-Date).AddSeconds($seconds)
  while ((Get-Date) -lt $end) {
    $result = & $check
    if ($result) { return $result }
    Start-Sleep -Milliseconds 200
  }
  Stop-With "gave up after ${seconds}s waiting for $what"
}

function Show-Tree($elements) {
  foreach ($e in $elements) { "$($e.Role) '$($e.Name)' ($($e.X), $($e.Y), $($e.Width), $($e.Height))" }
}

function In-Front {
  $handle = (Rlex).MainWindowHandle
  if ([Native]::GetForegroundWindow() -eq $handle) { return }
  # Windows lets a program raise a window only after input; an unassigned key counts.
  [Native]::keybd_event(0xE8, 0, 0, [IntPtr]::Zero)
  [Native]::keybd_event(0xE8, 0, 2, [IntPtr]::Zero)
  [Native]::SetForegroundWindow($handle) | Out-Null
  Wait-For { [Native]::GetForegroundWindow() -eq $handle } 5 "Rlex's window to be in front" | Out-Null
}

function Open-Rlex {
  $path = Get-Content "$run\exe"
  $p = Start-Process $path -PassThru -RedirectStandardError "$run\rlex-$(Get-Date -Format HHmmss).log"
  Set-Content "$run\pid" $p.Id
  Wait-For { Elements | Where-Object Name -eq 'My Library' } 60 "Rlex's window" | Out-Null
  # Maximized: Windows opens each window lower than the last, soon off a small screen.
  [Native]::ShowWindow((Rlex).MainWindowHandle, 3) | Out-Null
  Start-Sleep 1
}

function Close-Rlex {
  $p = Rlex
  if (-not $p) { return }
  $p.CloseMainWindow() | Out-Null
  if (-not $p.WaitForExit(15000)) { Write-Output "it didn't close by itself in 15s"; $p.Kill() }
}

switch ($Command) {
  'up' {
    if (Test-Path $run) { Stop-With "it's already up; run ``down`` first" }
    if (Test-Path $data) { Stop-With "$data already exists, and isn't this script's to replace" }
    if (-not (Test-Path $Exe)) { Stop-With "$Exe isn't there; install Rlex, or pass -Exe" }
    $clip = Join-Path $PSScriptRoot '..\..\assets\test\clip.mkv'
    New-Item -ItemType Directory -Force "$run\library", $data, $evidence | Out-Null
    foreach ($name in 'Inception.2010.1080p.BluRay', 'Zorbl.Quux.S01E01', 'Zorbl.Quux.S01E02') {
      Copy-Item $clip "$run\library\$name.mkv"
    }
    $settings = @{ library_folders = @("$run\library") } | ConvertTo-Json
    [IO.File]::WriteAllText("$data\settings.json", $settings)
    Set-Content "$run\exe" $Exe
    Open-Rlex
    Wait-For { (Test-Path "$data\rlex.db") -and (Elements | Where-Object { $_.Name.Contains('Zorbl Quux') }) } 60 'the library scan' | Out-Null
    "ready: $Exe`nevidence: $evidence"
  }
  'doctor' {
    $p = Rlex
    $checks = [ordered]@{
      'Rlex is running' = [bool]$p
      'its window answers' = $p -and [bool](Elements)
      "its data is this script's" = (Test-Path $run) -and (Test-Path $data)
      'the desktop is unlocked' = -not (Get-Process LogonUI -ErrorAction SilentlyContinue)
    }
    foreach ($check in $checks.GetEnumerator()) { "$(if ($check.Value) { 'ok   ' } else { 'FAIL ' }) $($check.Key)" }
    if ($checks.Values -contains $false) { exit 1 }
  }
  'tree' {
    $found = @(Elements | Where-Object { $_.Name.Contains($Text) })
    if (-not $found) { Stop-With "nothing on screen contains '$Text'" }
    Show-Tree $found
  }
  'click' {
    $found = @(Elements | Where-Object { $_.Name -eq $Text -and $_.Role -ne 'Text' })
    if (-not $found) { $found = @(Elements | Where-Object Name -eq $Text) }
    if ($found.Count -lt $Nth) { Stop-With "found $($found.Count) called '$Text'; see ``tree``" }
    In-Front
    $e = $found[$Nth - 1]
    $x = $e.X + [int]($e.Width / 2); $y = $e.Y + [int]($e.Height / 2)
    [Native]::SetCursorPos($x, $y) | Out-Null
    Start-Sleep -Milliseconds 100
    [Native]::mouse_event(2, 0, 0, 0, [IntPtr]::Zero)
    Start-Sleep -Milliseconds 50
    [Native]::mouse_event(4, 0, 0, 0, [IntPtr]::Zero)
    Start-Sleep -Milliseconds 400
    "clicked $($e.Role) '$Text' at $x,$y"
  }
  'type' { In-Front; [Windows.Forms.SendKeys]::SendWait(($Text -replace '([+^%~(){}\[\]])', '{$1}')); Start-Sleep -Milliseconds 300 }
  'key' { In-Front; [Windows.Forms.SendKeys]::SendWait($Text); Start-Sleep -Milliseconds 300 }
  'wait' {
    $there = { [bool](Elements | Where-Object { $_.Name.Contains($Text) }) }
    if ($Gone) { Wait-For { -not (& $there) } $Timeout "'$Text' to go" | Out-Null }
    else { Wait-For $there $Timeout "'$Text' to show" | Out-Null }
  }
  'shot' {
    $area = [Windows.Forms.SystemInformation]::VirtualScreen
    $picture = New-Object Drawing.Bitmap $area.Width, $area.Height
    [Drawing.Graphics]::FromImage($picture).CopyFromScreen($area.Location, [Drawing.Point]::Empty, $area.Size)
    $picture.Save("$evidence\$Text.png")
    Show-Tree (Elements) | Set-Content "$evidence\$Text.txt" -Encoding UTF8
    "$evidence\$Text.png"
  }
  'data' {
    if (-not (Test-Path "$data\$Text")) { Stop-With "Rlex hasn't saved $Text" }
    $stamp = Get-Date -Format HHmmss
    Copy-Item "$data\$Text" "$evidence\$stamp-$Text"
    if ($Text -eq 'rlex.db') {
      foreach ($suffix in '-wal', '-shm') {
        if (Test-Path "$data\$Text$suffix") {
          Copy-Item "$data\$Text$suffix" "$evidence\$stamp-$Text$suffix"
        }
      }
      "copied to $evidence\$stamp-$Text"
    } else {
      Get-Content "$data\$Text" -Raw
    }
  }
  'restart' { Close-Rlex; Open-Rlex; 'ready' }
  'down' {
    if (-not (Test-Path $run)) { Stop-With "it isn't up" }
    Close-Rlex
    Copy-Item "$run\*.log" $evidence
    Remove-Item -Recurse $run, $data
    "stopped; evidence kept in $evidence"
  }
}
