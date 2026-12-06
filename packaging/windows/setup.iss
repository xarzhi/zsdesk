; ZSDesk 安装包脚本（Inno Setup 6）。
; 由仓库根目录的 package.ps1 调用，路径与版本号通过 /D 传入：
;   ISCC /DSourceDir=<payload> /DOutputDir=<releases\版本> /DMyAppVersion=<版本> setup.iss
; 本文件保持纯 ASCII，中文界面由编译器自带的 ChineseSimplified.isl 提供，
; 避免 ISCC 按 ANSI 代码页读取源文件造成乱码。

#ifndef SourceDir
  #error SourceDir must point at the built payload
#endif
#ifndef OutputDir
  #error OutputDir must point at the release folder
#endif
#ifndef MyAppVersion
  #error MyAppVersion is required
#endif

#define MyAppName "ZSDesk"
#define MyAppExe "ZSDesk.exe"
#define MyAppPublisher "ZSDesk contributors"
#define MyAppUrl "https://github.com/qiu7824/zsdesk"
; 与程序启动时创建的互斥体同名（crates/zsdesk-app/src/edition.rs），
; 用来判断程序是不是还开着。
#define AppMutexName "Local\ZSDesk.Native.Application"
#define AppExeName "ZSDesk.exe"

[Setup]
; 与 scripts/package.ps1 的全量版共用 AppId，升级时会被识别为同一个程序。
AppId={{470DF6E5-CCB7-4A3F-9ED0-F68009D5A91A}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppUrl}
AppSupportURL={#MyAppUrl}/issues
AppUpdatesURL={#MyAppUrl}/releases
DefaultDirName={autopf}\ZSDesk
DefaultGroupName={#MyAppName}
AllowNoIcons=yes
UsePreviousAppDir=yes
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
OutputDir={#OutputDir}
OutputBaseFilename=ZSDesk-{#MyAppVersion}-x64-setup
SetupIconFile=..\..\crates\zsdesk-app\resources\zsdesk.ico
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
UninstallDisplayIcon={app}\{#MyAppExe}
UninstallDisplayName={#MyAppName} {#MyAppVersion}
; 程序在跑的时候由下面的 [Code] 问一句、关掉再装。AppMutex 只留消息不管用：
; 它弹出的「请关闭后点确定」对没有托盘图标的程序是个死结。
CloseApplications=no
RestartApplications=no
ShowLanguageDialog=auto
LanguageDetectionMethod=uilanguage
VersionInfoDescription={#MyAppName} {#MyAppVersion} Setup
VersionInfoProductName={#MyAppName}
VersionInfoCompany={#MyAppPublisher}

[Languages]
Name: "chinesesimp"; MessagesFile: "compiler:Languages\ChineseSimplified.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
; A desktop shortcut is what most people look for after installing, so the box
; starts ticked; it stays optional because the start-menu entry is always made.
; checkedonce：默认勾上，但记住用户上次取消的选择。
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: checkedonce

[Files]
Source: "{#SourceDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

; Modules of older versions are removed by ZSDesk itself, not by the installer.
; Another program holds the dialog module it loaded — that is what makes the
; feature work — and a delete that fails during setup aborts the whole upgrade
; with "file in use". ZSDesk retries at every start and skips a locked file.

[UninstallRun]
; The registry entry that gives programs ZSDesk's Open dialog must go before the
; module does: an entry pointing at a file that is gone leaves every program
; without an Open dialog.
Filename: "{app}\{#MyAppExe}"; Parameters: "--dialog-unregister"; Flags: runhidden; RunOnceId: "DialogUnregister"

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\{#MyAppExe}"; AppUserModelID: "ZSDesk.Native"
Name: "{group}\{cm:UninstallProgram,{#MyAppName}}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExe}"; AppUserModelID: "ZSDesk.Native"; Tasks: desktopicon

[Run]
Filename: "{app}\{#MyAppExe}"; Description: "{cm:LaunchProgram,{#MyAppName}}"; Flags: nowait postinstall skipifsilent

[CustomMessages]
chinesesimp.AppRunning=ZSDesk 正在运行，安装程序需要先关闭它才能替换文件。%n%n现在关闭 ZSDesk 并继续吗？已打开的文件夹会被记住。
english.AppRunning=ZSDesk is running, and Setup has to close it before replacing its files.%n%nClose ZSDesk now and continue?
chinesesimp.AppCancelled=已取消：请先退出 ZSDesk，再重新运行安装程序。
english.AppCancelled=Cancelled. Quit ZSDesk and run Setup again.
chinesesimp.AppCloseFailed=无法关闭正在运行的 ZSDesk。请在任务管理器中结束它，然后重新运行安装程序。
english.AppCloseFailed=The running ZSDesk could not be closed. End it in Task Manager, then run Setup again.

[Code]
// 程序还开着的时候问一句再关掉（无托盘图标，用户没有别的地方能退出它）。
#include "close-running-instance.iss"
