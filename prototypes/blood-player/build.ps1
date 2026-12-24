# PROTOTYPE: builds blood-player.exe and blood-fetch.exe in target\blood-player (Windows x86-64), as build.sh does on
# Linux. Needs PowerShell 7, git, 7-Zip, clang 19+ with lld-link, and Visual Studio's C++ tools.
$ErrorActionPreference = "Stop"
$PSNativeCommandUseErrorActionPreference = $true
$out = Join-Path (Resolve-Path "$PSScriptRoot\..\..") "target\blood-player"
$version = "0.0.22"
$commit = "0d07ddcf89721ce27cff19f8a346029fc0f28937"
# The same libmpv as .github/workflows/windows-release.yml ships.
$mpv = "https://github.com/media-kit/libmpv-win32-video-cmake/releases/download/20261123/mpv-dev-x86_64-20261123-git-b0841e8c4d.7z"
$mpvSha = "437191bc801cd6f9f87c24e79a7f4afd117d07f609d196184a031634bcc1dcd3"

New-Item -ItemType Directory -Force $out | Out-Null
if (-not (Test-Path "$out\blood")) {
    git clone -q --depth 1 -b "v$version" -c core.autocrlf=false -c core.eol=lf -c core.symlinks=false https://github.com/anomalyco/blood.git "$out\blood"
    if ((git -C "$out\blood" rev-parse HEAD) -ne $commit) { throw "v$version moved" }
}
$blood = "$out\toolchain\bin\blood.exe"
if (-not (Test-Path $blood)) {
    pwsh -File "$out\blood\tools\install\install.ps1" -Version $version -InstallRoot "$out\toolchain" -NoPathUpdate
}
$app = "$out\blood\apps\blood_player"
New-Item -ItemType Directory -Force $app | Out-Null
Copy-Item "$PSScriptRoot\package.blood", "$PSScriptRoot\main.blood", "$PSScriptRoot\video.c" $app
$fetch = "$out\blood\apps\blood_fetch"
New-Item -ItemType Directory -Force $fetch | Out-Null
Copy-Item "$PSScriptRoot\fetch\*" $fetch
if (-not (Test-Path "$app\libmpv\mpv.lib")) {
    Invoke-WebRequest $mpv -OutFile "$out\libmpv.7z"
    if ((Get-FileHash "$out\libmpv.7z").Hash -ne $mpvSha) { throw "libmpv's hash is wrong" }
    7z x "$out\libmpv.7z" "-o$app\libmpv" -y | Out-Null
    Copy-Item "$app\libmpv\libmpv.dll.a" "$app\libmpv\mpv.lib"
    Copy-Item "$app\libmpv\libmpv-2.dll" $out
}
Push-Location "$out\blood"
try {
    & $blood build blood_player.main -o "$out\blood-player.exe"
    & $blood build blood_fetch.main -o "$out\blood-fetch.exe"
} finally { Pop-Location }
