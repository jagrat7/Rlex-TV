# Builds rlex-share.exe next to Rlex in target\debug or target\release (Windows x86-64), as build.sh
# does on Linux.
#
#   share\build.ps1 [debug|release]
#
# Needs PowerShell 7, git, clang 19+ with lld-link, and Visual Studio's C++ tools.
param([string]$Target = "release")
$ErrorActionPreference = "Stop"
$PSNativeCommandUseErrorActionPreference = $true
$root = Resolve-Path "$PSScriptRoot\.."
$tools = "$root\target\blood"
$version = "0.0.22"
$installer = "https://raw.githubusercontent.com/anomalyco/blood/0d07ddcf89721ce27cff19f8a346029fc0f28937/tools/install/install.ps1"

New-Item -ItemType Directory -Force $tools, "$root\target\$Target" | Out-Null
$blood = "$tools\toolchain\bin\blood.exe"
if (-not (Test-Path $blood)) {
    Invoke-WebRequest $installer -OutFile "$tools\install.ps1"
    pwsh -File "$tools\install.ps1" -Version $version -InstallRoot "$tools\toolchain" -NoPathUpdate
}
$env:BLOOD_PKG_CACHE = "$tools\pkgs"
Push-Location $PSScriptRoot
try {
    & $blood pkg fetch
    & $blood build rlex_share.main -o "$root\target\$Target\rlex-share.exe"
} finally { Pop-Location }
