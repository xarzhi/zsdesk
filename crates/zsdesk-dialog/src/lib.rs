//! ZSDesk as the Open dialog: the module Windows loads for programs that ask
//! for one, and the registry entry that makes it load.
//!
//! How this works, and why it is done this way: programs do not create the
//! Open dialog themselves — they ask Windows for the class
//! `CLSID_FileOpenDialog` and talk to the object it hands back. Registering
//! this module as that class (per user, no administrator) means the object the
//! program gets is ours from the first call, so no native dialog is ever
//! created, not even for a moment. Because the registration is per user,
//! programs run as administrator do not read it and keep Windows' dialog, and
//! so do 32-bit programs (nothing is registered for them).

use std::path::PathBuf;

pub mod proto;

#[cfg(windows)]
mod dialog;
#[cfg(windows)]
mod pick;

#[cfg(windows)]
pub use dialog::{DllCanUnloadNow, DllGetClassObject, FILE_OPEN_DIALOG, FILE_SAVE_DIALOG};

/// One line to `%LOCALAPPDATA%\ZSDesk\dialog.log` (kept under 256 KB): which
/// program asked, whether ZSDesk answered, and how it read the result. The
/// module lives inside other programs, where nothing can be inspected.
pub(crate) fn log(line: &str) {
    use std::io::Write;
    let Some(base) = std::env::var_os("LOCALAPPDATA") else { return };
    let dir = PathBuf::from(base).join("ZSDesk");
    let path = dir.join("dialog.log");
    if std::fs::metadata(&path).is_ok_and(|meta| meta.len() > 256 << 10) {
        let _ = std::fs::remove_file(&path);
    }
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let program = std::env::current_exe().ok().and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())).unwrap_or_default();
        let _ = writeln!(file, "{}[{}] {}", program, std::process::id(), line);
    }
}

/// The registry entry: `HKCU\Software\Classes\CLSID\<Open dialog>\InprocServer32`.
#[cfg(windows)]
pub mod reg {
    use std::path::Path;
    use std::path::PathBuf;

    use windows::Win32::Foundation::WIN32_ERROR;
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegOpenKeyExW,
        RegQueryValueExW, RegSetValueExW,
    };
    use windows::core::{PCWSTR, w};

    use super::FILE_OPEN_DIALOG;

    /// What the module is called, whatever its version.
    pub const DLL_PREFIX: &str = "zsdesk_dialog";
    const CLSID_KEY: &str = r"Software\Classes\CLSID\{DC1C5A9C-E88A-4dde-A5A1-60F82A20AEF7}";

    fn server_key() -> String { format!(r"{CLSID_KEY}\InprocServer32") }

    fn wide(text: &str) -> Vec<u16> { text.encode_utf16().chain(std::iter::once(0)).collect() }

    fn open(path: &str, access: u32) -> Option<HKEY> {
        unsafe {
            let mut key = HKEY::default();
            let name = wide(path);
            let ok = RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(name.as_ptr()), Some(0), windows::Win32::System::Registry::REG_SAM_FLAGS(access), &mut key);
            (ok == WIN32_ERROR(0)).then_some(key)
        }
    }

    fn close(key: HKEY) { unsafe { let _ = RegCloseKey(key); } }

    /// The DLL the class is registered with now, whoever registered it.
    pub fn registered() -> Option<String> {
        let key = open(&server_key(), KEY_READ.0)?;
        let mut size = 0u32;
        let mut kind = REG_SZ;
        let found = unsafe { RegQueryValueExW(key, None, None, Some(&mut kind), None, Some(&mut size)) };
        if found != WIN32_ERROR(0) || size == 0 {
            close(key);
            return None;
        }
        let mut bytes = vec![0u8; size as usize];
        let found = unsafe { RegQueryValueExW(key, None, None, Some(&mut kind), Some(bytes.as_mut_ptr()), Some(&mut size)) };
        close(key);
        if found != WIN32_ERROR(0) { return None; }
        let units: Vec<u16> = bytes.chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect();
        let text = String::from_utf16_lossy(&units);
        let text = text.trim_end_matches('\0').to_string();
        (!text.is_empty()).then_some(text)
    }

    /// Whether the registration points at a module of ours (working or not).
    pub fn any_ours() -> bool { registered().is_some_and(|path| ours(&path)) }

    fn ours(path: &str) -> bool {
        Path::new(path).file_name().map(|name| name.to_string_lossy().to_lowercase()).is_some_and(|name| name.starts_with(DLL_PREFIX))
    }

    /// Whether ZSDesk's Open dialog is in place.
    pub fn is_enabled() -> bool { any_ours() }

    /// Points the class at `dll`.
    pub fn enable(dll: &Path) -> bool {
        if !dll.is_file() { return false; }
        let Some(text) = dll.to_str() else { return false };
        let key = match unsafe {
            let mut key = HKEY::default();
            let name = wide(&server_key());
            let created = RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(name.as_ptr()),
                Some(0),
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                None,
                &mut key,
                None,
            );
            (created == WIN32_ERROR(0)).then_some(key)
        } {
            Some(key) => key,
            None => return false,
        };
        let value = wide(text);
        let path = unsafe { RegSetValueExW(key, None, Some(0), REG_SZ, Some(std::slice::from_raw_parts(value.as_ptr() as *const u8, value.len() * 2))) };
        let model = wide("Apartment");
        let threading = unsafe {
            RegSetValueExW(key, w!("ThreadingModel"), Some(0), REG_SZ, Some(std::slice::from_raw_parts(model.as_ptr() as *const u8, model.len() * 2)))
        };
        close(key);
        path == WIN32_ERROR(0) && threading == WIN32_ERROR(0)
    }

    /// Removes the registration (Windows' own dialog comes back). Someone
    /// else's registration stays.
    pub fn disable() -> bool {
        if !any_ours() { return false; }
        let name = wide(CLSID_KEY);
        unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(name.as_ptr())) == WIN32_ERROR(0) }
    }

    /// Removes a registration of ours whose module is gone: on it every
    /// program's Open dialog fails, and some crash. Called at start, so a
    /// half-removed install heals itself.
    pub fn drop_dangling() -> bool {
        let gone = registered().is_some_and(|path| ours(&path) && !Path::new(&path).is_file());
        gone && disable()
    }

    /// While enabled: points the registration at `dll` when it points anywhere
    /// else (a newer build, a new install). A module that is gone is pointed
    /// back at this one, so the feature never leaves programs without a dialog.
    pub fn heal(dll: &Path) -> bool {
        let Some(current) = registered() else { return false };
        if current.eq_ignore_ascii_case(&dll.to_string_lossy()) { return false; }
        let moved = !Path::new(&current).is_file();
        (moved || ours(&current)) && enable(dll)
    }

    /// The module beside `exe`: the newest `zsdesk_dialog*.dll`, so an install
    /// that left an older one in place still points at the current build.
    pub fn module_beside(exe: &Path) -> Option<PathBuf> {
        let folder = exe.parent()?;
        let mut best: Option<(u64, PathBuf)> = None;
        for entry in std::fs::read_dir(folder).ok()?.flatten() {
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if !name.starts_with(DLL_PREFIX) || !name.ends_with(".dll") { continue; }
            // The version in the name decides; two files of one version fall
            // back to whichever was written last.
            let stamp = std::fs::metadata(entry.path()).and_then(|meta| meta.modified()).ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|age| age.as_secs()).unwrap_or(0);
            if best.as_ref().is_none_or(|(seen, _)| stamp >= *seen) { best = Some((stamp, entry.path())); }
        }
        best.map(|(_, path)| path)
    }

    /// Removes modules this build no longer ships: the old injected hook, and
    /// dialog modules of earlier versions.
    ///
    /// Deliberately done here and not by the installer. Another program holds
    /// the module it loaded (that is what makes the feature work), and a delete
    /// that fails during setup stops the whole upgrade with "file in use".
    /// Here a module that cannot go is simply tried again at the next start.
    pub fn purge_stale(exe: &Path) -> usize {
        let Some(folder) = exe.parent() else { return 0 };
        let keep = module_beside(exe);
        let Ok(entries) = std::fs::read_dir(folder) else { return 0 };
        let mut removed = 0;
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if !name.ends_with(".dll") { continue; }
            if !name.starts_with(DLL_PREFIX) && !name.starts_with("zsdesk_hook") { continue; }
            if keep.as_ref().is_some_and(|kept| *kept == entry.path()) { continue; }
            if std::fs::remove_file(entry.path()).is_ok() { removed += 1; }
        }
        removed
    }

    /// The whole job at start: no dangling entry, the entry pointing at the
    /// module that ships with this build, and no modules of older builds left
    /// in the folder.
    pub fn maintain(exe: &Path) {
        if drop_dangling() {
            purge_stale(exe);
            return;
        }
        if is_enabled() {
            if let Some(module) = module_beside(exe) { heal(&module); }
        }
        purge_stale(exe);
    }

    const _: () = { let _ = FILE_OPEN_DIALOG; };
}
