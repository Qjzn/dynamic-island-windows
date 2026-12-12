; 岛记 (Verjot) for Windows — installer (Inno Setup 6).
;
;   dotnet publish DynamicIsland.csproj -c Release -r win-x64 --self-contained true -o publish/Verjot
;   iscc /DAppVer=1.2.1 installer\DynamicIsland.iss          -> dist\Daoji-1.2.1-setup.exe
;
; Per-user install (no admin rights), Start-menu entry, optional desktop icon and autostart,
; a proper entry in Windows "Installed apps", and an uninstaller that also removes the Claude Code
; hooks and autostart, and offers to delete settings, notes and chat logins.

#ifndef AppVer
  #define AppVer "2.0.8"
#endif

[Setup]
AppId={{6D2A9B57-3C41-4E8E-9F0B-5A7C1E2D8B90}
AppName=岛记
AppVersion={#AppVer}
AppVerName=岛记 {#AppVer}
AppPublisher=Qjzn
AppPublisherURL=https://github.com/Qjzn/dynamic-island-windows
AppSupportURL=https://github.com/Qjzn/dynamic-island-windows/issues
AppUpdatesURL=https://github.com/Qjzn/dynamic-island-windows/releases
VersionInfoVersion={#AppVer}
DefaultDirName={localappdata}\Programs\Verjot
DisableProgramGroupPage=yes
DisableDirPage=auto
DisableWelcomePage=no
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\dist
OutputBaseFilename=Daoji-{#AppVer}-setup
SetupIconFile=..\Assets\icon.ico
UninstallDisplayIcon={app}\Verjot.exe
UninstallDisplayName=岛记
WizardStyle=modern
WizardImageFile=wizard.bmp
WizardSmallImageFile=wizard-small.bmp
Compression=lzma2/ultra64
SolidCompression=yes
CloseApplications=no
ShowLanguageDialog=auto
LanguageDetectionMethod=uilanguage
LicenseFile=..\LICENSE

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "ru"; MessagesFile: "compiler:Languages\Russian.isl"
Name: "uk"; MessagesFile: "compiler:Languages\Ukrainian.isl"
Name: "es"; MessagesFile: "compiler:Languages\Spanish.isl"
Name: "de"; MessagesFile: "compiler:Languages\German.isl"
Name: "pt"; MessagesFile: "compiler:Languages\BrazilianPortuguese.isl"
Name: "zh"; MessagesFile: "languages\ChineseSimplified.isl"

[CustomMessages]
en.AutoStart=Start Verjot with Windows
ru.AutoStart=Запускать 岛记 вместе с Windows
uk.AutoStart=Запускати 岛记 разом із Windows
es.AutoStart=Iniciar 岛记 con Windows
de.AutoStart=岛记 mit Windows starten
pt.AutoStart=Iniciar o Verjot com o Windows
zh.AutoStart=开机时启动岛记
en.DeleteData=Also delete your settings, notes and chat logins?
ru.DeleteData=Удалить также настройки, заметки и вход в чаты?
uk.DeleteData=Видалити також налаштування, нотатки та вхід у чати?
es.DeleteData=¿Eliminar también los ajustes, las notas y las sesiones de chat?
de.DeleteData=Auch Einstellungen, Notizen und Chat-Anmeldungen löschen?
pt.DeleteData=Excluir também configurações, notas e logins dos chats?
zh.DeleteData=同时删除设置、笔记和聊天登录信息吗？
en.Extras=Extras:
ru.Extras=Дополнительно:
uk.Extras=Додатково:
es.Extras=Extras:
de.Extras=Extras:
pt.Extras=Extras:
zh.Extras=附加选项：

[Tasks]
Name: "autostart"; Description: "{cm:AutoStart}"; GroupDescription: "{cm:Extras}"
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:Extras}"

[Files]
Source: "..\publish\Verjot\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\岛记"; Filename: "{app}\Verjot.exe"
Name: "{autodesktop}\岛记"; Filename: "{app}\Verjot.exe"; Tasks: desktopicon

[Registry]
; same value the app's own "Start with Windows" switch uses, so both stay in sync
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "Verjot"; \
  ValueData: """{app}\Verjot.exe"""; Tasks: autostart; Flags: uninsdeletevalue

[InstallDelete]
; shortcuts from before the rename
Type: files; Name: "{autoprograms}\Dynamic Island.lnk"
Type: files; Name: "{autoprograms}\Atoll.lnk"
Type: files; Name: "{autodesktop}\Dynamic Island.lnk"
Type: files; Name: "{autodesktop}\Atoll.lnk"

[Run]
Filename: "{app}\Verjot.exe"; Description: "{cm:LaunchProgram,岛记}"; Flags: nowait postinstall skipifsilent
; auto-update (setup.exe /SILENT /RELAUNCH=1): start the new version straight away
Filename: "{app}\Verjot.exe"; Flags: nowait; Check: ShouldRelaunch

[UninstallDelete]
Type: filesandordirs; Name: "{app}"

[Code]
function ShouldRelaunch(): Boolean;
begin
  Result := ExpandConstant('{param:RELAUNCH|0}') = '1';
end;

{ Close a running island gently (it saves cookies and settings), then make sure it is gone. }
procedure CloseIsland();
var
  Code: Integer;
begin
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/IM Verjot.exe', '', SW_HIDE, ewWaitUntilTerminated, Code);
  Sleep(1500);
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM Verjot.exe', '', SW_HIDE, ewWaitUntilTerminated, Code);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  CloseIsland();
  Result := '';
end;

function InitializeUninstall(): Boolean;
begin
  CloseIsland();
  Result := True;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usPostUninstall then
    RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'Verjot');
  if (CurUninstallStep = usPostUninstall) and (not UninstallSilent) then
    if MsgBox(CustomMessage('DeleteData'), mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES then
    begin
      DelTree(ExpandConstant('{userappdata}\Verjot'), True, True, True);
      DelTree(ExpandConstant('{localappdata}\Verjot'), True, True, True);
    end;
end;
