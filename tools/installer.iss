; The installer (Inno Setup 6). Built by tools/release.ps1, which passes the version and the folder with the licences.
; Installs for this user only, so Windows asks for no administrator. Projects and settings live elsewhere and are never touched.
#define Exe "..\target\release\rustcut.exe"

[Setup]
; Never change AppId: it's how a new version finds the old one.
AppId={{6F0C7A52-3B1E-4D0B-9C55-2D1A7E84B6F3}
AppName=RustCut
AppVersion={#Version}
AppPublisher=Varmite
AppPublisherURL=https://github.com/Varmite/RustCut
DefaultDirName={autopf}\RustCut
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
DisableProgramGroupPage=yes
; Asks to close RustCut first, when installing and uninstalling. It can't be closed from outside, so Setup doesn't try.
AppMutex=RustCutIsOpen
CloseApplications=no
WizardStyle=modern
SetupIconFile=..\assets\icon.ico
UninstallDisplayIcon={app}\rustcut.exe
Compression=lzma2/fast
OutputDir={#Out}
OutputBaseFilename=RustCut-{#Version}-setup

[Tasks]
Name: desktopicon; Description: "{cm:CreateDesktopIcon}"; Flags: unchecked

[Files]
Source: "{#Exe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"
Source: "{#Out}\THIRD-PARTY-LICENSES.txt"; DestDir: "{app}"

[Icons]
Name: "{autoprograms}\RustCut"; Filename: "{app}\rustcut.exe"
Name: "{autodesktop}\RustCut"; Filename: "{app}\rustcut.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\rustcut.exe"; Description: "{cm:LaunchProgram,RustCut}"; Flags: nowait postinstall skipifsilent
; An update from inside RustCut (src/update.rs) opens it again.
Filename: "{app}\rustcut.exe"; Flags: nowait; Check: Relaunch

[Code]
function Relaunch: Boolean;
begin
  Result := ExpandConstant('{param:RELAUNCH|0}') = '1';
end;
