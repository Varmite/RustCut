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

[UninstallDelete]
Type: files; Name: "{app}\rustcut.old*"

[Code]
{ AI apps that use RustCut keep a helper running: rustcut.exe again, which locks the file. A running program can still
  be renamed, so the old one steps aside; it's deleted now, or by the next version if the helper still runs. }
function Old(I: Integer): String;
begin
  Result := ExpandConstant('{app}\rustcut.old') + IntToStr(I);
end;

procedure Tidy;
var I: Integer;
begin
  for I := 0 to 9 do DeleteFile(Old(I));
end;

var
  Exe, Moved: String;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var I: Integer;
begin
  Result := '';
  Exe := ExpandConstant('{app}\rustcut.exe');
  Tidy;
  for I := 0 to 9 do
    if (Moved = '') and FileExists(Exe) and RenameFile(Exe, Old(I)) then Moved := Old(I);
end;

{ Back to how it was if nothing took its place. }
procedure DeinitializeSetup;
begin
  if (Moved <> '') and not FileExists(Exe) then RenameFile(Moved, Exe);
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then Tidy;
end;

function Relaunch: Boolean;
begin
  Result := ExpandConstant('{param:RELAUNCH|0}') = '1';
end;
