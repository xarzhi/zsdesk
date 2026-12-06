//! The registry entry that gives other programs' Open dialog to ZSDesk.
//!
//! Programs ask Windows for the dialog instead of creating one, so pointing
//! that class at our module means no native dialog is ever created — not even
//! for a moment. The entry is per user (no administrator), which is also why
//! programs run as administrator keep Windows' dialog: they do not read it.

use std::path::PathBuf;

/// Where "the user asked for Windows' dialog" is recorded, so a later start
/// does not turn the feature back on behind their back.
fn off_marker() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|base| PathBuf::from(base).join("ZSDesk").join("dialog-off"))
}

/// Turns the feature on the first time, and keeps the entry pointing at the
/// module this build ships. Runs at every start that opens a window.
pub fn maintain() {
    let Ok(exe) = std::env::current_exe() else { return };
    if off_marker().is_some_and(|path| path.exists()) {
        // A marker that outlived an uninstall would leave every program with a
        // broken dialog, so an entry of ours still goes.
        if zsdesk_dialog::reg::any_ours() { zsdesk_dialog::reg::disable(); }
    } else if zsdesk_dialog::reg::is_enabled() {
        zsdesk_dialog::reg::maintain(&exe);
        return;
    } else if let Some(module) = zsdesk_dialog::reg::module_beside(&exe) {
        zsdesk_dialog::reg::enable(&module);
    }
    zsdesk_dialog::reg::purge_stale(&exe);
}

/// `--dialog-unregister`: Windows' own dialog comes back, and stays back.
pub fn disable() -> bool {
    if let Some(marker) = off_marker() {
        if let Some(folder) = marker.parent() { let _ = std::fs::create_dir_all(folder); }
        let _ = std::fs::write(&marker, b"1");
    }
    zsdesk_dialog::reg::disable()
}

/// `--dialog-register`: turns the feature back on after `--dialog-unregister`.
/// Without this the only way back is knowing that a marker file has to go.
pub fn enable() -> bool {
    if let Some(marker) = off_marker() { let _ = std::fs::remove_file(marker); }
    let Ok(exe) = std::env::current_exe() else { return false };
    let Some(module) = zsdesk_dialog::reg::module_beside(&exe) else { return false };
    zsdesk_dialog::reg::enable(&module)
}
