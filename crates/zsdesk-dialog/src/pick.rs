//! From inside the asking program: hand the request to a ZSDesk window and
//! wait for its answer.
//!
//! The window is a separate process, so an answer cannot be waited for as a
//! process exit: it is written to a file the window fills in, and its opening
//! is announced by a marker. Without the marker, silence would mean two
//! different things — a window still being browsed, and one that never came
//! up — and a program that never came up must get its own dialog back instead
//! of being held for half an hour.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use crate::proto::{Answer, Request};

/// How long the window may take to appear (a cold start is well under a second).
const READY: Duration = Duration::from_secs(20);
/// Far past any real browsing session; it only bounds a request nobody will answer.
const BUDGET: Duration = Duration::from_secs(30 * 60);
const POLL: Duration = Duration::from_millis(80);

static SEQUENCE: AtomicU32 = AtomicU32::new(0);

/// What came of asking.
pub enum Outcome {
    /// The user chose these paths.
    Picked(Vec<String>),
    /// The user closed the window without choosing.
    Cancelled,
    /// No window: this program gets its own dialog back.
    Unavailable,
}

/// The program next to this module, which is the one that shows the window.
fn exe() -> Option<PathBuf> {
    let dir = module_dir()?;
    // The installed name, and the one a build tree hands out.
    ["ZSDesk.exe", "zsdesk-app.exe"].iter().map(|name| dir.join(name)).find(|path| path.is_file())
}

/// The folder this module was loaded from.
fn module_dir() -> Option<PathBuf> {
    use std::ffi::c_void;
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW, GetModuleHandleExW,
    };
    use windows::core::PCWSTR;
    unsafe {
        let mut module = HMODULE::default();
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(module_dir as *const c_void as *const u16),
            &mut module,
        )
        .ok()?;
        let mut buffer = vec![0u16; 32768];
        let length = GetModuleFileNameW(Some(module), &mut buffer) as usize;
        if length == 0 { return None; }
        PathBuf::from(String::from_utf16_lossy(&buffer[..length])).parent().map(Path::to_path_buf)
    }
}

/// Asks ZSDesk for an answer to `request`.
pub fn ask(request: &Request) -> Outcome {
    let Some(exe) = exe() else { return Outcome::Unavailable };
    let stem = format!("zsdesk-pick-{}-{}", std::process::id(), SEQUENCE.fetch_add(1, Ordering::Relaxed));
    let result = std::env::temp_dir().join(format!("{stem}.json"));
    let asked = std::env::temp_dir().join(format!("{stem}.request.json"));
    let ready = result.with_extension("ready");
    let _ = std::fs::remove_file(&result);
    let _ = std::fs::remove_file(&ready);
    if std::fs::write(&asked, match serde_json::to_vec(request) { Ok(bytes) => bytes, Err(_) => return Outcome::Unavailable }).is_err() {
        return Outcome::Unavailable;
    }

    let mut command = std::process::Command::new(&exe);
    command.arg("--pick").arg(&result).arg("--pick-request").arg(&asked);
    if let Some(start) = &request.start {
        if !start.is_empty() { command.arg(start); }
    }
    if command.spawn().is_err() {
        let _ = std::fs::remove_file(&asked);
        return Outcome::Unavailable;
    }

    if !wait_for(&ready, READY) {
        // No window came up: the program keeps its own dialog rather than
        // being left with nothing.
        let _ = std::fs::remove_file(&asked);
        let _ = std::fs::remove_file(&result);
        let _ = std::fs::remove_file(&ready);
        return Outcome::Unavailable;
    }
    let answer = wait_for(&result, BUDGET).then(|| std::fs::read(&result).ok()).flatten();
    let outcome = match answer.and_then(|bytes| serde_json::from_slice::<Answer>(&bytes).ok()) {
        Some(answer) if answer.picked() => Outcome::Picked(answer.paths),
        // An answer that says nothing is a cancel, exactly as the window's own
        // "cancel" and its close button both mean it.
        Some(_) => Outcome::Cancelled,
        None => Outcome::Unavailable,
    };
    let _ = std::fs::remove_file(&asked);
    let _ = std::fs::remove_file(&result);
    let _ = std::fs::remove_file(&ready);
    outcome
}

/// True as soon as `path` exists, false once `limit` passes.
fn wait_for(path: &Path, limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if path.exists() { return true; }
        std::thread::sleep(POLL);
    }
    path.exists()
}
