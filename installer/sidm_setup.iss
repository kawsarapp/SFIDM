; =====================================================================
; SIDM - Smart Internet Download Manager Professional Windows Setup
; Inno Setup Compiler Script (Produces single SIDM_Setup.exe)
; =====================================================================

#define MyAppName "SIDM"
#define MyAppVersion "1.1.11"
#define MyAppPublisher "SFIDM Inc."
#define MyAppURL "https://github.com/kawsarapp/SFIDM"
#define MyAppExeName "sidm-core.exe"
#define MyExtId "gadhilaplipaklonafepmbegnhoafice"

[Setup]
AppId={{E4FFB10A-53CD-2706-928A-98C7F0022026}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}
AppUpdatesURL={#MyAppURL}
DefaultDirName={autopf}\SIDM
DefaultGroupName={#MyAppName}
AllowNoIcons=yes
OutputDir=..\dist
OutputBaseFilename=SIDM_v1.1.11_Setup
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
PrivilegesRequired=lowest
ArchitecturesInstallIn64BitMode=x64
CloseApplications=yes
CloseApplicationsFilter=sidm-core.exe

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"
Name: "autostart"; Description: "Automatically launch SIDM when Windows starts"; GroupDescription: "System Integration:"

[Files]
; Core Daemon Binary
Source: "..\sidm-core\target\release\sidm-core.exe"; DestDir: "{app}"; Flags: ignoreversion
; Browser Integration Extension
Source: "..\sidm-extension\*"; DestDir: "{app}\extension"; Flags: ignoreversion recursesubdirs createallsubdirs
; Bundled yt-dlp Video Downloader & FFmpeg Video/Audio Merger (placed in both app root and bin)
; NOTE: Do NOT use skipifsourcedoesntexist here — installer build MUST fail loudly if FFmpeg/yt-dlp is missing!
Source: "..\bin\yt-dlp.exe"; DestDir: "{app}\bin"; Flags: ignoreversion
Source: "..\bin\yt-dlp.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\bin\ffmpeg.exe"; DestDir: "{app}\bin"; Flags: ignoreversion
Source: "..\bin\ffmpeg.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\bin\ffprobe.exe"; DestDir: "{app}\bin"; Flags: ignoreversion
Source: "..\bin\ffprobe.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\bin\deno.exe"; DestDir: "{app}\bin"; Flags: ignoreversion
Source: "..\bin\deno.exe"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Parameters: "server --open-dashboard"; WorkingDir: "{app}"
Name: "{group}\SIDM Web Dashboard"; Filename: "http://127.0.0.1:45678"
Name: "{group}\{cm:UninstallProgram,{#MyAppName}}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Parameters: "server --open-dashboard"; WorkingDir: "{app}"; Tasks: desktopicon
; Bulletproof Startup Folder shortcut so SIDM always auto-starts after Windows restart
Name: "{userstartup}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Parameters: "server"; WorkingDir: "{app}"; Tasks: autostart

[Registry]
; 1. Google Chrome Extension Auto-Registration
Root: HKCU; Subkey: "Software\Google\Chrome\Extensions\{#MyExtId}"; ValueType: string; ValueName: "path"; ValueData: "{app}\extension"; Flags: uninsdeletekey noerror
Root: HKCU; Subkey: "Software\Google\Chrome\Extensions\{#MyExtId}"; ValueType: string; ValueName: "version"; ValueData: "{#MyAppVersion}"; Flags: uninsdeletekey noerror

; 2. Microsoft Edge Extension Auto-Registration
Root: HKCU; Subkey: "Software\Microsoft\Edge\Extensions\{#MyExtId}"; ValueType: string; ValueName: "path"; ValueData: "{app}\extension"; Flags: uninsdeletekey noerror
Root: HKCU; Subkey: "Software\Microsoft\Edge\Extensions\{#MyExtId}"; ValueType: string; ValueName: "version"; ValueData: "{#MyAppVersion}"; Flags: uninsdeletekey noerror

; 3. Brave Browser Extension Auto-Registration
Root: HKCU; Subkey: "Software\BraveSoftware\Brave-Browser\Extensions\{#MyExtId}"; ValueType: string; ValueName: "path"; ValueData: "{app}\extension"; Flags: uninsdeletekey noerror
Root: HKCU; Subkey: "Software\BraveSoftware\Brave-Browser\Extensions\{#MyExtId}"; ValueType: string; ValueName: "version"; ValueData: "{#MyAppVersion}"; Flags: uninsdeletekey noerror

; 4. Windows Boot Startup (Run on Windows boot)
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "SIDM"; ValueData: """{app}\{#MyAppExeName}"" server"; Tasks: autostart; Flags: uninsdeletevalue noerror

[Run]
; Register Windows Logon Scheduled Task (optional backup auto-start when elevated)
Filename: "schtasks"; Parameters: "/Create /F /SC ONLOGON /TN ""SIDM Core Engine"" /TR ""\""{app}\{#MyAppExeName}\"" server"" /RL LIMITED"; Tasks: autostart; Flags: runhidden
; Always launch SIDM Server Daemon silently in background immediately after install
Filename: "{app}\{#MyAppExeName}"; Parameters: "server"; WorkingDir: "{app}"; Flags: nowait runhidden
; Open Web Dashboard
Filename: "http://127.0.0.1:45678"; Description: "Open SIDM Web Dashboard"; Flags: shellexec nowait postinstall skipifsilent

[UninstallRun]
; Remove scheduled logon task and kill running instance before uninstallation
Filename: "schtasks"; Parameters: "/Delete /F /TN ""SIDM Core Engine"""; Flags: runhidden
Filename: "taskkill"; Parameters: "/F /IM {#MyAppExeName}"; Flags: runhidden

[Code]
// Gracefully terminate any previous running instance before installing/upgrading
function InitializeSetup(): Boolean;
var
  ResultCode: Integer;
begin
  Exec('taskkill', '/F /IM {#MyAppExeName}', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Sleep(600);
  Result := True;
end;
