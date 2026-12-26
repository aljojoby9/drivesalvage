; Build: ISCC /DAppVersion=1.2.3 packaging\windows\DriveSalvage.iss
; Optional defines: /DSourceRoot=<repo root>  /DBinDir=<dir holding the release exes>
;                   /DOutputDir=<output dir>
;                   /DRehearsal  per-user copy with its own identity, for
;                                scripts\rehearse-windows.ps1; never ship it
; Signing is done by scripts\build-windows.ps1 on the finished installer.

#ifndef AppVersion
  #error AppVersion is required, e.g. ISCC /DAppVersion=1.2.3 DriveSalvage.iss
#endif
#ifndef SourceRoot
  #define SourceRoot "..\.."
#endif
#ifndef BinDir
  #define BinDir SourceRoot + "\target\release"
#endif
#ifndef OutputDir
  #define OutputDir SourceRoot + "\dist"
#endif

#ifdef Rehearsal
  #define AppName "DriveSalvage rehearsal"
  #define ProductId "{{0D5A17E5-3C52-4B0E-9F0B-7E57A9900001}"
  #define Privileges "lowest"
#else
  #define AppName "DriveSalvage"
  ; Never change ProductId: it is how upgrades and the uninstaller find this product.
  #define ProductId "{{03E69E6A-80CF-4CEB-9B30-C60163B78BE9}"
  #define Privileges "admin"
#endif
#define AppExe "DriveSalvage.exe"

[Setup]
AppId={#ProductId}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher=DriveSalvage contributors
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
PrivilegesRequired={#Privileges}
; x64 only for now; an arm64 build would need its own target triple and a second installer.
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
WizardStyle=modern
Compression=lzma2
SolidCompression=yes
SetupIconFile={#SourceRoot}\assets\icon.ico
UninstallDisplayIcon={app}\{#AppExe}
LicenseFile={#SourceRoot}\LICENSE
OutputDir={#OutputDir}
OutputBaseFilename=DriveSalvage-Setup-{#AppVersion}-x64

[Tasks]
Name: "desktopicon"; Description: "Create a &desktop shortcut"; GroupDescription: "Additional shortcuts:"; Flags: unchecked

[Files]
Source: "{#BinDir}\{#AppExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\drivesalvage-cli.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceRoot}\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceRoot}\THIRD-PARTY-NOTICES.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceRoot}\README.md"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist

[Icons]
Name: "{group}\{#AppName}"; Filename: "{app}\{#AppExe}"
Name: "{group}\Uninstall {#AppName}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Tasks: desktopicon

[Run]
; postinstall entries default to the original, non-elevated user, but the app's manifest
; requires elevation (CreateProcess fails with error 740). The installer is already
; elevated, so launch with its token instead of prompting again.
Filename: "{app}\{#AppExe}"; Description: "Launch {#AppName}"; Flags: nowait postinstall skipifsilent runascurrentuser
; "Check for updates" in the app installs silently and expects the app to come back.
Filename: "{app}\{#AppExe}"; Flags: nowait runascurrentuser; Check: StartedByApp

[UninstallDelete]
Type: filesandordirs; Name: "{app}\update"

[Code]
function StartedByApp: Boolean;
begin
  Result := ExpandConstant('{param:RESTARTAPP|0}') = '1';
end;

function InUse(const Path: String): Boolean;
var
  Stream: TFileStream;
begin
  Result := False;
  if not FileExists(Path) then
    Exit;
  try
    Stream := TFileStream.Create(Path, fmOpenReadWrite or fmShareExclusive);
    Stream.Free;
  except
    Result := True;
  end;
end;

{ Gives the app that started an update time to close. Any other copy may be in the middle of
  rescuing a drive, so it is never closed by force; the update is given up instead. }
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Waited: Integer;
begin
  Result := '';
  if not StartedByApp then
    Exit;
  Waited := 0;
  while InUse(ExpandConstant('{app}\{#AppExe}')) or InUse(ExpandConstant('{app}\drivesalvage-cli.exe')) do
  begin
    if Waited >= 15000 then
    begin
      Result := 'DriveSalvage is still open in another window, so it was not updated. ' +
        'Close every DriveSalvage window, then check for updates again.';
      Exit;
    end;
    Sleep(250);
    Waited := Waited + 250;
  end;
end;
