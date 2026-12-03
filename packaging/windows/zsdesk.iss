#ifndef SourceDir
#error SourceDir must point to a verified ZSDesk payload
#endif
#ifndef OutputDir
#error OutputDir must point to the installer output directory
#endif
#ifndef MyAppVersion
#error MyAppVersion is required
#endif
#ifndef Edition
#define Edition "full"
#endif
#ifndef EditionName
#define EditionName "全量版"
#endif
#if Edition == "themed"
#define ProductAppId "{{6C520A87-056A-4CD2-9989-F06398B6A284}"
#define ProductName "ZSDesk 主题版"
#define ProductDirectory "ZSDeskTheme"
#define ProductMutex "Local\ZSDesk.Theme.Application"
#define ProductModelId "ZSDesk.Theme"
#define AppMutexName "Local\ZSDesk.Theme.Application"
#else
#define ProductAppId "{{470DF6E5-CCB7-4A3F-9ED0-F68009D5A91A}"
#define ProductName "ZSDesk"
#define ProductDirectory "ZSDesk"
#define ProductMutex "Local\ZSDesk.Native.Application"
#define ProductModelId "ZSDesk.Native"
#define AppMutexName "Local\ZSDesk.Native.Application"
#endif
; 供 close-running-instance.iss 使用：互斥体用来判断程序是否还开着。
#define AppExeName "ZSDesk.exe"
#if !FileExists(SourceDir + "\ZSDesk.exe") || !FileExists(SourceDir + "\manifest.json")
#error The executable or verified package manifest is missing
#endif

[Setup]
AppId={#ProductAppId}
AppName={#ProductName}
AppVersion={#MyAppVersion}
AppVerName=ZSDesk {#MyAppVersion} {#EditionName}
AppPublisher=ZSDesk contributors
AppPublisherURL=https://github.com/qiu7824/zsdesk
AppSupportURL=https://github.com/qiu7824/zsdesk/issues
AppUpdatesURL=https://github.com/qiu7824/zsdesk/releases
DefaultDirName={localappdata}\Programs\{#ProductDirectory}
DefaultGroupName={#ProductName}
AllowNoIcons=yes
UsePreviousAppDir=yes
DisableWelcomePage=yes
DisableReadyPage=yes
DisableProgramGroupPage=yes
DisableDirPage=yes
OutputDir={#OutputDir}
OutputBaseFilename=ZSDesk-{#MyAppVersion}-{#Edition}-x64-setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
WizardSizePercent=120,120
WizardResizable=no
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.18362
SetupIconFile=..\..\crates\zsdesk-app\resources\zsdesk.ico
UninstallDisplayIcon={app}\ZSDesk.exe
CloseApplications=no
RestartApplications=no
ShowLanguageDialog=auto
LanguageDetectionMethod=uilanguage
VersionInfoDescription=ZSDesk {#EditionName} Setup

[Languages]
Name: "chinesesimp"; MessagesFile: "compiler:Languages\ChineseSimplified.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
; Ticked by default: the landing page's shortcut switch starts on, which is what
; most people expect after installing.
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: checkedonce

[Files]
Source: "{#SourceDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{group}\{#ProductName}"; Filename: "{app}\ZSDesk.exe"; AppUserModelID: "{#ProductModelId}"; Check: not WizardNoIcons
Name: "{autodesktop}\{#ProductName}"; Filename: "{app}\ZSDesk.exe"; AppUserModelID: "{#ProductModelId}"; Tasks: desktopicon; Check: not WizardNoIcons
[Run]
Filename: "{app}\ZSDesk.exe"; Description: "{cm:LaunchProgram,ZSDesk}"; Flags: nowait postinstall skipifsilent

[CustomMessages]
chinesesimp.LandingTitle=原生文件管理，简洁高效。
english.LandingTitle=Native file management, kept simple.
chinesesimp.LandingDetail=快速搜索 · 文件预览 · 系统集成
english.LandingDetail=Fast search · File preview · Shell integration
chinesesimp.KeepSettings=保留现有个人设置；文件打开方式可在软件内设置。
english.KeepSettings=Personal settings are kept. Folder integration is configured in the app.
chinesesimp.InstallFolder=安装位置
english.InstallFolder=Install location
chinesesimp.BrowseFolder=浏览…
english.BrowseFolder=Browse…
chinesesimp.InstallNow=立即安装
english.InstallNow=Install now
chinesesimp.InvalidFolder=请输入完整的安装路径。
english.InvalidFolder=Enter a full installation path.
chinesesimp.RestoreFailed=当前安装的系统集成还原失败，卸载已停止；请在 ZSDesk 中恢复系统集成后重试。
english.RestoreFailed=System integration could not be restored. Uninstall stopped; restore integration in ZSDesk and try again.
chinesesimp.AppRunning=ZSDesk 正在运行，安装程序需要先关闭它才能替换文件。%n%n现在关闭 ZSDesk 并继续吗？已打开的文件夹会被记住。
english.AppRunning=ZSDesk is running, and Setup has to close it before replacing its files.%n%nClose ZSDesk now and continue?
chinesesimp.AppCancelled=已取消：请先退出 ZSDesk，再重新运行安装程序。
english.AppCancelled=Cancelled. Quit ZSDesk and run Setup again.
chinesesimp.AppCloseFailed=无法关闭正在运行的 ZSDesk。请在任务管理器中结束它，然后重新运行安装程序。
english.AppCloseFailed=The running ZSDesk could not be closed. End it in Task Manager, then run Setup again.

[Code]
var
  Landing: TWizardPage;
  Location: TNewEdit;
  Shortcut: TNewCheckBox;

procedure ChooseFolder(Sender: TObject);
var
  Folder: String;
begin
  Folder := Location.Text;
  if BrowseForFolder(CustomMessage('InstallFolder'), Folder, True) then
  begin
    if CompareText(ExtractFileName(RemoveBackslashUnlessRoot(Folder)), '{#ProductDirectory}') <> 0 then
      Folder := AddBackslash(Folder) + '{#ProductDirectory}';
    Location.Text := Folder;
  end;
end;

procedure InitializeWizard;
var
  Brand, Title, Detail, FolderLabel, Settings: TNewStaticText;
  Browse: TNewButton;
begin
  Landing := CreateCustomPage(wpWelcome, '{#ProductName}', '{#EditionName}  {#MyAppVersion}');
  Brand := TNewStaticText.Create(Landing);
  Brand.Parent := Landing.Surface;
  Brand.Caption := 'ZSDesk';
  Brand.Font.Name := 'Segoe UI';
  Brand.Font.Size := 28;
  Brand.Font.Style := [fsBold];
  Brand.Font.Color := $00C56818;
  Brand.SetBounds(ScaleX(12), ScaleY(4), ScaleX(360), ScaleY(55));
  Title := TNewStaticText.Create(Landing);
  Title.Parent := Landing.Surface;
  Title.Caption := CustomMessage('LandingTitle');
  Title.Font.Size := 12;
  Title.SetBounds(ScaleX(14), ScaleY(68), Landing.SurfaceWidth-ScaleX(28), ScaleY(28));
  Detail := TNewStaticText.Create(Landing);
  Detail.Parent := Landing.Surface;
  Detail.Caption := CustomMessage('LandingDetail');
  Detail.Font.Color := $00707070;
  Detail.SetBounds(ScaleX(14), ScaleY(102), Landing.SurfaceWidth-ScaleX(28), ScaleY(26));
  FolderLabel := TNewStaticText.Create(Landing);
  FolderLabel.Parent := Landing.Surface;
  FolderLabel.Caption := CustomMessage('InstallFolder');
  FolderLabel.SetBounds(ScaleX(14), ScaleY(149), ScaleX(200), ScaleY(20));
  Location := TNewEdit.Create(Landing);
  Location.Parent := Landing.Surface;
  Location.Text := WizardDirValue;
  Location.SetBounds(ScaleX(14), ScaleY(173), Landing.SurfaceWidth-ScaleX(112), ScaleY(24));
  Browse := TNewButton.Create(Landing);
  Browse.Parent := Landing.Surface;
  Browse.Caption := CustomMessage('BrowseFolder');
  Browse.SetBounds(Landing.SurfaceWidth-ScaleX(88), ScaleY(172), ScaleX(74), ScaleY(26));
  Browse.OnClick := @ChooseFolder;
  Shortcut := TNewCheckBox.Create(Landing);
  Shortcut.Parent := Landing.Surface;
  Shortcut.Caption := ExpandConstant('{cm:CreateDesktopIcon}');
  { 起始状态看复选框自己，不看任务列表：InitializeWizard 这一刻任务还没按
    默认值填好，WizardIsTaskSelected 会答 false，于是框是空的、用户以为
    「安装程序没打算建快捷方式」。真正生效的是 NextButtonClick 里的同步。 }
  Shortcut.Checked := True;
  Shortcut.SetBounds(ScaleX(14), ScaleY(208), Landing.SurfaceWidth-ScaleX(28), ScaleY(24));
  Settings := TNewStaticText.Create(Landing);
  Settings.Parent := Landing.Surface;
  Settings.Caption := CustomMessage('KeepSettings');
  Settings.Font.Color := $00707070;
  Settings.WordWrap := True;
  Settings.SetBounds(ScaleX(14), ScaleY(243), Landing.SurfaceWidth-ScaleX(28), ScaleY(40));
end;

function NextButtonClick(CurPageID: Integer): Boolean;
var
  Folder: String;
begin
  Result := True;
  if CurPageID = Landing.ID then
  begin
    Folder := Trim(Location.Text);
    if (Length(Folder) < 3) or ((Pos(':\', Folder) <> 2) and (Pos('\\', Folder) <> 1)) then
    begin
      MsgBox(CustomMessage('InvalidFolder'), mbError, MB_OK);
      Result := False;
      Exit;
    end;
    WizardForm.DirEdit.Text := Folder;
    if Shortcut.Checked then WizardSelectTasks('desktopicon') else WizardSelectTasks('!desktopicon');
  end;
end;

procedure CurPageChanged(CurPageID: Integer);
begin
  if CurPageID = Landing.ID then
  begin
    Location.Text := WizardDirValue;
    WizardForm.NextButton.Caption := CustomMessage('InstallNow');
  end;
end;

function ShouldSkipPage(PageID: Integer): Boolean;
begin
  Result := PageID = wpSelectTasks;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  ExitCode: Integer;
begin
  if (CurUninstallStep = usUninstall) and FileExists(ExpandConstant('{app}\ZSDesk.exe')) then
  begin
    if not Exec(ExpandConstant('{app}\ZSDesk.exe'), '--uninstall-integration', ExpandConstant('{app}'), SW_HIDE, ewWaitUntilTerminated, ExitCode) then
      RaiseException(CustomMessage('RestoreFailed'));
    if ExitCode <> 0 then RaiseException(CustomMessage('RestoreFailed'));
  end;
end;

// 程序还开着的时候问一句再关掉（无托盘图标，用户没有别的地方能退出它）。
#include "close-running-instance.iss"
