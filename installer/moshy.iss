#define AppName "Moshy"
#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif

[Setup]
AppId={{8F4E9B2A-3C71-4D9E-A512-9B6C1D4E7F01}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
DefaultDirName={localappdata}\Programs\Moshy
DefaultGroupName={#AppName}
PrivilegesRequired=lowest
OutputBaseFilename=Moshy-Setup-x64
Compression=lzma2/ultra64
SolidCompression=yes
CloseApplications=yes
RestartApplications=yes
ChangesAssociations=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
DisableProgramGroupPage=yes
WizardStyle=modern

[Languages]
Name: "russian"; MessagesFile: "compiler:Languages\Russian.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "Создать ярлык на Рабочем столе"; GroupDescription: "Дополнительно:"; Flags: unchecked
Name: "startmenuicon"; Description: "Создать ярлык в меню Пуск"; GroupDescription: "Дополнительно:"
Name: "associate_moshy"; Description: "Открывать файлы .moshy в Moshy"; GroupDescription: "Дополнительно:"

[Files]
Source: "..\dist\staging\Moshy.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\dist\staging\bin\ffmpeg.exe"; DestDir: "{app}\bin"; Flags: ignoreversion
Source: "..\dist\staging\bin\ffprobe.exe"; DestDir: "{app}\bin"; Flags: ignoreversion

[Dirs]
Name: "{app}\bin"
Name: "{app}\Projects"; Flags: uninsneveruninstall
Name: "{app}\Cache"; Flags: uninsneveruninstall

[InstallDelete]
Type: files; Name: "{app}\Cache\prerender_*"

[Icons]
Name: "{group}\{#AppName}"; Filename: "{app}\Moshy.exe"; Tasks: startmenuicon
Name: "{group}\Удалить {#AppName}"; Filename: "{uninstallexe}"; Tasks: startmenuicon
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\Moshy.exe"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Classes\.moshy"; ValueType: string; ValueName: ""; ValueData: "Moshy.Project"; Flags: uninsdeletevalue; Tasks: associate_moshy
Root: HKCU; Subkey: "Software\Classes\Moshy.Project"; ValueType: string; ValueName: ""; ValueData: "Moshy Project"; Flags: uninsdeletekey; Tasks: associate_moshy
Root: HKCU; Subkey: "Software\Classes\Moshy.Project\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\Moshy.exe,0"; Tasks: associate_moshy
Root: HKCU; Subkey: "Software\Classes\Moshy.Project\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\Moshy.exe"" ""%1"""; Tasks: associate_moshy

[Run]
Filename: "{app}\Moshy.exe"; Description: "Запустить Moshy"; Flags: nowait postinstall skipifsilent
