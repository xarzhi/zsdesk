//! Asks for a file through the modern COM dialog, the way browsers, editors
//! and anything built on a current toolkit do.
use windows::core::*;
use windows::Win32::System::Com::*;
use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH};

fn main() {
    let out = std::env::temp_dir().join("zsdesk-com-out.txt");
    let _ = std::fs::write(&out, format!("pid {}\n", std::process::id()));
    std::thread::sleep(std::time::Duration::from_secs(3));
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dialog: IFileOpenDialog = match CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL) {
            Ok(dialog) => dialog,
            Err(error) => { let _ = std::fs::write(&out, format!("create failed: {error}\n")); return; }
        };
        let shown = dialog.Show(None);
        let mut text = format!("shown={}\n", shown.is_ok());
        if shown.is_ok() {
            match dialog.GetResult() {
                Ok(item) => {
                    match item.GetDisplayName(SIGDN_FILESYSPATH) {
                        Ok(name) => text.push_str(&format!("path={}\n", name.to_string().unwrap_or_default())),
                        Err(error) => text.push_str(&format!("name failed: {error}\n")),
                    }
                }
                Err(error) => text.push_str(&format!("result failed: {error}\n")),
            }
        }
        let _ = std::fs::write(&out, &text);
        let _ = CoUninitialize();
    }
    std::thread::sleep(std::time::Duration::from_secs(3));
}
