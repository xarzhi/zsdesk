//! 冒充"显示着某个文件夹的浏览窗口"，让「在文件夹中显示」把文件交给我们。
//!
//! 别的软件（浏览器、Telegram、下载器）定位文件，走的是
//! `SHOpenFolderAndSelectItems`：它先用我们的 `open` 动词打开文件夹，然后去系统的
//! 窗口列表（`IShellWindows`）里找**那个文件夹的浏览窗口**，让该窗口选中文件。
//! 命令行上只有文件夹名，文件身份从头到尾没经过我们——所以只靠 `--shell-open`
//! 无法高亮。
//!
//! 这里的做法：进程启动时开一个线程，在窗口列表里登记一个永不显示的窗口，
//! 声称自己浏览的就是这个文件夹，并实现 `IShellView::SelectItem`。系统随后会把
//! 相对标识（`ITEMIDLIST`）交过来，我们补上文件夹部分换成完整路径，交回主程序。
//!
//! 系统的做法没有一个字是官方文档写过的，这里的顺序（同一线程先
//! `RegisterPending`，第三个参数是空 `VARIANT`，位置是文件夹标识的字节数组
//! `VARIANT`，再 `Register` 再 `OnNavigate`）是从 Explorer++ / Files 的实现里学来的，
//! 顺序错了系统就永远找不到我们。

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use windows::{
    core::{implement, BSTR, BOOL, GUID, HRESULT, HSTRING, IUnknown, IUnknownImpl, Interface, PCWSTR, Ref, Result},
    Win32::{
        Foundation::{
            E_NOINTERFACE, E_NOTIMPL, HWND, LPARAM, RECT, S_FALSE, SHANDLE_PTR, VARIANT_BOOL, VARIANT_FALSE,
            VARIANT_TRUE, WPARAM,
        },
        System::{
            Com::{
                CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, DISPATCH_FLAGS, DISPPARAMS, EXCEPINFO,
                IDispatch, IDispatch_Impl, IServiceProvider, IServiceProvider_Impl, ITypeInfo, CLSCTX_ALL,
                COINIT_APARTMENTTHREADED,
            },
            Ole::IOleWindow_Impl,
            Threading::GetCurrentThreadId,
            Variant::{InitVariantFromBuffer, VARIANT},
        },
        UI::{
            Controls::LPFNSVADDPROPSHEETPAGE,
            Shell::{
                Common::ITEMIDLIST, FOLDERSETTINGS, IWebBrowser_Impl, IWebBrowserApp, IWebBrowserApp_Impl,
                IShellBrowser, IShellView, IShellView_Impl, IShellWindows, ShellWindows, ILCombine, ILFree, ILGetSize,
                SHGetNameFromIDList, SHParseDisplayName, SIGDN_FILESYSPATH, SVSI_EDIT, SVSI_ENSUREVISIBLE,
                SVSI_FOCUSED, SVSI_SELECT, SWC_BROWSER, _SVGIO,
            },
            WindowsAndMessaging::{
                CreateWindowExW, DestroyWindow, DispatchMessageW, GetMessageW, KillTimer, MSG, PostMessageW, SetTimer,
                TranslateMessage, WINDOW_STYLE, WM_APP, WM_TIMER, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
            },
        },
    },
};

/// 等待期间选中的文件被选中时，投给本线程消息循环的消息。
const WM_PICKED: u32 = WM_APP + 1;

/// 诊断记录：设了 `ZSDESK_SHELL_WINDOW_TRACE=1` 才写，写到临时目录。
fn trace(line: &str) {
    if std::env::var_os("ZSDESK_SHELL_WINDOW_TRACE").is_none() {
        return;
    }
    use std::io::Write;
    let path = std::env::temp_dir().join("zsdesk_shell_window.log");
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "[{}] {line}", std::process::id());
    }
}

fn not_impl<T>() -> Result<T> {
    Err(E_NOTIMPL.into())
}

/// 登记进窗口列表的对象。它不代表任何真实窗口，只回答系统的三个问题：
/// 你是谁（`IWebBrowserApp`）、文档是什么（自己，转 `IServiceProvider`）、
/// 请选中这一项（`IShellView::SelectItem`）。
#[implement(IWebBrowserApp, IServiceProvider, IShellView)]
struct ShellWindow {
    hwnd: HWND,
    /// 文件夹的绝对标识（存字节：调用方的副本可能比本对象先结束）。
    folder: Vec<u8>,
    name: String,
    /// `SelectItem` 可能被 COM 在别的线程上调用，结果放在这里。
    picked: Arc<Mutex<Option<PathBuf>>>,
}

impl IDispatch_Impl for ShellWindow_Impl {
    fn GetTypeInfoCount(&self) -> Result<u32> {
        Ok(0)
    }
    fn GetTypeInfo(&self, _: u32, _: u32) -> Result<ITypeInfo> {
        not_impl()
    }
    fn GetIDsOfNames(&self, _: *const GUID, _: *const PCWSTR, _: u32, _: u32, _: *mut i32) -> Result<()> {
        not_impl()
    }
    fn Invoke(
        &self,
        _: i32,
        _: *const GUID,
        _: u32,
        _: DISPATCH_FLAGS,
        _: *const DISPPARAMS,
        _: *mut VARIANT,
        _: *mut EXCEPINFO,
        _: *mut u32,
    ) -> Result<()> {
        not_impl()
    }
}

impl IWebBrowser_Impl for ShellWindow_Impl {
    fn GoBack(&self) -> Result<()> {
        not_impl()
    }
    fn GoForward(&self) -> Result<()> {
        not_impl()
    }
    fn GoHome(&self) -> Result<()> {
        not_impl()
    }
    fn GoSearch(&self) -> Result<()> {
        not_impl()
    }
    fn Navigate(
        &self,
        _: &BSTR,
        _: *const VARIANT,
        _: *const VARIANT,
        _: *const VARIANT,
        _: *const VARIANT,
    ) -> Result<()> {
        not_impl()
    }
    fn Refresh(&self) -> Result<()> {
        Ok(())
    }
    fn Refresh2(&self, _: *const VARIANT) -> Result<()> {
        Ok(())
    }
    fn Stop(&self) -> Result<()> {
        Ok(())
    }
    fn Application(&self) -> Result<IDispatch> {
        self.to_interface::<IWebBrowserApp>().cast()
    }
    fn Parent(&self) -> Result<IDispatch> {
        self.to_interface::<IWebBrowserApp>().cast()
    }
    fn Container(&self) -> Result<IDispatch> {
        not_impl()
    }
    /// 系统要的"文档"就是本对象：它在 `QueryService` 里交出视图。
    fn Document(&self) -> Result<IDispatch> {
        trace("shell window: 系统来取文档");
        self.to_interface::<IWebBrowserApp>().cast()
    }
    fn TopLevelContainer(&self) -> Result<VARIANT_BOOL> {
        Ok(VARIANT_TRUE)
    }
    fn Type(&self) -> Result<BSTR> {
        Ok(BSTR::from("File Folder"))
    }
    fn Left(&self) -> Result<i32> {
        Ok(0)
    }
    fn SetLeft(&self, _: i32) -> Result<()> {
        Ok(())
    }
    fn Top(&self) -> Result<i32> {
        Ok(0)
    }
    fn SetTop(&self, _: i32) -> Result<()> {
        Ok(())
    }
    fn Width(&self) -> Result<i32> {
        Ok(0)
    }
    fn SetWidth(&self, _: i32) -> Result<()> {
        Ok(())
    }
    fn Height(&self) -> Result<i32> {
        Ok(0)
    }
    fn SetHeight(&self, _: i32) -> Result<()> {
        Ok(())
    }
    fn LocationName(&self) -> Result<BSTR> {
        Ok(BSTR::from(self.name.as_str()))
    }
    fn LocationURL(&self) -> Result<BSTR> {
        not_impl()
    }
    fn Busy(&self) -> Result<VARIANT_BOOL> {
        Ok(VARIANT_FALSE)
    }
}

impl IWebBrowserApp_Impl for ShellWindow_Impl {
    fn Quit(&self) -> Result<()> {
        Ok(())
    }
    fn ClientToWindow(&self, _: *mut i32, _: *mut i32) -> Result<()> {
        not_impl()
    }
    fn PutProperty(&self, _: &BSTR, _: &VARIANT) -> Result<()> {
        not_impl()
    }
    fn GetProperty(&self, _: &BSTR) -> Result<VARIANT> {
        not_impl()
    }
    fn Name(&self) -> Result<BSTR> {
        Ok(BSTR::from("ZSDesk"))
    }
    fn HWND(&self) -> Result<SHANDLE_PTR> {
        Ok(SHANDLE_PTR(self.hwnd.0 as isize))
    }
    fn FullName(&self) -> Result<BSTR> {
        not_impl()
    }
    fn Path(&self) -> Result<BSTR> {
        not_impl()
    }
    fn Visible(&self) -> Result<VARIANT_BOOL> {
        Ok(VARIANT_TRUE)
    }
    fn SetVisible(&self, _: VARIANT_BOOL) -> Result<()> {
        Ok(())
    }
    fn StatusBar(&self) -> Result<VARIANT_BOOL> {
        Ok(VARIANT_FALSE)
    }
    fn SetStatusBar(&self, _: VARIANT_BOOL) -> Result<()> {
        Ok(())
    }
    fn StatusText(&self) -> Result<BSTR> {
        Ok(BSTR::new())
    }
    fn SetStatusText(&self, _: &BSTR) -> Result<()> {
        Ok(())
    }
    fn ToolBar(&self) -> Result<i32> {
        Ok(0)
    }
    fn SetToolBar(&self, _: i32) -> Result<()> {
        Ok(())
    }
    fn MenuBar(&self) -> Result<VARIANT_BOOL> {
        Ok(VARIANT_FALSE)
    }
    fn SetMenuBar(&self, _: VARIANT_BOOL) -> Result<()> {
        Ok(())
    }
    fn FullScreen(&self) -> Result<VARIANT_BOOL> {
        Ok(VARIANT_FALSE)
    }
    fn SetFullScreen(&self, _: VARIANT_BOOL) -> Result<()> {
        Ok(())
    }
}

impl IServiceProvider_Impl for ShellWindow_Impl {
    /// 不管要什么服务，一律交出视图（系统要的是 `IShellView`）。
    fn QueryService(&self, service: *const GUID, riid: *const GUID, ppv: *mut *mut core::ffi::c_void) -> Result<()> {
        let unk: IUnknown = self.to_interface::<IShellView>().cast()?;
        let outcome = unsafe { unk.query(riid, ppv).ok() };
        if std::env::var_os("ZSDESK_SHELL_WINDOW_TRACE").is_some() {
            let text = |p: *const GUID| {
                if p.is_null() {
                    "-".to_string()
                } else {
                    format!("{:?}", unsafe { *p })
                }
            };
            trace(&format!(
                "shell window: 要服务 {} 当 {}：{}",
                text(service),
                text(riid),
                if outcome.is_ok() { "给了" } else { "没给" }
            ));
        }
        outcome
    }
}

impl IOleWindow_Impl for ShellWindow_Impl {
    fn GetWindow(&self) -> Result<HWND> {
        Ok(self.hwnd)
    }
    fn ContextSensitiveHelp(&self, _: BOOL) -> Result<()> {
        not_impl()
    }
}

impl IShellView_Impl for ShellWindow_Impl {
    fn TranslateAccelerator(&self, _: *const MSG) -> HRESULT {
        S_FALSE
    }
    fn EnableModeless(&self, _: BOOL) -> Result<()> {
        Ok(())
    }
    fn UIActivate(&self, _: u32) -> Result<()> {
        Ok(())
    }
    fn Refresh(&self) -> Result<()> {
        Ok(())
    }
    fn CreateViewWindow(
        &self,
        _: Ref<IShellView>,
        _: *const FOLDERSETTINGS,
        _: Ref<IShellBrowser>,
        _: *const RECT,
    ) -> Result<HWND> {
        not_impl()
    }
    fn DestroyViewWindow(&self) -> Result<()> {
        Ok(())
    }
    fn GetCurrentInfo(&self) -> Result<FOLDERSETTINGS> {
        Ok(FOLDERSETTINGS::default())
    }
    fn AddPropertySheetPages(&self, _: u32, _: LPFNSVADDPROPSHEETPAGE, _: LPARAM) -> Result<()> {
        not_impl()
    }
    fn SaveViewState(&self) -> Result<()> {
        Ok(())
    }
    /// 要选中的那一项：相对标识补上文件夹就是完整路径，交回等待方。
    fn SelectItem(&self, item: *const ITEMIDLIST, flags: u32) -> Result<()> {
        let wanted = (SVSI_SELECT.0 | SVSI_FOCUSED.0 | SVSI_ENSUREVISIBLE.0 | SVSI_EDIT.0) as u32;
        trace(&format!(
            "shell window: SelectItem，flags {flags:#x}，项 {}",
            if item.is_null() { "空" } else { "有" }
        ));
        if item.is_null() || flags & wanted == 0 {
            return Ok(());
        }
        unsafe {
            let full = ILCombine(Some(self.folder.as_ptr().cast()), Some(item));
            if full.is_null() {
                return Ok(());
            }
            let name = SHGetNameFromIDList(full, SIGDN_FILESYSPATH);
            ILFree(Some(full));
            if let Ok(name) = name {
                let path = name.to_string().ok().map(PathBuf::from);
                CoTaskMemFree(Some(name.0 as *const _));
                if let Some(path) = path {
                    *self.picked.lock().unwrap_or_else(|error| error.into_inner()) = Some(path);
                    // 从 COM 调用的那个线程结束等待
                    let _ = PostMessageW(Some(self.hwnd), WM_PICKED, WPARAM(0), LPARAM(0));
                }
            }
        }
        Ok(())
    }
    fn GetItemObject(&self, _: &_SVGIO, _: *const GUID, ppv: *mut *mut core::ffi::c_void) -> Result<()> {
        if !ppv.is_null() {
            unsafe { *ppv = std::ptr::null_mut() };
        }
        Err(E_NOINTERFACE.into())
    }
}

/// 在系统窗口列表里为 `folder` 登记一个浏览窗口，最多等 `wait`，返回系统要求选中的文件。
/// 阻塞（自带消息循环），必须独占一个线程：在 ZSDesk 因打开文件夹而启动时调用。
pub fn wait_for_select(folder: &Path, wait: Duration) -> Option<PathBuf> {
    unsafe {
        let initialized = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let picked = register_and_wait(folder, wait);
        if initialized {
            CoUninitialize();
        }
        picked
    }
}

/// 一个文件夹在系统眼里的两种身份。系统只认它当年拿到的那一串标识：调用方用
/// `SHParseDisplayName` 还是一族 `ILCreateFromPathW`（Chromium 的「在文件夹中显示」
/// 走这条）算出来的字节不一样（Downloads 目录 60 字节对 379 字节，普通文件夹
/// 468 对 611），只按其中一种登记，另一种就找不到我们，调用方白等二十秒后放弃。
/// 所以两种都登记。
unsafe fn id_lists(folder: &Path) -> Vec<Vec<u8>> {
    unsafe {
        let name = HSTRING::from(folder.as_os_str());
        let mut lists: Vec<Vec<u8>> = Vec::new();
        let mut take = |pidl: *mut ITEMIDLIST| {
            if !pidl.is_null() {
                let bytes = std::slice::from_raw_parts(pidl as *const u8, ILGetSize(Some(pidl)) as usize).to_vec();
                CoTaskMemFree(Some(pidl as *const _));
                if !lists.contains(&bytes) {
                    lists.push(bytes);
                }
            }
        };
        let mut parsed: *mut ITEMIDLIST = std::ptr::null_mut();
        if SHParseDisplayName(&name, None, &mut parsed, 0, None).is_ok() {
            take(parsed);
        }
        take(windows::Win32::UI::Shell::ILCreateFromPathW(&name));
        lists
    }
}

unsafe fn register_and_wait(folder: &Path, wait: Duration) -> Option<PathBuf> {
    unsafe {
        let lists = id_lists(folder);
        if lists.is_empty() {
            trace("shell window: 生成不出文件夹标识");
            return None;
        }
        let picked = Arc::new(Mutex::new(None));
        let name = folder
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| folder.to_string_lossy().into_owned());
        let windows: IShellWindows = match CoCreateInstance(&ShellWindows, None, CLSCTX_ALL) {
            Ok(windows) => windows,
            Err(error) => {
                trace(&format!("shell window: 拿不到窗口列表：{error}"));
                return None;
            }
        };
        // 一个永不显示的窗口（和 Files 的启动器一样）配每一份标识一条登记
        let mut held: Vec<(HWND, IWebBrowserApp, Option<i32>)> = Vec::new();
        for bytes in &lists {
            let Ok(location) = InitVariantFromBuffer(bytes.as_ptr().cast(), bytes.len() as u32) else { continue };
            let Ok(hwnd) = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                windows::core::w!("STATIC"),
                windows::core::w!("ZSDesk shell window"),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                None,
                None,
                None,
                None,
            ) else {
                continue;
            };
            let app: IWebBrowserApp = ShellWindow { hwnd, folder: bytes.clone(), name: name.clone(), picked: picked.clone() }.into();
            let registered = (|| -> Result<i32> {
                let empty = VARIANT::default();
                windows.RegisterPending(GetCurrentThreadId() as i32, &location, &empty, SWC_BROWSER)?;
                let dispatch: IDispatch = app.cast()?;
                let cookie = windows.Register(&dispatch, hwnd.0 as isize as i32, SWC_BROWSER)?;
                windows.OnNavigate(cookie, &location)?;
                Ok(cookie)
            })();
            match &registered {
                Ok(_) => trace(&format!(
                    "shell window: 已为 {} 登记（标识 {} 字节）",
                    folder.display(),
                    bytes.len()
                )),
                Err(error) => trace(&format!(
                    "shell window: 为 {} 登记失败（{} 字节）：{error}",
                    folder.display(),
                    bytes.len()
                )),
            }
            held.push((hwnd, app, registered.ok()));
        }
        if let Some(&(main, _, _)) = held.iter().find(|held| held.2.is_some()) {
            SetTimer(Some(main), 1, wait.as_millis().min(u32::MAX as u128) as u32, None);
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                let ours = held.iter().any(|held| held.0 == msg.hwnd);
                if ours && (msg.message == WM_PICKED || (msg.hwnd == main && msg.message == WM_TIMER)) {
                    break;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let _ = KillTimer(Some(main), 1);
        }
        for (hwnd, app, cookie) in held {
            if let Some(cookie) = cookie {
                let _ = windows.Revoke(cookie);
            }
            let _ = DestroyWindow(hwnd);
            drop(app);
        }
        let got = picked.lock().unwrap_or_else(|error| error.into_inner()).take();
        trace(if got.is_some() { "shell window: 收到了要选中的项" } else { "shell window: 等待结束也没收到项" });
        got
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::IServiceProvider;
    use windows::Win32::UI::Shell::{IFolderView, SWFO_NEEDDISPATCH};

    /// 系统的另一半：像 `SHOpenFolderAndSelectItems` 那样按文件夹找到我们登记的窗口，
    /// 让它选中一个文件；等待方应当拿到那个文件的路径。
    #[test]
    fn the_shell_finds_the_window_and_selection_arrives() {
        shell_select_round(false);
    }

    /// 同上，文件夹按 Chromium 的「在文件夹中显示」的方式命名。
    #[test]
    fn the_shell_finds_the_window_by_chromiums_id_list_too() {
        shell_select_round(true);
    }

    fn shell_select_round(chromium: bool) {
        // 窗口列表由 shell 提供：没有 Explorer 时登记会一直等下去
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        if unsafe { CoCreateInstance::<_, IShellWindows>(&ShellWindows, None, CLSCTX_ALL) }.is_err() {
            eprintln!("跳过：没有可用的 shell 窗口列表");
            return;
        }
        let dir = std::env::temp_dir().join(format!("zs-shellwin-{}-{chromium}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // 系统回的是长名；临时目录被给了短名（RUNNER~1）时按长名再取一次
        let dir = std::fs::canonicalize(&dir)
            .map(|path| PathBuf::from(path.to_string_lossy().trim_start_matches(r"\\?\")))
            .unwrap_or(dir);
        let file = dir.join("报告 ü.txt");
        std::fs::write(&file, b"x").unwrap();
        let d = dir.clone();
        let started = std::time::Instant::now();
        let waiter = std::thread::spawn(move || (wait_for_select(&d, Duration::from_secs(10)), started.elapsed()));
        // 系统的这一侧，另开一个线程（自己的单元）
        let shell = std::thread::spawn({
            let dir = dir.clone();
            let file = file.clone();
            move || unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_ALL).unwrap();
                let pidl = if chromium {
                    windows::Win32::UI::Shell::ILCreateFromPathW(&HSTRING::from(dir.as_os_str()))
                } else {
                    let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
                    SHParseDisplayName(&HSTRING::from(dir.as_os_str()), None, &mut pidl, 0, None).unwrap();
                    pidl
                };
                let location = InitVariantFromBuffer(pidl as *const _, ILGetSize(Some(pidl))).unwrap();
                let empty = VARIANT::default();
                let mut found = None;
                for _ in 0..100 {
                    let mut hwnd = 0i32;
                    if let Ok(dispatch) = windows.FindWindowSW(&location, &empty, SWC_BROWSER, &mut hwnd, SWFO_NEEDDISPATCH) {
                        found = Some(dispatch);
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                let dispatch = found.expect("登记的窗口应当被找到");
                let app: IWebBrowserApp = dispatch.cast().unwrap();
                let document = app.Document().unwrap();
                let provider: IServiceProvider = document.cast().unwrap();
                let view: IShellView = provider.QueryService::<IShellView>(&IFolderView::IID).unwrap();
                // 文件的标识：相对文件夹的最后一项
                let mut file_pidl: *mut ITEMIDLIST = std::ptr::null_mut();
                if chromium {
                    file_pidl = windows::Win32::UI::Shell::ILCreateFromPathW(&HSTRING::from(file.as_os_str()));
                } else {
                    SHParseDisplayName(&HSTRING::from(file.as_os_str()), None, &mut file_pidl, 0, None).unwrap();
                }
                let child = windows::Win32::UI::Shell::ILFindLastID(file_pidl);
                view.SelectItem(child, (SVSI_SELECT.0 | SVSI_ENSUREVISIBLE.0 | SVSI_FOCUSED.0) as u32).unwrap();
                CoTaskMemFree(Some(pidl as *const _));
                CoTaskMemFree(Some(file_pidl as *const _));
                CoUninitialize();
            }
        });
        shell.join().unwrap();
        let (got, took) = waiter.join().unwrap();
        eprintln!("选中在 {took:?} 后到达");
        assert!(took < Duration::from_secs(5), "{took:?}");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            got.as_deref().map(|path| path.to_string_lossy().to_lowercase()),
            Some(file.to_string_lossy().to_lowercase())
        );
    }
}
