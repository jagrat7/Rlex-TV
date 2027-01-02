; The Windows installer, for the current user, so it never asks for an administrator.
; Built by .github/workflows/release.yml with Inno Setup 6:
;
;   iscc /DVersion=0.2.1 /DFiles=C:\path\to\rlex /O. rlex.iss
;
; Files is a folder with everything the zip has. Rlex loads libmpv-2.dll from beside its
; exe, so they're installed together. Settings and history are in %APPDATA%\rlex, which
; neither upgrading nor uninstalling touches.

[Setup]
; Windows knows an upgrade by this. Never change it.
AppId={{0C0F9E8C-5B0B-4A53-9C39-6E7C6A2B7D1F}
AppName=Rlex
AppVersion={#Version}
AppPublisher=Rlex
AppPublisherURL=https://github.com/jagrat7/Rlex-TV
VersionInfoVersion={#Copy(Version, 1, Pos("-", Version + "-") - 1)}
PrivilegesRequired=lowest
DefaultDirName={autopf}\Rlex
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
SetupIconFile=rlex.ico
UninstallDisplayIcon={app}\rlex.exe
UninstallDisplayName=Rlex
WizardStyle=modern
Compression=lzma2
SolidCompression=yes
OutputBaseFilename=rlex-windows-x64-setup

[Tasks]
Name: desktopicon; Description: "{cm:CreateDesktopIcon}"; Flags: unchecked

[Files]
Source: "{#Files}\rlex.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Files}\libmpv-2.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Files}\vcruntime140.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Files}\libmpv.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Files}\sandbox\vulkan-1.dll"; DestDir: "{app}\sandbox"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Rlex"; Filename: "{app}\rlex.exe"
Name: "{autodesktop}\Rlex"; Filename: "{app}\rlex.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\rlex.exe"; Description: "{cm:LaunchProgram,Rlex}"; Flags: nowait postinstall skipifsilent
