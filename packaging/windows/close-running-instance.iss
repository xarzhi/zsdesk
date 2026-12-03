// 安装/卸载前关掉正在运行的 ZSDesk。
//
// 程序自己不收托盘图标，用户没有「右键退出」这种入口；[Setup] 的 AppMutex
// 只会弹一句「请先关闭程序，然后点确定」，点完程序还在，安装就永远走不下去。
// 这里改成问一次、然后替用户关掉：先发关闭请求（WM_CLOSE，程序会先存好当前
// 打开的文件夹），等不到就强制结束；两条路都不通才让安装停下来说清楚原因。
//
// 纯 Pascal 片段，由 setup.iss / zsdesk.iss 在各自的 [Code] 段里 #include。
// 两个定义必须先给出：
// AppMutexName  与程序启动时创建的互斥体同名（见 crates/zsdesk-app/src/edition.rs）
// AppExeName    要结束的进程名
// 用到的消息 AppRunning / AppCancelled / AppCloseFailed 由包含方提供。

#ifndef AppMutexName
  #error AppMutexName must be defined before including this file
#endif
#ifndef AppExeName
  #error AppExeName must be defined before including this file
#endif

const
  RunningMutex = '{#AppMutexName}';
  RunningExe = '{#AppExeName}';
  { 关闭请求的等待时间：程序存完会话、窗口消失通常只要一两百毫秒，但它的
    进程收尾（停搜索引擎、等图标线程）有时会拖到十几秒。窗口一消失会话就已经
    写盘了，所以等不到进程退干净就直接结束，别让安装界面干等着。 }
  GracefulWaitMs = 5000;
  { 强杀之后等进程退干净，文件句柄才会真正释放。 }
  ForcedWaitMs = 5000;

function AppIsRunning(): Boolean;
begin
  Result := CheckForMutexes(RunningMutex);
end;

function WaitForAppExit(Milliseconds: Integer): Boolean;
var
  Waited: Integer;
begin
  Waited := 0;
  while AppIsRunning() and (Waited < Milliseconds) do
  begin
    Sleep(150);
    Waited := Waited + 150;
  end;
  Result := not AppIsRunning();
end;

function RunTaskkill(Force: Boolean): Boolean;
var
  Code: Integer;
  Params: String;
begin
  Params := '/IM ' + RunningExe;
  if Force then
    Params := Params + ' /F';
  Result := Exec(ExpandConstant('{sys}\taskkill.exe'), Params, '', SW_HIDE, ewWaitUntilTerminated, Code);
end;

function StopRunningApp(): Boolean;
var
  Sent: Boolean;
begin
  Result := True;
  if not AppIsRunning() then
    Exit;
  Log('zsdesk-setup: asking the running app to close');
  { 不带 /F 等于给窗口发 WM_CLOSE：程序走正常收尾，会话不会丢。 }
  Sent := RunTaskkill(False);
  Log('zsdesk-setup: taskkill returned=' + IntToStr(Ord(Sent)));
  Result := WaitForAppExit(GracefulWaitMs);
  Log('zsdesk-setup: graceful wait over, closed=' + IntToStr(Ord(Result)));
  if Result then
    Exit;
  Log('zsdesk-setup: forcing the app to close');
  RunTaskkill(True);
  Result := WaitForAppExit(ForcedWaitMs);
  Log('zsdesk-setup: forced wait over, closed=' + IntToStr(Ord(Result)));
end;

{ 问一句再关；用户说不关就停下，不要背着他把程序杀掉。 }
function CloseRunningApp(Ask: Boolean): Boolean;
begin
  Result := True;
  if not AppIsRunning() then
    Exit;
  if Ask and (MsgBox(CustomMessage('AppRunning'), mbConfirmation, MB_YESNO) <> IDYES) then
  begin
    Result := False;
    Exit;
  end;
  Result := StopRunningApp();
end;

function InitializeSetup(): Boolean;
var
  Silent: Boolean;
begin
  Silent := WizardSilent;
  Result := CloseRunningApp(not Silent);
  if (not Result) and (not Silent) and AppIsRunning() then
    MsgBox(CustomMessage('AppCloseFailed'), mbError, MB_OK);
end;

{ 向导停在安装页上时用户又把程序打开了，进安装步骤前再确认一次。 }
function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Result := '';
  NeedsRestart := False;
  if not AppIsRunning() then
    Exit;
  if (not WizardSilent) and (MsgBox(CustomMessage('AppRunning'), mbConfirmation, MB_YESNO) <> IDYES) then
  begin
    Result := CustomMessage('AppCancelled');
    Exit;
  end;
  if not StopRunningApp() then
    Result := CustomMessage('AppCloseFailed');
end;

{ 卸载同样要先把程序关掉：文件占着的时候删不干净，用户只能去任务管理器。 }
function InitializeUninstall(): Boolean;
begin
  Result := CloseRunningApp(True);
  if (not Result) and AppIsRunning() then
    MsgBox(CustomMessage('AppCloseFailed'), mbError, MB_OK);
end;
