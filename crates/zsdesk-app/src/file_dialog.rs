//! Replace other programs' file dialogs with ZSDesk.
//!
//! A file dialog belongs to the program that opened it, and Windows offers no
//! supported way to hand it to someone else. But a dialog is a window: it can
//! be taken off the screen the instant it appears while its own modal loop
//! keeps running untouched. ZSDesk's picker then answers it — the chosen path
//! is typed into the hidden dialog and its own accept button is pressed — so
//! the caller still receives the answer from the dialog it created. Nothing is
//! injected into the other process, and the native dialog never paints.
use std::{collections::HashMap, path::{Path, PathBuf}, sync::{Arc, Mutex, atomic::{AtomicBool, AtomicIsize, Ordering}}, thread, time::{Duration, Instant}};
use windows::{core::{w, PCWSTR}, Win32::{Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, WPARAM}, System::{Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED}, LibraryLoader::GetModuleHandleW, Threading::CreateMutexW},
    UI::{Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK},
        WindowsAndMessaging::*}}};
use zsdesk_windows::file_dialog;

const CLASS: PCWSTR = w!("ZSDesk.DialogOfferHost");
/// Held by a live background watcher, so window processes do not start another.
const WATCH_MARKER: PCWSTR = w!("Local\\ZSDesk.DialogWatcher");
const WM_EARLY: u32 = WM_APP + 130;
const WM_CHECK: u32 = WM_APP + 131;
const WM_GONE: u32 = WM_APP + 132;
const WM_RELEASE: u32 = WM_APP + 133;
const TIMER_SWEEP: usize = 0x0d1a;
/// How long a picker may stay open before its answer is no longer wanted.
const PICK_BUDGET: Duration = Duration::from_secs(900);
/// How long the picker gets to put its window up before the dialog is given
/// back. A window that never appears is not an answer.
const PICK_START: Duration = Duration::from_secs(20);
/// A dialog that is created but never shown must not stay cloaked.
const EARLY_GRACE: Duration = Duration::from_secs(3);

static HOST: AtomicIsize = AtomicIsize::new(0);
/// Dialogs with a picker already open, so a second one cannot start.
static PICKING: Mutex<Vec<isize>> = Mutex::new(Vec::new());

struct Host {
    profile: PathBuf,
    hwnd: HWND,
    /// Dialogs taken off the screen and answered by a picker.
    masked: HashMap<isize, Instant>,
    /// `#32770` windows cloaked at creation, before they could be classified.
    early: HashMap<isize, Instant>,
    /// Windows this host took off screen itself, to be shown again if they turn
    /// out not to be dialogs the picker answers.
    hidden: HashMap<isize, Instant>,
}

impl Host {
    /// A window was created. Cloaking here is what keeps the native dialog
    /// from painting even once: DWM stops compositing it before it is shown.
    fn early(&mut self, window: HWND) {
        let key = window.0 as isize;
        if self.masked.contains_key(&key) || self.early.contains_key(&key) { return; }
        cloak(window, 1);
        self.early.insert(key, Instant::now());
    }

    /// A window was shown: decide whether it is a file dialog worth replacing.
    fn check(&mut self, dialog: HWND) {
        let key = dialog.0 as isize;
        if self.masked.contains_key(&key) { return; }
        if !file_dialog::is_file_dialog(dialog) {
            self.release(key);
            return;
        }
        // A save dialog asks for a name that does not exist yet; the browser
        // has nothing to show for it, so it keeps its own dialog. Judging that
        // reads only the title, so it is cheap enough to run before hiding —
        // and it keeps a save dialog from flickering when it is not ours.
        if !file_dialog::opens_file(dialog) {
            offer_trace("kept: reads as a save dialog");
            self.release(key);
            return;
        }
        // Off screen before anything slow. Reading the folder the dialog shows
        // goes through UI Automation and takes long enough for the native
        // dialog to be seen; the skip-a-frame measure has to come first.
        //
        // Hidden whether or not it was cloaked at creation: a missed create
        // event means this window is on screen right now, and the cloak alone
        // would only take it away after the reads below.
        if self.hidden.insert(key, Instant::now()).is_none() {
            unsafe { let _ = ShowWindow(dialog, SW_HIDE); }
            offer_trace("hidden");
        }
        // The folder is only in the automation tree, which exists while the
        // window is shown. A cloaked window is shown without ever being
        // composited, so this read costs no visible frame.
        file_dialog::expose(dialog);
        let hint = file_dialog::folder_hint(dialog);
        // Taken out of sight first: the picker takes a moment to start, and the
        // dialog must not be usable in between.
        file_dialog::mask(dialog);
        self.early.remove(&key);
        self.masked.insert(key, Instant::now());
        offer_trace(&format!("picker for {}", hint.as_ref().map(|path| path.display().to_string()).unwrap_or_default()));
        open_picker(dialog, &self.profile, hint);
    }

    /// Gives a cloaked window back to its owner.
    fn release(&mut self, key: isize) {
        let hidden = self.hidden.remove(&key).is_some();
        let cloaked = self.early.remove(&key).is_some();
        // A window this host hid has to come back even when it was never
        // cloaked at creation — otherwise a missed create event leaves the
        // owner with an invisible dialog it can never answer.
        if cloaked || hidden {
            let window = HWND(key as *mut _);
            if unsafe { IsWindow(Some(window)) }.as_bool() {
                cloak(window, 0);
                if hidden { unsafe { let _ = ShowWindow(window, SW_SHOWNOACTIVATE); } }
            }
        }
    }

    fn gone(&mut self, key: isize) {
        self.early.remove(&key);
        self.masked.remove(&key);
        self.hidden.remove(&key);
        if let Ok(mut picking) = PICKING.lock() { picking.retain(|item| *item != key); }
    }

    /// Restores every dialog this host hid: called when the watcher stops.
    fn release_all(&mut self) {
        for (key, _) in self.masked.drain() {
            let window = HWND(key as *mut _);
            if unsafe { IsWindow(Some(window)) }.as_bool() { file_dialog::unmask(window); }
        }
        // Hidden windows come back whether or not they were cloaked: a missed
        // create event leaves an entry in this map alone, and the owner would
        // otherwise be left with a dialog it cannot see or answer.
        let escaped: Vec<isize> = self.early.drain().map(|(key, _)| key).collect();
        for key in escaped.iter().chain(self.hidden.keys()) {
            let window = HWND(*key as *mut _);
            if unsafe { IsWindow(Some(window)) }.as_bool() {
                cloak(window, 0);
                unsafe { let _ = ShowWindow(window, SW_SHOWNOACTIVATE); }
            }
        }
        self.hidden.clear();
    }

    /// Windows that were cloaked but never became file dialogs go back.
    fn sweep(&mut self) {
        let stale: Vec<isize> = self.early.iter().filter(|(_, at)| at.elapsed() > EARLY_GRACE).map(|(key, _)| *key).collect();
        for key in stale { self.release(key); }
    }
}

fn cloak(window: HWND, cloak: i32) {
    unsafe {
        let _ = windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(window,
            windows::Win32::Graphics::Dwm::DWMWA_CLOAK, &cloak as *const i32 as *const _, 4);
    }
}

/// Appends a line to `%TEMP%\zsdesk-offer.log`, capped in size.
///
/// A dialog that is taken off screen and never replaced looks exactly like
/// nothing having happened, so each decision is written down where it can be
/// read afterwards without a debugger.
fn offer_trace(line: &str) {
    use std::io::Write;
    let path = std::env::temp_dir().join("zsdesk-offer.log");
    if let Ok(meta) = std::fs::metadata(&path) {
        if meta.len() > 256 * 1024 { let _ = std::fs::remove_file(&path); }
    }
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let tick = unsafe { windows::Win32::System::SystemInformation::GetTickCount64() };
        let _ = writeln!(file, "{tick} {} {line}", std::process::id());
    }
}

unsafe extern "system" fn host_proc(hwnd: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if message == WM_NCCREATE {
        let create = unsafe { &*(lp.0 as *const CREATESTRUCTW) };
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize) };
        return LRESULT(1);
    }
    let pointer = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut Host;
    if pointer.is_null() { return unsafe { DefWindowProcW(hwnd, message, wp, lp) }; }
    let host = unsafe { &mut *pointer };
    match message {
        WM_EARLY => { host.early(HWND(wp.0 as *mut _)); return LRESULT(0); }
        WM_CHECK => { host.check(HWND(wp.0 as *mut _)); return LRESULT(0); }
        WM_GONE => { host.gone(wp.0 as isize); return LRESULT(0); }
        WM_RELEASE => { host.release_all(); return LRESULT(0); }
        WM_TIMER if wp.0 == TIMER_SWEEP => { host.sweep(); return LRESULT(0); }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, message, wp, lp) }
}

unsafe extern "system" fn window_event(_hook: HWINEVENTHOOK, event: u32, window: HWND, object: i32, child: i32, _thread: u32, _time: u32) {
    // OBJID_WINDOW is 0; child 0 means the window itself, not a control in it.
    if object != 0 || child != 0 || window.0.is_null() { return; }
    let host = HOST.load(Ordering::Acquire);
    if host == 0 { return; }
    let message = match event {
        EVENT_OBJECT_CREATE => WM_EARLY,
        EVENT_OBJECT_SHOW => WM_CHECK,
        EVENT_OBJECT_DESTROY => WM_GONE,
        _ => return,
    };
    if event != EVENT_OBJECT_DESTROY {
        let mut class = [0u16; 32];
        let length = unsafe { GetClassNameW(window, &mut class) }.max(0) as usize;
        if !String::from_utf16_lossy(&class[..length]).eq_ignore_ascii_case("#32770") { return; }
    }
    unsafe { let _ = PostMessageW(Some(HWND(host as *mut _)), message, WPARAM(window.0 as usize), LPARAM(0)); }
}

/// Opens the picker window for `dialog` and waits for its answer.
fn open_picker(dialog: HWND, profile: &Path, hint: Option<PathBuf>) {
    let key = dialog.0 as isize;
    {
        let Ok(mut picking) = PICKING.lock() else { return; };
        // A second answer must not start a second picker; the dialog stays
        // hidden until the first one reports back.
        if picking.contains(&key) { return; }
        picking.push(key);
    }
    let result = std::env::temp_dir().join(format!("zsdesk-pick-{}-{}.json", std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)));
    let spawned = (|| -> std::io::Result<std::process::Child> {
        let mut command = std::process::Command::new(std::env::current_exe()?);
        command.arg("--pick").arg(&result);
        if let Some(folder) = hint.filter(|folder| folder.is_dir()) { command.arg(folder); }
        if let Some(directory) = profile.parent() { command.arg("--profile-dir").arg(directory); }
        command.spawn()
    })();
    if spawned.is_err() {
        offer_trace("picker failed to start, dialog handed back");
        if let Ok(mut picking) = PICKING.lock() { picking.retain(|item| *item != key); }
        file_dialog::unmask(dialog);
        return;
    }
    let dialog = dialog.0 as isize;
    thread::spawn(move || {
        // UI Automation lives in COM: without an apartment of its own this
        // thread would fail before the dialog ever sees the path.
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let dialog = HWND(dialog as *mut _);
        // The launcher hands the window to the profile's host and exits, so the
        // answer is polled rather than waited for as a process exit.
        let ready = result.with_extension("ready");
        let start = Instant::now();
        let deadline = start + PICK_BUDGET;
        while Instant::now() < deadline {
            match crate::window::pick::take_result(&result) {
                Some(crate::window::pick::Answer::Picked(paths)) => {
                    if file_dialog::still_open(dialog) {
                        // First try to answer while DWM still skips the dialog:
                        // the caller never sees a native dialog at all. Only a
                        // dialog that insists on being painted costs a brief
                        // appearance before it closes.
                        file_dialog::expose(dialog);
                        if !file_dialog::accept_hidden(dialog, &paths) && file_dialog::still_open(dialog) {
                            file_dialog::unmask(dialog);
                            unsafe { let _ = SetForegroundWindow(dialog); }
                            let _ = file_dialog::fill_and_accept(dialog, &paths);
                        }
                    }
                    break;
                }
                Some(crate::window::pick::Answer::Cancelled) => {
                    // The caller must see its own "cancel": the dialog is
                    // answered, not merely put back on screen.
                    file_dialog::expose(dialog);
                    file_dialog::cancel(dialog);
                    break;
                }
                None => {}
            }
            // A picker that never showed its window would leave the dialog
            // hidden with nobody able to answer it — the program hangs on a
            // dialog the user cannot see. After a reasonable start-up the
            // dialog goes back to its owner instead.
            if start.elapsed() > PICK_START && !ready.exists() {
                offer_trace("picker never showed, dialog handed back");
                break;
            }
            if !file_dialog::still_open(dialog) { break; }
            thread::sleep(Duration::from_millis(120));
        }
        // Nothing was answered in time: the dialog goes back so its owner can
        // finish, and the next dialog can be handled.
        if file_dialog::still_open(dialog) { file_dialog::unmask(dialog); }
        let _ = std::fs::remove_file(&result);
        let _ = std::fs::remove_file(&ready);
        if let Ok(mut picking) = PICKING.lock() { picking.retain(|item| *item != key); }
        unsafe { CoUninitialize(); }
    });
}

/// Keeps one process in charge of replacing other programs' dialogs.
///
/// The claim is a session-wide named mutex: two watchers would answer the same
/// dialog twice, and the second answer would land on a dialog that is already
/// gone. Ownership has to be retried rather than taken once — the owner can be
/// closed while other ZSDesk processes keep running, and a process that lost
/// the race at startup must be able to take over when the winner exits.
pub struct Watcher { stop: Arc<AtomicBool>, worker: Option<thread::JoinHandle<()>> }

impl Watcher {
    pub fn start(profile: &Path) -> Option<Self> {
        let profile = profile.to_path_buf();
        let stop = Arc::new(AtomicBool::new(false));
        let signal = stop.clone();
        let worker = thread::Builder::new().name("zsdesk-dialog-offers".into()).stack_size(256 * 1024)
            .spawn(move || supervise(profile, signal)).ok()?;
        Some(Self { stop, worker: Some(worker) })
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() { let _ = worker.join(); }
    }
}

/// Starts the background watcher if none is running.
///
/// A window process can answer dialogs itself, but it dies with its window. The
/// background process is what keeps the replacement working afterwards, so an
/// upload in another program still opens ZSDesk when the window is closed.
pub fn ensure_watch_process(profile: &Path) {
    let Ok(marker) = (unsafe { CreateMutexW(None, false, WATCH_MARKER) }) else { return; };
    let running = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    if !running {
        let directory = profile.parent().unwrap_or(profile);
        if let Ok(exe) = std::env::current_exe() {
            use std::os::windows::process::CommandExt;
            let _ = std::process::Command::new(exe)
                .arg("--watch").arg("--profile-dir").arg(directory)
                .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
                .spawn();
        }
    }
    let _ = unsafe { CloseHandle(marker) };
}

/// Claims the session, serves dialogs while holding it, and keeps trying when
/// somebody else holds it. It never gives up: the process watching today may be
/// gone tomorrow, and the dialog replacement must not go with it.
fn supervise(profile: PathBuf, stop: Arc<AtomicBool>) {
    let mut claim: Option<isize> = None;
    while !stop.load(Ordering::Acquire) {
        if claim.is_none() {
            if let Ok(handle) = unsafe { CreateMutexW(None, false, w!("Local\\ZSDesk.DialogOffers")) } {
                if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
                    let _ = unsafe { CloseHandle(handle) };
                } else {
                    claim = Some(handle.0 as isize);
                }
            }
        }
        if claim.is_some() {
            run(profile.clone(), stop.clone());
            if let Some(handle) = claim.take() {
                let _ = unsafe { CloseHandle(windows::Win32::Foundation::HANDLE(handle as *mut _)) };
            }
        }
        // Another process answers dialogs right now; wait, then look again.
        for _ in 0..20 {
            if stop.load(Ordering::Acquire) { return; }
            thread::sleep(Duration::from_millis(100));
        }
    }
}

fn run(profile: PathBuf, stop: Arc<AtomicBool>) {
    if unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_err() { return; }
    struct Apartment;
    impl Drop for Apartment { fn drop(&mut self) { unsafe { CoUninitialize(); } } }
    let _apartment = Apartment;
    let Ok(module) = (unsafe { GetModuleHandleW(None) }) else { return; };
    unsafe { RegisterClassW(&WNDCLASSW { hInstance: module.into(), lpfnWndProc: Some(host_proc), lpszClassName: CLASS, ..Default::default() }) };
    let mut host = Box::new(Host { profile, hwnd: HWND::default(), masked: HashMap::new(), early: HashMap::new(), hidden: HashMap::new() });
    let Ok(hwnd) = (unsafe { CreateWindowExW(WINDOW_EX_STYLE::default(), CLASS, w!("ZSDesk"), WS_POPUP, 0, 0, 0, 0, None, None, Some(module.into()), Some((&mut *host as *mut Host).cast())) }) else { return; };
    host.hwnd = hwnd;
    HOST.store(hwnd.0 as isize, Ordering::Release);
    unsafe { SetTimer(Some(hwnd), TIMER_SWEEP, 700, None) };
    let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
    let created = unsafe { SetWinEventHook(EVENT_OBJECT_CREATE, EVENT_OBJECT_CREATE, None, Some(window_event), 0, 0, flags) };
    let shown = unsafe { SetWinEventHook(EVENT_OBJECT_SHOW, EVENT_OBJECT_SHOW, None, Some(window_event), 0, 0, flags) };
    let gone = unsafe { SetWinEventHook(EVENT_OBJECT_DESTROY, EVENT_OBJECT_DESTROY, None, Some(window_event), 0, 0, flags) };
    let mut message = MSG::default();
    while !stop.load(Ordering::Acquire) {
        // Waiting on the queue instead of polling: a window-shown event can be
        // tens of milliseconds old by the time a sleep loop notices it, and
        // that is exactly the frame the user sees.
        let wait = unsafe { MsgWaitForMultipleObjectsEx(None, 40, QS_ALLINPUT, MWMO_INPUTAVAILABLE) };
        if wait == windows::Win32::Foundation::WAIT_FAILED { break; }
        while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
            unsafe { let _ = TranslateMessage(&message); DispatchMessageW(&message); }
        }
    }
    unsafe {
        let _ = UnhookWinEvent(created); let _ = UnhookWinEvent(shown); let _ = UnhookWinEvent(gone);
        let _ = KillTimer(Some(hwnd), TIMER_SWEEP);
        let _ = DestroyWindow(hwnd);
    }
    HOST.store(0, Ordering::Release);
}
