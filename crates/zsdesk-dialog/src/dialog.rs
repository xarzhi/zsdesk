//! ZSDesk as the Open dialog.
//!
//! Windows is told (per user, in the registry) that the class of its Open
//! dialog is this module. A program that asks for the dialog then loads this
//! module and talks to an object of ours: every call it makes is recorded and
//! passed on to Windows' own dialog object — taken straight out of comdlg32,
//! whatever the registry says — so that dialog stays set up exactly as the
//! program asked. `Show` asks ZSDesk instead; only a program that put its own
//! controls in the dialog, or one ZSDesk cannot reach, gets the real dialog.
//!
//! Nothing is injected and no native dialog is ever created for the programs
//! this covers: the dialog is ours from the first call.

#![allow(non_snake_case)]

use std::cell::RefCell;
use std::ffi::c_void;

use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_FAIL, E_NOINTERFACE, E_POINTER, ERROR_CANCELLED, HMODULE, HWND, S_FALSE, S_OK,
};
use windows::Win32::System::Com::{BIND_OPTS, CoTaskMemAlloc, CoTaskMemFree, IBindCtx, IClassFactory, IClassFactory_Impl, STGM_CREATE};
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN, GetModuleHandleExW, GetProcAddress, LoadLibraryW,
};
use windows::Win32::System::Ole::{IObjectWithSite, IObjectWithSite_Impl, IOleWindow};
use windows::Win32::System::SystemServices::SFGAO_FILESYSTEM;
use windows::Win32::UI::Shell::Common::{COMDLG_FILTERSPEC, ITEMIDLIST};
use windows::Win32::UI::Shell::*;
use windows::core::{GUID, HRESULT, IUnknown, Interface, IUnknownImpl as _, PCWSTR, PWSTR, Ref, Result, implement, w};

use crate::proto::{Filter, Mode, Request};

/// `CLSID_FileOpenDialog`: the class Windows registers its Open dialog under.
pub const FILE_OPEN_DIALOG: GUID = GUID::from_u128(0xDC1C5A9C_E88A_4DDE_A5A1_60F82A20AEF7);
/// `CLSID_FileSaveDialog`, named here only so a save dialog is recognised and
/// left to Windows: ZSDesk has nothing to say about a name that does not exist.
pub const FILE_SAVE_DIALOG: GUID = GUID::from_u128(0xC0B4E2F3_BA21_4773_8DBA_335EC946EB8B);

type ClassObject = unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT;

/// comdlg32's own `DllGetClassObject`: our registration would otherwise point
/// `CoCreateInstance` back at this module.
fn comdlg32_class_object() -> Result<ClassObject> {
    unsafe {
        let library = LoadLibraryW(w!("comdlg32.dll"))?;
        let function = GetProcAddress(library, windows::core::s!("DllGetClassObject")).ok_or_else(|| windows::core::Error::from(E_FAIL))?;
        Ok(std::mem::transmute::<unsafe extern "system" fn() -> isize, ClassObject>(function))
    }
}

/// Windows' own dialog class, from comdlg32 directly.
fn real_dialog() -> Result<IFileDialog> {
    unsafe {
        let factory = comdlg32_class_object()?;
        let mut object: *mut c_void = std::ptr::null_mut();
        factory(&FILE_OPEN_DIALOG, &IClassFactory::IID, &mut object).ok()?;
        let factory = IClassFactory::from_raw(object);
        factory.CreateInstance::<Option<&IUnknown>, IFileDialog>(None)
    }
}

fn wstr(p: &PCWSTR) -> String {
    if p.is_null() { String::new() } else { unsafe { p.to_string().unwrap_or_default() } }
}

fn co_string(s: &str) -> Result<PWSTR> {
    let wide: Vec<u16> = s.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let p = CoTaskMemAlloc(wide.len() * 2) as *mut u16;
        if p.is_null() { return Err(E_FAIL.into()); }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), p, wide.len());
        Ok(PWSTR(p))
    }
}

fn item_path(item: &IShellItem) -> Option<String> {
    unsafe {
        let p = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let text = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const c_void));
        text
    }
}

/// A shell item for a path. A picked folder or file exists, so the plain parse
/// is enough; the create-mode parse (what a save dialog needs for a name that
/// does not exist yet) is kept as the fallback because some pickers hand back
/// a path whose item the shell will only build that way.
fn item_for(path: &str) -> Result<IShellItem> {
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        if let Ok(item) = SHCreateItemFromParsingName::<PCWSTR, Option<&IBindCtx>, IShellItem>(PCWSTR(wide.as_ptr()), None) {
            return Ok(item);
        }
        if let Ok(context) = windows::Win32::System::Com::CreateBindCtx(0) {
            let options = BIND_OPTS {
                cbStruct: std::mem::size_of::<BIND_OPTS>() as u32,
                grfFlags: 0,
                grfMode: STGM_CREATE.0,
                dwTickCountDeadline: 0,
            };
            if context.SetBindOptions(&options).is_ok() {
                if let Ok(item) = SHCreateItemFromParsingName::<PCWSTR, Option<&IBindCtx>, IShellItem>(PCWSTR(wide.as_ptr()), Some(&context)) {
                    return Ok(item);
                }
            }
        }
        let list = SHSimpleIDListFromPath(PCWSTR(wide.as_ptr()));
        if list.is_null() { return Err(E_FAIL.into()); }
        let result = SHCreateItemFromIDList::<IShellItem>(list);
        CoTaskMemFree(Some(list as *const c_void));
        result
    }
}

/// The picked paths as an item array, each a real file system item.
///
/// A bare ID list would carry no attributes, and an app that asks each item
/// whether it is a file system item before reading its path would read none
/// (Qt 6 does exactly that, as do print drivers).
fn items_for(paths: &[String]) -> Result<IShellItemArray> {
    let mut lists: Vec<*const ITEMIDLIST> = Vec::new();
    let mut owned: Vec<*mut ITEMIDLIST> = Vec::new();
    for path in paths {
        let list = item_for(path).ok().and_then(|item| unsafe { SHGetIDListFromObject(&item) }.ok()).unwrap_or_else(|| {
            let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe { SHSimpleIDListFromPath(PCWSTR(wide.as_ptr())) }
        });
        if !list.is_null() {
            owned.push(list);
            lists.push(list);
        }
    }
    let result = unsafe { SHCreateShellItemArrayFromIDLists(&lists) };
    for list in owned {
        unsafe { CoTaskMemFree(Some(list as *const c_void)) };
    }
    result
}

/// The name of the program this module is loaded into.
fn exe_name() -> String {
    std::env::current_exe().ok().and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())).unwrap_or_default()
}

/// Programs whose Open dialog stays Windows' own: the shell itself (a dialog
/// from it is the desktop's own business), and ZSDesk — asking itself for a
/// dialog would open a picker to answer a picker.
const UNTOUCHED: [&str; 8] = [
    "explorer.exe",
    "zsdesk.exe",
    "zsdesk-app.exe",
    "ShellHost.exe",
    "StartMenuExperienceHost.exe",
    "SearchHost.exe",
    "TextInputHost.exe",
    "ApplicationFrameHost.exe",
];

fn untouched(exe: &str) -> bool { UNTOUCHED.iter().any(|name| exe.eq_ignore_ascii_case(name)) }

/// `ZSDESK_DIALOG_OFF=1` gives every dialog in this program back to Windows,
/// which is how the feature is turned off for one program while it is tested.
fn bypass() -> bool {
    std::env::var("ZSDESK_DIALOG_OFF").ok().is_some_and(|value| {
        let value = value.trim();
        value.eq_ignore_ascii_case("1") || value.eq_ignore_ascii_case("true") || value.eq_ignore_ascii_case("yes") || value.eq_ignore_ascii_case("on")
    })
}

/// Every call the app makes, recorded.
#[derive(Default)]
struct State {
    options: FILEOPENDIALOGOPTIONS,
    title: String,
    ok_label: String,
    filters: Vec<Filter>,
    type_index: u32,
    default_ext: String,
    folder: Option<String>,
    default_folder: Option<String>,
    file_name: String,
    /// The app put its own controls in the dialog: only Windows' dialog can show them.
    customized: bool,
    sinks: Vec<(u32, IFileDialogEvents)>,
    /// Picked in ZSDesk (None: not answered by us, Windows' dialog has it).
    result: Option<Vec<String>>,
    /// While `Show` runs: the window that owns it, which is what the dialog's
    /// window is as far as the app can tell (`IOleWindow`).
    showing_owner: Option<isize>,
}

// Not agile: Windows' dialog answers no to IAgileObject and IMarshal, so a
// program in another apartment gets COM's proxy, exactly as with the real one.
#[implement(IFileOpenDialog, IFileDialog2, IFileDialogCustomize, IOleWindow, IObjectWithSite, Agile = false)]
pub struct Dialog {
    real: IFileDialog,
    st: RefCell<State>,
}

impl Dialog {
    fn new() -> Result<Self> {
        let real = real_dialog()?;
        // The app may add to the options it reads instead of setting them whole.
        let options = unsafe { real.GetOptions() }.unwrap_or_default();
        Ok(Self { real, st: RefCell::new(State { options, ..State::default() }) })
    }

    /// The paths picked, copied out: no borrow of the state outlives this.
    fn picked(&self) -> Option<Vec<String>> { self.st.borrow().result.clone() }

    fn first_picked(&self) -> Option<String> { self.st.borrow().result.as_ref().and_then(|paths| paths.first().cloned()) }

    /// The folder a picked path is in — a picked folder is its own folder.
    fn picked_folder(&self) -> Option<String> {
        let st = self.st.borrow();
        let first = st.result.as_ref()?.first()?.clone();
        if st.options.0 & FOS_PICKFOLDERS.0 != 0 { return Some(first); }
        std::path::Path::new(&first).parent().map(|folder| folder.to_string_lossy().into_owned())
    }

    /// What ZSDesk is asked, from what the app said.
    fn request(&self, owner: HWND) -> Request {
        let st = self.st.borrow();
        let folder_mode = st.options.0 & FOS_PICKFOLDERS.0 != 0;
        let start = st.folder.clone().or_else(|| st.default_folder.clone()).or_else(|| {
            let path = std::path::Path::new(&st.file_name);
            path.parent().filter(|parent| !parent.as_os_str().is_empty()).map(|parent| parent.to_string_lossy().into_owned())
        });
        Request {
            mode: if folder_mode { Mode::Folder } else { Mode::File },
            multi: !folder_mode && st.options.0 & FOS_ALLOWMULTISELECT.0 != 0,
            title: st.title.clone(),
            start,
            file_name: st.file_name.clone(),
            filters: st.filters.clone(),
            owner: owner.0 as i64,
            app: exe_name(),
        }
    }

    fn sinks(&self) -> Vec<IFileDialogEvents> { self.st.borrow().sinks.iter().map(|(_, sink)| sink.clone()).collect() }
}

/// Windows' dialog is told to forget the relays this wrapper gave it before the
/// wrapper goes, so no relay outlives the object it points at.
impl Drop for Dialog {
    fn drop(&mut self) {
        let cookies: Vec<u32> = self.st.get_mut().sinks.drain(..).map(|(cookie, _)| cookie).collect();
        for cookie in cookies {
            let _ = unsafe { self.real.Unadvise(cookie) };
        }
    }
}

/// The interfaces a [`Dialog`] has a table for, with the number of entries.
const TABLES: [(GUID, usize); 6] = [
    (IUnknown::IID, size_of::<windows::core::IInspectable_Vtbl>() / size_of::<usize>()),
    (IFileOpenDialog::IID, size_of::<IFileOpenDialog_Vtbl>() / size_of::<usize>()),
    (IFileDialog2::IID, size_of::<IFileDialog2_Vtbl>() / size_of::<usize>()),
    (IFileDialogCustomize::IID, size_of::<IFileDialogCustomize_Vtbl>() / size_of::<usize>()),
    (IOleWindow::IID, size_of::<windows::Win32::System::Ole::IOleWindow_Vtbl>() / size_of::<usize>()),
    (IObjectWithSite::IID, size_of::<windows::Win32::System::Ole::IObjectWithSite_Vtbl>() / size_of::<usize>()),
];

/// Our copies of the tables, one per original:
/// `[original table, QueryInterface without IInspectable, the rest of the original]`.
static COPIES: std::sync::Mutex<Vec<(usize, usize)>> = std::sync::Mutex::new(Vec::new());

/// QueryInterface of a copied table: no to IInspectable, the original's answer otherwise.
unsafe extern "system" fn query_without_inspectable(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    unsafe {
        if !iid.is_null() && *iid == windows::core::IInspectable::IID {
            if !out.is_null() { *out = std::ptr::null_mut(); }
            return E_NOINTERFACE;
        }
        let table = *(this as *const *const usize);
        let original = *table.sub(1) as *const usize;
        let query: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT = std::mem::transmute(*original);
        query(this, iid, out)
    }
}

/// A new dialog as COM sees it.
///
/// `#[implement]` makes every object an IInspectable and Windows' dialog is not
/// one; .NET's WinRT layer wraps an IInspectable as a WinRT object that then
/// will not cast to IFileOpenDialog. Each table is therefore swapped for a copy
/// that says no to IInspectable.
fn make() -> Result<IUnknown> {
    let unknown: IUnknown = Dialog::new()?.into();
    let mut copies = COPIES.lock().unwrap_or_else(|error| error.into_inner());
    for (iid, length) in TABLES {
        let mut slot = std::ptr::null_mut();
        if unsafe { unknown.query(&iid, &mut slot) }.is_err() || slot.is_null() {
            continue;
        }
        // the reference the query added goes back at once: `unknown` keeps the object alive
        let field = unsafe { IUnknown::from_raw(slot) }.as_raw() as *mut usize;
        let table = unsafe { *field };
        if copies.iter().any(|&(_, copy)| copy == table) {
            continue; // two interfaces of one table
        }
        let copy = match copies.iter().find(|&&(original, _)| original == table) {
            Some(&(_, copy)) => copy,
            None => {
                let mut entries = Vec::with_capacity(length + 1);
                entries.push(table);
                entries.push(query_without_inspectable as *const () as usize);
                entries.extend((1..length).map(|index| unsafe { *(table as *const usize).add(index) }));
                let copy = unsafe { Box::leak(entries.into_boxed_slice()).as_ptr().add(1) } as usize;
                copies.push((table, copy));
                copy
            }
        };
        unsafe { *field = copy };
    }
    Ok(unknown)
}

impl windows::Win32::UI::Shell::IModalWindow_Impl for Dialog_Impl {
    fn Show(&self, owner: HWND) -> Result<()> {
        // A dialog with the app's own controls in it is the app's: ours cannot
        // hold those controls, and losing them would change what the app does.
        if self.st.borrow().customized || bypass() {
            return unsafe { self.real.Show(Some(owner)) };
        }
        let request = self.request(owner);
        let has_owner = !owner.is_invalid();
        self.st.borrow_mut().showing_owner = Some(owner.0 as isize);
        // Windows' dialog tells its event sinks the first folder is in place as
        // it opens; Firefox's input protection refuses a pick that comes before
        // that, so the sinks are told now, before the user is asked.
        {
            let sinks = self.sinks();
            if let Ok(me) = self.to_interface::<IFileOpenDialog>().cast::<IFileDialog>() {
                for sink in &sinks {
                    let _ = unsafe { (Interface::vtable(sink).OnFolderChange)(Interface::as_raw(sink), Interface::as_raw(&me)) };
                }
            }
        }
        let outcome = crate::pick::ask(&request);
        self.st.borrow_mut().showing_owner = None;
        let paths = match outcome {
            crate::pick::Outcome::Picked(paths) => paths,
            crate::pick::Outcome::Cancelled => {
                let _ = has_owner;
                return Err(ERROR_CANCELLED.to_hresult().into());
            }
            // ZSDesk could not be reached: the program gets the dialog it asked
            // for, already set up exactly as it asked.
            crate::pick::Outcome::Unavailable => return unsafe { self.real.Show(Some(owner)) },
        };
        {
            let mut st = self.st.borrow_mut();
            st.file_name = std::path::Path::new(&paths[0]).file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
            st.result = Some(paths.clone());
        }
        let sinks = self.sinks();
        let Ok(me) = self.to_interface::<IFileOpenDialog>().cast::<IFileDialog>() else { return Ok(()) };
        // The folder the pick was made in is told first, as Windows' dialog tells
        // every folder it goes to: Qt 6 keeps its folder from that call alone.
        if let Some(folder) = self.picked_folder()
            .and_then(|folder| item_for(&folder).ok().map(|item| (folder, item)))
        {
            let (_, item) = folder;
            for sink in &sinks {
                let _ = unsafe { (Interface::vtable(sink).OnFolderChanging)(Interface::as_raw(sink), Interface::as_raw(&me), Interface::as_raw(&item)) };
            }
        }
        for sink in sinks {
            let ok = || unsafe { (Interface::vtable(&sink).OnFileOk)(Interface::as_raw(&sink), Interface::as_raw(&me)) };
            let mut result = ok();
            if result == S_FALSE {
                // A guard against a click that comes too soon says no to a pick
                // made within its delay; the window cannot stay open for a
                // second try, so the pick is offered once more after it.
                std::thread::sleep(std::time::Duration::from_millis(700));
                result = ok();
            }
            if result == S_FALSE {
                self.st.borrow_mut().result = None;
                return Err(ERROR_CANCELLED.to_hresult().into());
            }
        }
        Ok(())
    }
}

// A program may ask for the dialog's window while it answers the pick (WPF
// does, for the overwrite question). Windows' dialog object is one; while
// ZSDesk is picking, the window that is "the dialog's" is the app's own.
impl windows::Win32::System::Ole::IOleWindow_Impl for Dialog_Impl {
    fn GetWindow(&self) -> Result<HWND> {
        if let Some(hwnd) = self.st.borrow().showing_owner {
            return Ok(HWND(hwnd as *mut c_void));
        }
        unsafe { self.real.cast::<IOleWindow>()?.GetWindow() }
    }

    fn ContextSensitiveHelp(&self, enter: windows::core::BOOL) -> Result<()> {
        unsafe { self.real.cast::<IOleWindow>()?.ContextSensitiveHelp(enter.as_bool()) }
    }
}

impl IObjectWithSite_Impl for Dialog_Impl {
    fn SetSite(&self, site: Ref<IUnknown>) -> Result<()> {
        unsafe { self.real.cast::<IObjectWithSite>()?.SetSite(site.as_ref()) }
    }

    fn GetSite(&self, iid: *const GUID, out: *mut *mut c_void) -> Result<()> {
        let site = self.real.cast::<IObjectWithSite>()?;
        unsafe { (Interface::vtable(&site).GetSite)(Interface::as_raw(&site), iid, out).ok() }
    }
}

impl IFileDialog2_Impl for Dialog_Impl {
    fn SetCancelButtonLabel(&self, label: &PCWSTR) -> Result<()> {
        unsafe { self.real.cast::<IFileDialog2>()?.SetCancelButtonLabel(*label) }
    }

    fn SetNavigationRoot(&self, item: Ref<IShellItem>) -> Result<()> {
        unsafe { self.real.cast::<IFileDialog2>()?.SetNavigationRoot(item.ok()?) }
    }
}

impl IFileOpenDialog_Impl for Dialog_Impl {
    fn GetResults(&self) -> Result<IShellItemArray> {
        if let Some(paths) = self.picked() {
            return items_for(&paths);
        }
        unsafe { self.real.cast::<IFileOpenDialog>()?.GetResults() }
    }

    fn GetSelectedItems(&self) -> Result<IShellItemArray> {
        if let Some(paths) = self.picked() {
            return items_for(&paths);
        }
        unsafe { self.real.cast::<IFileOpenDialog>()?.GetSelectedItems() }
    }
}

impl IFileDialog_Impl for Dialog_Impl {
    fn SetFileTypes(&self, count: u32, specs: *const COMDLG_FILTERSPEC) -> Result<()> {
        if specs.is_null() { return Err(E_POINTER.into()); }
        let specs = unsafe { std::slice::from_raw_parts(specs, count as usize) };
        self.st.borrow_mut().filters = specs.iter().map(|spec| Filter { name: wstr(&spec.pszName), spec: wstr(&spec.pszSpec) }).collect();
        unsafe { self.real.SetFileTypes(specs) }
    }

    fn SetFileTypeIndex(&self, index: u32) -> Result<()> {
        self.st.borrow_mut().type_index = index;
        unsafe { self.real.SetFileTypeIndex(index) }
    }

    fn GetFileTypeIndex(&self) -> Result<u32> {
        if self.st.borrow().result.is_some() {
            return Ok(self.st.borrow().type_index);
        }
        unsafe { self.real.GetFileTypeIndex() }
    }

    fn Advise(&self, sink: Ref<IFileDialogEvents>) -> Result<u32> {
        let sink = sink.ok()?.clone();
        // Windows' dialog is given a relay: what it tells the sink names this
        // object, the one the app holds and may cast further.
        let me = self.to_interface::<IFileOpenDialog>().cast::<IFileDialog>()?;
        let customize = self.to_interface::<IFileDialogCustomize>();
        let relay: IFileDialogEvents = Relay { app: sink.clone(), me: me.as_raw(), customize: customize.as_raw() }.into();
        let cookie = unsafe { self.real.Advise(&relay)? };
        self.st.borrow_mut().sinks.push((cookie, sink));
        Ok(cookie)
    }

    fn Unadvise(&self, cookie: u32) -> Result<()> {
        self.st.borrow_mut().sinks.retain(|(kept, _)| *kept != cookie);
        unsafe { self.real.Unadvise(cookie) }
    }

    fn SetOptions(&self, options: FILEOPENDIALOGOPTIONS) -> Result<()> {
        self.st.borrow_mut().options = options;
        unsafe { self.real.SetOptions(options) }
    }

    fn GetOptions(&self) -> Result<FILEOPENDIALOGOPTIONS> {
        if self.st.borrow().result.is_some() {
            return Ok(self.st.borrow().options);
        }
        unsafe { self.real.GetOptions() }
    }

    fn SetDefaultFolder(&self, item: Ref<IShellItem>) -> Result<()> {
        let item = item.ok()?;
        self.st.borrow_mut().default_folder = item_path(item);
        unsafe { self.real.SetDefaultFolder(item) }
    }

    fn SetFolder(&self, item: Ref<IShellItem>) -> Result<()> {
        let item = item.ok()?;
        self.st.borrow_mut().folder = item_path(item);
        unsafe { self.real.SetFolder(item) }
    }

    fn GetFolder(&self) -> Result<IShellItem> {
        if let Some(folder) = self.picked_folder() {
            return item_for(&folder);
        }
        unsafe { self.real.GetFolder() }
    }

    fn GetCurrentSelection(&self) -> Result<IShellItem> {
        if let Some(first) = self.first_picked() {
            return item_for(&first);
        }
        unsafe { self.real.GetCurrentSelection() }
    }

    fn SetFileName(&self, name: &PCWSTR) -> Result<()> {
        self.st.borrow_mut().file_name = wstr(name);
        unsafe { self.real.SetFileName(*name) }
    }

    fn GetFileName(&self) -> Result<PWSTR> {
        if self.st.borrow().result.is_some() {
            return co_string(&self.st.borrow().file_name);
        }
        unsafe { self.real.GetFileName() }
    }

    fn SetTitle(&self, title: &PCWSTR) -> Result<()> {
        self.st.borrow_mut().title = wstr(title);
        unsafe { self.real.SetTitle(*title) }
    }

    fn SetOkButtonLabel(&self, text: &PCWSTR) -> Result<()> {
        self.st.borrow_mut().ok_label = wstr(text);
        unsafe { self.real.SetOkButtonLabel(*text) }
    }

    fn SetFileNameLabel(&self, label: &PCWSTR) -> Result<()> { unsafe { self.real.SetFileNameLabel(*label) } }

    fn GetResult(&self) -> Result<IShellItem> {
        if let Some(first) = self.first_picked() {
            let item = item_for(&first);
            // Whether the app gets a file system item: print drivers check it.
            let filesystem = item.as_ref().ok().and_then(|item| unsafe { item.GetAttributes(SFGAO_FILESYSTEM) }.ok())
                .is_some_and(|attributes| attributes.0 & SFGAO_FILESYSTEM.0 != 0);
            crate::log(&format!("GetResult -> {}, file system item: {filesystem}", if item.is_ok() { "ok" } else { "FAILED" }));
            return item;
        }
        unsafe { self.real.GetResult() }
    }

    fn AddPlace(&self, item: Ref<IShellItem>, place: FDAP) -> Result<()> { unsafe { self.real.AddPlace(item.ok()?, place) } }

    fn SetDefaultExtension(&self, extension: &PCWSTR) -> Result<()> {
        self.st.borrow_mut().default_ext = wstr(extension);
        unsafe { self.real.SetDefaultExtension(*extension) }
    }

    fn Close(&self, result: HRESULT) -> Result<()> { unsafe { self.real.Close(result) } }

    fn SetClientGuid(&self, guid: *const GUID) -> Result<()> {
        if guid.is_null() { return Err(E_POINTER.into()); }
        unsafe { self.real.SetClientGuid(guid) }
    }

    fn ClearClientData(&self) -> Result<()> { unsafe { self.real.ClearClientData() } }

    fn SetFilter(&self, filter: Ref<IShellItemFilter>) -> Result<()> { unsafe { self.real.SetFilter(filter.ok()?) } }
}

/// The app's own controls: recorded as "this dialog is the app's" and passed to
/// Windows' dialog, which is the only one that can show them.
impl IFileDialogCustomize_Impl for Dialog_Impl {
    fn EnableOpenDropDown(&self, id: u32) -> Result<()> { self.customized(); unsafe { self.customize()?.EnableOpenDropDown(id) } }
    fn AddMenu(&self, id: u32, label: &PCWSTR) -> Result<()> { self.customized(); unsafe { self.customize()?.AddMenu(id, *label) } }
    fn AddPushButton(&self, id: u32, label: &PCWSTR) -> Result<()> { self.customized(); unsafe { self.customize()?.AddPushButton(id, *label) } }
    fn AddComboBox(&self, id: u32) -> Result<()> { self.customized(); unsafe { self.customize()?.AddComboBox(id) } }
    fn AddRadioButtonList(&self, id: u32) -> Result<()> { self.customized(); unsafe { self.customize()?.AddRadioButtonList(id) } }
    fn AddCheckButton(&self, id: u32, label: &PCWSTR, checked: windows::core::BOOL) -> Result<()> {
        self.customized();
        unsafe { self.customize()?.AddCheckButton(id, *label, checked.as_bool()) }
    }
    fn AddEditBox(&self, id: u32, text: &PCWSTR) -> Result<()> { self.customized(); unsafe { self.customize()?.AddEditBox(id, *text) } }
    fn AddSeparator(&self, id: u32) -> Result<()> { self.customized(); unsafe { self.customize()?.AddSeparator(id) } }
    fn AddText(&self, id: u32, text: &PCWSTR) -> Result<()> { self.customized(); unsafe { self.customize()?.AddText(id, *text) } }
    fn SetControlLabel(&self, id: u32, label: &PCWSTR) -> Result<()> { unsafe { self.customize()?.SetControlLabel(id, *label) } }
    fn GetControlState(&self, id: u32) -> Result<CDCONTROLSTATEF> { unsafe { self.customize()?.GetControlState(id) } }
    fn SetControlState(&self, id: u32, state: CDCONTROLSTATEF) -> Result<()> { unsafe { self.customize()?.SetControlState(id, state) } }
    fn GetEditBoxText(&self, id: u32) -> Result<*mut u16> { unsafe { self.customize()?.GetEditBoxText(id) } }
    fn SetEditBoxText(&self, id: u32, text: &PCWSTR) -> Result<()> { unsafe { self.customize()?.SetEditBoxText(id, *text) } }
    fn GetCheckButtonState(&self, id: u32) -> Result<windows::core::BOOL> { unsafe { self.customize()?.GetCheckButtonState(id) } }
    fn SetCheckButtonState(&self, id: u32, checked: windows::core::BOOL) -> Result<()> { unsafe { self.customize()?.SetCheckButtonState(id, checked.as_bool()) } }
    fn AddControlItem(&self, id: u32, item: u32, label: &PCWSTR) -> Result<()> { unsafe { self.customize()?.AddControlItem(id, item, *label) } }
    fn RemoveControlItem(&self, id: u32, item: u32) -> Result<()> { unsafe { self.customize()?.RemoveControlItem(id, item) } }
    fn RemoveAllControlItems(&self, id: u32) -> Result<()> { unsafe { self.customize()?.RemoveAllControlItems(id) } }
    fn GetControlItemState(&self, id: u32, item: u32) -> Result<CDCONTROLSTATEF> { unsafe { self.customize()?.GetControlItemState(id, item) } }
    fn SetControlItemState(&self, id: u32, item: u32, state: CDCONTROLSTATEF) -> Result<()> { unsafe { self.customize()?.SetControlItemState(id, item, state) } }
    fn GetSelectedControlItem(&self, id: u32) -> Result<u32> { unsafe { self.customize()?.GetSelectedControlItem(id) } }
    fn SetSelectedControlItem(&self, id: u32, item: u32) -> Result<()> { unsafe { self.customize()?.SetSelectedControlItem(id, item) } }
    fn StartVisualGroup(&self, id: u32, label: &PCWSTR) -> Result<()> { unsafe { self.customize()?.StartVisualGroup(id, *label) } }
    fn EndVisualGroup(&self) -> Result<()> { unsafe { self.customize()?.EndVisualGroup() } }
    fn MakeProminent(&self, id: u32) -> Result<()> { unsafe { self.customize()?.MakeProminent(id) } }
    fn SetControlItemText(&self, id: u32, item: u32, label: &PCWSTR) -> Result<()> { unsafe { self.customize()?.SetControlItemText(id, item, *label) } }
}

impl Dialog_Impl {
    fn customized(&self) { self.st.borrow_mut().customized = true; }

    fn customize(&self) -> Result<IFileDialogCustomize> { self.real.cast::<IFileDialogCustomize>() }
}

/// Passes what Windows' dialog says to the app's sink, naming this object
/// rather than the real one: an app that casts the dialog it is given (WPF
/// does, to reach its own controls) must reach ours.
#[implement(IFileDialogEvents, IFileDialogControlEvents)]
struct Relay {
    app: IFileDialogEvents,
    me: *mut c_void,
    customize: *mut c_void,
}

/// An HRESULT as the `Result` of an implemented method, keeping a success code
/// other than S_OK: an OnFileOk that answers S_FALSE refuses the file.
fn pass(result: HRESULT) -> Result<()> {
    if result == S_OK { Ok(()) } else { Err(windows::core::Error::from_hresult(result)) }
}

impl IFileDialogEvents_Impl for Relay_Impl {
    fn OnFileOk(&self, _: Ref<IFileDialog>) -> Result<()> {
        pass(unsafe { (Interface::vtable(&self.app).OnFileOk)(Interface::as_raw(&self.app), self.me) })
    }

    fn OnFolderChanging(&self, _: Ref<IFileDialog>, folder: Ref<IShellItem>) -> Result<()> {
        let folder = folder.as_ref().map_or(std::ptr::null_mut(), Interface::as_raw);
        pass(unsafe { (Interface::vtable(&self.app).OnFolderChanging)(Interface::as_raw(&self.app), self.me, folder) })
    }

    fn OnFolderChange(&self, _: Ref<IFileDialog>) -> Result<()> {
        pass(unsafe { (Interface::vtable(&self.app).OnFolderChange)(Interface::as_raw(&self.app), self.me) })
    }

    fn OnSelectionChange(&self, _: Ref<IFileDialog>) -> Result<()> {
        pass(unsafe { (Interface::vtable(&self.app).OnSelectionChange)(Interface::as_raw(&self.app), self.me) })
    }

    fn OnShareViolation(&self, _: Ref<IFileDialog>, item: Ref<IShellItem>) -> Result<FDE_SHAREVIOLATION_RESPONSE> {
        let item = item.as_ref().map_or(std::ptr::null_mut(), Interface::as_raw);
        let mut answer = FDE_SHAREVIOLATION_RESPONSE::default();
        pass(unsafe { (Interface::vtable(&self.app).OnShareViolation)(Interface::as_raw(&self.app), self.me, item, &mut answer) }).map(|_| answer)
    }

    fn OnTypeChange(&self, _: Ref<IFileDialog>) -> Result<()> {
        pass(unsafe { (Interface::vtable(&self.app).OnTypeChange)(Interface::as_raw(&self.app), self.me) })
    }

    fn OnOverwrite(&self, _: Ref<IFileDialog>, item: Ref<IShellItem>) -> Result<FDE_OVERWRITE_RESPONSE> {
        let item = item.as_ref().map_or(std::ptr::null_mut(), Interface::as_raw);
        let mut answer = FDE_OVERWRITE_RESPONSE::default();
        pass(unsafe { (Interface::vtable(&self.app).OnOverwrite)(Interface::as_raw(&self.app), self.me, item, &mut answer) }).map(|_| answer)
    }
}

impl IFileDialogControlEvents_Impl for Relay_Impl {
    fn OnItemSelected(&self, _: Ref<IFileDialogCustomize>, id: u32, item: u32) -> Result<()> {
        let events: IFileDialogControlEvents = self.app.cast().map_err(|_| windows::core::Error::from(windows::Win32::Foundation::E_NOTIMPL))?;
        pass(unsafe { (Interface::vtable(&events).OnItemSelected)(Interface::as_raw(&events), self.customize, id, item) })
    }

    fn OnButtonClicked(&self, _: Ref<IFileDialogCustomize>, id: u32) -> Result<()> {
        let events: IFileDialogControlEvents = self.app.cast().map_err(|_| windows::core::Error::from(windows::Win32::Foundation::E_NOTIMPL))?;
        pass(unsafe { (Interface::vtable(&events).OnButtonClicked)(Interface::as_raw(&events), self.customize, id) })
    }

    fn OnCheckButtonToggled(&self, _: Ref<IFileDialogCustomize>, id: u32, checked: windows::core::BOOL) -> Result<()> {
        let events: IFileDialogControlEvents = self.app.cast().map_err(|_| windows::core::Error::from(windows::Win32::Foundation::E_NOTIMPL))?;
        pass(unsafe { (Interface::vtable(&events).OnCheckButtonToggled)(Interface::as_raw(&events), self.customize, id, checked) })
    }

    fn OnControlActivating(&self, _: Ref<IFileDialogCustomize>, id: u32) -> Result<()> {
        let events: IFileDialogControlEvents = self.app.cast().map_err(|_| windows::core::Error::from(windows::Win32::Foundation::E_NOTIMPL))?;
        pass(unsafe { (Interface::vtable(&events).OnControlActivating)(Interface::as_raw(&events), self.customize, id) })
    }
}

#[implement(IClassFactory)]
struct Factory;

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(&self, outer: Ref<IUnknown>, iid: *const GUID, object: *mut *mut c_void) -> Result<()> {
        if object.is_null() || iid.is_null() { return Err(E_POINTER.into()); }
        unsafe { *object = std::ptr::null_mut() };
        if outer.is_some() { return Err(CLASS_E_NOAGGREGATION.into()); }
        let unknown = make()?;
        unsafe { unknown.query(iid, object) }.ok()
    }

    fn LockServer(&self, _: windows::core::BOOL) -> Result<()> { Ok(()) }
}

/// COM entry point: the Open dialog class.
///
/// # Safety
/// Called by COM with valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllGetClassObject(class: *const GUID, interface: *const GUID, out: *mut *mut c_void) -> HRESULT {
    if class.is_null() || interface.is_null() || out.is_null() { return E_POINTER; }
    pin();
    unsafe { *out = std::ptr::null_mut() };
    let save = match unsafe { *class } {
        c if c == FILE_SAVE_DIALOG => true,
        c if c == FILE_OPEN_DIALOG => false,
        _ => return CLASS_E_CLASSNOTAVAILABLE,
    };
    // A save dialog, the shell's own, or this program's own: Windows' class.
    if save || bypass() || untouched(&exe_name()) {
        return match comdlg32_class_object() {
            Ok(factory) => unsafe { factory(class, interface, out) },
            Err(error) => error.code(),
        };
    }
    let factory: IClassFactory = Factory.into();
    unsafe { factory.query(interface, out) }
}

/// Keeps this module mapped for the life of the program.
///
/// A program may release its dialog object after it has shut COM down; COM then
/// unloads the server while a table of ours is still in the program's hands,
/// and the last Release jumps into freed code. Pinned, that last call lands in
/// code that is still there and simply returns.
fn pin() {
    static PINNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if PINNED.swap(true, std::sync::atomic::Ordering::Relaxed) { return; }
    let mut module = HMODULE::default();
    let _ = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
            PCWSTR(DllGetClassObject as *const () as *const u16),
            &mut module,
        )
    };
}

/// Kept loaded: a program may still hold objects, and loading is cheap.
#[unsafe(no_mangle)]
pub extern "system" fn DllCanUnloadNow() -> HRESULT { S_FALSE }

