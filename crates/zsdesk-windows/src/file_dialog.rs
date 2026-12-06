//! Third-party file dialogs: recognise them, take them off the screen while
//! ZSDesk answers, and write the answer back through UI Automation.
//!
//! Windows gives another process no supported way to read a common file
//! dialog's current folder: the shell view inside it exposes neither
//! `IShellBrowser` nor `IShellWindows`, and the address bar stays empty until
//! it is put into edit mode. What is readable is the *name* of the folder in
//! the breadcrumb ("地址: 图片"), so the folder is recovered from known folders
//! and from an absolute path typed into the file-name box. Everything else
//! falls back to the picker's own last location.
use std::path::PathBuf;
use windows::core::{BSTR, w};
use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Accessibility::{CUIAutomation8, IUIAutomation, IUIAutomationElement,
    IUIAutomationInvokePattern, IUIAutomationValuePattern, TreeScope_Descendants,
    UIA_InvokePatternId, UIA_ValuePatternId};
use windows::Win32::UI::Input::KeyboardAndMouse::{SendInput, INPUT,
    INPUT_MOUSE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEINPUT};
use windows::Win32::UI::Shell::{FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads,
    FOLDERID_Music, FOLDERID_Pictures, FOLDERID_Profile, FOLDERID_Videos, SHGetKnownFolderPath};
use windows::Win32::UI::WindowsAndMessaging::*;

const FILE_NAME_EDIT: i32 = 1148;
const LEGACY_FILE_NAME_EDIT: i32 = 1152;

/// Brings the dialog in front of everything, without joining its input queue:
/// `AttachThreadInput` deadlocks when that thread is inside the dialog's own
/// modal loop, which is exactly the thread a file dialog runs on.
fn take_foreground(hwnd: HWND) {
    unsafe {
        if GetForegroundWindow() == hwnd { return; }
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetWindowPos(hwnd, Some(HWND_NOTOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
        if GetForegroundWindow() != hwnd { let _ = BringWindowToTop(hwnd); }
    }
}

/// Clicks a button the way a person would. The modern dialog's DirectUI button
/// reports a successful `Invoke` without acting on it unless it holds the
/// foreground, and a real click never depends on that.
fn click_element(element: &IUIAutomationElement) -> bool {
    let Ok(area) = (unsafe { element.CurrentBoundingRectangle() }) else { return false; };
    if area.right <= area.left || area.bottom <= area.top { return false; }
    let x = (area.left + area.right) / 2;
    let y = (area.top + area.bottom) / 2;
    let mut down = INPUT::default();
    down.r#type = INPUT_MOUSE;
    down.Anonymous.mi = MOUSEINPUT { dx: 0, dy: 0, mouseData: 0, dwFlags: MOUSEEVENTF_LEFTDOWN, time: 0, dwExtraInfo: 0 };
    let mut up = down;
    up.Anonymous.mi.dwFlags = MOUSEEVENTF_LEFTUP;
    unsafe {
        let _ = SetCursorPos(x, y);
        std::thread::sleep(std::time::Duration::from_millis(120));
        SendInput(&[down], std::mem::size_of::<INPUT>() as i32);
        std::thread::sleep(std::time::Duration::from_millis(70));
        SendInput(&[up], std::mem::size_of::<INPUT>() as i32);
    }
    true
}

/// Types a space and removes it again: enough to run the edit's change
/// notification, which is what enables the dialog's accept button.
fn nudge_text_box() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{KEYBDINPUT, KEYBD_EVENT_FLAGS,
        INPUT_KEYBOARD, VK_BACK, VK_SPACE};
    let key = |code: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY, flags: u32| {
        let mut input = INPUT::default();
        input.r#type = INPUT_KEYBOARD;
        input.Anonymous.ki = KEYBDINPUT { wVk: code, wScan: 0, dwFlags: KEYBD_EVENT_FLAGS(flags), time: 0, dwExtraInfo: 0 };
        input
    };
    let size = std::mem::size_of::<INPUT>() as i32;
    unsafe {
        SendInput(&[key(VK_SPACE, 0)], size);
        std::thread::sleep(std::time::Duration::from_millis(30));
        SendInput(&[key(VK_SPACE, 2)], size);
        std::thread::sleep(std::time::Duration::from_millis(30));
        SendInput(&[key(VK_BACK, 0)], size);
        std::thread::sleep(std::time::Duration::from_millis(30));
        SendInput(&[key(VK_BACK, 2)], size);
    }
}

/// Presses Enter on whatever has the foreground. The default button of a file
/// dialog is "open", so this is the keyboard equivalent of clicking it.
fn press_enter() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{KEYBDINPUT, KEYBD_EVENT_FLAGS,
        INPUT_KEYBOARD, VK_RETURN};
    let mut down = INPUT::default();
    down.r#type = INPUT_KEYBOARD;
    down.Anonymous.ki = KEYBDINPUT { wVk: VK_RETURN, wScan: 0, dwFlags: KEYBD_EVENT_FLAGS(0), time: 0, dwExtraInfo: 0 };
    let mut up = down;
    up.Anonymous.ki.dwFlags = KEYBD_EVENT_FLAGS(2);
    unsafe {
        SendInput(&[down], std::mem::size_of::<INPUT>() as i32);
        std::thread::sleep(std::time::Duration::from_millis(70));
        SendInput(&[up], std::mem::size_of::<INPUT>() as i32);
    }
}

fn class_of(hwnd: HWND) -> String {
    let mut class = [0u16; 96];
    let n = unsafe { GetClassNameW(hwnd, &mut class) }.max(0) as usize;
    String::from_utf16_lossy(&class[..n])
}

fn text_of(hwnd: HWND) -> String {
    let mut buf = [0u16; 1024];
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..n])
}

/// The dialog's folder as far as it can be recovered without injecting.
pub struct DialogInfo {
    pub folder_hint: Option<PathBuf>,
}

/// Whether `hwnd` is a common file dialog owned by another process.
///
/// A file dialog is a `#32770` whose client area carries either the DirectUI
/// shell view (`DUIViewWndClassName`, the modern `IFileDialog`) or a shell
/// address bar next to a file-name edit (the legacy `GetOpenFileName` layout).
/// Stock message boxes and property sheets have neither.
/// Whether this window is a file dialog at all, judged by the controls it owns.
///
/// Deliberately cheap: it runs before the dialog is taken off screen, so it must
/// not walk the automation tree. Reading the current folder does, which is why
/// that part is separate.
pub fn is_file_dialog(hwnd: HWND) -> bool {
    if class_of(hwnd) != "#32770" { return false; }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid == 0 || pid == std::process::id() { return false; }
    let shell_view = unsafe { FindWindowExW(Some(hwnd), None, w! ("DUIViewWndClassName"), None) }.is_ok();
    let address_bar = unsafe { FindWindowExW(Some(hwnd), None, w!("ComboBoxEx32"), None) }.is_ok();
    if !shell_view && !address_bar { return false; }
    file_name_edit(hwnd).is_some()
}

/// The folder the dialog is showing, so the picker opens in the same place.
/// Slow (UI Automation), so it is asked for only once the dialog is out of sight.
pub fn folder_hint(hwnd: HWND) -> Option<PathBuf> {
    current_folder(hwnd)
}

pub fn file_dialog(hwnd: HWND) -> Option<DialogInfo> {
    if !unsafe { IsWindowVisible(hwnd) }.as_bool() || !is_file_dialog(hwnd) { return None; }
    Some(DialogInfo { folder_hint: current_folder(hwnd) })
}

/// The edit that receives a typed path. The modern dialog and the legacy one
/// use different ids; the combo box in between is not the edit itself.
fn file_name_edit(hwnd: HWND) -> Option<HWND> {
    for id in [FILE_NAME_EDIT, LEGACY_FILE_NAME_EDIT] {
        let Ok(combo) = (unsafe { GetDlgItem(Some(hwnd), id) }) else { continue; };
        if combo.0.is_null() { continue; }
        if class_of(combo) == "Edit" { return Some(combo); }
        // A combo box reports no child when its edit is not created yet; the
        // combo itself still accepts focus and text, so it is the fallback.
        if let Ok(edit) = unsafe { FindWindowExW(Some(combo), None, w!("Edit"), None) } {
            if !edit.0.is_null() { return Some(edit); }
        }
        return Some(combo);
    }
    None
}

fn known_folder(id: &windows::core::GUID) -> Option<PathBuf> {
    let raw = unsafe { SHGetKnownFolderPath(id, windows::Win32::UI::Shell::KF_FLAG_DEFAULT, None) }.ok()?;
    let path = unsafe { raw.to_string() }.ok().map(PathBuf::from);
    unsafe { windows::Win32::System::Com::CoTaskMemFree(Some(raw.0 as *mut _)) };
    path
}

/// Names the shell shows for the locations a dialog usually starts in.
fn known_by_name(name: &str) -> Option<PathBuf> {
    let candidates: [(&str, &windows::core::GUID); 16] = [
        ("桌面", &FOLDERID_Desktop), ("Desktop", &FOLDERID_Desktop),
        ("下载", &FOLDERID_Downloads), ("Downloads", &FOLDERID_Downloads),
        ("文档", &FOLDERID_Documents), ("Documents", &FOLDERID_Documents),
        ("图片", &FOLDERID_Pictures), ("Pictures", &FOLDERID_Pictures),
        ("音乐", &FOLDERID_Music), ("Music", &FOLDERID_Music),
        ("视频", &FOLDERID_Videos), ("Videos", &FOLDERID_Videos),
        ("主文件夹", &FOLDERID_Profile), ("Home", &FOLDERID_Profile),
        ("个人文件夹", &FOLDERID_Profile), ("Profile", &FOLDERID_Profile),
    ];
    candidates.iter().find(|(label, _)| *label == name).and_then(|(_, id)| known_folder(id))
}

/// A crumb that stands for a whole location: a known folder or a drive.
fn root_of(crumb: &str) -> Option<PathBuf> {
    if let Some(path) = known_by_name(crumb) { return Some(path); }
    // "本地磁盘 (C:)" / "Local Disk (C:)" — the drive root is the location.
    let drive = match crumb.rfind('(') {
        Some(open) => crumb[open + 1..].trim_end_matches(')').trim_end_matches(':').to_string(),
        None => crumb.trim_end_matches(':').to_string(),
    };
    let is_drive = drive.len() == 1 && drive.chars().all(|c| c.is_ascii_alphabetic());
    if is_drive && (crumb.contains('(') || crumb.len() <= 2) {
        let root = PathBuf::from(format!("{drive}:\\"));
        if root.is_dir() { return Some(root); }
    }
    None
}

/// Strips the bidi marks the shell inserts between path segments.
fn clean_crumb(name: &str) -> String {
    name.chars().filter(|c| !matches!(*c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}')).collect::<String>().trim().to_string()
}

fn automation() -> Option<IUIAutomation> {
    unsafe { CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER) }.ok()
}

fn descendants(root: &IUIAutomationElement) -> Vec<IUIAutomationElement> {
    let Some(automation) = automation() else { return Vec::new(); };
    let Ok(condition) = (unsafe { automation.CreateTrueCondition() }) else { return Vec::new(); };
    let Ok(all) = (unsafe { root.FindAll(TreeScope_Descendants, &condition) }) else { return Vec::new(); };
    let count = unsafe { all.Length() }.unwrap_or(0).clamp(0, 4096);
    (0..count).filter_map(|i| unsafe { all.GetElement(i) }.ok()).collect()
}

fn value_of(element: &IUIAutomationElement) -> Option<String> {
    let pattern = unsafe { element.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) }.ok()?;
    let value = unsafe { pattern.CurrentValue() }.ok()?;
    Some(value.to_string())
}

/// Best-effort recovery of the folder a dialog is showing.
pub fn current_folder(hwnd: HWND) -> Option<PathBuf> {
    // A typed absolute path already names the folder the user is working in.
    if let Some(edit) = file_name_edit(hwnd) {
        let typed = text_of(edit).trim_matches('"').to_string();
        if !typed.is_empty() {
            let candidate = PathBuf::from(&typed);
            if candidate.is_absolute() {
                if candidate.is_dir() { return Some(candidate); }
                if let Some(parent) = candidate.parent().filter(|p| p.is_dir()) { return Some(parent.to_path_buf()); }
            }
        }
    }
    // The legacy dialog keeps its folder in the address combo box, which is a
    // real control: its text reads even while the dialog is off screen, unlike
    // the automation tree, which only exposes children of a shown window.
    if let Ok(combo) = unsafe { FindWindowExW(Some(hwnd), None, w!("ComboBoxEx32"), None) } {
        if !combo.0.is_null() {
            if let Some(path) = folder_from_address(&text_of(combo)) { return Some(path); }
        }
    }
    let root = unsafe { automation()?.ElementFromHandle(hwnd) }.ok()?;
    let elements = descendants(&root);
    let breadcrumb = elements.iter().find(|element| {
        unsafe { element.CurrentAutomationId() }.map(|id| id.to_string() == "1001").unwrap_or(false)
    })?.clone();
    let Ok(label) = (unsafe { breadcrumb.CurrentName() }) else { return None; };
    let label = label.to_string();
    let text = label.strip_prefix("地址: ").or_else(|| label.strip_prefix("Address: ")).unwrap_or(label.as_str()).trim();
    // While the address bar is showing a path instead of a name — which is
    // what happens outside the known folders — the text is the answer.
    let typed = PathBuf::from(text.trim_matches('"'));
    if typed.is_absolute() && typed.is_dir() { return Some(typed); }
    if let Some(path) = known_by_name(text) { return Some(path); }
    if let Some(path) = root_of(text) { return Some(path); }
    // Otherwise the crumbs spell the folder out one segment at a time: the
    // first crumb that names a real location anchors the rest.
    let mut path: Option<PathBuf> = None;
    for crumb in descendants(&breadcrumb).iter().filter_map(|element| unsafe { element.CurrentName() }.ok()) {
        let crumb = clean_crumb(&crumb.to_string());
        if crumb.is_empty() || matches!(crumb.as_str(), "所有位置" | "All Locations" | "此电脑" | "This PC") { continue; }
        if let Some(location) = root_of(&crumb) { path = Some(location); continue; }
        if let Some(current) = path.take() { path = Some(current.join(&crumb)); }
    }
    path.filter(|path| path.is_dir())
}

/// Reads the folder out of an address bar's text: a full path, a known folder
/// name, or just a drive letter.
fn folder_from_address(text: &str) -> Option<PathBuf> {
    let text = text.trim().trim_matches('"').trim();
    if text.is_empty() { return None; }
    let path = PathBuf::from(text);
    if path.is_absolute() && path.is_dir() { return Some(path); }
    known_by_name(text).or_else(|| root_of(text))
}

/// Writes `paths` into the dialog's file-name box and presses its accept
/// button. Several paths become the shell's quoted multi-select syntax.
pub fn fill_and_accept(hwnd: HWND, paths: &[PathBuf]) -> Result<(), String> {
    if paths.is_empty() { return Err("没有选择文件".into()); }
    let root = unsafe { automation().ok_or("UI Automation 不可用")?.ElementFromHandle(hwnd) }.map_err(|e| e.to_string())?;
    let mut edit = None;
    let mut accept = None;
    for element in descendants(&root) {
        let kind = unsafe { element.CurrentControlType() }.map(|k| k.0).unwrap_or(0);
        let id = unsafe { element.CurrentAutomationId() }.map(|b| b.to_string()).unwrap_or_default();
        let class = unsafe { element.CurrentClassName() }.map(|b| b.to_string()).unwrap_or_default();
        if kind == 50004 && (id == "1148" || id == "1152" || class == "Edit") && value_of(&element).is_some() {
            // The address bar edit is also an Edit; the file-name one is the
            // last of the shell edits and carries the dialog's file-name id.
            if id == "1148" || id == "1152" { edit = Some(element.clone()); }
        }
        if kind == 50000 {
            let name = unsafe { element.CurrentName() }.map(|b| b.to_string()).unwrap_or_default();
            let name = name.trim_start_matches('&');
            let labels = ["打开", "Open", "保存", "Save", "选择文件夹", "Select Folder"];
            if labels.iter().any(|label| name.starts_with(label)) {
                // The dialog also carries small look-alikes (the drop-down arrow
                // beside 打开, a help glyph). The real button is the big one, and
                // its automation id is the dialog's own "1".
                let area = unsafe { element.CurrentBoundingRectangle() }
                    .map(|r| (r.right - r.left).max(0) as i64 * (r.bottom - r.top).max(0) as i64)
                    .unwrap_or(0);
                let rank = if id == "1" { i64::MAX / 2 } else { 0 } + area;
                if accept.as_ref().map_or(true, |(best, _)| rank > *best) {
                    accept = Some((rank, element.clone()));
                }
            }
        }
    }
    let accept = accept.map(|(_, element)| element);
    let edit = edit.ok_or("找不到文件名输入框")?;
    let text = if paths.len() == 1 {
        paths[0].to_string_lossy().into_owned()
    } else {
        // The shell's own syntax for several files: one quoted path each.
        paths.iter().map(|p| format!("\"{}\"", p.display())).collect::<Vec<_>>().join(" ")
    };
    // The dialog rejects anything but backslashes, and reports "文件名无效"
    // on a perfectly good path that happens to be written with slashes.
    let text = text.replace('/', "\\");
    let pattern = unsafe { edit.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) }.map_err(|e| e.to_string())?;
    unsafe { pattern.SetValue(&BSTR::from(text.clone())) }.map_err(|e| e.to_string())?;
    // Writing through UI Automation changes the控件's value without the shell
    // noticing: its "open" button stays disabled. One real keystroke and a
    // backspace put the dialog back in sync with its own text box.
    let _ = unsafe { edit.SetFocus() };
    std::thread::sleep(std::time::Duration::from_millis(80));
    nudge_text_box();
    // Writing a path opens the file-name box's auto-complete list, which is a
    // topmost window that swallows clicks aimed at the buttons beneath it.
    // Leaving the field closes it; the accept button is where a click lands.
    take_foreground(hwnd);
    if let Some(button) = &accept {
        let _ = unsafe { button.SetFocus() };
        std::thread::sleep(std::time::Duration::from_millis(120));
    }
    // Three ways to press "open", tried in turn until the dialog is gone. The
    // modern DirectUI button reports a successful Invoke without acting on it,
    // so the answer to each attempt is the dialog's own state, not its result.
    if let Some(button) = &accept {
        if let Ok(invoke) = unsafe { button.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) } {
            let _ = unsafe { invoke.Invoke() };
            if !still_open(hwnd) { return Ok(()); }
        }
    }
    // IDOK: what a click on the default button becomes.
    let _ = unsafe { PostMessageW(Some(hwnd), WM_COMMAND, windows::Win32::Foundation::WPARAM(1), LPARAM(0)) };
    std::thread::sleep(std::time::Duration::from_millis(180));
    if !still_open(hwnd) { return Ok(()); }
    // A legacy dialog keeps a real IDOK child window that can be clicked.
    if let Ok(ok) = unsafe { GetDlgItem(Some(hwnd), 1) } {
        if !ok.0.is_null() {
            let _ = unsafe { PostMessageW(Some(ok), BM_CLICK, windows::Win32::Foundation::WPARAM(0), LPARAM(0)) };
            std::thread::sleep(std::time::Duration::from_millis(180));
            if !still_open(hwnd) { return Ok(()); }
        }
    }
    // Last resort, and the ones that always match a person: click the button,
    // then press Enter. The picker has just closed, so its window may still be
    // swallowing a click aimed underneath it; the keyboard does not care.
    if let Some(button) = &accept {
        std::thread::sleep(std::time::Duration::from_millis(220));
        take_foreground(hwnd);
        // The first click may land on the file-name box's auto-complete list,
        // which is a topmost window parked over the buttons; the one after it
        // reaches the button itself.
        for _ in 0..3 {
            if !click_element(button) { break; }
            std::thread::sleep(std::time::Duration::from_millis(320));
            if !still_open(hwnd) { return Ok(()); }
        }
    }
    press_enter();
    std::thread::sleep(std::time::Duration::from_millis(400));
    if !still_open(hwnd) { return Ok(()); }
    Err("对话框没有接受选中的文件".into())
}

/// The dialog's screen rectangle, used to park the offer button.
pub fn client_rect(hwnd: HWND) -> Option<windows::Win32::Foundation::RECT> {
    let mut rect = Default::default();
    unsafe { GetWindowRect(hwnd, &mut rect) }.ok()?;
    Some(rect)
}

/// Whether the window still exists and still looks like a file dialog.
pub fn still_open(hwnd: HWND) -> bool {
    unsafe { IsWindow(Some(hwnd)) }.as_bool() && class_of(hwnd) == "#32770"
}

pub fn enum_dialogs() -> Vec<HWND> {
    unsafe extern "system" fn each(hwnd: HWND, param: LPARAM) -> BOOL {
        let out = &mut *(param.0 as *mut Vec<HWND>);
        if file_dialog(hwnd).is_some() { out.push(hwnd); }
        BOOL(1)
    }
    let mut out = Vec::new();
    unsafe { EnumWindows(Some(each), LPARAM(&mut out as *mut _ as isize)).ok(); }
    out
}

// ---------------------------------------------------------------------------
// Replacing the dialog on screen
// ---------------------------------------------------------------------------

use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_CLOAK};

/// Takes the dialog off the screen. Cloaking stops DWM from composing it, so
/// it never paints even for one frame; hiding takes it out of the taskbar and
/// Alt+Tab. The window itself stays alive: its own modal loop keeps running and
/// it is still the thing that will hand the answer back to the caller.
pub fn mask(hwnd: HWND) {
    let cloak = 1i32;
    unsafe {
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_CLOAK, &cloak as *const i32 as *const _, 4);
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
}

/// Puts the dialog back, without stealing the foreground.
pub fn unmask(hwnd: HWND) {
    let cloak = 0i32;
    unsafe {
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_CLOAK, &cloak as *const i32 as *const _, 4);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
}

/// Answers the dialog with "cancel", as if its own button had been pressed.
/// The dialog is not put on screen first: the caller has already shown ZSDesk
/// in its place, and cancelling must not flash the native dialog either.
pub fn cancel(hwnd: HWND) -> bool {
    if !still_open(hwnd) { return true; }
    if press_cancel(hwnd) || press_close(hwnd) { return true; }
    // Last resort: put it back and cancel it the ordinary way.
    unmask(hwnd);
    press_cancel(hwnd) || press_close(hwnd)
}

fn press_cancel(hwnd: HWND) -> bool {
    // The button first: a DirectUI dialog can ignore the command message when
    // its thread is busy, while Invoke goes straight to the automation peer.
    if let Some(automation) = automation() {
        if let Ok(root) = unsafe { automation.ElementFromHandle(hwnd) } {
            for element in descendants(&root) {
                if unsafe { element.CurrentControlType() }.map(|k| k.0).unwrap_or(0) != 50000 { continue; }
                let name = unsafe { element.CurrentName() }.map(|b| b.to_string()).unwrap_or_default();
                let name = name.trim_start_matches('&');
                if !["取消", "Cancel"].iter().any(|label| name.starts_with(label)) { continue; }
                if let Ok(invoke) = unsafe { element.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) } {
                    let _ = unsafe { invoke.Invoke() };
                    std::thread::sleep(std::time::Duration::from_millis(200));
                    if !still_open(hwnd) { return true; }
                }
            }
        }
    }
    let _ = unsafe { PostMessageW(Some(hwnd), WM_COMMAND, windows::Win32::Foundation::WPARAM(2), LPARAM(0)) };
    for _ in 0..5 {
        std::thread::sleep(std::time::Duration::from_millis(120));
        if !still_open(hwnd) { return true; }
    }
    false
}

fn press_close(hwnd: HWND) -> bool {
    let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, windows::Win32::Foundation::WPARAM(0), LPARAM(0)) };
    for _ in 0..5 {
        std::thread::sleep(std::time::Duration::from_millis(120));
        if !still_open(hwnd) { return true; }
    }
    false
}

/// Makes a cloaked dialog answerable through UI Automation: a window that is
/// hidden exposes no automation children, while a cloaked one does — and DWM
/// keeps skipping a cloaked window, so it never paints.
pub fn expose(hwnd: HWND) {
    unsafe { let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE); }
}

/// Answers a dialog that is still hidden: writes the path, tells the shell the
/// file-name box changed, and presses its accept button through automation.
/// Returns false when the dialog insists on being on screen — the caller then
/// puts it back and answers it the visible way.
pub fn accept_hidden(hwnd: HWND, paths: &[PathBuf]) -> bool {
    if paths.is_empty() || !still_open(hwnd) { return false; }
    let Some(automation) = automation() else { return false; };
    let Ok(root) = (unsafe { automation.ElementFromHandle(hwnd) }) else { return false; };
    let mut edit = None;
    let mut accept = None;
    for element in descendants(&root) {
        let kind = unsafe { element.CurrentControlType() }.map(|k| k.0).unwrap_or(0);
        let id = unsafe { element.CurrentAutomationId() }.map(|b| b.to_string()).unwrap_or_default();
        if kind == 50004 && (id == "1148" || id == "1152") { edit = Some(element.clone()); }
        if kind == 50000 {
            let name = unsafe { element.CurrentName() }.map(|b| b.to_string()).unwrap_or_default();
            let name = name.trim_start_matches('&');
            if ["打开", "Open", "选择文件夹", "Select Folder"].iter().any(|label| name.starts_with(label)) {
                let area = unsafe { element.CurrentBoundingRectangle() }
                    .map(|r| (r.right - r.left).max(0) as i64 * (r.bottom - r.top).max(0) as i64).unwrap_or(0);
                if accept.as_ref().map_or(true, |(best, _)| area > *best) { accept = Some((area, element.clone())); }
            }
        }
    }
    let (Some(edit), Some((_, accept))) = (edit, accept) else { return false; };
    let text = if paths.len() == 1 {
        paths[0].to_string_lossy().into_owned()
    } else {
        paths.iter().map(|p| format!("\"{}\"", p.display())).collect::<Vec<_>>().join(" ")
    }.replace('/', "\\");
    let Ok(pattern) = (unsafe { edit.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) }) else { return false; };
    if unsafe { pattern.SetValue(&BSTR::from(text)) }.is_err() { return false; }
    // The shell only enables its accept button when the box reports a change;
    // a hidden box cannot be typed into, so the notification is sent instead.
    let id = unsafe { edit.CurrentAutomationId() }.map(|b| b.to_string()).ok()
        .and_then(|id| id.parse::<u32>().ok()).unwrap_or(FILE_NAME_EDIT as u32);
    let edit_window = unsafe { edit.CurrentNativeWindowHandle() }.unwrap_or_default();
    let change = ((0x0300u32 << 16) | id) as usize;
    unsafe { let _ = PostMessageW(Some(hwnd), WM_COMMAND, windows::Win32::Foundation::WPARAM(change),
        LPARAM(edit_window.0 as isize)); }
    std::thread::sleep(std::time::Duration::from_millis(120));
    // IDOK first: a dialog that is not on screen still handles the command
    // message its own default button would send.
    let _ = unsafe { PostMessageW(Some(hwnd), WM_COMMAND, windows::Win32::Foundation::WPARAM(1), LPARAM(0)) };
    for _ in 0..6 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        if !still_open(hwnd) { return true; }
    }
    if let Ok(invoke) = unsafe { accept.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) } {
        let _ = unsafe { invoke.Invoke() };
    }
    for _ in 0..8 {
        std::thread::sleep(std::time::Duration::from_millis(120));
        if !still_open(hwnd) { return true; }
    }
    false
}

/// Whether the dialog wants an existing file ("打开") rather than a new name
/// ("保存"). Only the first kind is replaced by the picker: a save dialog is
/// answered with a name that does not exist yet, which a browser cannot show.
///
/// The caption decides, not UI Automation. The dialog is cloaked the instant it
/// is created and this runs at the first show, before its DirectUI content is
/// built — an automation tree read here is empty, which used to make every
/// open dialog look like a save dialog. The caption is already there, and it is
/// what the user reads anyway.
pub fn opens_file(hwnd: HWND) -> bool {
    let caption = text_of(hwnd);
    if mentions(&caption, &["另存为", "保存", "Save As", "Save as", "Save to"]) { return false; }
    if mentions(&caption, &["打开", "Open", "选择", "Select", "浏览", "Browse"]) { return true; }
    // A caller-supplied caption: the classic dialog still has its accept button
    // as a child window, and that one also spells the answer out.
    let button = match unsafe { GetDlgItem(Some(hwnd), 1) } { Ok(button) if !button.0.is_null() => text_of(button), _ => String::new() };
    if mentions(&button, &["保存", "Save"]) { return false; }
    if mentions(&button, &["打开", "Open", "选择", "Select"]) { return true; }
    // A caption this build does not know is far more likely to be a caller's
    // own title on an open dialog; every save dialog Windows or an app creates
    // still says so in its caption or on its accept button.
    true
}

fn mentions(text: &str, labels: &[&str]) -> bool {
    labels.iter().any(|label| text.contains(label))
}
