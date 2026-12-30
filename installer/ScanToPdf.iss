; Inno Setup script for ScanToPdf
; Build example:
;   ISCC.exe /DMyAppVersion=1.0.0 /DSourceExe=..\dist\ScanToPdf.exe installer\ScanToPdf.iss

#ifndef MyAppVersion
  #define MyAppVersion "1.0.0"
#endif
#ifndef SourceExe
  #define SourceExe "..\dist\ScanToPdf.exe"
#endif
#ifndef OutputDir
  #define OutputDir "..\dist"
#endif
; Target architecture: "x64" (default) or "win32" (32-bit x86 build).
#ifndef Arch
  #define Arch "x64"
#endif
#if Arch == "win32"
  #define SetupSuffix "-win32"
#else
  #define SetupSuffix ""
#endif


#define MyAppName "ScanToPdf"
#define MyAppPublisher "lexxkrt"
#define MyAppURL "https://github.com/lexxkrt/ScanToPdf"
#define MyAppExeName "ScanToPdf.exe"

[Setup]
AppId={{B7E1C2A4-5F3D-4E6A-9C8B-1D2E3F4A5B6C}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}/issues
AppUpdatesURL={#MyAppURL}/releases
VersionInfoVersion={#MyAppVersion}
VersionInfoDescription={#MyAppName} Setup
VersionInfoProductName={#MyAppName}
VersionInfoCompany={#MyAppPublisher}
DefaultDirName={autopf}\ScanToPdf
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
; Per-user installation without administrator rights: automatic updates from the app
; run the installer silently under the current user.
PrivilegesRequired=lowest
OutputDir={#OutputDir}
; x64:   ScanToPdf-Setup-<version>.exe
; win32: ScanToPdf-Setup-win32-<version>.exe  (sorts after the x64 installer, so older
;        versions of the app that did not know about architectures still pick the x64 one)
OutputBaseFilename=ScanToPdf-Setup{#SetupSuffix}-{#MyAppVersion}
SetupIconFile=..\assets\icon.ico
UninstallDisplayIcon={app}\{#MyAppExeName}
UninstallDisplayName={#MyAppName}
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
#if Arch == "win32"
ArchitecturesAllowed=x86compatible
#else
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
#endif
CloseApplications=yes
RestartApplications=no
SetupLogging=yes

[Languages]
Name: "russian"; MessagesFile: "compiler:Languages\Russian.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"

[Files]
Source: "{#SourceExe}"; DestDir: "{app}"; DestName: "{#MyAppExeName}"; Flags: ignoreversion

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"
Name: "{group}\{cm:UninstallProgram,{#MyAppName}}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "{cm:LaunchProgram,{#StringChange(MyAppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent
Filename: "{app}\{#MyAppExeName}"; Flags: nowait; Check: IsRelaunchRequested

[Code]
function IsRelaunchRequested: Boolean;
begin
  Result := ExpandConstant('{param:RELAUNCH|0}') = '1';
end;
