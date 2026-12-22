[Setup]
AppId={{6B1C9C0E-52C4-4D3B-9E0C-6E2C1B7C4A11}
AppName=Viark TV
AppVersion=0.1.0
DefaultDirName={autopf}\Viark TV
DefaultGroupName=Viark TV
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\salida
OutputBaseFilename=ViarkTV-instalador
SetupIconFile=..\app\ui\icono.ico
UninstallDisplayIcon={app}\viark-tv.exe
Compression=lzma2
SolidCompression=yes
WizardStyle=modern

[Languages]
Name: "es"; MessagesFile: "compiler:Languages\Spanish.isl"

[Tasks]
Name: "escritorio"; Description: "Crear un acceso directo en el escritorio"

[Files]
Source: "..\ViarkTV\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs

[Icons]
Name: "{group}\Viark TV"; Filename: "{app}\viark-tv.exe"
Name: "{autodesktop}\Viark TV"; Filename: "{app}\viark-tv.exe"; Tasks: escritorio

[Run]
Filename: "{app}\viark-tv.exe"; Description: "Abrir Viark TV"; Flags: nowait postinstall skipifsilent
