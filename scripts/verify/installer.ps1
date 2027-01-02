<#
Installs, opens, upgrades and uninstalls Rlex the way a user does, and checks what each step
left on the computer. Release.yml runs it on every build; it also runs on any Windows
computer that has no Rlex on it.

  powershell -ExecutionPolicy Bypass -File scripts\verify\installer.ps1 `
    -Setup new\rlex-windows-x64-setup.exe -Older old\rlex-windows-x64-setup.exe

Screenshots land in -Evidence. Exits 1 at the first thing that's wrong.
#>
param(
  [Parameter(Mandatory)] [string] $Setup,
  # An installer of an earlier version, to upgrade from.
  [Parameter(Mandatory)] [string] $Older,
  [string] $Evidence = "installer-evidence"
)
$ErrorActionPreference = 'Stop'
$app = "$env:LOCALAPPDATA\Programs\Rlex"
$data = "$env:APPDATA\rlex"
$startMenu = "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\Rlex.lnk"
$desktop = "$([Environment]::GetFolderPath('Desktop'))\Rlex.lnk"
$files = 'rlex.exe', 'libmpv-2.dll', 'vcruntime140.dll', 'libmpv.txt', 'sandbox\vulkan-1.dll'

function Check($ok, $what) {
  if (-not $ok) { Write-Host "FAIL  $what"; exit 1 }
  Write-Host "ok    $what"
}
function Installed {
  Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\*' -ErrorAction SilentlyContinue |
    Where-Object DisplayName -eq 'Rlex'
}
function Run($exe, $arguments) {
  $p = Start-Process $exe $arguments -PassThru -Wait
  Check ($p.ExitCode -eq 0) "$(Split-Path $exe -Leaf) $arguments"
}
function Shot($name) {
  Add-Type -AssemblyName System.Windows.Forms, System.Drawing
  $area = [Windows.Forms.SystemInformation]::VirtualScreen
  $picture = New-Object Drawing.Bitmap $area.Width, $area.Height
  [Drawing.Graphics]::FromImage($picture).CopyFromScreen($area.Location, [Drawing.Point]::Empty, $area.Size)
  $picture.Save("$Evidence\$name.png")
}
# Opens Rlex from its Start Menu shortcut, and gives back its process once the window shows.
function Open-Rlex {
  Start-Process $startMenu
  foreach ($i in 1..120) {
    $p = Get-Process rlex -ErrorAction SilentlyContinue | Where-Object MainWindowHandle -ne 0
    if ($p) { return $p }
    Start-Sleep -Milliseconds 500
  }
  Check $false 'the window opens from the Start Menu'
}

$Setup = (Resolve-Path $Setup).Path
$Older = (Resolve-Path $Older).Path
$Evidence = (New-Item -ItemType Directory -Force $Evidence).FullName
Check (-not (Installed) -and -not (Test-Path $app) -and -not (Test-Path $data)) 'this computer has no Rlex to lose'

Write-Host "`nInstall $Older"
Run $Older '/VERYSILENT /SUPPRESSMSGBOXES'
$old = Installed
Check ($old.InstallLocation.TrimEnd('\') -eq $app) "Installed apps lists Rlex $($old.DisplayVersion), in $app"
foreach ($file in $files) { Check (Test-Path "$app\$file") "$file is beside rlex.exe" }
Check ((Get-Content "$app\libmpv.txt" -Raw) -match 'LGPL.*https://') "libmpv.txt has the license and where the source is"
$shortcut = (New-Object -ComObject WScript.Shell).CreateShortcut($startMenu)
Check ($shortcut.TargetPath -eq "$app\rlex.exe") 'the Start Menu shortcut opens it'
Check (-not (Test-Path $desktop)) 'no desktop shortcut unless asked for'

$bytes = [IO.File]::ReadAllBytes("$app\rlex.exe")
$pe = [BitConverter]::ToInt32($bytes, 0x3c)
Check ([BitConverter]::ToUInt16($bytes, $pe + 0x5c) -eq 2) 'rlex.exe is a windowed program, so no console opens'
Check ((Get-Item "$app\rlex.exe").VersionInfo.FileDescription -eq 'Rlex') 'Windows calls it Rlex'

Write-Host "`nOpen"
$p = Open-Rlex
Check $true 'the window opens from the Start Menu'
$consoles = Get-CimInstance Win32_Process -Filter "ParentProcessId=$($p.Id)" | Where-Object Name -eq 'conhost.exe'
Check (-not $consoles) 'with no console'
Start-Sleep 5
Shot 'opened'
New-Item -ItemType Directory -Force $data | Out-Null
$settings = '{"omdb_api_key":"kept"}'
[IO.File]::WriteAllText("$data\settings.json", $settings)

Write-Host "`nUpgrade while it's open, asking for a desktop shortcut"
Run $Setup '/VERYSILENT /SUPPRESSMSGBOXES /TASKS=desktopicon'
$new = Installed
Check (@($new).Count -eq 1 -and $new.DisplayVersion -ne $old.DisplayVersion) "Installed apps lists only $($new.DisplayVersion)"
Check (Test-Path $desktop) 'the desktop shortcut is there'
Check ((Get-Content "$data\settings.json" -Raw) -match '"omdb_api_key":\s*"kept"') 'settings are kept'
Get-Process rlex -ErrorAction SilentlyContinue | Stop-Process -Force
$p = Open-Rlex
Check $true 'the new version opens'
Start-Sleep 5
Shot 'upgraded'
$p.Refresh()
Check ($p.CloseMainWindow()) 'Windows accepted the request to close the main window'
Check ($p.WaitForExit(15000)) 'it quits when its window closes'

Write-Host "`nUninstall"
Run "$app\unins000.exe" '/VERYSILENT /SUPPRESSMSGBOXES'
# The uninstaller finishes from a copy of itself, which deletes the original last.
foreach ($i in 1..60) { if (-not (Test-Path $app)) { break }; Start-Sleep -Milliseconds 500 }
Check (-not (Test-Path $app)) 'the program folder is gone'
Check (-not (Installed)) "Installed apps doesn't list it"
Check (-not (Test-Path $startMenu) -and -not (Test-Path $desktop)) 'the shortcuts are gone'
Check (Test-Path "$data\settings.json") 'settings and history stay, for the next install'
Remove-Item -Recurse $data
Write-Host "`nAll good. Screenshots: $Evidence"
