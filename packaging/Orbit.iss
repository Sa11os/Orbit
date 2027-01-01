#ifndef AppVersion
  #define AppVersion "0.3.0"
#endif

[Setup]
AppId={{4E8A9B73-6D2C-4F18-9A5E-3B7D2C8E1F04}
AppName=Orbit
AppVersion={#AppVersion}
AppVerName=Orbit {#AppVersion}
AppPublisher=Orbit
DefaultDirName={autopf}\Orbit
DefaultGroupName=Orbit
DisableProgramGroupPage=yes
DisableReadyPage=no
#if VER >= 0x06030000
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
#else
ArchitecturesAllowed=x64
ArchitecturesInstallIn64BitMode=x64
#endif
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
CloseApplications=yes
CloseApplicationsFilter=Orbit.exe,orbit.exe
RestartApplications=no
ShowLanguageDialog=auto
LanguageDetectionMethod=uilanguage
WizardStyle=modern
SetupIconFile=Orbit.ico
UninstallDisplayIcon={app}\Orbit.ico
UninstallDisplayName=Orbit
Compression=lzma2/ultra64
SolidCompression=yes
OutputDir=..\dist\releases\v{#AppVersion}
OutputBaseFilename=Orbit-Setup-{#AppVersion}-x64

[Languages]
Name: "zhcn"; MessagesFile: "ChineseSimplified.isl"
Name: "en"; MessagesFile: "compiler:Default.isl"

[Messages]
en.WelcomeLabel2=This will install [name/ver] on your computer (AI task desktop widget with real-time Antigravity and ChatGPT sync).%n%nInstalls for the current user by default without administrator privileges. Upgrades automatically close running Orbit windows and keep existing preferences.
en.InstallingLabel=Installing [name], please wait...
en.FinishedLabel=[name] has been installed. Open Orbit from the Start Menu or desktop shortcut.
en.ConfirmUninstall=Uninstall %1?%n%nRunning Orbit windows will be closed automatically. User preferences in %LOCALAPPDATA%\Orbit are retained.

[CustomMessages]
zhcn.LaunchApp=立即启动 Orbit
en.LaunchApp=Launch Orbit now
zhcn.UninstallLink=卸载 Orbit
en.UninstallLink=Uninstall Orbit
zhcn.AppComment=Orbit · AI 任务桌面组件
en.AppComment=Orbit AI Task Desktop Widget
zhcn.AdditionalIcons=快捷方式与启动选项：
en.AdditionalIcons=Shortcuts and startup:
zhcn.CreateDesktopIcon=创建桌面快捷方式
en.CreateDesktopIcon=Create a desktop shortcut
zhcn.AutoStartTask=登录 Windows 时自动启动 Orbit
en.AutoStartTask=Start Orbit automatically when signing in to Windows

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"
Name: "autostart"; Description: "{cm:AutoStartTask}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "..\target\release\orbit.exe"; DestDir: "{app}"; DestName: "Orbit.exe"; Flags: ignoreversion
Source: "Orbit.ico"; DestDir: "{app}"; Flags: ignoreversion
Source: "Usage.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\example.json"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Orbit\Orbit"; Filename: "{app}\Orbit.exe"; IconFilename: "{app}\Orbit.ico"; Comment: "{cm:AppComment}"
Name: "{autoprograms}\Orbit\{cm:UninstallLink}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\Orbit"; Filename: "{app}\Orbit.exe"; IconFilename: "{app}\Orbit.ico"; Comment: "{cm:AppComment}"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "Orbit"; ValueData: """{app}\Orbit.exe"""; Flags: uninsdeletevalue; Tasks: autostart

[Run]
Filename: "{app}\Orbit.exe"; Description: "{cm:LaunchApp}"; Flags: nowait postinstall skipifsilent

[Code]
procedure StopRunningOrbit();
var
  ResultCode: Integer;
begin
  // Try graceful close first, then force-terminate if the process is still running.
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/IM Orbit.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  if ResultCode = 0 then
    Sleep(300);
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM Orbit.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Result := '';
  StopRunningOrbit();
end;

function InitializeUninstall(): Boolean;
begin
  StopRunningOrbit();
  Result := True;
end;
