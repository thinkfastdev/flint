#ifndef MyAppVersion
  #define MyAppVersion "0.1.0"
#endif

[Setup]
AppId={{8D6B4F43-2C7E-4D1C-9E6F-9B61F1A7F117}
AppName=FLINT
AppVersion={#MyAppVersion}
AppPublisher=thinkfastdev
AppPublisherURL=https://github.com/thinkfastdev/flint
AppSupportURL=https://github.com/thinkfastdev/flint/issues
AppUpdatesURL=https://github.com/thinkfastdev/flint/releases
DefaultDirName={autopf}\FLINT
DefaultGroupName=FLINT
ArchitecturesInstallIn64BitMode=x64compatible
ArchitecturesAllowed=x64compatible
OutputDir=..\dist
OutputBaseFilename=FLINT-v{#MyAppVersion}-x64-Setup
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
PrivilegesRequiredOverridesAllowed=dialog
LicenseFile=..\LICENSE
UninstallDisplayIcon={app}\flint.exe
ChangesEnvironment=yes

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "service"; Description: "Install FLINT NTFS Index Service (recommended: instant full-drive MFT indexing without admin prompts)"; Flags: checkedonce; Check: IsAdminInstallMode
Name: "autostart"; Description: "Start FLINT automatically when Windows starts"; Flags: checkedonce
Name: "addpath"; Description: "Add 'fl' CLI to system/user PATH"; Flags: checkedonce
Name: "desktopicon"; Description: "Create a desktop shortcut"; Flags: unchecked

[Files]
Source: "..\target\release\flint.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\fl.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\flint-svc.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\FLINT"; Filename: "{app}\flint.exe"
Name: "{group}\Uninstall FLINT"; Filename: "{uninstallexe}"
Name: "{autodesktop}\FLINT"; Filename: "{app}\flint.exe"; Tasks: desktopicon

[Registry]
Root: HKA; Subkey: "SYSTEM\CurrentControlSet\Control\Session Manager\Environment"; ValueType: expandsz; ValueName: "Path"; ValueData: "{olddata};{app}"; Check: IsAdminInstallMode and NeedsAddPath(ExpandConstant('{app}')); Tasks: addpath
Root: HKCU; Subkey: "Environment"; ValueType: expandsz; ValueName: "Path"; ValueData: "{olddata};{app}"; Check: (not IsAdminInstallMode) and NeedsAddPath(ExpandConstant('{app}')); Tasks: addpath
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "FLINT"; ValueData: """{app}\flint.exe"" --tray"; Flags: uninsdeletevalue; Tasks: autostart

[Run]
Filename: "{app}\fl.exe"; Parameters: "service install"; Flags: runhidden waituntilterminated; Tasks: service; Check: IsAdminInstallMode
Filename: "{app}\flint.exe"; Description: "Launch FLINT now"; Flags: nowait postinstall skipifsilent

[UninstallRun]
Filename: "{app}\fl.exe"; Parameters: "service uninstall"; Flags: runhidden waituntilterminated; Check: IsAdminInstallMode; RunOnceId: "RemoveFlintService"
Filename: "taskkill.exe"; Parameters: "/F /IM flint.exe"; Flags: runhidden waituntilterminated; RunOnceId: "KillFlintGui"

[Code]
function NeedsAddPath(Param: string): boolean;
var
  OrigPath: string;
begin
  if IsAdminInstallMode then
  begin
    if not RegQueryStringValue(HKEY_LOCAL_MACHINE, 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment', 'Path', OrigPath) then
    begin
      Result := True;
      exit;
    end;
  end
  else
  begin
    if not RegQueryStringValue(HKEY_CURRENT_USER, 'Environment', 'Path', OrigPath) then
    begin
      Result := True;
      exit;
    end;
  end;
  Result := Pos(';' + Uppercase(Param) + ';', ';' + Uppercase(OrigPath) + ';') = 0;
end;
