; Per-user installer for ColdSteel (Inno Setup 6.3 or newer). From the repository root:
;   ISCC.exe /DAppVersion=0.3.0 packaging\windows\coldsteel.iss
; The install folder must match the one src/update.rs uses: the app updates itself there.

#ifndef AppVersion
  #error Pass the version with /DAppVersion=x.y.z
#endif
#ifndef Binary
  #define Binary AddBackslash(SourcePath) + "..\..\target\release\coldsteel.exe"
#endif

[Setup]
; AppId identifies the installation for upgrades and uninstall. Never change it.
AppId=ColdSteel
AppName=ColdSteel
AppVersion={#AppVersion}
AppPublisher=ColdSteel
AppPublisherURL=https://github.com/distantsoil/ColdSteel
; build.rs embeds this number in the exe; an exe without it is a broken build.
VersionInfoVersion={#GetVersionNumbersString(Binary)}
PrivilegesRequired=lowest
DefaultDirName={localappdata}\Programs\ColdSteel
DisableDirPage=yes
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
SetupIconFile=..\..\assets\windows\coldsteel.ico
UninstallDisplayIcon={app}\coldsteel.exe
UninstallDisplayName=ColdSteel
WizardStyle=modern
; StopApp below does this; a normal close request only hides the app in the tray.
CloseApplications=no
OutputDir=..\..\dist
OutputBaseFilename=coldsteel-windows-x86_64-setup
; Set by sign-windows.yml: Inno Setup puts the uninstaller here to be signed, then uses it.
#ifdef UninstallerDir
SignedUninstaller=yes
SignedUninstallerDir={#UninstallerDir}
#endif

[Tasks]
Name: desktopicon; Description: "{cm:CreateDesktopIcon}"; Flags: unchecked

[Files]
Source: "{#Binary}"; DestDir: "{app}"; DestName: "coldsteel.exe"; Flags: ignoreversion

[Icons]
Name: "{userprograms}\ColdSteel"; Filename: "{app}\coldsteel.exe"
Name: "{userdesktop}\ColdSteel"; Filename: "{app}\coldsteel.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\coldsteel.exe"; Description: "{cm:LaunchProgram,ColdSteel}"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
; Left behind by the self-updater. Settings in {userappdata}\coldsteel are kept.
Type: files; Name: "{app}\.coldsteel.exe.old"
Type: files; Name: "{app}\.coldsteel.exe.new"
Type: files; Name: "{app}\.coldsteel.exe.update.lock"

[Code]
procedure StopApp;
var
  ResultCode: Integer;
  Window: HWND;
begin
  { Lets the mixer restore app volumes; see watch_session_end in src/native/windows.rs. }
  Window := FindWindowByClassName('ColdSteelSessionEnd');
  if Window <> 0 then
    SendMessage(Window, $0010 { WM_CLOSE }, 0, 0);
  if Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM coldsteel.exe', '',
    SW_HIDE, ewWaitUntilTerminated, ResultCode) and (ResultCode = 0) then
    Sleep(1000); { let Windows release the file }
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  StopApp;
  Result := '';
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
  begin
    StopApp;
    { Autostart entry written by src/desktop.rs. }
    RegDeleteValue(HKEY_CURRENT_USER,
      'Software\Microsoft\Windows\CurrentVersion\Run', 'ColdSteel');
    { Notification sender name written by src/notify.rs. }
    RegDeleteKeyIncludingSubkeys(HKEY_CURRENT_USER,
      'Software\Classes\AppUserModelId\ColdSteel');
  end;
end;
