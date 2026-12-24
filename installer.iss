[Setup]
AppName=AG's Launcher
AppVersion=2.1.0
AppPublisher=ArtistGamerz
DefaultDirName={userappdata}\AGsLauncher
DefaultGroupName=AG's Launcher
OutputDir=.
OutputBaseFilename=AGsLauncher-Setup
SetupIconFile=assets\icon.ico
UninstallDisplayIcon={app}\AGsLauncher.exe
Compression=lzma
SolidCompression=yes
PrivilegesRequired=lowest

[Tasks]
Name: "desktopicon"; Description: "Create a &Desktop shortcut"; GroupDescription: "Additional icons:"

[Files]
Source: "AGsLauncher.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "assets\icon.ico"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\AG's Launcher"; Filename: "{app}\AGsLauncher.exe"; IconFilename: "{app}\icon.ico"
Name: "{autodesktop}\AG's Launcher"; Filename: "{app}\AGsLauncher.exe"; IconFilename: "{app}\icon.ico"; Tasks: desktopicon

[Run]
Filename: "{app}\AGsLauncher.exe"; Description: "Launch AG's Launcher"; Flags: nowait postinstall skipifsilent
