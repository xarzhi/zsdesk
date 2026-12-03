//! Shortcuts wear their target's icon, not their own.
//!
//! `SHGetFileInfo` answers a `.lnk` with the generic page glyph: the picture
//! Explorer shows lives in the target, or in the icon file an installer
//! recorded inside the link. Both have to be read out of the link itself.

use std::{
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
};

use windows::{
    core::{Interface, PCWSTR},
    Win32::{
        Storage::FileSystem::WIN32_FIND_DATAW,
        System::Com::{CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER, STGM_READ},
        UI::Shell::{IShellLinkW, ShellLink, SLGP_RAWPATH},
    },
};

/// Room for a long path plus its terminator.
const BUFFER_CHARS: usize = 1024;

/// True for the one extension whose icon the Shell refuses to resolve.
pub fn is_shortcut(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("lnk"))
}

/// Path whose icon the link shows: the icon file recorded inside the link
/// first (that is the picture the user picked), the target second.
pub fn icon_source(path: &Path) -> Option<PathBuf> {
    let link = open(path)?;

    let mut icon = [0u16; BUFFER_CHARS];
    let mut index = 0i32;
    if unsafe { link.GetIconLocation(&mut icon, &mut index) }.is_ok() {
        if let Some(file) = text(&icon) {
            let candidate = PathBuf::from(expand(&file));
            if candidate.is_file() { return Some(candidate); }
        }
    }

    let mut target = [0u16; BUFFER_CHARS];
    let mut data = WIN32_FIND_DATAW::default();
    if unsafe { link.GetPath(&mut target, &mut data, SLGP_RAWPATH.0 as u32) }.is_ok() {
        if let Some(file) = text(&target) {
            let candidate = PathBuf::from(expand(&file));
            if candidate.exists() { return Some(candidate); }
        }
    }
    None
}

fn open(path: &Path) -> Option<IShellLinkW> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let link: IShellLinkW = unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }.ok()?;
    let file: IPersistFile = link.cast().ok()?;
    unsafe { file.Load(PCWSTR(wide.as_ptr()), STGM_READ) }.ok()?;
    Some(link)
}

fn text(buffer: &[u16]) -> Option<String> {
    let length = buffer.iter().position(|&unit| unit == 0).unwrap_or(buffer.len());
    (length > 0).then(|| String::from_utf16_lossy(&buffer[..length]))
}

/// `%SystemRoot%\system32\shell32.dll` is how installers write icon paths.
fn expand(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find('%') else {
            out.push_str(&rest[start..]);
            return out;
        };
        match std::env::var(&after[..end]) {
            Ok(value) => out.push_str(&value),
            Err(_) => {
                out.push('%');
                out.push_str(&after[..end]);
                out.push('%');
            }
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_links_are_resolved() {
        assert!(is_shortcut(Path::new(r"C:\Users\me\Desktop\ZSDesk.lnk")));
        assert!(is_shortcut(Path::new(r"C:\Users\me\Desktop\ZSDesk.LNK")));
        assert!(!is_shortcut(Path::new(r"C:\Users\me\Desktop\ZSDesk.exe")));
        assert!(!is_shortcut(Path::new(r"C:\Users\me\Desktop\notes.txt")));
    }

    #[test]
    fn environment_variables_are_expanded() {
        assert_eq!(expand(r"C:\plain\icon.ico"), r"C:\plain\icon.ico");
        assert_eq!(expand("%SystemRoot%\\system32\\shell32.dll"), format!(r"{}\system32\shell32.dll",
            std::env::var("SystemRoot").unwrap()));
        // An unknown variable stays literal instead of vanishing.
        assert_eq!(expand("%NOT_A_REAL_VARIABLE%\\x.ico"), "%NOT_A_REAL_VARIABLE%\\x.ico");
        assert_eq!(expand("%unterminated"), "%unterminated");
    }
}
