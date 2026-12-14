[Setup]
AppId=io.prudown.Prudown
AppName=Prudown
AppVersion={#Version}
DefaultDirName={localappdata}\Programs\Prudown
DefaultGroupName=Prudown
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#Output}
OutputBaseFilename=Prudown-{#Version}-windows-x64
SetupIconFile={#Payload}\Prudown.ico
UninstallDisplayIcon={app}\Prudown.ico
Compression=lzma2/fast
SolidCompression=yes
WizardStyle=modern

[Files]
Source: "{#Payload}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{userprograms}\Prudown"; Filename: "{app}\prudown.exe"; IconFilename: "{app}\Prudown.ico"

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: none; ValueName: "Prudown"; Flags: uninsdeletevalue

[Run]
Filename: "{app}\prudown.exe"; Description: "Open Prudown"; Flags: nowait postinstall skipifsilent
