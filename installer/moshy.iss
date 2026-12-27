#define AppName "Moshy"
#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif

[Setup]
AppId={{8F4E9B2A-3C71-4D9E-A512-9B6C1D4E7F01}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
DisableDirPage=no
UsePreviousAppDir=yes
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
Name: "desktopicon"; Description: "Создать ярлык на Рабочем столе"; GroupDescription: "Дополнительные значки:"; Flags: unchecked
Name: "startmenuicon"; Description: "Создать ярлык в меню Пуск"; GroupDescription: "Дополнительные значки:"
Name: "associate_moshy"; Description: "Открывать файлы .moshy в Moshy"; GroupDescription: "Ассоциации файлов:"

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
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\Moshy.exe"; WorkingDir: "{app}"; IconFilename: "{app}\Moshy.exe"; Tasks: desktopicon
Name: "{userprograms}\{#AppName}"; Filename: "{app}\Moshy.exe"; WorkingDir: "{app}"; IconFilename: "{app}\Moshy.exe"; Tasks: startmenuicon

[Registry]
Root: HKCU; Subkey: "Software\Classes\.moshy"; ValueType: string; ValueName: ""; ValueData: "Moshy.Project"; Flags: uninsdeletevalue; Tasks: associate_moshy
Root: HKCU; Subkey: "Software\Classes\Moshy.Project"; ValueType: string; ValueName: ""; ValueData: "Moshy Project"; Flags: uninsdeletekey; Tasks: associate_moshy
Root: HKCU; Subkey: "Software\Classes\Moshy.Project\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\Moshy.exe,0"; Tasks: associate_moshy
Root: HKCU; Subkey: "Software\Classes\Moshy.Project\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\Moshy.exe"" ""%1"""; Tasks: associate_moshy

[Run]
Filename: "{app}\Moshy.exe"; Description: "Запустить Moshy"; Flags: nowait postinstall skipifsilent

[Code]
const
  SHCNE_UPDATEDIR = $00001000;
  SHCNF_PATHW = $0005;

procedure SHChangeNotify(wEventId: Integer; uFlags: Cardinal; dwItem1: String; dwItem2: Integer);
  external 'SHChangeNotify@shell32.dll stdcall';

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if (CurStep = ssPostInstall) and WizardIsTaskSelected('startmenuicon') then
    SHChangeNotify(SHCNE_UPDATEDIR, SHCNF_PATHW, ExpandConstant('{userprograms}'), 0);
end;
