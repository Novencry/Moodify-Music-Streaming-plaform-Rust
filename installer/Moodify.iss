; Moodify - Windows installer (Inno Setup 6).
; Built in CI by .github/workflows/combined-release.yml:
;   iscc /DSrcDir=<extracted Moodify-windows-x64.zip> /DOutDir=<out> installer\Moodify.iss

#ifndef AppVersion
  #error Pass /DAppVersion=<version from Cargo.toml>
#endif
#ifndef SrcDir
  #define SrcDir "dist\Moodify-windows-x64"
#endif
#ifndef OutDir
  #define OutDir "dist-installer"
#endif

#define AppName "Moodify"

[Setup]
AppId={{9A3F6C2E-7B41-4E8D-9C2A-5D6E7F8A9B0C}
AppName={#AppName}
AppVersion={#AppVersion}
VersionInfoVersion={#AppVersion}
AppPublisher=Moodify contributors
AppPublisherURL=https://github.com/Novencry/Moodify-Music-Streaming-plaform-Rust
AppSupportURL=https://github.com/Novencry/Moodify-Music-Streaming-plaform-Rust/issues
AppUpdatesURL=https://github.com/Novencry/Moodify-Music-Streaming-plaform-Rust/releases
DefaultDirName={localappdata}\Programs\Moodify
DefaultGroupName=Moodify
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
OutputDir={#OutDir}
OutputBaseFilename=Moodify-Setup
SetupIconFile=..\assets\moodify.ico
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
UninstallDisplayName=Moodify
UninstallDisplayIcon={app}\Moodify.exe
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut"; GroupDescription: "Additional shortcuts:"; Flags: unchecked

[Files]
Source: "{#SrcDir}\Moodify.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SrcDir}\yt-dlp.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SrcDir}\ffmpeg.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SrcDir}\THIRD_PARTY.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SrcDir}\licenses\*"; DestDir: "{app}\licenses"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Moodify"; Filename: "{app}\Moodify.exe"; WorkingDir: "{app}"; Comment: "Moodify music player"
Name: "{autodesktop}\Moodify"; Filename: "{app}\Moodify.exe"; WorkingDir: "{app}"; Tasks: desktopicon

[Run]
Filename: "{app}\Moodify.exe"; Description: "Launch Moodify"; Flags: nowait postinstall skipifsilent

[Code]
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  ResultCode: Integer;
begin
  // A running Moodify holds Moodify.exe open; close it first
  // (user data in %LOCALAPPDATA%\moodify is untouched).
  Exec('taskkill.exe', '/IM Moodify.exe /F', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Result := '';
end;
