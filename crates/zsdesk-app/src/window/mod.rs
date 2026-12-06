//! Windows 11 style Explorer window.
//!
//! The title bar is replaced by the tab strip: `WM_NCCALCSIZE` removes the
//! caption, the DWM frame is extended over the strip so DWM keeps drawing the
//! real caption buttons (with Snap Layouts) and the Mica backdrop on Windows
//! 11. The rest of the chrome is painted with Direct2D using ZSUI Fluent
//! tokens; the folder view, tree and text boxes stay native Shell / Win32.

mod bookmarks;
mod geometry;
mod tab_ghost;
mod tab_transfer;
pub(crate) mod pick;
mod window_actions;
mod input;
mod keyboard;
mod routing_settings;
mod navigation;
mod terminal;
mod quick_preview;
pub(crate) mod preview_process;
mod wps_preview;
mod preview_handlers;
mod hover_preview;
mod paint;
mod file_view;
mod list_loader;
mod custom_view;
mod nav_tree;
mod edits;
mod global_search;
mod search_panel;
mod integrated_search;
mod startup_settings;
mod context_menu;
#[cfg(test)]mod context_menu_regression;
mod listary;
mod mouse_navigation;
#[cfg(test)]mod integration_navigation_regression;
#[cfg(test)]
mod selection_regression;
#[cfg(test)]
mod geometry_regression;
#[cfg(test)]
mod interaction_regression;
#[cfg(test)]
mod search_regression;
#[cfg(test)]
mod everything_regression;

use std::{cell::{Cell, RefCell}, collections::HashMap, mem::size_of, path::PathBuf, rc::Rc};
use anyhow::{Context, Result};
use windows::{core::{PCWSTR, PWSTR}, Win32::{
    Foundation::{COLORREF, HWND, HINSTANCE, LPARAM, LRESULT, WPARAM, POINT, RECT},
    Graphics::{Dwm::{DwmDefWindowProc, DwmSetWindowAttribute, DWMWA_CLOAK}, Gdi::{BeginPaint, BitBlt, CreateFontIndirectW, CreateRectRgn, CreateSolidBrush, DeleteObject, EndPaint,
        InvalidateRect, GetDC, ReleaseDC, ScreenToClient, ClientToScreen, SetBkColor, SetTextColor, SetWindowRgn, HBRUSH, HDC, HFONT, PAINTSTRUCT, SRCCOPY,
        MonitorFromRect, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL}},
    System::{DataExchange::COPYDATASTRUCT, LibraryLoader::GetModuleHandleW, Ole::{OleInitialize, OleUninitialize, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE}, SystemServices::{MK_CONTROL, MK_SHIFT}},
    UI::{Controls::*, HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi, SystemParametersInfoForDpi},
        Input::KeyboardAndMouse::*, Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::*},
}};
use zsdesk_core::model::explorer::{ExplorerSession, ExplorerTab, ShellLocation, WindowPlacement};
use zsdesk_ui::{chrome::{scale, ChromeInput, ChromeLayout, Hit, Rect as LayoutRect, STRIP_H}, theme::{Mode, Palette}};
use zsdesk_windows::{gfx::{Gfx, Surface}, ole::{all_inside, crosses_volume, has_hdrop, hdrop_paths, DropHandler, DropRegistration},
    shell::{acknowledge_selection_changed, commands::ViewStatus, Crumb, ExplorerBrowserHost, NamespaceTreeHost, Panes,
        WM_BOOKMARK_PATH_DROPPED, WM_SHELL_FOLDER_INVOKED, WM_SHELL_NAVIGATED, WM_SHELL_NAVIGATION_FAILED,
        WM_SHELL_SELECTION_CHANGED, WM_TREE_NAVIGATE}, theme};
use crate::{commands::Command, storage};
use navigation::NavigationRequest;

pub(super) const ID_ADDRESS: usize = 1001;
pub(super) const ID_BOOKMARK_RENAME: usize = 1002;
pub(super) const ID_SEARCH: usize = 1007;
pub(super) const ID_VIEW_RENAME: usize = 1008;
pub(super) const ACTION_SEARCH: usize = 2109;
pub(super) const ACTION_COMMIT_ADDRESS: usize = 2101;
pub(super) const ACTION_CANCEL_ADDRESS: usize = 2102;
pub(super) const ACTION_COMMIT_RENAME: usize = 2103;
pub(super) const ACTION_CANCEL_RENAME: usize = 2104;
pub(super) const ACTION_END_ADDRESS_EDIT: usize = 2110;
pub(super) const ACTION_FOCUS_VIEW: usize = 2111;
pub(super) const ACTION_VIEW_RENAME: usize = 2115;
pub(super) const ACTION_VIEW_COMMIT: usize = 2116;
pub(super) const ACTION_VIEW_CANCEL: usize = 2117;
pub(super) const ACTION_SEARCH_SETTINGS:usize=2112;
pub(super) const ACTION_SEARCH_PAGE:usize=2113;
pub(super) const ACTION_CLOSE_SEARCH:usize=2114;
/// A drag that ended in a move: the rows have to be read again.
pub(super) const ACTION_AFTER_DRAG: usize = 2118;
/// 重命名 chosen for a navigation-pane row.
pub(super) const ACTION_TREE_RENAME: usize = 2119;
/// The worker that empties the Recycle Bin finished; the value is its HRESULT.
pub(super) const ACTION_EMPTY_RECYCLE_DONE: usize = 2120;
const WM_LAYOUT: u32 = WM_APP + 2;
pub(super) const WM_ACTION: u32 = WM_APP + 3;
const WM_OPEN_REQUEST: u32 = WM_APP + 4;
const WM_OPEN_TAB_PATH: u32 = WM_APP + 5;
const TIMER_STATUS: usize = 1;
const TIMER_MESSAGE: usize = 2;
const TIMER_SEARCH: usize = 3;
const TIMER_FAST_SEARCH:usize=4;
const TIMER_PLACEMENT:usize=9;
/// Coalesces session writes while the user opens or closes tree branches.
const TIMER_TREE_STATE:usize=10;
/// Retries a "show this item in its folder" request while the view is still
/// enumerating, so the item ends up selected and scrolled into view.
const TIMER_REVEAL:usize=11;
/// Re-reads the pinned quick-access folders once the Shell has finished a pin.
const TIMER_NAV_REFRESH:usize=12;
/// Renders the wallpaper at the size a drag left behind.
const TIMER_WALLPAPER:usize=13;
const WM_FAST_SEARCH:u32=WM_APP+43;
const WM_DIAGNOSTIC:u32=WM_APP+44;
/// Starts an OLE drag of the selected rows. Runs outside the state borrow so
/// the modal drag loop can re-enter this window normally.
const WM_BEGIN_DRAG: u32 = WM_APP + 50;
/// Files were dropped on the list: the payload is a `DroppedFiles`.
const WM_DROP_PATHS: u32 = WM_APP + 51;
/// The pointer moved over the list during a drag; carries client x and y.
const WM_DROP_HOVER: u32 = WM_APP + 52;
/// The drag left the list or ended: the drop highlight goes away.
const WM_DROP_LEAVE: u32 = WM_APP + 53;
/// The thumbnail worker finished one picture: WPARAM carries its loader token.
const WM_VIEW_IMAGES: u32 = WM_APP + 54;
/// A text field gained (WPARAM=1) or lost (WPARAM=0) the focus. Posted by the
/// field's subclass, because `EN_SETFOCUS` is lost when the field is focused
/// from inside an action — the state is borrowed then, and a reentrant
/// `WM_COMMAND` has nowhere to go.
const WM_EDIT_FOCUS: u32 = WM_APP + 55;
type Slot = RefCell<Option<WindowState>>;
#[derive(Clone,Copy,PartialEq,Eq)]
enum BrowserRole{Fresh,Ordinary,Results}

thread_local! {
    static DEFERRED_MESSAGES: RefCell<std::collections::VecDeque<(HWND,u32,WPARAM,LPARAM)>> = const { RefCell::new(std::collections::VecDeque::new()) };
}

const EDIT_COLORS_PROPERTY:PCWSTR=windows::core::w!("ZSDesk.EditColors");
const DEFERRED_PAINT_PROPERTY:PCWSTR=windows::core::w!("ZSDesk.DeferredPaint");
#[derive(Clone,Copy)]
struct EditColors{normal:isize,focused:isize,background:u32,focus_background:u32,text:u32}
struct EditColorBrushes(EditColors);
impl Drop for EditColorBrushes{fn drop(&mut self){
    for brush in [self.0.normal,self.0.focused]{if brush!=0{let _=unsafe{DeleteObject(HBRUSH(brush as*mut _).into())};}}
}}
fn edit_colors(hwnd:HWND)->Option<EditColors>{
    let pointer=unsafe{GetPropW(hwnd,EDIT_COLORS_PROPERTY)}.0 as*const EditColorBrushes;
    (!pointer.is_null()).then(||unsafe{(*pointer).0})
}
fn replace_edit_colors(hwnd:HWND,background:u32,focus_background:u32,text:u32)->bool{
    let normal=unsafe{CreateSolidBrush(COLORREF(background))};let focused=unsafe{CreateSolidBrush(COLORREF(focus_background))};
    let brushes=Box::new(EditColorBrushes(EditColors{normal:normal.0 as isize,focused:focused.0 as isize,background,focus_background,text}));
    if normal.0.is_null()||focused.0.is_null(){return false;}
    let old=unsafe{GetPropW(hwnd,EDIT_COLORS_PROPERTY)}.0 as*mut EditColorBrushes;
    let pointer=Box::into_raw(brushes);
    if unsafe{SetPropW(hwnd,EDIT_COLORS_PROPERTY,Some(windows::Win32::Foundation::HANDLE(pointer.cast())))}.is_err(){
        unsafe{drop(Box::from_raw(pointer));}return false;
    }
    if !old.is_null(){unsafe{drop(Box::from_raw(old));}}
    true
}
fn take_deferred_paint(hwnd:HWND)->bool{
    unsafe{RemovePropW(hwnd,DEFERRED_PAINT_PROPERTY)}.is_ok_and(|value|!value.0.is_null())
}
fn release_window_properties(hwnd:HWND){
    if let Ok(value)=unsafe{RemovePropW(hwnd,EDIT_COLORS_PROPERTY)}{
        let pointer=value.0 as*mut EditColorBrushes;if !pointer.is_null(){unsafe{drop(Box::from_raw(pointer));}}
    }
    let _=take_deferred_paint(hwnd);
    for property in [windows::core::w!("ZSDesk.NativeCaption"),windows::core::w!("ZSDesk.CaptionVisual"),windows::core::w!("ZSDesk.CaptionPress")]{let _=unsafe{RemovePropW(hwnd,property)};}
}

pub fn run(session: ExplorerSession, config_path: PathBuf, selection: Option<std::ffi::OsString>, modern: bool, secondary_window: bool,
    focus_search:Option<bool>, at: Option<(i32, i32)>, silent: bool, pick: Option<pick::Pick>) -> Result<()> {
    unsafe { OleInitialize(None).context("OleInitialize failed")?; }
    let result = unsafe { run_inner(session, config_path, selection, modern, secondary_window,focus_search,at,silent,pick) };
    crate::runtime::trace("window-loop-return");
    unsafe { OleUninitialize(); }
    result
}

unsafe fn run_inner(session: ExplorerSession, config_path: PathBuf, selection: Option<std::ffi::OsString>, modern: bool,
    secondary_window: bool, focus_search:Option<bool>, at: Option<(i32, i32)>, silent: bool, pick: Option<pick::Pick>) -> Result<()> {
    unsafe { InitCommonControlsEx(&INITCOMMONCONTROLSEX { dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_BAR_CLASSES | ICC_STANDARD_CLASSES }) }.ok()?;
    let instance = HINSTANCE(unsafe { GetModuleHandleW(None)? }.0);
    let class = wide("ZSDesk.Native.Explorer");
    let wc = WNDCLASSW {
        // Without CS_DBLCLKS the window never receives WM_LBUTTONDBLCLK: the
        // Shell view used to handle double clicks itself, the self-drawn list
        // cannot, so the window has to ask the system for the message.
        style: CS_DBLCLKS,
        lpfnWndProc: Some(window_proc), hInstance: instance,
        hIcon: unsafe { LoadIconW(Some(instance), PCWSTR(101usize as *const u16))? },
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW)? }, hbrBackground: HBRUSH::default(),
        lpszClassName: pcwstr(&class), ..Default::default()
    };
    unsafe { RegisterClassW(&wc) };
    let placement = session.ui.window;
    // The slot outlives the window and every callback that can reach it.
    let mut state = WindowState::new(session, config_path, selection, modern, pick);
    state.secondary_window = secondary_window;
    state.silent = silent;
    let slot = Box::new(RefCell::new(Some(state)));
    let (x, y, w, h) = initial_rect(placement);
    // A tab dropped outside its window opens right under the pointer; a window
    // opened from an already running one cascades instead of covering it.
    let (x, y, w, h) = if let Some(point) = at {
        dropped_rect((x, y, w, h), point, unsafe { windows::Win32::UI::HiDpi::GetDpiForSystem() }.max(96))
    } else if secondary_window && !placement.is_some_and(|p| p.maximized) {
        cascade_rect((x, y, w, h), unsafe { windows::Win32::UI::HiDpi::GetDpiForSystem() }.max(96))
    } else { (x, y, w, h) };
    let hwnd = unsafe { CreateWindowExW(WINDOW_EX_STYLE::default(), pcwstr(&class), PCWSTR(wide("ZSDesk").as_ptr()),
        WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN, x, y, w, h, None, None, Some(instance), Some((&*slot as *const Slot).cast()))? };
    // Apply the custom frame before anything is painted.
    let _ = unsafe { SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE) };
    let created = slot.borrow_mut().as_mut().map(|s| unsafe { s.create(hwnd) });
    if let Some(Err(error)) = created {
        let text = wide(&format!("无法创建文件管理窗口：{error:#}"));
        unsafe { MessageBoxW(Some(hwnd), pcwstr(&text), PCWSTR(wide("ZSDesk").as_ptr()), MB_OK | MB_ICONERROR); }
        let _ = unsafe { DestroyWindow(hwnd) };
        return Err(error);
    }
    flush_deferred(hwnd,true);
    let accelerators = unsafe { CreateAcceleratorTableW(&accelerator_table())? };
    // A dropped tab is a new, free-standing window even when the window it came
    // from was maximized.
    let maximized = at.is_none() && placement.is_some_and(|p| p.maximized);
    // A login start builds the window without showing it: the folder that
    // triggered Win+E or an Explorer takeover arrives as an open request, and
    // that path reveals the window through the activation protocol.
    if !silent {
        // An extended frame leaves the client area to DWM, which fills it with
        // the plain glass colour until the application paints — a full white
        // rectangle on a light theme. Showing first and painting after is
        // exactly that flash, so the window is shown *cloaked*: DWM keeps it
        // off screen while the first frame is drawn into its real surface, and
        // only then is the cloak lifted.
        let cloak = 1i32;
        unsafe { DwmSetWindowAttribute(hwnd, DWMWA_CLOAK, &cloak as *const i32 as *const _, 4) };
        let _ = unsafe { ShowWindow(hwnd, if maximized { SW_SHOWMAXIMIZED } else { SW_SHOW }) };
        // Visible now, so `WM_PAINT` is delivered for real; this runs it
        // synchronously, before the cloak comes off.
        let _ = unsafe { windows::Win32::Graphics::Gdi::UpdateWindow(hwnd) };
        let cloak = 0i32;
        unsafe { DwmSetWindowAttribute(hwnd, DWMWA_CLOAK, &cloak as *const i32 as *const _, 4) };
        // A picker answers a request made in another program, so it has to be
        // in front of that program. Windows does not let a background process
        // take the foreground on its own, and a picker the user never notices
        // is the same as one that never opened.
        let picking = slot.try_borrow().ok().and_then(|slot| slot.as_ref().map(|state| state.pick.is_some())).unwrap_or(false);
        if picking {
            if let Ok(slot) = slot.try_borrow() { if let Some(state) = slot.as_ref() { state.mark_pick_ready(); } }
            bring_to_front(hwnd);
        }
    }
    if let Some(settings)=focus_search{post(hwnd,WM_ACTION,if settings{ACTION_SEARCH_SETTINGS}else{Command::FocusSearch.id()as usize},0);}
    let mut msg = MSG::default();
    let mut quick_preview:Option<preview_process::PreviewProcess>=None;
    let mut pane_preview:Option<preview_process::PreviewProcess>=None;
    preview_process::sync_pane(hwnd,&slot,&mut pane_preview);
    let mut hover_preview=hover_preview::HoverPreview::new(hwnd);
    let mut middle_click=hover_preview::MiddleClick::new(hwnd);
    loop {
        let result = unsafe { GetMessageW(&mut msg, None, 0, 0) }.0;
        if result <= 0 { break; }
        if mouse_navigation::pre_translate(hwnd,&msg){continue;}
        if msg.hwnd==hwnd && msg.message==WM_TIMER && msg.wParam.0==preview_process::TIMER {
            if let Some(dark)=slot.try_borrow().ok().and_then(|slot|slot.as_ref().map(|state|state.dark)){
                for preview in [quick_preview.as_mut(),pane_preview.as_mut()].into_iter().flatten(){let _=preview.set_dark(dark);}
            }
            if let Some(preview)=quick_preview.as_mut(){if let Some(error)=preview.poll(){if let Ok(mut slot)=slot.try_borrow_mut(){if let Some(state)=slot.as_mut(){state.show_message(error);}}}}
            if let Some(preview)=pane_preview.as_mut(){if let Some(error)=preview.poll(){if let Ok(mut slot)=slot.try_borrow_mut(){if let Some(state)=slot.as_mut(){state.show_message(error);}}}}
            preview_process::sync_pane(hwnd,&slot,&mut pane_preview);
            if quick_preview.is_none()&&pane_preview.is_none(){let _=unsafe{KillTimer(Some(hwnd),preview_process::TIMER)};}
            continue;
        }
        if middle_click.process(&msg,&slot){hover_preview.dismiss(&mut quick_preview);continue;}
        if hover_preview.process(&msg,&slot,&mut quick_preview) {continue;}
        if let Some(preview)=quick_preview.as_mut().filter(|p|p.owns_window(msg.hwnd)){
            if !preview.pre_translate(&msg){unsafe{let _=TranslateMessage(&msg);DispatchMessageW(&msg);}}
            continue;
        }
        if msg.message == WM_MOUSEWHEEL {
            let handled = slot.try_borrow_mut().ok().and_then(|mut slot| slot.as_mut().map(|state| state.wheel_zoom(&msg))).unwrap_or(false);
            if handled { continue; }
        }
        let plain_key=msg.message==WM_KEYDOWN && ![VK_CONTROL,VK_SHIFT,VK_MENU].iter().any(|k|unsafe{GetKeyState(k.0 as i32)}<0);
        let enabled=slot.try_borrow().ok().and_then(|s|s.as_ref().map(|s|s.session.ui.space_preview)).unwrap_or(false);
        if plain_key && !text_input_window(msg.hwnd) && (msg.wParam.0==VK_SPACE.0 as usize || (msg.wParam.0==VK_ESCAPE.0 as usize && quick_preview.as_ref().is_some_and(|p|p.is_open()))){
            if quick_preview.as_ref().is_some_and(|p|p.is_open()){hover_preview.dismiss(&mut quick_preview);quick_preview=None;continue;}
            if enabled && msg.wParam.0==VK_SPACE.0 as usize {
                let request=slot.try_borrow().ok().and_then(|s|s.as_ref().and_then(|s|s.browser.as_ref()
                    .and_then(|b|b.first_selected_path()).map(|path|(path,s.session.ui.preview_provider,s.dark))));
                if let Some((path,provider,dark))=request {
                    match preview_process::PreviewProcess::open_with_options(hwnd,&path,provider,dark,false){Ok(preview)=>quick_preview=Some(preview),Err(error)=>{if let Ok(mut s)=slot.try_borrow_mut(){if let Some(s)=s.as_mut(){s.show_message(format!("无法预览：{error}"));}}}}
                    continue;
                }
            }
        }
        let editing = text_input_window(msg.hwnd) || text_input_window(unsafe { GetFocus() });
        if plain_key && msg.wParam.0 == VK_ESCAPE.0 as usize && !editing
            && slot.try_borrow().ok().and_then(|slot| slot.as_ref().map(|state| state.pick.is_some())).unwrap_or(false) {
            let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
            continue;
        }
        if plain_key && msg.wParam.0 == VK_ESCAPE.0 as usize && !editing && window_actions::fullscreen(hwnd) {
            post(hwnd, WM_ACTION, Command::ToggleFullscreen.id() as usize, 0); continue;
        }
        let modifiers = keyboard::Modifiers { control: unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0,
            shift: unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0, alt: unsafe { GetKeyState(VK_MENU.0 as i32) } < 0 };
        if (msg.message == WM_KEYDOWN || msg.message == WM_SYSKEYDOWN) && !editing {
            // The self-drawn list handles its own arrows, page keys and Enter;
            // everything else falls through to the Shell view.
            let handled = slot.try_borrow_mut().ok().and_then(|mut slot| slot.as_mut()
                .map(|state| if state.tree_focus { state.tree_key(msg.wParam.0 as u16, modifiers.shift) }
                    else { state.view_key(msg.wParam.0 as u16, modifiers.shift, modifiers.control) })).unwrap_or(false);
            if handled { continue; }
        }
        if msg.message == WM_KEYDOWN || msg.message == WM_SYSKEYDOWN {
            if let Some(action) = keyboard::resolve(msg.wParam.0 as u16, modifiers, true, editing) {
                // Search results are drawn rows: the hidden Shell view holds no
                // items for them, so these commands address the rows instead.
                let drawn = slot.try_borrow_mut().ok().and_then(|mut slot| slot.as_mut()
                    .map(|state| state.search_shortcut(action))).unwrap_or(false);
                if drawn { continue; }
                let view = slot.try_borrow().ok().and_then(|s| s.as_ref().and_then(|s| s.keyboard_view(&msg, true)));
                if let Some(view) = view {
                    // Shell verbs can enter COM/modal loops: release the state borrow first.
                    let outcome = keyboard::execute_message(&view, hwnd, action, &msg);
                    if let Ok(mut state) = slot.try_borrow_mut() { if let Some(state) = state.as_mut() { state.shell_result(Some(outcome)); } }
                    continue;
                }
            }
        }
        let file_only_accelerator = modifiers.control && !modifiers.alt &&
            ((modifiers.shift && ([VK_C.0 as usize, VK_N.0 as usize].contains(&msg.wParam.0)
                || (VK_1.0 as usize..=VK_8.0 as usize).contains(&msg.wParam.0)))
            || [VK_OEM_PLUS.0 as usize, VK_OEM_MINUS.0 as usize, VK_0.0 as usize].contains(&msg.wParam.0));
        if !(editing && file_only_accelerator) && unsafe { TranslateAcceleratorW(hwnd, accelerators, &msg) } != 0 { continue; }
        if (WM_KEYFIRST..=WM_KEYLAST).contains(&msg.message) && !editing {
            let view = slot.try_borrow().ok().and_then(|s| s.as_ref().and_then(|s| s.keyboard_view(&msg, false)));
            if let Some(view) = view {
                if unsafe { view.TranslateAccelerator(&msg) } == windows::core::HRESULT(0) { continue; }
                if msg.message == WM_KEYDOWN && msg.wParam.0 == VK_BACK.0 as usize && !modifiers.control && !modifiers.shift && !modifiers.alt {
                    post(hwnd, WM_ACTION, Command::Back.id() as usize, 0); continue;
                }
            }
        }
        unsafe { let _ = TranslateMessage(&msg); DispatchMessageW(&msg); }
        if [WM_ACTION,WM_LAYOUT,WM_SIZE,WM_SHELL_SELECTION_CHANGED,WM_SHELL_NAVIGATED].contains(&msg.message){
            preview_process::sync_pane(hwnd,&slot,&mut pane_preview);
        }
        if msg.message==WM_SHELL_SELECTION_CHANGED {
            if let Some(preview)=quick_preview.as_mut().filter(|p|p.is_open() && !p.is_hover()){
                let path=slot.try_borrow().ok().and_then(|s|s.as_ref().and_then(|s|s.browser.as_ref().and_then(|b|b.first_selected_path())));
                if let Some(path)=path{let _=preview.update(&path);}
            }
        }
    }
    drop(hover_preview);
    drop(quick_preview);
    drop(pane_preview);
    let _ = unsafe { DestroyAcceleratorTable(accelerators) };
    // Posted payloads still own their allocation even after the receiver is destroyed.
    for message in [WM_SHELL_NAVIGATED, WM_SHELL_FOLDER_INVOKED, WM_BOOKMARK_PATH_DROPPED, WM_OPEN_REQUEST, WM_TREE_NAVIGATE, WM_OPEN_TAB_PATH, WM_SHELL_SELECTION_CHANGED, crate::routing_control::WM_RESULT, WM_DIAGNOSTIC, tab_transfer::WM_TAB_TRANSFER] {
        while unsafe { PeekMessageW(&mut msg, Some(hwnd), message, message, PM_REMOVE) }.as_bool() {
            if msg.lParam.0 == 0 { continue; }
            unsafe {
                match message {
                    WM_BOOKMARK_PATH_DROPPED | WM_OPEN_TAB_PATH => drop(Box::from_raw(msg.lParam.0 as *mut PathBuf)),
                    WM_OPEN_REQUEST => drop(Box::from_raw(msg.lParam.0 as *mut crate::instance::OpenRequest)),
                    tab_transfer::WM_TAB_TRANSFER => drop(Box::from_raw(msg.lParam.0 as *mut tab_transfer::Transfer)),
                    WM_SHELL_SELECTION_CHANGED => acknowledge_selection_changed(msg.lParam.0),
                    crate::routing_control::WM_RESULT => drop(Box::from_raw(msg.lParam.0 as *mut String)),
                    WM_DIAGNOSTIC=>drop(Box::from_raw(msg.lParam.0 as *mut crate::instance::DiagnosticRequest)),
                    _ => drop(Box::from_raw(msg.lParam.0 as *mut ShellLocation)),
                }
            }
        }
    }
    Ok(())
}

fn initial_rect(placement: Option<WindowPlacement>) -> (i32, i32, i32, i32) {
    if let Some(p) = placement {
        let rect = RECT { left: p.x, top: p.y, right: p.x + p.width, bottom: p.y + p.height };
        if p.width >= 480 && p.height >= 320 && !unsafe { MonitorFromRect(&rect, MONITOR_DEFAULTTONULL) }.is_invalid() {
            return (p.x, p.y, p.width, p.height);
        }
    }
    let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForSystem() };
    (CW_USEDEFAULT, CW_USEDEFAULT, scale(1180, dpi), scale(760, dpi))
}

/// Additional windows start at the saved position; each one steps down and
/// right from the previous window by a fixed offset, so a new window never
/// hides exactly behind the one that opened it and the cascade stays legible
/// however many windows are open. Once the work area runs out the cascade
/// restarts near its corner.
fn cascade_rect(rect: (i32, i32, i32, i32), dpi: u32) -> (i32, i32, i32, i32) {
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITORINFO};
    /// Origin of the last window this process placed, if any.
    static LAST: std::sync::Mutex<Option<(i32, i32)>> = std::sync::Mutex::new(None);
    let (x, y, w, h) = rect;
    if x == CW_USEDEFAULT { return rect; }
    let monitor = unsafe { MonitorFromRect(&RECT { left: x, top: y, right: x + w, bottom: y + h }, MONITOR_DEFAULTTONEAREST) };
    let mut area = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let work = if !monitor.is_invalid() && unsafe { GetMonitorInfoW(monitor, &mut area) }.as_bool() { area.rcWork }
        else { RECT { left: 0, top: 0, right: i32::MAX, bottom: i32::MAX } };
    let previous = LAST.lock().ok().and_then(|last| *last);
    let (left, top) = geometry::cascaded_origin(previous, (x, y), (w, h), scale(28, dpi), scale(24, dpi), work);
    if let Ok(mut last) = LAST.lock() { *last = Some((left, top)); }
    (left, top, w, h)
}

/// Brings a window to the front even though this process is not the one the
/// user is working in.
///
/// Windows hands the foreground to whichever thread already owns it, so a
/// window opened on behalf of another program ends up behind that program with
/// only a taskbar flash to announce it. Attaching to the foreground thread for
/// the two calls is what an ordinary window would get for free.
fn bring_to_front(hwnd: HWND) {
    use windows::Win32::System::Threading::AttachThreadInput;
    use windows::Win32::UI::WindowsAndMessaging::{BringWindowToTop, GetForegroundWindow, SetForegroundWindow};
    unsafe {
        let current = windows::Win32::System::Threading::GetCurrentThreadId();
        let foreground = GetForegroundWindow();
        let owner = if foreground.0.is_null() { 0 } else { GetWindowThreadProcessId(foreground, None) };
        let attached = owner != 0 && owner != current && AttachThreadInput(current, owner, true).as_bool();
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        if attached { let _ = AttachThreadInput(current, owner, false); }
    }
}

/// A window created by dropping a tab outside its source window starts where
/// the pointer was released, with the pointer over its tab strip.
fn dropped_rect(rect: (i32, i32, i32, i32), point: (i32, i32), dpi: u32) -> (i32, i32, i32, i32) {
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO};
    let (_, _, w, h) = rect;
    let monitor = unsafe { MonitorFromPoint(POINT { x: point.0, y: point.1 }, MONITOR_DEFAULTTONEAREST) };
    let mut area = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let work = if !monitor.is_invalid() && unsafe { GetMonitorInfoW(monitor, &mut area) }.as_bool() { area.rcWork }
        else { RECT { left: 0, top: 0, right: i32::MAX, bottom: i32::MAX } };
    let (left, top) = geometry::dropped_origin(point, (w, h), (scale(96, dpi), scale(14, dpi)), work);
    (left, top, w, h)
}

fn is_text_box(hwnd: HWND) -> bool {    [ID_ADDRESS as i32, ID_BOOKMARK_RENAME as i32, ID_SEARCH as i32].contains(&unsafe { GetDlgCtrlID(hwnd) })
}
fn text_input_window(hwnd:HWND)->bool{
    if is_text_box(hwnd){return true;}
    let mut name=[0u16;128];let length=unsafe{GetClassNameW(hwnd,&mut name)}.max(0)as usize;
    String::from_utf16_lossy(&name[..length]).to_ascii_lowercase().contains("edit")
}

/// A breadcrumb hit target inside the address box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CrumbPart { Crumb(usize), Chevron(usize), Overflow }

#[derive(Clone, Copy, Debug)]
pub(super) struct CrumbSlot { pub part: CrumbPart, pub rect: LayoutRect }

/// The footer a picker window draws above its status bar: the path that will
/// be handed back, and the two answers a file dialog offers.
#[derive(Clone, Copy, Debug)]
pub(super) struct PickFooter { pub bar: LayoutRect, pub accept: LayoutRect, pub cancel: LayoutRect }

#[derive(Clone, Copy, Debug)]
pub(super) struct TabDrag { pub index: usize, pub start_axis: i32, pub moved: bool }

/// Drop zones of the chrome shared with the OLE drop target.
#[derive(Clone, Copy, Default)]
pub(super) struct DropZones {
    pub bookmarks: LayoutRect,
    pub strip: LayoutRect,
    pub tabs: LayoutRect,
    /// File pane, and the navigation tree beside it.
    pub browser: LayoutRect,
    pub tree: LayoutRect,
}

/// Files dropped on the window, resolved to a folder on the UI thread.
struct DroppedFiles { paths: Vec<PathBuf>, x: i32, y: i32, moving: bool }

struct WindowState {
    search_panel:search_panel::SearchPanel,
    hwnd: HWND,
    dpi: u32,
    session: ExplorerSession,
    config_path: PathBuf,
    modern: bool,
    browser: Option<ExplorerBrowserHost>,
    tree: Option<NamespaceTreeHost>,
    address_edit: HWND,
    search_edit: HWND,
    rename_hwnd: HWND,
    rename_index: Option<usize>,
    tooltip: HWND,
    tooltip_text: Vec<u16>,
    font: HFONT,
    gfx: Option<Gfx>,
    surface: Option<Surface>,
    palette: Palette,
    dark: bool,
    /// A DWM material is composited behind the window: pixels may be transparent.
    material: bool,
    /// The text fields are currently reduced to an empty window region so the
    /// native controls paint nothing; `material` is what turns that on.
    edits_hollow: bool,
    wallpaper: crate::wallpaper::WallpaperLayer,
    /// The list is painted by ZSDesk and the Shell view is only its model.
    file_view: file_view::FileView,
    /// The navigation tree is painted by ZSDesk as well, for the same reason.
    nav_tree: nav_tree::NavTree,
    /// Keyboard focus last landed on the tree instead of the file list.
    tree_focus: bool,
    custom_view: bool,
    /// Paths of the current search page, in the order the engine streamed
    /// them. The drawn list owns them, so it can select a row without asking
    /// the Shell to materialize every result first.
    search_paths: Vec<PathBuf>,
    /// Identity of every path already queued for the list, so a path repeated
    /// by a refinement never becomes a second row.
    search_seen: std::collections::HashSet<Vec<u16>>,
    /// Paths waiting for a row-building worker; one batch at a time.
    search_queue: Vec<PathBuf>,
    /// A row-building worker is in flight.
    search_listing: bool,
    /// Listing token of the search rows on screen.
    search_token: u64,
    /// In-place rename editor over a painted row.
    view_rename: HWND,
    view_rename_index: Option<usize>,
    /// The same editor, over a navigation-pane row instead of a list row.
    tree_rename_index: Option<usize>,
    /// Row of the previous click and when it happened: a second click inside
    /// the double-click time opens it, even when the window never receives a
    /// `WM_LBUTTONDBLCLK` (slow pointer, remote session, synthetic input).
    last_click: Option<(usize, std::time::Instant)>,
    /// The row a left press landed on and where it landed. Once the pointer
    /// leaves that spot the press turns into a Shell drag of the selection
    /// instead of a click, which is how Explorer's own list behaves.
    view_press: Option<(POINT, usize)>,
    /// The pinned navigation row a left press landed on, and where. Moving away
    /// from that spot reorders the quick-access group instead of navigating.
    tree_press: Option<(POINT, usize)>,
    /// Pinned row being dragged: the root of the block that follows the pointer.
    tree_drag: Option<usize>,
    /// EDIT whose selection is being dragged out with the pointer.
    edit_drag: Option<isize>,
    /// Horizontal scroll per self-drawn text field, keyed by window handle.
    edit_scroll: HashMap<isize, f32>,
    /// Caret blink phase and whether the blink timer is armed.
    caret_on: bool,
    caret_timer: bool,
    /// Placeholder of the search box, drawn by hand instead of by the EDIT.
    search_cue: String,
    /// Text areas of the EDITs, kept so the drawn text does not depend on the
    /// shrunk control rectangles.
    search_area: LayoutRect,
    address_area: LayoutRect,
    view_rename_area: LayoutRect,
    rename_area: LayoutRect,
    active: bool,
    /// Built by the login start: the window exists but was never shown, so the
    /// first folder that arrives takes it over instead of opening another one.
    silent: bool,
    layout: ChromeLayout,
    crumbs: Vec<Crumb>,
    crumb_slots: Vec<CrumbSlot>,
    crumbs_for: Option<ShellLocation>,
    address_editing: bool,
    open_chevron: Option<CrumbPart>,
    hover: Hit,
    hover_crumb: Option<CrumbPart>,
    pressed: Option<Hit>,
    tracking_mouse: bool,
    tab_drag: Option<TabDrag>,
    /// Card that follows the pointer once a tab is dragged out of the window.
    drag_ghost: Option<tab_ghost::TabGhost>,
    splitter_drag: Option<(i32, i32)>,
    icons: HashMap<String, paint::IconEntry>,
    /// Thumbnails and per-file icons for the drawn list, keyed by kind, size and
    /// path. `None` means the Shell has no image for that file.
    view_images: HashMap<String, paint::IconEntry>,
    /// Keys already handed to the worker, so repaints never queue them twice.
    view_images_wanted: std::collections::HashSet<String>,
    /// Background STA that decodes pictures and reads per-file icons.
    images: Option<zsdesk_windows::shell::icons::IconLoader>,
    /// Embedded application icon shown at the far left of the title bar.
    app_icon: Option<paint::IconEntry>,
    view_status: ViewStatus,
    view_mode: (i32, i32),
    /// Worker that enumerates the folder the drawn list shows.
    list_loader: list_loader::ListLoader,
    bookmark_widths: Vec<i32>,
    drop_registration: Option<DropRegistration>,
    drop_zones: Rc<Cell<DropZones>>,
    /// Folder the painted list shows; `None` while the Shell view owns the pane.
    drop_folder: Rc<RefCell<Option<PathBuf>>>,
    /// Pointer origin of a press on a row. Moving far enough turns the press
    /// into an OLE drag instead of a click.
    view_drag: Option<POINT>,
    last_focus: HWND,
    pending: Option<NavigationRequest>,
    queued: Option<NavigationRequest>,
    shown_tab: Option<u64>,
    closed_tabs: Vec<ExplorerTab>,
    status: String,
    /// An empty-the-bin worker is running: a second click must not start one.
    empty_bin_running: bool,
    launch_selection: Option<std::ffi::OsString>,
    launch_selections: Vec<std::ffi::OsString>,
    /// Pending "show this item" request, retried until the view confirms it.
    reveal: Option<navigation::PendingReveal>,
    open_requests: std::collections::VecDeque<crate::instance::OpenRequest>,
    /// Folder the current search started from, and the results location it produced.
    search_scope: Option<ShellLocation>,
    search_result: Option<ShellLocation>,
    browser_role:BrowserRole,
    fast_search:Option<crate::fast_search::FastSearch>,
    fast_generation:u64,
    fast_submitted:Option<integrated_search::SubmittedSearch>,
    fast_found:usize,
    /// The last progress event, kept so the status line can be recomputed when
    /// rows land after it: the count it was built with is then out of date.
    fast_last:Option<crate::fast_search::SearchEvent>,
    search_progress:Option<String>,
    fast_events:std::collections::VecDeque<crate::fast_search::SearchEvent>,
    fast_reset_pending:bool,
    fast_clearing:Option<std::time::Instant>,
    fast_restore:Option<global_search::SelectionRestore>,
    search_settings_job:Option<integrated_search::SettingsJob>,
    fullscreen_restore: Option<window_actions::FullscreenRestore>,
    wheel_remainder: i32,
    secondary_window: bool,
    preview_rect: Option<LayoutRect>,
    /// Set when the window's last tab left for another window: only the
    /// teardown messages run from then on, because every other handler would
    /// index a tab list that no longer has an entry.
    closing: bool,
    /// Opened by a file dialog's offer button: Enter answers with the
    /// selection, Escape closes without one.
    pick: Option<pick::Pick>,
}

impl WindowState {
    fn new(mut session: ExplorerSession, config_path: PathBuf, launch_selection: Option<std::ffi::OsString>, modern: bool, pick: Option<pick::Pick>) -> Self {
        if !modern{session.ui.context_menu.mode=zsdesk_core::model::explorer::ContextMenuMode::Original;}
        let modern=session.ui.context_menu.mode==zsdesk_core::model::explorer::ContextMenuMode::Windows11;
        Self {
            search_panel:search_panel::SearchPanel::default(),
            hwnd: HWND::default(), dpi: 96, session, config_path, modern, browser: None, tree: None,
            address_edit: HWND::default(), search_edit: HWND::default(), rename_hwnd: HWND::default(), rename_index: None,
            tooltip: HWND::default(), tooltip_text: vec![0], font: HFONT::default(), gfx: None, surface: None,
            palette: Palette::light(), dark: false, material: false, edits_hollow: false, wallpaper: crate::wallpaper::WallpaperLayer::default(),
            file_view: file_view::FileView::default(), custom_view: false, search_paths: Vec::new(), search_seen: Default::default(),
            search_queue: Vec::new(), search_listing: false, search_token: 0,
            view_rename: HWND::default(), view_rename_index: None, tree_rename_index: None, last_click: None, view_press: None,
            tree_press: None, tree_drag: None,
            edit_drag: None, edit_scroll: HashMap::new(), caret_on: true, caret_timer: false, search_cue: String::new(), search_area: LayoutRect::default(), address_area: LayoutRect::default(), view_rename_area: LayoutRect::default(), rename_area: LayoutRect::default(),
            nav_tree: nav_tree::NavTree::default(), tree_focus: false,
            active: true, silent: false, layout: ChromeLayout::default(),
            crumbs: Vec::new(), crumb_slots: Vec::new(), crumbs_for: None, address_editing: false, open_chevron: None,
            hover: Hit::None, hover_crumb: None, pressed: None, tracking_mouse: false, tab_drag: None, drag_ghost: None,
            splitter_drag: None,
            icons: HashMap::new(), app_icon: None, view_images: HashMap::new(), view_images_wanted: std::collections::HashSet::new(), images: None, view_status: ViewStatus::default(), view_mode: (0, 0), bookmark_widths: Vec::new(), list_loader: Default::default(),
            drop_registration: None, drop_zones: Rc::new(Cell::new(DropZones::default())),
            drop_folder: Rc::new(RefCell::new(None)), view_drag: None, last_focus: HWND::default(),
            pending: None, queued: None, shown_tab: None, closed_tabs: Vec::new(), status: String::new(), empty_bin_running: false,
            launch_selection, launch_selections:Vec::new(), reveal:None, open_requests: Default::default(), search_scope: None, search_result: None,
            browser_role:BrowserRole::Fresh,fast_search:None,fast_generation:0,fast_submitted:None,fast_found:0,fast_last:None,search_progress:None,fast_events:Default::default(),
            fast_reset_pending:false,fast_clearing:None,fast_restore:None,
            search_settings_job:None,
            fullscreen_restore:None,wheel_remainder:0,
            secondary_window:false,
            preview_rect:None,
            closing:false,
            pick,
        }
    }

    unsafe fn create(&mut self, hwnd: HWND) -> Result<()> {
        let started = std::time::Instant::now();
        let stage = |name: &str| if crate::runtime::tracing() { crate::runtime::trace(&format!("window-create {name} {}ms", started.elapsed().as_millis())) };
        self.hwnd = hwnd;
        self.dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
        self.list_loader.attach(hwnd);
        // Decoding a JPEG or reading a program's icon is a Shell call that can
        // block; it runs on its own STA and wakes this window when a result is
        // ready, so painting never waits for it.
        self.images = Some(zsdesk_windows::shell::icons::IconLoader::spawn(hwnd, WM_VIEW_IMAGES));
        listary::initialize(hwnd)?;
        stage("listary");
        context_menu::install();
        let key = crate::instance::property(&self.config_path);
        unsafe { SetPropW(hwnd, PCWSTR(key.as_ptr()), Some(windows::Win32::Foundation::HANDLE(1usize as *mut _)))?; }
        let route_key = crate::routing_control::profile_property(&self.config_path);
        unsafe { SetPropW(hwnd, PCWSTR(route_key.as_ptr()), Some(windows::Win32::Foundation::HANDLE(1usize as *mut _)))?; }
        unsafe { SetPropW(hwnd, windows::core::w!("ZSDesk.Activate.v1"), Some(windows::Win32::Foundation::HANDLE(1usize as *mut _)))?; }
        let preferred_show=if self.session.ui.window.is_some_and(|p|p.maximized){SW_SHOWMAXIMIZED.0}else{SW_SHOWNORMAL.0};
        unsafe{SetPropW(hwnd,windows::core::w!("ZSDesk.PreferredShow"),Some(windows::Win32::Foundation::HANDLE(preferred_show as usize as *mut _)))?;}
        let (family, _) = zsdesk_windows::gfx::system_ui_font(Some(hwnd));
        self.gfx = Some(Gfx::new(&family).context("Direct2D 初始化失败")?);
        stage("gfx");
        self.address_edit = unsafe { child(hwnd, "EDIT", "", ID_ADDRESS, ES_AUTOHSCROLL as u32, false)? };
        self.search_edit = unsafe { child(hwnd, "EDIT", "", ID_SEARCH, ES_AUTOHSCROLL as u32, true)? };
        for (edit, id) in [(self.address_edit, ID_ADDRESS), (self.search_edit, ID_SEARCH)] {
            unsafe { SetWindowSubclass(edit, Some(edit_proc), id, hwnd.0 as usize) }.ok()?;
        }
        self.tooltip = unsafe { create_tooltip(hwnd) };
        stage("controls");
        self.apply_theme();
        unsafe { self.update_font(); }
        let handler = Rc::new(ChromeDrop {
            hwnd: hwnd.0 as isize,
            zones: self.drop_zones.clone(),
            folder: self.drop_folder.clone(),
            accepted: Cell::new(false),
            cross_volume: Cell::new(false),
        });
        self.drop_registration = unsafe { DropRegistration::register(hwnd, handler) }.ok();
        stage("theme-font");
        self.measure_bookmarks();
        self.relayout();
        stage("measure-relayout");
        let panes = Panes { preview: false, details: self.session.ui.show_details };
        #[cfg(not(test))]
        let browser = unsafe { ExplorerBrowserHost::create(hwnd, win_rect(self.layout.browser), self.modern, panes)? };
        #[cfg(test)]
        let browser = unsafe { ExplorerBrowserHost::create_transient(hwnd, win_rect(self.layout.browser), self.modern, panes)? };
        self.browser = Some(browser);
        self.guard_native_view();
        stage("browser");
        if let Some(browser)=&self.browser{browser.set_context_menu_options(crate::context_preferences::native(&self.session.ui.context_menu));}
        self.tree = unsafe { NamespaceTreeHost::create(hwnd, win_rect(self.layout.tree)) }.ok();
        // The window reopens the branches it was closed with; the tree expands
        // them level by level while the folder view starts up.
        if let Some(tree) = self.tree.as_ref().filter(|_| !self.session.ui.tree_expanded.is_empty()) {
            tree.restore_expanded(&self.session.ui.tree_expanded);
        }
        stage("tree");
        self.theme_children();
        self.position_children();
        unsafe { SetTimer(Some(hwnd), TIMER_STATUS, 1200, None); }
        unsafe { self.navigate_current(); }
        stage("navigate");
        #[cfg(not(test))]
        {
            self.check_integration();
            stage("integration");
            if let Err(error) = crate::routing_control::refresh_owned_target(&self.config_path, hwnd) {
                self.show_message(format!("文件位置绑定检查失败：{error}"));
            }
            stage("routing");
            if let Err(error) = crate::quick_search::start_if_enabled(&self.config_path) {
                self.show_message(format!("后台搜索启动失败：{error:#}"));
            }
            stage("quick-search");
            // The engine's start-up and index load are the slowest part of a
            // first search. Pay for them now, in the background, while the user
            // is still looking at the folder instead of typing a keyword.
            crate::fast_search::warm_up(self.config_path.clone());
            stage("search-warmup");
        }
        stage("done");
        Ok(())
    }

    /// Integration health check: if the registered executable no longer exists
    /// (moved or upgraded to another folder), point the verbs at this copy.
    fn check_integration(&mut self) {
        use zsdesk_windows::integration::{self, Integration};
        let level = integration::current();
        if level == Integration::Off { return; }
        if level==Integration::Default {
            let recycle=self.session.ui.recycle_bin_takeover;
            if let Ok(exe)=std::env::current_exe(){
                if let Err(error)=integration::upgrade_default(&exe,&self.config_path.with_file_name("takeover-backup.json"),recycle) {
                    self.show_message(format!("Win+E 接管尚未更新：{error}"));
                }
            }
        }
        let Some(command) = integration::registered_command() else { return };
        let registered = command.trim_start_matches('"').split('"').next().unwrap_or_default().to_string();
        if std::path::Path::new(&registered).exists() { return; }
        if let Ok(exe) = std::env::current_exe() {
            let backup = self.config_path.with_file_name("takeover-backup.json");
            if integration::apply(level, &exe, &backup, self.session.ui.recycle_bin_takeover).is_err() { self.show_message("系统集成需要修复：请在“设置 → 系统集成”中重新选择".into()); }
        }
    }

    fn current_location(&self) -> &ShellLocation { self.session.current_location() }
    fn s(&self, v: i32) -> i32 { scale(v, self.dpi) }
    fn client_size(&self) -> (i32, i32) {
        let mut r = RECT::default();
        let _ = unsafe { GetClientRect(self.hwnd, &mut r) };
        (r.right, r.bottom)
    }

    /// The height of a picker's bottom strip.
    ///
    /// The strip is part of the window, not something laid over it: the list
    /// above it is shortened by exactly this much.
    pub(super) fn pick_strip_height(&self) -> i32 { self.s(48) }

    /// The footer a picker window shows along its bottom edge: the path that
    /// will be handed back, and the two answers a file dialog offers.
    pub(super) fn pick_footer(&self) -> Option<PickFooter> {
        if self.pick.is_none() { return None; }
        let (width, height) = self.client_size();
        let bar_height = self.pick_strip_height();
        // Flush with the window edge and the full width, the way the status bar
        // of an Explorer window is.
        let bar = LayoutRect::new(0, (height - bar_height).max(0), width, bar_height);
        let button_height = self.s(30);
        let button_width = self.s(82);
        let pad = self.s(14);
        let cancel = LayoutRect::new(bar.x + bar.width - pad - button_width, bar.y + (bar_height - button_height) / 2, button_width, button_height);
        let accept = LayoutRect::new(cancel.x - self.s(8) - button_width, cancel.y, button_width, button_height);
        Some(PickFooter { bar, accept, cancel })
    }

    /// Whether the accept button has an answer to give: a folder picker always
    /// does (the folder on screen), a file picker needs a selected item.
    pub(super) fn pick_ready(&self) -> bool {
        self.pick.as_ref().is_some_and(|pick| pick.folder()) || !self.pick_paths().is_empty()
    }

    /// What the footer names: the selection, or the folder being browsed.
    pub(super) fn pick_subject(&self) -> String {
        let paths = self.pick_paths();
        if self.pick.as_ref().is_some_and(|pick| pick.folder()) {
            let folder = paths.first().map(|path| path.display().to_string()).unwrap_or_default();
            return if folder.is_empty() { "选择文件夹".into() } else { format!("选择文件夹　·　{folder}") };
        }
        match paths.len() {
            // Naming the folder alone reads like a finished answer, and the
            // accept button then looks broken when it correctly refuses.
            0 => {
                let folder = self.session.active_tab().current().as_path().map(|path| path.display().to_string()).unwrap_or_default();
                if folder.is_empty() { "还没有选中文件".into() } else { format!("还没有选中文件　·　当前文件夹 {folder}") }
            }
            1 => paths[0].display().to_string(),
            count => format!("{}  （已选 {} 项）", paths[0].display(), count),
        }
    }

    /// The paths the picker answers with.
    pub(super) fn pick_paths(&self) -> Vec<PathBuf> {
        let Some(folder) = self.session.active_tab().current().as_path().map(PathBuf::from) else { return Vec::new(); };
        let chosen: Vec<usize> = if self.file_view.selection.is_empty() {
            self.file_view.focus().into_iter().collect()
        } else {
            self.file_view.selection.iter().copied().collect()
        };
        let mut paths: Vec<PathBuf> = chosen.iter().filter_map(|index| self.file_view.items.get(*index))
            .filter_map(|entry| entry.path.clone().or_else(|| Some(folder.join(entry.file_name())))).collect();
        // The drawn list and the Shell view can disagree for a moment after a
        // tab switch; the Shell is what the dialog's own controls would read.
        if paths.is_empty() {
            if let Some(path) = self.browser.as_ref().and_then(|browser| browser.first_selected_path()) {
                paths.push(path);
            }
        }
        let folder_mode = self.pick.as_ref().is_some_and(|pick| pick.folder());
        if folder_mode {
            // A folder dialog answers with a folder: the selected one, or the
            // folder being browsed when nothing in the list is one. Windows'
            // own folder dialog answers the same way with nothing selected.
            paths.retain(|path| path.is_dir());
            if paths.is_empty() { paths.push(folder); }
        } else {
            // A dialog that takes one file must not be handed two: the program
            // would keep the first and the rest would look ignored.
            if !self.pick.as_ref().is_some_and(|pick| pick.multi) { paths.truncate(1); }
        }
        paths
    }

    /// Says this window is on screen and ready for an answer.
    ///
    /// The program waiting can only see two things: the answer file, or
    /// silence. Without this marker a picker that never opened is
    /// indistinguishable from one the user is still browsing in, and the
    /// caller would hold its own modal loop open for minutes over nothing.
    pub(super) fn mark_pick_ready(&self) { if let Some(pick) = self.pick.as_ref() { pick.mark_ready(); } }

    /// Hit test for the footer, which sits above the laid-out chrome.
    pub(super) fn pick_hit(&self, x: i32, y: i32) -> Option<Hit> {
        let footer = self.pick_footer()?;
        if footer.accept.contains(x, y) { return Some(Hit::PickAccept); }
        if footer.cancel.contains(x, y) { return Some(Hit::PickCancel); }
        if footer.bar.contains(x, y) { return Some(Hit::PickBar); }
        None
    }

    /// Caption buttons (minimize, maximize, close) in client coordinates.
    pub(super) fn caption_buttons(&self) -> Option<[LayoutRect; 3]> {
        caption_rects(self.hwnd)
    }

    /// Width covered by the DWM caption buttons, in client pixels.
    fn caption_width(&self) -> i32 {
        if window_actions::fullscreen(self.hwnd) { return self.s(46*3); }
        let (width, _) = self.client_size();
        if let Some(bounds) = theme::caption_button_bounds(self.hwnd) {
            let mut window = RECT::default();
            let _ = unsafe { GetWindowRect(self.hwnd, &mut window) };
            let mut origin = POINT::default();
            let _ = unsafe { ClientToScreen(self.hwnd, &mut origin) };
            let left_in_client = bounds.left - (origin.x - window.left);
            if left_in_client > 0 && left_in_client < width { return width - left_in_client; }
        }
        self.s(46 * 3)
    }

    fn relayout(&mut self) {
        let (width, height) = self.client_size();
        let picking = self.pick.is_some();
        let input = ChromeInput {
            search_panel_open:self.search_panel.open,
            tab_placement:self.session.ui.tab_placement,
            width, height, dpi: self.dpi, caption_width: self.caption_width(),
            caption_button: self.caption_buttons().map(|r|r[0]), command_bar: &self.session.ui.command_bar,
            tab_count: self.session.tabs.len(), active_tab: self.session.active_tab,
            // A window that received a tab while in "new window" mode has a
            // strip to show, so the single-tab chrome is only for one folder.
            single_tab: self.session.ui.open_mode.single_tab() && self.session.tabs.len() <= 1,
            show_tree: self.session.ui.show_tree && self.tree.is_some() && (!self.session.ui.show_preview || width>=self.s(if self.session.ui.open_mode.single_tab()||self.session.ui.tab_placement==zsdesk_core::model::explorer::TabPlacement::Top{900}else{1110})), tree_width: self.s(self.session.ui.tree_width),
            show_bookmarks: self.session.ui.show_bookmarks, status_bar: !picking, view_toggles: true, bookmark_widths: &self.bookmark_widths,
            recycle_bin: self.current_location().is_recycle_bin(),
        };
        let mut layout=ChromeLayout::new(&input);
        layout.retain_tab_viewport(&self.layout,self.session.tabs.len(),self.session.active_tab);
        // A picker's footer is the window's own bottom strip: the list and the
        // tree stop above it, so nothing floats over the content and nothing
        // sits under it. It is part of the layout, not an overlay.
        if picking {
            let strip = self.pick_strip_height();
            for area in [&mut layout.browser, &mut layout.tree] {
                if !area.is_empty() {
                    let bottom = (area.y + area.height).min(height - strip);
                    area.height = (bottom - area.y).max(0);
                }
            }
        }
        self.layout=layout;
        self.preview_rect=None;
        if self.session.ui.show_preview && self.layout.browser.width>self.s(240){
            let area=self.layout.browser;
            let width=(area.width/3).clamp(self.s(280),self.s(520)).min(area.width-self.s(160));
            self.layout.browser.width-=width+self.s(1);
            self.preview_rect=Some(LayoutRect::new(area.x+area.width-width,area.y,width,area.height));
        }
        self.layout_crumbs();
        self.drop_zones.set(DropZones { bookmarks: self.layout.bookmarks_row, strip: self.layout.strip,tabs:self.layout.tab_panel,
            browser: self.layout.browser, tree: self.layout.tree });
        // A material covers the whole client area; the classic look only needs
        // the frame over the caption strip for the real caption buttons.
        let frame_height = if self.material { height } else { self.layout.strip.height };
        theme::extend_frame(self.hwnd, if self.fullscreen_restore.is_some() { 0 } else { frame_height });
    }

    fn position_children(&mut self) {
        if let Some(browser) = &self.browser { unsafe { browser.resize(win_rect(self.layout.browser)); } }
        if let Some(tree) = &self.tree {
            // With the self-drawn mode the tree is only a size placeholder: its
            // pixels belong to `nav_tree`, and the native control must not paint
            // over them.
            let visible = self.session.ui.show_tree && !self.layout.tree.is_empty() && !self.session.ui.custom_view;
            if visible { unsafe { tree.resize(win_rect(self.layout.tree)); } }
            tree.set_visible(visible);
        }
        let line = self.edit_line_height();
        let field = self.layout.search;
        let pad = self.s(10);
        self.place_edit(self.search_edit, LayoutRect::new(field.x + pad, field.y + (field.height - line) / 2, (field.width - pad - self.s(34)).max(0), line));
        let address = self.layout.address;
        self.place_edit(self.address_edit, LayoutRect::new(address.x + pad, address.y + (address.height - line) / 2, (address.width - pad * 2).max(0), line));
        let _ = unsafe { ShowWindow(self.address_edit, if self.address_editing { SW_SHOWNOACTIVATE } else { SW_HIDE }) };
        if let (Some(index), false) = (self.rename_index, self.rename_hwnd.0.is_null()) {
            if let Some(r) = self.layout.bookmarks.get(index) {
                let pad = self.s(8);
                self.place_edit(self.rename_hwnd, LayoutRect::new(r.x + pad, r.y + (r.height - line) / 2, r.width.max(self.s(140)) - pad * 2, line));
            }
        }
        // An open rename editor sits on a row, and the row may have moved with
        // the pane, a resize or a scroll.
        self.sync_rename_editor();
        self.invalidate();
    }

    fn edit_line_height(&self) -> i32 {
        let mut metrics = windows::Win32::Graphics::Gdi::TEXTMETRICW::default();
        let dc = unsafe { windows::Win32::Graphics::Gdi::GetDC(Some(self.address_edit)) };
        let old = unsafe { windows::Win32::Graphics::Gdi::SelectObject(dc, self.font.into()) };
        let _ = unsafe { windows::Win32::Graphics::Gdi::GetTextMetricsW(dc, &mut metrics) };
        unsafe { windows::Win32::Graphics::Gdi::SelectObject(dc, old); windows::Win32::Graphics::Gdi::ReleaseDC(Some(self.address_edit), dc); }
        (metrics.tmHeight + self.s(2)).max(self.s(16))
    }

    unsafe fn resize(&mut self) {
        let dpi = unsafe { GetDpiForWindow(self.hwnd) }.max(96);
        if dpi != self.dpi {
            self.dpi = dpi;
            unsafe { self.update_font(); }
            self.icons.clear();
            self.measure_bookmarks();
        }
        // Keep native panes at their normal dimensions while the main window
        // is iconic; a zero-sized Shell view can retain stale layout on restore.
        if unsafe { IsIconic(self.hwnd) }.as_bool() { return; }
        self.relayout();
        self.position_children();
    }

    unsafe fn update_font(&mut self) {
        let mut metrics = NONCLIENTMETRICSW { cbSize: size_of::<NONCLIENTMETRICSW>() as u32, ..Default::default() };
        let _ = unsafe { SystemParametersInfoForDpi(SPI_GETNONCLIENTMETRICS.0, metrics.cbSize, Some((&mut metrics as *mut NONCLIENTMETRICSW).cast()), 0, self.dpi) };
        let old = self.font;
        self.font = unsafe { CreateFontIndirectW(&metrics.lfMessageFont) };
        for hwnd in [self.address_edit, self.search_edit, self.rename_hwnd, self.tooltip] {
            if !hwnd.0.is_null() { unsafe { SendMessageW(hwnd, WM_SETFONT, Some(WPARAM(self.font.0 as usize)), Some(LPARAM(1))); } }
        }
        if !old.0.is_null() { let _ = unsafe { DeleteObject(old.into()) }; }
    }

    /// Follows the system app mode for the chrome, DWM frame and Shell controls.
    fn apply_theme(&mut self) {
        // The colour mode is a user preference, not an edition: every build can
        // switch between light, dark and the Windows setting.
        let prefs = &self.session.ui.appearance;
        let scheme = prefs.color_scheme;
        self.dark = theme::configure_color_scheme(scheme);
        self.palette = Palette::for_mode(if self.dark { Mode::Dark } else { Mode::Light });
        theme::set_dark_frame(self.hwnd, self.dark);
        theme::round_corners(self.hwnd, false);
        theme::round_corners(self.tooltip, true);
        self.material = theme::set_backdrop(self.hwnd, prefs.backdrop);
        unsafe {
            if self.material { let _=SetPropW(self.hwnd,windows::core::w!("ZSDesk.NativeCaption"),Some(windows::Win32::Foundation::HANDLE(1usize as *mut _))); }
            else { let _=RemovePropW(self.hwnd,windows::core::w!("ZSDesk.NativeCaption")); }
        }
        let (normal, focused, text) = (colorref(self.palette.input), colorref(self.palette.input_focused), colorref(self.palette.text));
        let _=replace_edit_colors(self.hwnd,normal,focused,text);
        self.update_search_cue();
        for control in [self.address_edit, self.search_edit, self.rename_hwnd, self.view_rename, self.tooltip] {
            theme::theme_control(control, self.dark);
        }
        // The material decides whether the native fields may paint at all.
        self.sync_edit_regions();
    }

    /// Keeps the search placeholder naming the folder on screen. It is part of
    /// the chrome, so a tab that moves to another folder has to refresh it.
    pub(super) fn update_search_cue(&mut self) {
        let cue = format!("搜索 {}", self.current_location().title());
        if cue == self.search_cue { return; }
        self.search_cue = cue;
        let text = wide(&self.search_cue);
        unsafe { SendMessageW(self.search_edit, EM_SETCUEBANNER, Some(WPARAM(1)), Some(LPARAM(text.as_ptr() as isize))); }
    }

    /// The settings dialog edits the saved preferences on its own; this pulls
    /// them back in and re-applies everything they drive.
    fn reload_preferences(&mut self) {
        let Ok(saved) = storage::load(&self.config_path) else { return };
        let old = std::mem::replace(&mut self.session.ui, saved.ui);
        let ui = self.session.ui.clone();
        if old.appearance != ui.appearance {
            self.apply_theme();
            self.theme_children();
            if old.appearance.color_scheme != ui.appearance.color_scheme {
                self.set_panes(ui.show_preview, ui.show_details);
            }
        }
        if old.context_menu != ui.context_menu {
            self.modern = ui.context_menu.mode == zsdesk_core::model::explorer::ContextMenuMode::Windows11;
            let options = crate::context_preferences::native(&ui.context_menu);
            zsdesk_windows::shell::menu::set_context_menu_options(options.clone());
            if let Some(browser) = &self.browser { browser.set_context_menu_options(options); }
        }
        if old.search_all_files != ui.search_all_files {
            let scope = if ui.search_all_files { None } else {
                self.search_scope.as_ref().unwrap_or_else(|| self.current_location()).as_path().map(PathBuf::from)
            };
            self.search_controls_mut().scope = scope;
            unsafe { SetTimer(Some(self.hwnd), TIMER_SEARCH, 20, None); }
        }
        if old.search_recursive != ui.search_recursive {
            self.search_controls_mut().recursive = ui.search_recursive;
            // Only refresh results the user is actually looking at; a closed
            // panel must not pop back open just because the preference changed.
            let showing = self.search_panel.open && matches!(self.current_location(), ShellLocation::Search { .. });
            if showing { unsafe { self.request_integrated_search(true); } }
        }
        if old.search_backend != ui.search_backend { self.search_backend_changed(); }
        // Switching back to one window per folder collapses this window to the
        // tab the user is looking at; the tab strip disappears with the layout.
        if old.open_mode != ui.open_mode && ui.open_mode.single_tab() {
            self.session.retain_active_tab();
        }
        if old.custom_view != ui.custom_view { self.sync_file_view(); }
        self.crumbs_for = None;
        self.measure_bookmarks();
        self.relayout();
        self.position_children();
        if self.pending.is_none() && ui.show_tree && old.show_tree != ui.show_tree {
            if let Some(tree) = &self.tree {
                let location = self.current_location();
                if !matches!(location, ShellLocation::Search { .. }) {
                    unsafe { tree.select_location_with_policy(location, self.navigation_auto_expand()); }
                }
            }
        }
        unsafe { self.update_address(); }
        self.invalidate();
    }

    fn refresh_system_theme(&mut self){
        // A changed caption/frame mode invalidates an in-progress press.
        unsafe{SendMessageW(self.hwnd,WM_CANCELMODE,None,None);}
        self.apply_theme();self.theme_children();
        self.relayout();self.position_children();self.invalidate();
    }

    fn theme_children(&self) {
        // DefView owns its ItemsView theme lifecycle. Retheming it during
        // asynchronous navigation suppresses selection backgrounds in new views.
        if let Some(tree) = &self.tree { tree.apply_theme(self.dark, colorref(self.palette.content), colorref(self.palette.text)); }
    }

    fn invalidate(&self) { let _ = unsafe { InvalidateRect(Some(self.hwnd), None, false) }; }
    fn invalidate_rect(&self, r: LayoutRect) {
        let rect = win_rect(r);
        let _ = unsafe { InvalidateRect(Some(self.hwnd), Some(&rect), false) };
    }

    fn keyboard_view(&self, msg: &MSG, allow_chrome: bool) -> Option<windows::Win32::UI::Shell::IShellView> {
        if self.pending.is_some() { return None; }
        let browser = self.browser.as_ref()?;
        let view = browser.view_window()?;
        let focus = unsafe { GetFocus() };
        let in_view = focus == view || unsafe { IsChild(view, focus) }.as_bool();
        let chrome = allow_chrome && (focus == self.hwnd || (focus.0.is_null() && msg.hwnd == self.hwnd));
        if !in_view && !chrome { return None; }
        unsafe { browser.current_view().ok() }
    }

    fn owns_live_focus(&self, target: HWND) -> bool {
        !target.0.is_null() && unsafe { IsWindow(Some(target)) }.as_bool()
            && unsafe { IsChild(self.hwnd, target) }.as_bool()
            && unsafe { IsWindowVisible(target) }.as_bool()
            && unsafe { IsWindowEnabled(target) }.as_bool()
    }

    fn refresh_status(&mut self) {
        // The drawn list is the folder on screen: its count is known as soon as
        // the listing lands, while the Shell view behind it lags a navigation
        // by its own enumeration.
        let (status, mode) = if self.custom_view {
            let layout = self.file_view.layout();
            let mode = match layout {
                file_view::Layout::Details => 4,
                file_view::Layout::Listing => 3,
                file_view::Layout::Content => 8,
                file_view::Layout::Icons { .. } => 1,
            };
            (ViewStatus { items: self.file_view.items.len(), selected: self.file_view.selection.len(),
                selected_bytes: self.file_view.selected_bytes() },
             (mode, layout.icon_px(self.dpi) as i32))
        } else {
            (self.browser.as_ref().map(|b| b.status()).unwrap_or_default(),
             self.browser.as_ref().and_then(|b| b.view_mode()).unwrap_or((0, 0)))
        };
        if status != self.view_status || mode != self.view_mode {
            let selection_changed = (status.selected > 0) != (self.view_status.selected > 0);
            self.view_status = status;
            self.view_mode = mode;
            self.invalidate_rect(self.layout.status);
            if selection_changed { self.invalidate_rect(self.layout.command_row); }
        }
    }

    fn show_message(&mut self, text: String) {
        self.status = text;
        self.relayout();self.position_children();
        unsafe { SetTimer(Some(self.hwnd), TIMER_MESSAGE, 6000, None); }
        self.invalidate_rect(self.layout.command_row);
        self.invalidate_rect(self.layout.status);
        // While picking the status bar is not there: the strip at the bottom
        // carries the message instead.
        if let Some(footer) = self.pick_footer() { self.invalidate_rect(footer.bar); }
    }

    /// Answers the file dialog that opened this window and closes it.
    fn confirm_pick(&mut self) {        if self.pick.is_none() { return; }
        if self.session.active_tab().current().as_path().is_none() {
            self.show_message("请先打开一个文件夹".into());
            return;
        }
        let paths = self.pick_paths();
        if paths.is_empty() {
            self.show_message("在列表里选中文件或文件夹，再点「打开」".into());
            return;
        }
        // Taken here so closing the window does not report a cancellation
        // over the answer that was just written.
        let Some(pick) = self.pick.take() else { return; };
        if let Err(error) = pick.save(&paths) {
            self.pick = Some(pick);
            self.show_message(format!("无法写回选择结果：{error:#}"));
            return;
        }
        unsafe { let _ = DestroyWindow(self.hwnd); }
    }

    fn save(&mut self) {
        // A picker window is a temporary answer to another program: its
        // navigation must not overwrite the user's own session. Answering "no"
        // belongs to closing the window, not to saving a placement.
        if self.pick.is_some() { return; }
        let result = storage::save_window(&self.config_path, &self.session, self.secondary_window);
        if let Err(e) = result { self.show_message(format!("保存会话失败：{e}")); }
    }

    fn remember_placement(&mut self) {
        if self.fullscreen_restore.is_some() { return; }
        let mut placement = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        if unsafe { GetWindowPlacement(self.hwnd, &mut placement) }.is_ok() {
            let mut r = placement.rcNormalPosition;
            // rcNormalPosition is in workspace coordinates; convert by the work-area offset.
            let (dx, dy) = if !unsafe{IsZoomed(self.hwnd)}.as_bool()&&!unsafe{IsIconic(self.hwnd)}.as_bool()
                &&unsafe{GetWindowRect(self.hwnd,&mut r)}.is_ok(){(0,0)}else{work_area_offset(self.hwnd)};
            self.session.ui.window = Some(WindowPlacement { x: r.left + dx, y: r.top + dy, width: r.right - r.left, height: r.bottom - r.top,
                maximized: geometry::restore_maximized(placement.showCmd, placement.flags.0) });
        }
    }

    unsafe fn destroy(&mut self) {
        context_menu::destroy(self.hwnd);
        // Closing the picker without choosing releases the program that opened
        // it; it must happen here and nowhere else.
        if let Some(pick) = self.pick.take() { pick.cancel(); }
        self.cancel_fast_search();self.fast_search=None;
        if !self.session.tabs.is_empty() { unsafe { self.capture_active(); } }
        unsafe { self.commit_bookmark_rename(); }
        self.remember_placement();
        self.drop_registration = None;
        // Read the tree before dropping it: its branches are part of the session.
        if let Some(tree) = &self.tree { self.session.ui.tree_expanded = tree.expanded(); }
        self.tree = None;
        self.browser = None;
        self.save();
        if !self.font.0.is_null() { let _ = unsafe { DeleteObject(self.font.into()) }; self.font = HFONT::default(); }
    }
}

fn work_area_offset(hwnd: HWND) -> (i32, i32) {
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        (info.rcWork.left - info.rcMonitor.left, info.rcWork.top - info.rcMonitor.top)
    } else { (0, 0) }
}

/// Frame thickness used for the resize border (matches the system caption metrics).
fn frame_size(dpi: u32) -> (i32, i32) {
    let padded = unsafe { GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi) };
    (unsafe { GetSystemMetricsForDpi(SM_CXFRAME, dpi) } + padded, unsafe { GetSystemMetricsForDpi(SM_CYFRAME, dpi) } + padded)
}

fn resize_cursor(hit:u32)->Option<PCWSTR>{
    Some(match hit{HTLEFT|HTRIGHT=>IDC_SIZEWE,HTTOP|HTBOTTOM=>IDC_SIZENS,
        HTTOPLEFT|HTBOTTOMRIGHT=>IDC_SIZENWSE,HTTOPRIGHT|HTBOTTOMLEFT=>IDC_SIZENESW,_=>return None})
}
fn caption_rects(hwnd:HWND)->Option<[LayoutRect;3]>{
    let mut client=RECT::default();unsafe{GetClientRect(hwnd,&mut client)}.ok()?;
    if client.right<=0{return None;}
    let dpi=unsafe{GetDpiForWindow(hwnd)}.max(96);
    if !window_actions::fullscreen(hwnd){
        if let Some(bounds)=theme::caption_button_bounds(hwnd){
            let mut window=RECT::default();unsafe{GetWindowRect(hwnd,&mut window)}.ok()?;
            let mut origin=POINT::default();unsafe{ClientToScreen(hwnd,&mut origin)}.ok().ok()?;
            // DWM reports the whole button band, which starts at the frame border
            // and is a few pixels wider than the three buttons; the buttons
            // themselves are one `scale(46)` cell wide and end at the client edge.
            let y=(bounds.top-(origin.y-window.top)).max(0);
            let width=scale(46,dpi);let height=bounds.bottom-(origin.y-window.top)-y;
            if height>0&&client.right>=width*3{return Some([0,1,2].map(|i|LayoutRect::new(client.right-width*(3-i),y,width,height)));}
        }
    }
    let width=scale(46,dpi);Some([0,1,2].map(|i|LayoutRect::new(client.right-width*(3-i),0,width,scale(STRIP_H,dpi))))
}
fn caption_hit(hwnd:HWND,mut point:POINT)->Option<u32>{
    unsafe{ScreenToClient(hwnd,&mut point)}.ok().ok()?;
    caption_rects(hwnd)?.iter().zip([HTMINBUTTON,HTMAXBUTTON,HTCLOSE]).find_map(|(rect,hit)|rect.contains(point.x,point.y).then_some(hit))
}
fn native_caption(hwnd:HWND)->bool{
    !window_actions::fullscreen(hwnd)&&!unsafe{GetPropW(hwnd,windows::core::w!("ZSDesk.NativeCaption"))}.0.is_null()
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg==WM_NCDESTROY{release_window_properties(hwnd);}
    let native_caption = native_caption(hwnd);
    let caption_message = matches!(msg, WM_NCHITTEST | WM_NCMOUSEMOVE | WM_NCMOUSELEAVE | WM_NCLBUTTONDOWN | WM_NCLBUTTONUP | WM_NCLBUTTONDBLCLK);
    if native_caption && caption_message {
        let mut result = LRESULT(0);
        if unsafe { DwmDefWindowProc(hwnd, msg, wp, lp, &mut result) }.as_bool() {
            if msg==WM_NCHITTEST&&unsafe{IsZoomed(hwnd)}.as_bool()&&geometry::is_resize_hit(result.0 as u32){return unsafe{hit_test(hwnd,lp)};}
            return result;
        }
    }
    if msg==WM_APPCOMMAND&&mouse_navigation::app_command(hwnd,wp,lp){return LRESULT(1);}
    if msg==WM_TIMER&&wp.0==context_menu::TIMER{context_menu::poll(hwnd);return LRESULT(0);}
    if msg == WM_NCHITTEST {
        if let Some(hit)=caption_hit(hwnd,POINT{x:x_lparam(lp.0),y:y_lparam(lp.0)}){return LRESULT(hit as isize);}
        if window_actions::fullscreen(hwnd) { return LRESULT(HTCLIENT as isize); }
        let mut bounds=RECT::default();
        if unsafe {GetWindowRect(hwnd,&mut bounds)}.is_ok() {
            let point=POINT{x:x_lparam(lp.0),y:y_lparam(lp.0)};
            let resizable=unsafe {GetWindowLongPtrW(hwnd,GWL_STYLE)} as u32 & WS_THICKFRAME.0 != 0;
            if let Some(hit)=geometry::resize_hit(bounds,point,frame_size(unsafe {GetDpiForWindow(hwnd)}.max(96)),unsafe {IsZoomed(hwnd)}.as_bool(),resizable) {
                return LRESULT(hit as isize);
            }
        }
    }
    if msg == WM_NCCALCSIZE && window_actions::fullscreen(hwnd) { return LRESULT(0); }
    if let Some(result) = zsdesk_windows::shell::menu::forward_menu_message(msg, wp, lp) { return result; }
    // Child controls own their cursor, including edit/IME and native Shell
    // cursors. Returning FALSE lets the child finish WM_SETCURSOR processing.
    if msg == WM_SETCURSOR && wp.0 != hwnd.0 as usize { return LRESULT(0); }
    if msg == WM_SETCURSOR {
        if let Some(cursor)=resize_cursor((lp.0&0xffff)as u32){
            if let Ok(cursor)=unsafe{LoadCursorW(None,cursor)}{unsafe{SetCursor(Some(cursor));}return LRESULT(1);}
        }
    }
    // The painted buttons must use the same rectangles for input. DWM may
    // return HTCAPTION for an extended frame after maximizing.
    // DwmDefWindowProc has already had first refusal for a native caption.
    // When it declines button input, keep the same explicit fallback used by
    // the painted caption instead of entering DefWindowProc's tracking loop.
    if msg==WM_NCLBUTTONDOWN&&[HTMINBUTTON,HTMAXBUTTON,HTCLOSE].contains(&(wp.0 as u32)){
        unsafe{SetPropW(hwnd,windows::core::w!("ZSDesk.CaptionPress"),Some(windows::Win32::Foundation::HANDLE(wp.0 as*mut _))).ok();SetCapture(hwnd);}
        track_caption_buttons(hwnd,msg,wp);return LRESULT(0);
    }
    let caption_press=unsafe{GetPropW(hwnd,windows::core::w!("ZSDesk.CaptionPress"))}.0 as usize;
    if caption_press!=0&&matches!(msg,WM_LBUTTONUP|WM_NCLBUTTONUP|WM_CAPTURECHANGED|WM_CANCELMODE){
        let _=unsafe{RemovePropW(hwnd,windows::core::w!("ZSDesk.CaptionPress"))};
        // Cancel/capture loss must disarm before ReleaseCapture re-enters this
        // procedure; never release a different window's mouse capture.
        if unsafe{GetCapture()}==hwnd{let _=unsafe{ReleaseCapture()};}
        if matches!(msg,WM_LBUTTONUP|WM_NCLBUTTONUP){
            let mut p=POINT{x:x_lparam(lp.0),y:y_lparam(lp.0)};
            if msg==WM_LBUTTONUP{let _=unsafe{ClientToScreen(hwnd,&mut p)};}
            if caption_hit(hwnd,p)==Some(caption_press as u32){
                let command=match caption_press as u32{HTCLOSE=>SC_CLOSE,HTMINBUTTON=>SC_MINIMIZE,_=>if window_actions::fullscreen(hwnd)||unsafe{IsZoomed(hwnd)}.as_bool(){SC_RESTORE}else{SC_MAXIMIZE}};
                post(hwnd,WM_SYSCOMMAND,command as usize,0);
            }
        }
        track_caption_buttons(hwnd,WM_NCMOUSELEAVE,WPARAM(0));return LRESULT(0);
    }
    if msg==WM_CANCELMODE&&unsafe{GetCapture()}==hwnd{let _=unsafe{ReleaseCapture()};}
    if caption_press != 0 && msg == WM_MOUSEMOVE {
        let mut point = POINT { x: x_lparam(lp.0), y: y_lparam(lp.0) };
        let _ = unsafe { ClientToScreen(hwnd, &mut point) };
        let hit = caption_hit(hwnd, point).unwrap_or(0);
        track_caption_buttons(hwnd, WM_NCLBUTTONDOWN, WPARAM(if hit == caption_press as u32 { hit as usize } else { 0 }));
        return LRESULT(0);
    }
    track_caption_buttons(hwnd, msg, wp);
    // DWM draws and hit-tests the caption buttons in the extended frame.
    let mut dwm_result = LRESULT(0);
    if !caption_message && unsafe { DwmDefWindowProc(hwnd, msg, wp, lp, &mut dwm_result) }.as_bool() {
        return dwm_result;
    }
    match msg {
        WM_NCCREATE => {
            let cs = unsafe { &*(lp.0 as *const CREATESTRUCTW) };
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize); }
            return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
        }
        WM_NCCALCSIZE if lp.0 != 0 => {
            let client = if wp.0 != 0 { unsafe { std::ptr::addr_of_mut!((*(lp.0 as *mut NCCALCSIZE_PARAMS)).rgrc[0]) } }
                else { lp.0 as *mut RECT };
            let proposed = unsafe { *client };
            let _ = unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
            let (_, frame_y) = frame_size(unsafe { GetDpiForWindow(hwnd) }.max(96));
            unsafe { *client = geometry::captionless_client(proposed, *client, IsZoomed(hwnd).as_bool(), frame_y); }
            // No WVR_VALIDRECTS: the native preserved rectangles describe a
            // caption that this window removed. Repaint using the new bounds.
            return LRESULT(0);
        }
        WM_NCHITTEST => return unsafe { hit_test(hwnd, lp) },
        WM_ERASEBKGND => return LRESULT(1),
        WM_CTLCOLOREDIT => {
            if let Some(colors)=edit_colors(hwnd){
                let dc = HDC(wp.0 as *mut _);
                let is_focused = unsafe { GetFocus() }.0 == lp.0 as *mut _;
                unsafe { SetTextColor(dc,COLORREF(colors.text));SetBkColor(dc,COLORREF(if is_focused{colors.focus_background}else{colors.background})); }
                let brush=if is_focused{colors.focused}else{colors.normal};if brush!=0{return LRESULT(brush);}
            }
        }
        WM_COPYDATA if lp.0 != 0 => {
            let data = unsafe { &*(lp.0 as *const COPYDATASTRUCT) };
            if data.dwData==crate::instance::FOCUS_SEARCH_MAGIC{
                if data.cbData!=1||data.lpData.is_null(){return LRESULT(0);}
                let settings=unsafe{*(data.lpData as*const u8)};if settings>1{return LRESULT(0);}
                post(hwnd,WM_ACTION,if settings==1{ACTION_SEARCH_SETTINGS}else{Command::FocusSearch.id()as usize},0);return LRESULT(1);
            }
            if data.dwData==crate::reveal::VERIFY_THIS_PC&&data.cbData==0{
                let pointer=unsafe{GetWindowLongPtrW(hwnd,GWLP_USERDATA)}as*const Slot;
                let accepted=!pointer.is_null()&&unsafe{&*pointer}.try_borrow().ok().is_some_and(|slot|slot.as_ref().is_some_and(|state|state.pending.is_none()&&state.queued.is_none()&&matches!(state.current_location(),ShellLocation::ThisPc)));
                return LRESULT(accepted as isize);
            }
            // A tab dragged here from another file window joins this one.
            if data.dwData==tab_transfer::MAGIC {
                if data.cbData==0||data.lpData.is_null(){return LRESULT(0);}
                let bytes=unsafe{std::slice::from_raw_parts(data.lpData as*const u8,data.cbData as usize)};
                let Ok(transfer)=serde_json::from_slice::<tab_transfer::Transfer>(bytes)else{return LRESULT(0);};
                let pointer=unsafe{GetWindowLongPtrW(hwnd,GWLP_USERDATA)}as*const Slot;
                if pointer.is_null(){return LRESULT(0);}
                // A window that shows one folder at a time cannot take a tab.
                let accepted=unsafe{&*pointer}.try_borrow().ok().is_some_and(|slot|slot.as_ref().is_some_and(|state|state.can_take_tab()));
                if !accepted{return LRESULT(0);}
                let payload=Box::into_raw(Box::new(transfer));
                if unsafe{PostMessageW(Some(hwnd),tab_transfer::WM_TAB_TRANSFER,WPARAM(0),LPARAM(payload as isize))}.is_err(){
                    unsafe{drop(Box::from_raw(payload));}
                    return LRESULT(0);
                }
                return LRESULT(1);
            }
            if data.dwData==crate::reveal::VERIFY_RECYCLE_BIN&&data.cbData==0{
                let pointer=unsafe{GetWindowLongPtrW(hwnd,GWLP_USERDATA)}as*const Slot;
                let accepted=!pointer.is_null()&&unsafe{&*pointer}.try_borrow().ok().is_some_and(|slot|slot.as_ref().is_some_and(|state|state.pending.is_none()&&state.queued.is_none()
                    &&matches!(state.current_location(),ShellLocation::Shell{parsing_name,..} if parsing_name.eq_ignore_ascii_case(zsdesk_core::model::explorer::RECYCLE_BIN_ADDRESS))));
                return LRESULT(accepted as isize);
            }
            if data.dwData==crate::reveal::VERIFY_TAG {
                if data.lpData.is_null()||data.cbData>1024*1024{return LRESULT(0);}
                let bytes=unsafe{std::slice::from_raw_parts(data.lpData as*const u8,data.cbData as usize)};
                let Some((folder,names))=crate::reveal::decode(bytes)else{return LRESULT(0);};
                let pointer=unsafe{GetWindowLongPtrW(hwnd,GWLP_USERDATA)}as*const Slot;
                if pointer.is_null(){return LRESULT(0);}
                let accepted=unsafe{&*pointer}.try_borrow().ok().is_some_and(|slot|slot.as_ref().is_some_and(|state|{
                    if state.pending.is_some()||state.queued.is_some()||!state.current_location().as_path().is_some_and(|path|crate::explorer_forwarder::same_path(path,&folder)){return false;}
                    if names.is_empty(){return true;}
                    let selected=state.browser.as_ref().map(|browser|browser.selection_paths_limit(128)).unwrap_or_default();
                    selected.len()==names.len()&&names.iter().all(|name|selected.iter().any(|path|crate::explorer_forwarder::same_path(std::path::Path::new(path),&folder.join(name))))
                }));
                return LRESULT(accepted as isize);
            }
            if data.dwData == crate::instance::ACTIVATE_MAGIC && data.cbData == 0 {
                return LRESULT(unsafe { crate::instance::activate(hwnd) } as isize);
            }
            if data.dwData==crate::instance::DIAGNOSTICS_MAGIC{
                if data.lpData.is_null() || data.cbData>65536{return LRESULT(0);}
                let bytes=unsafe{std::slice::from_raw_parts(data.lpData as *const u8,data.cbData as usize)};
                let Ok(request)=serde_json::from_slice::<crate::instance::DiagnosticRequest>(bytes)else{return LRESULT(0);};
                if !request.output.is_absolute(){return LRESULT(0);}
                let p=Box::into_raw(Box::new(request));
                if unsafe{PostMessageW(Some(hwnd),WM_DIAGNOSTIC,WPARAM(0),LPARAM(p as isize))}.is_err(){unsafe{drop(Box::from_raw(p));}return LRESULT(0);}
                return LRESULT(1);
            }
            if data.dwData==crate::reveal::COPYDATA_TAG {
                if data.lpData.is_null() || data.cbData>1024*1024{return LRESULT(0);}
                let bytes=unsafe{std::slice::from_raw_parts(data.lpData as *const u8,data.cbData as usize)};
                let Some((folder,selections))=crate::reveal::decode(bytes) else{return LRESULT(0);};
                let payload=Box::into_raw(Box::new(crate::instance::OpenRequest{location:ShellLocation::Path(folder),selection:None,selections}));
                if unsafe{PostMessageW(Some(hwnd),WM_OPEN_REQUEST,WPARAM(0),LPARAM(payload as isize))}.is_err(){unsafe{drop(Box::from_raw(payload));}return LRESULT(0);}
                return LRESULT(1);
            }
            if data.dwData != crate::instance::OPEN_MAGIC || data.cbData > 65536 || data.lpData.is_null() { return LRESULT(0); }
            let bytes = unsafe { std::slice::from_raw_parts(data.lpData.cast::<u8>(), data.cbData as usize) };
            let Ok((target, selection)) = serde_json::from_slice::<(Option<ShellLocation>, Option<String>)>(bytes) else { return LRESULT(0) };
            if let Some(location) = target {
                let payload = Box::into_raw(Box::new(crate::instance::OpenRequest { location, selection: selection.map(Into::into), selections:Vec::new() }));
                if unsafe { PostMessageW(Some(hwnd), WM_OPEN_REQUEST, WPARAM(0), LPARAM(payload as isize)) }.is_err() {
                    unsafe { drop(Box::from_raw(payload)); }
                    return LRESULT(0);
                }
            }
            return LRESULT(1);
        }
        WM_GETMINMAXINFO if lp.0 != 0 => {
            let _ = unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
            let info = unsafe { &mut *(lp.0 as *mut MINMAXINFO) };
            let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
            info.ptMinTrackSize = POINT { x: scale(640, dpi), y: scale(420, dpi) };
            return LRESULT(0);
        }
        WM_DPICHANGED if lp.0 != 0 => {
            let r = unsafe { &*(lp.0 as *const RECT) };
            let _ = unsafe { SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE) };
            // A DPI change can keep the same physical size and omit WM_SIZE.
            // Rebuild fonts, size-specific icons and all child metrics anyway.
            post(hwnd, WM_LAYOUT, 0, 0);
            return LRESULT(0);
        }
        _ => {}
    }
    // A file drag runs a modal OLE loop that re-enters this procedure for every
    // pointer move and paint request. It must not hold the state borrow while it
    // does, so the drag starts here rather than inside `handle`.
    if msg == WM_BEGIN_DRAG {
        let pidls = unsafe { *Box::from_raw(lp.0 as *mut Vec<Vec<u8>>) };
        let allowed = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;
        let outcome = unsafe { zsdesk_windows::ole::begin_drag(hwnd, &pidls, allowed) };
        let effect = outcome.unwrap_or(DROPEFFECT_NONE);
        // A move already happened on disk when the target applied it; a copy
        // leaves the rows alone.
        if effect & DROPEFFECT_MOVE != DROPEFFECT_NONE { post(hwnd, WM_ACTION, ACTION_AFTER_DRAG, 0); }
        return LRESULT(0);
    }
    let pointer = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const Slot;
    if pointer.is_null() { return unsafe { DefWindowProcW(hwnd, msg, wp, lp) }; }
    if msg == WM_NCDESTROY {
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0); }
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    }
    // DefWindowProc must run outside the state borrow for system commands.
    // It enters modal move/size loops and dispatches WM_DESTROY synchronously.
    if msg==WM_SYSCOMMAND&&window_actions::fullscreen(hwnd)&&matches!((wp.0 as u32)&0xfff0,SC_RESTORE|SC_MAXIMIZE){
        post(hwnd,WM_ACTION,Command::ToggleFullscreen.id()as usize,0);return LRESULT(0);
    }
    // Calls into Shell and native controls may synchronously re-enter this procedure.
    let Ok(mut slot) = (unsafe { &*pointer }).try_borrow_mut() else {
        return unsafe { reentrant(hwnd, msg, wp, lp) };
    };
    let Some(state) = slot.as_mut() else { return unsafe { DefWindowProcW(hwnd, msg, wp, lp) } };
    if state.hwnd.0.is_null() {
        if msg==WM_CLOSE{defer_message(hwnd,msg,wp,lp);return LRESULT(0);}
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    }
    let result = unsafe { state.handle(msg, wp, lp) };
    if msg == WM_DESTROY { *slot = None; }
    let live=slot.is_some();
    drop(slot);
    flush_deferred(hwnd,live);
    if take_deferred_paint(hwnd)&&live { let _ = unsafe { InvalidateRect(Some(hwnd), None, false) }; }
    result.unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, wp, lp) })
}

/// Hover/press state of the caption buttons. Without Mica the strip is opaque and
/// ZSDesk paints the buttons itself, while DWM keeps hit-testing them.
fn caption_visual(hwnd: HWND) -> (u32, bool) {
    let value = unsafe { GetPropW(hwnd, windows::core::w!("ZSDesk.CaptionVisual")) }.0 as usize;
    ((value & 0xffff) as u32, value & 0x10000 != 0)
}

fn track_caption_buttons(hwnd: HWND, msg: u32, wp: WPARAM) {
    let code = wp.0 as u32;
    let is_button = [HTMINBUTTON, HTMAXBUTTON, HTCLOSE].contains(&code);
    let (old, pressed) = caption_visual(hwnd);
    let new = match msg {
        WM_NCMOUSEMOVE => {
            let mut track = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE | TME_NONCLIENT, hwndTrack: hwnd, dwHoverTime: 0 };
            let _ = unsafe { TrackMouseEvent(&mut track) };
            (if is_button { code } else { 0 }, pressed && is_button && code == old)
        }
        WM_NCLBUTTONDOWN => (if is_button { code } else { 0 }, is_button),
        WM_NCLBUTTONUP => (if is_button { code } else { 0 }, false),
        WM_NCMOUSELEAVE | WM_MOUSEMOVE | WM_CANCELMODE | WM_CAPTURECHANGED | WM_KILLFOCUS => (0, false),
        _ => return,
    };
    if new != (old, pressed) {
        unsafe { let _ = SetPropW(hwnd, windows::core::w!("ZSDesk.CaptionVisual"), Some(windows::Win32::Foundation::HANDLE((new.0 as usize | ((new.1 as usize) << 16)) as *mut _))); }
        let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
        let mut client = RECT::default();
        let _ = unsafe { GetClientRect(hwnd, &mut client) };
        let strip = RECT { bottom: scale(STRIP_H, dpi), ..client };
        let _ = unsafe { InvalidateRect(Some(hwnd), Some(&strip), false) };
    }
}

/// Messages that arrive while a modal loop holds the state.
unsafe fn reentrant(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_SETTINGCHANGE if theme_setting_changed(wp,lp)=>{
            // WM_SETTINGCHANGE may carry a borrowed system string. Convert it
            // to a pointer-free refresh before deferring through a modal loop.
            defer_message(hwnd,WM_THEMECHANGED,WPARAM(0),LPARAM(0));LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            unsafe { BeginPaint(hwnd, &mut ps); let _ = EndPaint(hwnd, &ps); }
            let _=unsafe{SetPropW(hwnd,DEFERRED_PAINT_PROPERTY,Some(windows::Win32::Foundation::HANDLE(1usize as*mut _)))};
            LRESULT(0)
        }
        WM_CLOSE | WM_LAYOUT | WM_ACTION | WM_SHELL_NAVIGATED | WM_SHELL_FOLDER_INVOKED | WM_SHELL_NAVIGATION_FAILED | WM_BOOKMARK_PATH_DROPPED
        | WM_OPEN_REQUEST | WM_TREE_NAVIGATE | WM_OPEN_TAB_PATH | WM_SHELL_SELECTION_CHANGED | crate::routing_control::WM_RESULT | WM_FAST_SEARCH | WM_DIAGNOSTIC
        | WM_DROP_PATHS | WM_DROP_HOVER | WM_DROP_LEAVE | WM_VIEW_IMAGES | WM_EDIT_FOCUS
        | zsdesk_windows::shell::WM_TREE_STATE | tab_transfer::WM_TAB_TRANSFER
        | WM_CANCELMODE | WM_CAPTURECHANGED | WM_THEMECHANGED | WM_DWMCOMPOSITIONCHANGED | WM_SYSCOLORCHANGE => {
            defer_message(hwnd,msg,wp,lp);
            LRESULT(0)
        }
        WM_SIZE => { defer_message(hwnd,WM_LAYOUT,WPARAM(0),LPARAM(0)); LRESULT(0) }
        message if message >= 0xC000 && message == zsdesk_windows::shell::menu::failure_message() => {
            defer_message(hwnd,msg,wp,lp); LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

fn defer_message(hwnd:HWND,message:u32,wp:WPARAM,lp:LPARAM){
    DEFERRED_MESSAGES.with(|pending|{
        let mut pending=pending.borrow_mut();
        if [WM_LAYOUT,WM_FAST_SEARCH,WM_THEMECHANGED,WM_DWMCOMPOSITIONCHANGED,WM_SYSCOLORCHANGE].contains(&message) && pending.iter().any(|(h,m,_,_)|*h==hwnd && *m==message){return;}
        pending.push_back((hwnd,message,wp,lp));
    });
}

fn theme_setting_changed(wp:WPARAM,lp:LPARAM)->bool{
    wp.0==SPI_SETHIGHCONTRAST.0 as usize || (lp.0!=0&&unsafe{PCWSTR(lp.0 as*const u16).to_string()}.is_ok_and(|value|value=="ImmersiveColorSet"))
}
fn flush_deferred(hwnd:HWND,live:bool){
    let messages=DEFERRED_MESSAGES.with(|pending|std::mem::take(&mut *pending.borrow_mut()));
    for(h,message,wp,lp)in messages{
        if h!=hwnd {defer_message(h,message,wp,lp);continue;}
        if live && unsafe{PostMessageW(Some(h),message,wp,lp)}.is_ok(){continue;}
        if lp.0==0{continue;}
        unsafe{match message{
            WM_BOOKMARK_PATH_DROPPED|WM_OPEN_TAB_PATH=>drop(Box::from_raw(lp.0 as *mut PathBuf)),
            WM_OPEN_REQUEST=>drop(Box::from_raw(lp.0 as *mut crate::instance::OpenRequest)),
            tab_transfer::WM_TAB_TRANSFER=>drop(Box::from_raw(lp.0 as *mut tab_transfer::Transfer)),
            WM_SHELL_SELECTION_CHANGED=>acknowledge_selection_changed(lp.0),
            crate::routing_control::WM_RESULT=>drop(Box::from_raw(lp.0 as *mut String)),
            WM_DIAGNOSTIC=>drop(Box::from_raw(lp.0 as *mut crate::instance::DiagnosticRequest)),
            WM_SHELL_NAVIGATED|WM_SHELL_FOLDER_INVOKED|WM_TREE_NAVIGATE=>drop(Box::from_raw(lp.0 as *mut ShellLocation)),
            _=>{},
        }}
    }
}

unsafe fn hit_test(hwnd: HWND, lp: LPARAM) -> LRESULT {
    let mut point = POINT { x: x_lparam(lp.0), y: y_lparam(lp.0) };
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    let maximized=unsafe {IsZoomed(hwnd)}.as_bool();
    let mut window = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut window) }.is_ok() {
        let resizable = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32 & WS_THICKFRAME.0 != 0;
        if let Some(edge) = geometry::resize_hit(window, point, frame_size(dpi), maximized, resizable) {
            return LRESULT(edge as isize);
        }
    }
    let mut default = unsafe { DefWindowProcW(hwnd, WM_NCHITTEST, WPARAM(0), lp) };
    if maximized && geometry::is_resize_hit(default.0 as u32) {default=LRESULT(HTBORDER as isize);}
    if [HTMINBUTTON, HTMAXBUTTON, HTCLOSE, HTSYSMENU].contains(&(default.0 as u32)) { return default; }
    let _ = unsafe { ScreenToClient(hwnd, &mut point) };
    let mut client = RECT::default();let _ = unsafe { GetClientRect(hwnd, &mut client) };
    if point.x < 0 || point.y < 0 || point.x >= client.right || point.y >= client.bottom { return default; }
    let pointer = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const Slot;
    let hit = (!pointer.is_null()).then(|| unsafe { &*pointer }.try_borrow().ok()
        .and_then(|s| s.as_ref().map(|s| s.layout.hit(point.x, point.y)))).flatten();
    match hit {
        Some(Hit::Caption) => LRESULT(HTCAPTION as isize),
        None if point.y < scale(STRIP_H, dpi) => LRESULT(HTCAPTION as isize),
        _ => LRESULT(HTCLIENT as isize),
    }
}

impl WindowState {
    unsafe fn handle(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        let point = || POINT { x: x_lparam(lp.0), y: y_lparam(lp.0) };
        // The last tab moved to another window, so this window is on its way
        // out. Layout, shell callbacks and timers would all read a tab that no
        // longer exists; only painting (already guarded) and teardown run.
        if self.closing && !matches!(msg, WM_PAINT | WM_CLOSE | WM_DESTROY) { return Some(LRESULT(0)); }
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = unsafe { BeginPaint(self.hwnd, &mut ps) };
                self.paint();
                if let Some(surface) = &self.surface {
                    // The first paint happens while the window is still
                    // cloaked; its update rectangle can come back empty, in
                    // which case the whole surface is blitted.
                    let r = ps.rcPaint;
                    let (x, y, w, h) = if r.right > r.left && r.bottom > r.top {
                        (r.left, r.top, r.right - r.left, r.bottom - r.top)
                    } else { (0, 0, surface.width, surface.height) };
                    let _ = unsafe { BitBlt(dc, x, y, w, h, Some(surface.dc), x, y, SRCCOPY) };
                }
                let _ = unsafe { EndPaint(self.hwnd, &ps) };
            }
            WM_SIZE => {
                unsafe { self.resize();SetTimer(Some(self.hwnd),TIMER_PLACEMENT,300,None);SetTimer(Some(self.hwnd),TIMER_WALLPAPER,120,None); }
            },
            WM_EXITSIZEMOVE => { self.remember_placement(); self.save(); unsafe { self.resize(); } }
            WM_LAYOUT => unsafe { self.resize() },
            WM_ACTIVATE => {
                let activation = (wp.0 & 0xFFFF) as u32;
                let active = activation != WA_INACTIVE;
                if !active {
                    let focus = unsafe { GetFocus() };
                    self.last_focus = if self.owns_live_focus(focus) { focus } else { HWND::default() };
                }
                self.active = active;
                self.relayout();
                self.invalidate_rect(self.layout.strip);
                if activation == WA_ACTIVE {
                    // Coming back from Explorer: the pinned folders may have
                    // been changed while this window was in the background.
                    self.refresh_nav_tree();
                    let target = self.last_focus;
                    if self.owns_live_focus(target) { let _ = unsafe { SetFocus(Some(target)) }; }
                    else if self.custom_view { let _ = unsafe { SetFocus(Some(self.hwnd)) }; }
                    else if let Some(b) = &self.browser { unsafe { b.focus(); } }
                }
                return Some(LRESULT(0));
            }
            WM_SETTINGCHANGE => {
                let area = if lp.0 != 0 { unsafe { PCWSTR(lp.0 as *const u16).to_string() }.unwrap_or_default() } else { String::new() };
                if theme_setting_changed(wp,lp) {self.refresh_system_theme();self.icons.clear();}
                if area == "ShellState" || area.is_empty() { self.invalidate(); }
            }
            WM_THEMECHANGED | WM_DWMCOMPOSITIONCHANGED | WM_SYSCOLORCHANGE => self.refresh_system_theme(),
            WM_TIMER => {
                if wp.0 == edits::TIMER_CARET { self.tick_caret(); }
                if wp.0==TIMER_PLACEMENT{let _=unsafe{KillTimer(Some(self.hwnd),TIMER_PLACEMENT)};self.remember_placement();self.save();}
                if wp.0==TIMER_WALLPAPER{
                    let _=unsafe{KillTimer(Some(self.hwnd),TIMER_WALLPAPER)};
                    // The stretch shown while dragging is replaced by the exact
                    // size once the window stopped changing size.
                    let (width, height) = self.client_size();
                    let prefs = self.session.ui.appearance.wallpaper.clone().normalized();
                    let Self { gfx, wallpaper, .. } = &mut *self;
                    let settled = gfx.as_ref().is_some_and(|gfx| wallpaper.settle(gfx, width, height, &prefs));
                    if settled { self.invalidate(); }
                }
                if wp.0 == TIMER_STATUS { self.refresh_status();self.poll_search_settings(); }
                if wp.0 == TIMER_SEARCH { let _ = unsafe { KillTimer(Some(self.hwnd), TIMER_SEARCH) }; unsafe { self.live_search(); } }
                if wp.0 == TIMER_FAST_SEARCH { let _=unsafe{KillTimer(Some(self.hwnd),TIMER_FAST_SEARCH)};self.poll_fast_search(); }
                if wp.0 == TIMER_NAV_REFRESH {
                    let _ = unsafe { KillTimer(Some(self.hwnd), TIMER_NAV_REFRESH) };
                    self.refresh_nav_tree();
                }
                if wp.0 == TIMER_MESSAGE {
                    let _ = unsafe { KillTimer(Some(self.hwnd), TIMER_MESSAGE) };
                    self.status.clear();
                    self.relayout();self.position_children();
                    self.invalidate_rect(self.layout.command_row);
                    self.invalidate_rect(self.layout.status);
                    if let Some(footer) = self.pick_footer() { self.invalidate_rect(footer.bar); }
                }
                if wp.0 == TIMER_TREE_STATE {
                    let _ = unsafe { KillTimer(Some(self.hwnd), TIMER_TREE_STATE) };
                    // A branch reports itself open only once the Shell has
                    // enumerated its children, which is later than the click.
                    if let Some(tree) = &self.tree { self.session.ui.tree_expanded = tree.expanded(); }
                    self.save();
                }
                if wp.0 == TIMER_REVEAL { self.poll_reveal(); }
            }
            WM_MOUSEWHEEL if self.custom_view || self.custom_tree() => {
                // Wheel coordinates are screen pixels for this message.
                let mut p = POINT { x: x_lparam(lp.0), y: y_lparam(lp.0) };
                let _ = unsafe { ScreenToClient(self.hwnd, &mut p) };
                let delta = ((wp.0 >> 16) as i16) as f32;
                if self.custom_tree() && self.tree_rect().contains(p.x as f32, p.y as f32) {
                    self.tree_scroll(-delta / 120.0 * self.nav_tree.row_height() * 3.0);
                    return Some(LRESULT(0));
                }
                if self.view_wheel(p) {
                    self.view_scroll(-delta / 120.0);
                    return Some(LRESULT(0));
                }
                return None;
            }
            WM_MOUSEMOVE => self.mouse_move(point(), wp.0),
            WM_MOUSELEAVE => {
                self.tracking_mouse = false;
                if self.tab_drag.is_none() && self.splitter_drag.is_none() { self.set_hover(Hit::None, None); }
                if self.nav_tree.hover().is_some() {
                    self.nav_tree.set_hover(None);
                    self.invalidate_rect(self.layout.tree);
                }
                // The lane highlight and the row hover both follow the pointer,
                // so leaving the window clears them even mid-drag.
                if self.file_view.set_hover(None) | self.file_view.set_bar_hot(false) {
                    self.invalidate_rect(self.layout.browser);
                }
            }
            WM_LBUTTONDOWN => self.mouse_down(point()),
            WM_LBUTTONUP => self.mouse_up(point()),
            WM_LBUTTONDBLCLK => {
                let p = point();
                if self.select_edit_at(p) {
                    // Selecting the value of a self-drawn field; nothing else.
                } else if self.custom_tree() && self.tree_rect().contains(p.x as f32, p.y as f32) {
                    // Double-clicking a tree row folds it out, like Explorer.
                    if let nav_tree::NavHit::Row(index) | nav_tree::NavHit::Chevron(index) = self.tree_hit(p) {
                        self.nav_tree.toggle(index);
                        self.invalidate_rect(self.layout.tree);
                    }
                } else if !unsafe { self.view_double_click(p) } { self.mouse_down(p); }
            }
            WM_MBUTTONUP => self.middle_click(point()),
            WM_RBUTTONUP => self.right_click(point()),
            WM_CANCELMODE => {
                self.cancel_tab_drag();
                self.tab_drag = None; self.splitter_drag = None; self.pressed = None;
                self.view_drag = None;
                self.end_edit_drag();
                self.end_view_drag_bar();
                if unsafe { GetCapture() } == self.hwnd { let _ = unsafe { ReleaseCapture() }; }
                self.set_hover(Hit::None, None); self.invalidate();
            }
            WM_CAPTURECHANGED => {
                self.cancel_tab_drag();
                self.tab_drag = None; self.splitter_drag = None; self.pressed = None;
                self.view_drag = None;
                self.end_edit_drag();
                // A menu or another window taking the capture ends the thumb drag.
                self.end_view_drag_bar();
                self.end_view_drag_divider();
                self.invalidate();
            }
            WM_SETCURSOR => {
                if (lp.0 & 0xFFFF) as u32 == HTCLIENT {
                    let mut p = POINT::default();
                    let _ = unsafe { GetCursorPos(&mut p) };
                    let _ = unsafe { ScreenToClient(self.hwnd, &mut p) };
                    let cursor = match self.layout.hit(p.x, p.y) {
                        Hit::Splitter => Some(IDC_SIZEWE),
                        Hit::Address if !self.address_editing && self.crumb_at(p.x, p.y).is_none() => Some(IDC_IBEAM),
                        _ => None,
                    };
                    // A column boundary in the details header reads as a splitter.
                    let cursor = cursor
                        .or(matches!(self.view_hit(p), Some(file_view::ViewHit::HeaderDivider(_))).then_some(IDC_SIZEWE))
                        .or(self.splitter_drag.map(|_| IDC_SIZEWE))
                        .or(self.file_view.dragging_divider().then_some(IDC_SIZEWE))
                        .unwrap_or(IDC_ARROW);
                    if let Ok(c) = unsafe { LoadCursorW(None, cursor) } { unsafe { SetCursor(Some(c)); } }
                    return Some(LRESULT(1));
                }
            }
            WM_SETFOCUS => {
                if let Some(b) = &self.browser { unsafe { b.focus(); } }
                return Some(LRESULT(0));
            }
            WM_COMMAND => {
                let id = wp.0 & 0xFFFF;
                let code = (wp.0 >> 16) as u32;
                if lp.0 != 0 {
                    // Notifications from native EDIT children.
                    // A field tells the window when it gains or loses the focus
                    // so the self-drawn caret can blink. The notification is
                    // also posted from the field's subclass, because focusing a
                    // rename editor from inside an action loses `WM_COMMAND`.
                    if code == EN_SETFOCUS { self.edit_focus_changed(true); }
                    if code == EN_KILLFOCUS { self.edit_focus_changed(false); }
                    if (id == ID_ADDRESS || id == ID_SEARCH) && (code == EN_SETFOCUS || code == EN_KILLFOCUS) {
                        self.invalidate_rect(self.layout.nav_row);
                        if id==ID_SEARCH && code==EN_SETFOCUS && !self.search_panel.open { post(self.hwnd,WM_ACTION,Command::FocusSearch.id() as usize,0); }
                        if id == ID_ADDRESS && code == EN_KILLFOCUS { post(self.hwnd, WM_ACTION, ACTION_END_ADDRESS_EDIT, 0); }
                    }
                    if id == ID_BOOKMARK_RENAME && code == EN_KILLFOCUS { post(self.hwnd, WM_ACTION, ACTION_COMMIT_RENAME, 0); }
                    if id == ID_VIEW_RENAME && code == EN_KILLFOCUS { post(self.hwnd, WM_ACTION, ACTION_VIEW_COMMIT, 0); }
                    // A hollow field draws nothing itself: its text only reaches
                    // the screen through the window's own paint, so every edit
                    // and every selection move has to ask for one.
                    if matches!(code, EN_CHANGE | EN_UPDATE) {
                        if let Some(edit) = self.edit_handle(id) { self.refresh_edit(edit); }
                    }
                    // Search as you type, after a short pause (like Windows 11).
                    if id == ID_SEARCH && code == EN_CHANGE && unsafe { GetFocus() } == self.search_edit {
                        unsafe { SetTimer(Some(self.hwnd), TIMER_SEARCH, 250, None); }
                    }
                } else {
                    post(self.hwnd, WM_ACTION, id, 0);
                }
                return Some(LRESULT(0));
            }
            WM_EDIT_FOCUS => self.edit_focus_changed(wp.0 != 0),
            WM_ACTION => unsafe { self.action(wp.0, lp.0) },
            WM_SHELL_NAVIGATED => if lp.0 != 0 { unsafe { self.navigation_completed(*Box::from_raw(lp.0 as *mut ShellLocation)); } },
            WM_SHELL_FOLDER_INVOKED => if lp.0 != 0 { unsafe { self.navigate_to(*Box::from_raw(lp.0 as *mut ShellLocation)); } },
            WM_SHELL_NAVIGATION_FAILED => unsafe { self.navigation_failed() },
            WM_SHELL_SELECTION_CHANGED => {
                unsafe { acknowledge_selection_changed(lp.0); }
                self.adopt_shell_selection();
                self.refresh_status();
            }
            WM_TREE_NAVIGATE => if lp.0 != 0 {
                let location = unsafe { *Box::from_raw(lp.0 as *mut ShellLocation) };
                if wp.0 != 0 { unsafe { self.new_tab(location); } } else { unsafe { self.navigate_from_tree(location); } }
            },
            WM_BOOKMARK_PATH_DROPPED => if lp.0 != 0 { self.add_bookmark_path(unsafe { *Box::from_raw(lp.0 as *mut PathBuf) }); },
            WM_OPEN_TAB_PATH => if lp.0 != 0 {
                let path = unsafe { *Box::from_raw(lp.0 as *mut PathBuf) };
                let target = if path.is_dir() { path } else { path.parent().map(PathBuf::from).unwrap_or(path) };
                unsafe { self.new_tab(ShellLocation::Path(target)); }
            },
            WM_OPEN_REQUEST => if lp.0 != 0 { unsafe { self.open_requested(*Box::from_raw(lp.0 as *mut crate::instance::OpenRequest)); } },
            tab_transfer::WM_TAB_TRANSFER => if lp.0 != 0 {
                unsafe { self.add_transferred_tab(*Box::from_raw(lp.0 as *mut tab_transfer::Transfer)); }
            },
            zsdesk_windows::shell::WM_TREE_STATE => {
                if let Some(tree) = &self.tree { self.session.ui.tree_expanded = tree.expanded(); }
                crate::runtime::trace(&format!("tree-state open={}",self.session.ui.tree_expanded.len()));
                // One click can open a whole branch; write once it settles.
                unsafe { SetTimer(Some(self.hwnd), TIMER_TREE_STATE, 500, None); }
            }
            WM_FAST_SEARCH => self.poll_fast_search(),
            WM_DROP_PATHS => if lp.0 != 0 {
                let dropped = unsafe { *Box::from_raw(lp.0 as *mut DroppedFiles) };
                self.drop_files(dropped);
            },
            WM_DROP_HOVER => self.drop_highlight(Some(POINT { x: wp.0 as i32, y: lp.0 as i32 })),
            WM_DROP_LEAVE => self.drop_highlight(None),
            WM_VIEW_IMAGES => self.apply_view_images(wp.0),
            list_loader::WM_VIEW_LISTED => self.apply_listed_folders(),
            WM_DIAGNOSTIC=>if lp.0!=0{let request=unsafe{Box::from_raw(lp.0 as *mut crate::instance::DiagnosticRequest)};let _=self.write_diagnostics(&request);},
            crate::routing_control::WM_RESULT => if lp.0!=0{self.show_message(unsafe{*Box::from_raw(lp.0 as *mut String)});},
            message if message>=0xC000&&message==zsdesk_windows::shell::file_transfer::result_message()=>{
                let code=wp.0 as u32;
                if code==0{
                    if let Some(path)=zsdesk_windows::shell::file_transfer::take_created_folder(self.hwnd){if let(Some(browser),Some(name))=(&self.browser,path.file_name()){let _=browser.select_child(name);let _=browser.rename_selection();}}
                    // A copy, move or delete changed the folder: read it again.
                    // Re-listing the same folder keeps the scroll position and
                    // the selection, so nothing jumps under the pointer.
                    else { self.reload_file_view(); }
                }else if code!=0x800704c7{self.show_message(format!("文件操作未完成：{}",windows::core::Error::from_hresult(windows::core::HRESULT(code as i32))));}
            },
            message if message >= 0xC000 && message == zsdesk_windows::shell::menu::failure_message() => {
                self.show_message(format!("右键菜单加载失败（0x{:08X}），隐藏设置仍保留。", wp.0 as u32));
            }
            crate::settings::WM_SETTINGS_CHANGED => self.reload_preferences(),
            crate::settings::WM_SETTINGS_ACTION => {
                if lp.0 != 0 {
                    let action = unsafe { *Box::from_raw(lp.0 as *mut String) };
                    unsafe { self.run_app_action(Some(action.as_str())) };
                    return Some(LRESULT(1));
                }
            }
            WM_DESTROY => {
                if !self.view_rename.0.is_null() { let _ = unsafe { DestroyWindow(self.view_rename) }; }
                unsafe { self.destroy(); PostQuitMessage(0); }
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

/// Accepts files dragged from anywhere: the bookmarks bar and the tab strip
/// turn them into a bookmark or a tab, the painted file list copies or moves
/// them into the folder under the pointer.
struct ChromeDrop {
    hwnd: isize,
    zones: Rc<Cell<DropZones>>,
    /// Folder the painted list shows. The handler cannot borrow the window
    /// state (OLE calls it from inside the drag loop), so it keeps its own copy.
    folder: Rc<RefCell<Option<PathBuf>>>,
    accepted: Cell<bool>,
    /// Source and destination sit on different volumes: copy, do not move.
    cross_volume: Cell<bool>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DropZone { Bookmark, Tab, Files }

impl ChromeDrop {
    fn zone(&self, point: POINT) -> Option<DropZone> {
        let hwnd = HWND(self.hwnd as *mut _);
        let mut p = point;
        let _ = unsafe { ScreenToClient(hwnd, &mut p) };
        let zones = self.zones.get();
        if zones.bookmarks.contains(p.x, p.y) {
            Some(DropZone::Bookmark)
        } else if zones.strip.contains(p.x, p.y) || zones.tabs.contains(p.x, p.y) {
            Some(DropZone::Tab)
        } else if (zones.browser.contains(p.x, p.y) || zones.tree.contains(p.x, p.y))
            && self.folder.borrow().is_some() {
            Some(DropZone::Files)
        } else {
            None
        }
    }

    fn client(&self, point: POINT) -> POINT {
        let mut p = point;
        let _ = unsafe { ScreenToClient(HWND(self.hwnd as *mut _), &mut p) };
        p
    }

    /// What the cursor offers over `zone`, following the Explorer convention:
    /// Ctrl copies, Shift moves, Alt links, and an unmodified drag moves inside
    /// one volume but copies across volumes.
    fn effect(&self, keys: u32, zone: DropZone, allowed: DROPEFFECT) -> DROPEFFECT {
        let offered = match zone {
            DropZone::Bookmark | DropZone::Tab => DROPEFFECT_LINK,
            DropZone::Files => {
                // Alt is not part of the drag key state, so it is read directly.
                if unsafe { GetKeyState(VK_MENU.0 as i32) } < 0 { DROPEFFECT_LINK }
                else if keys & MK_CONTROL.0 != 0 { DROPEFFECT_COPY }
                else if keys & MK_SHIFT.0 != 0 { DROPEFFECT_MOVE }
                else if self.cross_volume.get() { DROPEFFECT_COPY }
                else { DROPEFFECT_MOVE }
            }
        };
        offered & allowed
    }

    /// Points the window at the row to outline (or clears it). The walk from a
    /// point to a row happens there: only the window knows the rows.
    fn highlight(&self, point: Option<POINT>) {
        let hwnd = HWND(self.hwnd as *mut _);
        match point {
            Some(point) => {
                let client = self.client(point);
                let _ = unsafe { PostMessageW(Some(hwnd), WM_DROP_HOVER, WPARAM(client.x as usize), LPARAM(client.y as isize)) };
            }
            None => { let _ = unsafe { PostMessageW(Some(hwnd), WM_DROP_LEAVE, WPARAM(0), LPARAM(0)) }; }
        }
    }
}

impl DropHandler for ChromeDrop {
    fn enter(&self, data: &windows::Win32::System::Com::IDataObject, keys: u32, point: POINT, allowed: DROPEFFECT) -> DROPEFFECT {
        let paths = if has_hdrop(data) { hdrop_paths(data) } else { Vec::new() };
        self.accepted.set(!paths.is_empty());
        let folder = self.folder.borrow().clone();
        self.cross_volume.set(folder.as_ref().is_some_and(|folder| crosses_volume(&paths, folder)));
        self.over(keys, point, allowed)
    }
    fn over(&self, keys: u32, point: POINT, allowed: DROPEFFECT) -> DROPEFFECT {
        if !self.accepted.get() { return DROPEFFECT_NONE; }
        let Some(zone) = self.zone(point) else {
            self.highlight(None);
            return DROPEFFECT_NONE;
        };
        let effect = self.effect(keys, zone, allowed);
        self.highlight((zone == DropZone::Files && effect != DROPEFFECT_NONE).then_some(point));
        effect
    }
    fn leave(&self) {
        self.accepted.set(false);
        self.highlight(None);
    }
    fn dropped(&self, data: &windows::Win32::System::Com::IDataObject, keys: u32, point: POINT, allowed: DROPEFFECT) -> DROPEFFECT {
        if !self.accepted.get() { return DROPEFFECT_NONE; }
        let Some(zone) = self.zone(point) else { return DROPEFFECT_NONE };
        let effect = self.effect(keys, zone, allowed);
        if effect == DROPEFFECT_NONE { return DROPEFFECT_NONE; }
        let hwnd = HWND(self.hwnd as *mut _);
        match zone {
            DropZone::Bookmark | DropZone::Tab => {
                let message = if zone == DropZone::Bookmark { WM_BOOKMARK_PATH_DROPPED } else { WM_OPEN_TAB_PATH };
                for path in hdrop_paths(data).into_iter().take(32) {
                    let payload = Box::into_raw(Box::new(path));
                    if unsafe { PostMessageW(Some(hwnd), message, WPARAM(0), LPARAM(payload as isize)) }.is_err() {
                        unsafe { drop(Box::from_raw(payload)); }
                    }
                }
            }
            DropZone::Files => {
                // The window resolves the folder under the pointer, because the
                // OLE call runs where the window state cannot be borrowed.
                let paths = hdrop_paths(data);
                if paths.is_empty() { return DROPEFFECT_NONE; }
                let client = self.client(point);
                let dropped = DroppedFiles { paths, x: client.x, y: client.y, moving: effect == DROPEFFECT_MOVE };
                let payload = Box::into_raw(Box::new(dropped));
                if unsafe { PostMessageW(Some(hwnd), WM_DROP_PATHS, WPARAM(0), LPARAM(payload as isize)) }.is_err() {
                    unsafe { drop(Box::from_raw(payload)); }
                    return DROPEFFECT_NONE;
                }
            }
        }
        self.highlight(None);
        effect
    }
}

unsafe fn child(parent: HWND, class: &str, text: &str, id: usize, style: u32, visible: bool) -> windows::core::Result<HWND> {
    let visible = if visible { WS_VISIBLE } else { WINDOW_STYLE(0) };
    unsafe { CreateWindowExW(WINDOW_EX_STYLE::default(), PCWSTR(wide(class).as_ptr()), PCWSTR(wide(text).as_ptr()),
        WS_CHILD | visible | WS_TABSTOP | WINDOW_STYLE(style), 0, 0, 1, 1, Some(parent), Some(HMENU(id as *mut _)), None, None) }
}

unsafe fn create_tooltip(owner: HWND) -> HWND {
    let Ok(tip) = (unsafe { CreateWindowExW(WS_EX_TOPMOST, TOOLTIPS_CLASSW, PCWSTR::null(), WS_POPUP | WINDOW_STYLE(TTS_NOPREFIX | TTS_ALWAYSTIP),
        CW_USEDEFAULT, CW_USEDEFAULT, CW_USEDEFAULT, CW_USEDEFAULT, Some(owner), None, None, None) }) else { return HWND::default() };
    let mut empty = [0u16];
    let info = TTTOOLINFOW { cbSize: size_of::<TTTOOLINFOW>() as u32, uFlags: TTF_SUBCLASS, hwnd: owner, uId: 1,
        lpszText: PWSTR(empty.as_mut_ptr()), ..Default::default() };
    unsafe { SendMessageW(tip, TTM_ADDTOOLW, None, Some(LPARAM(&info as *const TTTOOLINFOW as isize))); }
    unsafe { SendMessageW(tip, TTM_SETMAXTIPWIDTH, None, Some(LPARAM(600))); }
    tip
}

pub(super) unsafe fn move_control(hwnd: HWND, r: LayoutRect) {
    if !hwnd.0.is_null() { let _ = unsafe { MoveWindow(hwnd, r.x, r.y, r.width, r.height, true) }; }
}
/// Moves a control without asking it to repaint. Used for the hollow text
/// fields: their pixels are not theirs to draw, and a repaint is exactly what
/// puts the white an EDIT keeps in its backing store back on screen.
pub(super) unsafe fn move_control_quiet(hwnd: HWND, r: LayoutRect) {
    if hwnd.0.is_null() { return; }
    let _ = unsafe { SetWindowPos(hwnd, None, r.x, r.y, r.width, r.height, SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOREDRAW) };
}
pub(super) fn win_rect(r: LayoutRect) -> RECT { RECT { left: r.x, top: r.y, right: r.x + r.width, bottom: r.y + r.height } }
pub(super) fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() }
pub(super) fn pcwstr(s: &[u16]) -> PCWSTR { PCWSTR(s.as_ptr()) }
pub(super) fn post(hwnd: HWND, msg: u32, wp: usize, lp: isize) { let _ = unsafe { PostMessageW(Some(hwnd), msg, WPARAM(wp), LPARAM(lp)) }; }

pub(super) fn x_lparam(v: isize) -> i32 { (v as i16) as i32 }
pub(super) fn y_lparam(v: isize) -> i32 { ((v >> 16) as i16) as i32 }
pub(super) fn colorref(c: zsdesk_ui::theme::Color) -> u32 {
    // Flatten translucent tokens onto white/black is unnecessary: EDIT colors are opaque.
    (c.r as u32) | ((c.g as u32) << 8) | ((c.b as u32) << 16)
}

fn accelerator_table() -> Vec<ACCEL> {
    let mut table: Vec<(ACCEL_VIRT_FLAGS, VIRTUAL_KEY, Command)> = vec![
        (FCONTROL | FVIRTKEY, VK_T, Command::NewTab), (FCONTROL | FVIRTKEY, VK_W, Command::CloseTab),
        (FCONTROL | FVIRTKEY, VK_F4, Command::CloseTab),
        (FCONTROL | FSHIFT | FVIRTKEY, VK_T, Command::ReopenTab), (FCONTROL | FVIRTKEY, VK_TAB, Command::NextTab),
        (FCONTROL | FSHIFT | FVIRTKEY, VK_TAB, Command::PreviousTab), (FALT | FVIRTKEY, VK_LEFT, Command::Back),
        (FALT | FVIRTKEY, VK_RIGHT, Command::Forward), (FALT | FVIRTKEY, VK_UP, Command::Up),
        (FCONTROL | FVIRTKEY, VK_L, Command::FocusAddress), (FALT | FVIRTKEY, VK_D, Command::FocusAddress),
        (FVIRTKEY, VK_F4, Command::FocusAddress), (FVIRTKEY, VK_F5, Command::Refresh),
        (FCONTROL | FVIRTKEY, VK_D, Command::AddBookmark), (FCONTROL | FVIRTKEY, VK_F, Command::FocusSearch),
        (FCONTROL | FVIRTKEY, VK_E, Command::FocusSearch), (FVIRTKEY, VK_F3, Command::FocusSearch),
        (FCONTROL | FSHIFT | FVIRTKEY, VK_N, Command::NewFolder), (FCONTROL | FSHIFT | FVIRTKEY, VK_C, Command::CopyPath),
        (FALT | FVIRTKEY, VK_P, Command::TogglePreview), (FALT | FSHIFT | FVIRTKEY, VK_P, Command::ToggleDetails),
        (FCONTROL | FVIRTKEY, VK_N, Command::NewWindow),
        (FVIRTKEY, VK_F11, Command::ToggleFullscreen),
        (FVIRTKEY, VK_F6, Command::FocusNext), (FSHIFT | FVIRTKEY, VK_F6, Command::FocusPrevious),
        (FCONTROL | FVIRTKEY, VK_R, Command::Refresh),
        (FCONTROL | FVIRTKEY, VK_OEM_PLUS, Command::ZoomIn),
        (FCONTROL | FVIRTKEY, VK_OEM_MINUS, Command::ZoomOut),
        (FCONTROL | FVIRTKEY, VK_0, Command::ResetZoom),
    ];
    for n in 1..=9u8 {
        table.push((FCONTROL | FVIRTKEY, VIRTUAL_KEY(VK_0.0 + n as u16), Command::SelectTab(n)));
    }
    for n in 1..=8u8 {
        table.push((FCONTROL | FSHIFT | FVIRTKEY, VIRTUAL_KEY(VK_0.0 + n as u16), Command::ViewPreset(n)));
    }
    table.into_iter().map(|(flags, key, c)| ACCEL { fVirt: flags, key: key.0, cmd: c.id() }).collect()
}

unsafe extern "system" fn edit_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, id: usize, parent: usize) -> LRESULT {
    let result = unsafe { edit_field_proc(hwnd, msg, wp, lp, id, parent) };
    // A hollow field still owns the thread's system caret. A focused EDIT
    // creates one in `WM_SETFOCUS`, and the system draws it outside the
    // control's paints — not clipped by the one-pixel window, which only hides
    // the plate — so it shows as a second, blinking bar at the field's origin
    // while `paint_edits` draws the real caret at the text position. Take the
    // caret away again after every message that can bring it back.
    if edits::field_hollow(hwnd) && matches!(msg, WM_SETFOCUS | WM_KILLFOCUS) {
        // Focus also has to reach the window as a posted message: opening the
        // rename editor focuses it from inside an action, when the state is
        // borrowed, and the EDIT's own `EN_SETFOCUS` would be dropped there.
        post(HWND(parent as *mut _), WM_EDIT_FOCUS, (msg == WM_SETFOCUS) as usize, 0);
    }
    if edits::field_hollow(hwnd) && matches!(msg, WM_SETFOCUS | WM_KILLFOCUS | WM_LBUTTONDOWN
        | WM_LBUTTONDBLCLK | WM_CHAR | WM_KEYDOWN | WM_PASTE | WM_CUT | WM_CLEAR | WM_UNDO
        | WM_IME_STARTCOMPOSITION | WM_IME_COMPOSITION | WM_IME_ENDCOMPOSITION)
    {
        unsafe { drop_system_caret(hwnd) };
    }
    result
}

/// Removes the system caret a hollow field would otherwise show on screen.
///
/// `DestroyCaret` only works on the window that owns the caret, so the focused
/// field is the one asked to give it up. Only hollow fields are touched: a
/// classic window keeps its native fields and their carets untouched.
unsafe fn drop_system_caret(hwnd: HWND) {
    let focus = unsafe { GetFocus() };
    if focus.0.is_null() || (focus != hwnd && !edits::field_hollow(focus)) { return; }
    let _ = unsafe { HideCaret(Some(focus)) };
    let _ = unsafe { DestroyCaret() };
}

unsafe extern "system" fn edit_field_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, id: usize, parent: usize) -> LRESULT {
    // A hollow field paints nothing: an EDIT erases its own background without
    // consulting its window region, so an empty region alone still left an
    // opaque plate on screen. The text, caret, selection and IME composition
    // are drawn by `paint_edits`; here the update region is only validated.
    if edits::field_hollow(hwnd) {
        if msg == WM_ERASEBKGND { return LRESULT(1); }
        if msg == WM_PAINT || msg == WM_PRINTCLIENT {
            let mut ps = PAINTSTRUCT::default();
            unsafe { BeginPaint(hwnd, &mut ps); }
            let _ = unsafe { EndPaint(hwnd, &ps) };
            return LRESULT(0);
        }
        // A hollow field puts no pixels on screen, so the only way its text,
        // selection and caret reach the display is a repaint of the window that
        // draws them. Typing, deleting, pasting and moving the caret all land
        // here; without this the field looked dead until Enter committed and
        // the list repainted for another reason.
        if matches!(msg, WM_CHAR | WM_KEYUP | WM_PASTE | WM_CUT | WM_CLEAR | WM_UNDO) {
            let _ = unsafe { InvalidateRect(Some(HWND(parent as *mut _)), None, false) };
        }
    }
    // EDIT focus notifications can arrive while the parent state is borrowed
    // by Shell. Queue the transition directly so reentrancy cannot lose it.
    if msg==WM_KILLFOCUS && id==ID_ADDRESS {post(HWND(parent as *mut _),WM_ACTION,ACTION_END_ADDRESS_EDIT,0);}
    if msg==WM_SETFOCUS && id==ID_SEARCH {post(HWND(parent as *mut _),WM_ACTION,Command::FocusSearch.id() as usize,0);}
    if msg == WM_KEYDOWN && wp.0 == VK_A.0 as usize && unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0
        && unsafe { GetKeyState(VK_MENU.0 as i32) } >= 0 {
        unsafe { SendMessageW(hwnd, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1))); }
        return LRESULT(0);
    }
    if msg == WM_KEYDOWN && [VK_RETURN.0 as usize, VK_ESCAPE.0 as usize, VK_TAB.0 as usize].contains(&wp.0) {
        // Let the IME commit or cancel a composition before handling navigation.
        if edit_composing(hwnd) {return unsafe{DefSubclassProc(hwnd,msg,wp,lp)};}
        let enter = wp.0 == VK_RETURN.0 as usize;
        let action = match (id, wp.0) {
            (_, k) if k == VK_TAB.0 as usize => ACTION_FOCUS_VIEW,
            (ID_SEARCH, _) if enter => ACTION_SEARCH,
            (ID_SEARCH, _) => ACTION_CLOSE_SEARCH,
            (ID_ADDRESS, _) if enter => ACTION_COMMIT_ADDRESS,
            (ID_ADDRESS, _) => ACTION_CANCEL_ADDRESS,
            (_, _) if enter => ACTION_COMMIT_RENAME,
            _ => ACTION_CANCEL_RENAME,
        };
        post(HWND(parent as *mut _), WM_ACTION, action, 0);
        return LRESULT(0);
    }
    // Swallow the beep for Enter/Escape/Tab characters.
    if msg == WM_CHAR && [0x01, 0x0D, 0x1B, 0x09].contains(&wp.0) { return LRESULT(0); }
    if msg == WM_NCDESTROY { unsafe { let _ = RemoveWindowSubclass(hwnd, Some(edit_proc), id); } }
    unsafe { DefSubclassProc(hwnd, msg, wp, lp) }
}

fn edit_composing(hwnd:HWND)->bool{
    use windows::Win32::UI::Input::Ime::{ImmGetContext,ImmReleaseContext,ImmGetCompositionStringW,GCS_COMPSTR};
    let context=unsafe{ImmGetContext(hwnd)};
    if context.0.is_null(){return false;}
    let composing=unsafe{ImmGetCompositionStringW(context,GCS_COMPSTR,None,0)}>0;
    let _=unsafe{ImmReleaseContext(hwnd,context)};composing
}

#[cfg(test)]mod deferred_tests{
    use super::*;
    #[test]
    fn ctrl_a_selects_owned_edit_text_without_changing_it() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyboardState, SetKeyboardState};
        struct OwnedEdit { owner: HWND, keys: Option<[u8; 256]> }
        impl Drop for OwnedEdit {
            fn drop(&mut self) { unsafe {
                if let Some(keys) = &self.keys { let _ = SetKeyboardState(keys); }
                let _ = DestroyWindow(self.owner);
            } }
        }
        unsafe {
            let owner = CreateWindowExW(WS_EX_NOACTIVATE, windows::core::w!("STATIC"), windows::core::w!("text shortcut test"),
                WS_POPUP, 0, 0, 160, 40, None, None, None, None).unwrap();
            let mut owned = OwnedEdit { owner, keys: None };
            let edit = child(owner, "EDIT", "alpha beta", ID_ADDRESS, ES_AUTOHSCROLL as u32, false).unwrap();
            SetWindowSubclass(edit, Some(edit_proc), ID_ADDRESS, owner.0 as usize).ok().unwrap();
            let mut keys = [0u8; 256];
            GetKeyboardState(&mut keys).unwrap();
            owned.keys = Some(keys);
            keys[VK_CONTROL.0 as usize] = 0x80;
            keys[VK_MENU.0 as usize] = 0;
            SetKeyboardState(&keys).unwrap();
            SendMessageW(edit, WM_KEYDOWN, Some(WPARAM(VK_A.0 as usize)), None);
            let selection = SendMessageW(edit, EM_GETSEL, None, None).0 as u32;
            assert_eq!((selection & 0xffff, selection >> 16), (0, 10));
            SendMessageW(edit, WM_CHAR, Some(WPARAM(1)), None);
            let mut text = [0u16; 32];
            let length = GetWindowTextW(edit, &mut text).max(0) as usize;
            assert_eq!(String::from_utf16_lossy(&text[..length]), "alpha beta");
            assert!(!IsWindowVisible(edit).as_bool());
        }
    }
    #[test]fn modal_messages_wait_without_reposting_and_layout_is_coalesced(){
        DEFERRED_MESSAGES.with(|q|q.borrow_mut().clear());
        let h=HWND::default();
        defer_message(h,WM_LAYOUT,WPARAM(0),LPARAM(0));defer_message(h,WM_LAYOUT,WPARAM(0),LPARAM(0));
        defer_message(h,WM_ACTION,WPARAM(10),LPARAM(1));defer_message(h,WM_ACTION,WPARAM(11),LPARAM(2));
        let q=DEFERRED_MESSAGES.with(|q|std::mem::take(&mut *q.borrow_mut()));
        assert_eq!(q.len(),3);assert_eq!(q[1].2.0,10);assert_eq!(q[2].3.0,2);
    }
    /// Two timers on one id share one setting: starting the caret blink stopped
    /// the navigation refresh, and killing that refresh stopped the blink.
    #[test]fn every_timer_uses_its_own_id(){
        let ids=[TIMER_STATUS,TIMER_MESSAGE,TIMER_SEARCH,TIMER_FAST_SEARCH,TIMER_PLACEMENT,
            TIMER_TREE_STATE,TIMER_REVEAL,TIMER_NAV_REFRESH,edits::TIMER_CARET];
        let mut unique=ids.to_vec();unique.sort_unstable();unique.dedup();
        assert_eq!(unique.len(),ids.len(),"a timer id is shared");
    }
}
