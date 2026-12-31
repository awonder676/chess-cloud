; Builds Talon's setup.exe from a folder made by package-release.ps1, which runs this.
; Needs Inno Setup 7. Installs for the current user, so no administrator password is needed.
;
; Databases, MyWork and settings live in %LOCALAPPDATA%\Talon\data. Setup never writes there, and
; uninstalling leaves them. Keep it that way: no [UninstallDelete] entries for that folder.

#ifndef AppName
  #define AppName "Talon"
#endif
#ifndef AppId
  #define AppId "7C0E5C0B-6C43-4E0B-9C53-6A0F6B7D21A4"
#endif

[Setup]
AppId={{{#AppId}}
AppName={#AppName}
AppVersion={#Version}
AppPublisher=chess-cloud contributors
AppPublisherURL=https://github.com/awonder676/chess-cloud
DefaultDirName={autopf}\{#AppName}
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
LicenseFile={#Source}\LICENSE
DisableProgramGroupPage=yes
DisableDirPage=no
SetupIconFile={#Source}\web\talon.ico
UninstallDisplayIcon={app}\Talon.exe
UninstallDisplayName={#AppName}
WizardStyle=modern
Compression=lzma2/max
SolidCompression=yes
OutputDir={#OutDir}
OutputBaseFilename={#OutName}
; The lock Talon holds while it is open. Setup and uninstall ask for it to be closed first.
AppMutex={#AppName} is open
CloseApplications=no

[Tasks]
Name: desktopicon; Description: "Create a &desktop shortcut"; Check: not HasDesktopIcon
; It may open another copy of Talon, and uninstalling removes shortcuts made here.
Name: replaceicon; Description: "Replace the Talon shortcut on the &desktop with this copy"; Check: HasDesktopIcon; Flags: unchecked

Name: starter; Description: "Add &sample databases to a new library"

[InstallDelete]
; The samples of an older version, and those already installed if they are not wanted now.
Type: filesandordirs; Name: "{app}\starter"
; Interface files that a newer version no longer has.
Type: filesandordirs; Name: "{app}\web"

[Files]
; Without a data folder beside it, Talon keeps user data in the per-user folder.
Source: "{#Source}\*"; DestDir: "{app}"; Excludes: "\data,\portable.txt,\starter"; Flags: recursesubdirs ignoreversion
; Talon copies these on its very first start. It never adds them to a library in use.
Source: "{#Source}\starter\*"; DestDir: "{app}\starter"; Flags: recursesubdirs ignoreversion skipifsourcedoesntexist; Tasks: starter

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\Talon.exe"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\Talon.exe"; Tasks: desktopicon replaceicon

[Run]
Filename: "{app}\Talon.exe"; Description: "Open {#AppName}"; Flags: nowait postinstall skipifsilent

[Code]
const
  WebView2Key = 'Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}';
  WebView2Page = 'https://developer.microsoft.com/microsoft-edge/webview2/';

function HasDesktopIcon: Boolean;
begin
  Result := FileExists(ExpandConstant('{autodesktop}\{#AppName}.lnk'));
end;

function HasWebView2: Boolean;
var
  Version: String;
begin
  Result :=
    (RegQueryStringValue(HKLM32, 'SOFTWARE\' + WebView2Key, 'pv', Version) or
     RegQueryStringValue(HKCU, 'Software\' + WebView2Key, 'pv', Version)) and
    (Version <> '') and (Version <> '0.0.0.0');
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Result := '';
  { A data folder beside the program means a portable copy, whose data this would mix up. }
  if DirExists(ExpandConstant('{app}\data')) then
    Result := 'That folder holds a portable copy of Talon with its own data. Go back and choose another folder.';
end;

{ Talon draws its screens with Microsoft's WebView2. Nearly every PC has it already. }
procedure CurStepChanged(CurStep: TSetupStep);
var
  Code: Integer;
begin
  if (CurStep <> ssPostInstall) or HasWebView2 then
    Exit;
  WizardForm.StatusLabel.Caption := 'Getting Microsoft WebView2...';
  try
    DownloadTemporaryFile('https://go.microsoft.com/fwlink/p/?LinkId=2124703', 'WebView2Setup.exe', '', nil);
    Exec(ExpandConstant('{tmp}\WebView2Setup.exe'), '/silent /install', '', SW_SHOW, ewWaitUntilTerminated, Code);
  except
    Log(GetExceptionMessage);
  end;
  if not HasWebView2 then
    SuppressibleMsgBox('Talon also needs Microsoft WebView2, which could not be installed. Get it from:' + #13#10 +
      WebView2Page, mbInformation, MB_OK, IDOK);
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Data: String;
begin
  Data := ExpandConstant('{localappdata}\Talon\data');
  if (CurUninstallStep = usPostUninstall) and DirExists(Data) then
    SuppressibleMsgBox('Your databases, MyWork and settings were kept in:' + #13#10 + Data + #13#10#13#10 +
      'Delete that folder yourself if you no longer want them.', mbInformation, MB_OK, IDOK);
end;
