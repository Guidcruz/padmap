//! "Record shortcut": captures the next key combination typed on the keyboard through a
//! low-level keyboard hook. While recording, keys are swallowed (so Win doesn't open Start and
//! Alt doesn't open menus). PadMap's own simulated input is ignored.
//!
//! Windows does not call a process' low-level keyboard hook for keys going to that same
//! process' window (tested: the hook stays silent while PadMap has focus, on any thread). So the
//! hook runs in a short-lived helper: PadMap's own executable started with `--keycapture`. It
//! prints the combination on stdout and exits.

use crate::output::{Key, INJECTED_TAG};
use std::cell::RefCell;
use std::io::{BufRead, BufReader};
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, HANDLE, LPARAM, LRESULT, WAIT_OBJECT_0, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, MsgWaitForMultipleObjects, PeekMessageW, SetWindowsHookExW,
    UnhookWindowsHookEx, KBDLLHOOKSTRUCT, LLKHF_EXTENDED, LLKHF_INJECTED, LLKHF_UP, MSG, PM_REMOVE, QS_ALLINPUT,
    WH_KEYBOARD_LL,
};

/// Command-line switch that turns the executable into the capture helper.
pub const CHILD_ARG: &str = "--keycapture";
/// Followed by PadMap's process id: the helper quits as soon as PadMap is gone, instead of
/// swallowing the keyboard until its timeout.
const PARENT_ARG: &str = "--parent=";
/// The helper gives up after this long.
const CHILD_TIMEOUT: Duration = Duration::from_secs(60);
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Receives the recorded combination (neutral key names, modifiers first) on the UI thread;
/// empty when the helper ended without one (timeout, error).
pub type OnDone = fn(Vec<String>);

/// Bumped by every start and stop, so a reader thread only reports for its own recording.
static GENERATION: AtomicU32 = AtomicU32::new(0);

/// Pure combination tracker (unit-tested without a hook).
#[derive(Default, Debug)]
pub struct ComboTracker {
    /// Modifiers held, in press order.
    mods: Vec<Key>,
    /// Modifiers pressed at any point (for a modifier-only combination like "Shift").
    mods_seen: Vec<Key>,
}

impl ComboTracker {
    /// Feeds one key event; returns the finished combination, if any.
    pub fn feed(&mut self, key: Key, down: bool) -> Option<Vec<Key>> {
        if key.is_modifier() {
            if down {
                if !self.mods.contains(&key) {
                    self.mods.push(key);
                }
                if !self.mods_seen.contains(&key) {
                    self.mods_seen.push(key);
                }
                None
            } else {
                self.mods.retain(|k| *k != key);
                // All modifiers released without another key: the modifiers are the combination.
                (self.mods.is_empty() && !self.mods_seen.is_empty()).then(|| std::mem::take(&mut self.mods_seen))
            }
        } else if down {
            let mut combo = self.mods.clone();
            combo.push(key);
            Some(combo)
        } else {
            None
        }
    }
}

// ---------------------------------------------------------------------------
// Helper process side
// ---------------------------------------------------------------------------

#[derive(Default)]
struct HelperState {
    tracker: ComboTracker,
    result: Option<Vec<Key>>,
}

thread_local! {
    static HELPER: RefCell<HelperState> = RefCell::new(HelperState::default());
}

/// Resolves a hook event to one of PadMap's keys.
fn resolve(kb: &KBDLLHOOKSTRUCT) -> Option<Key> {
    let vk = kb.vkCode as u16;
    // Keys without a usable scan code (Pause, media keys) are identified by virtual key.
    if let Some(k) = Key::from_vk(vk).filter(|k| k.def().scan == 0) {
        return Some(k);
    }
    let extended = kb.flags.contains(LLKHF_EXTENDED);
    Key::from_scan(kb.scanCode as u16, extended).or_else(|| Key::from_vk(vk))
}

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code < 0 {
        return CallNextHookEx(None, code, wparam, lparam);
    }
    // SAFETY: for WH_KEYBOARD_LL, lparam points to a KBDLLHOOKSTRUCT.
    let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
    // Debug builds can accept simulated keys (PADMAP_TEST_INJECTED) to test recording.
    let accept_injected = cfg!(debug_assertions) && std::env::var_os("PADMAP_TEST_INJECTED").is_some();
    if (kb.flags.contains(LLKHF_INJECTED) && !accept_injected) || kb.dwExtraInfo == INJECTED_TAG {
        return CallNextHookEx(None, code, wparam, lparam);
    }
    let down = !kb.flags.contains(LLKHF_UP);
    let swallow = HELPER.with(|h| {
        let mut h = h.borrow_mut();
        if h.result.is_some() {
            // Done: let the release of the last key through.
            return false;
        }
        if let Some(combo) = resolve(kb).and_then(|key| h.tracker.feed(key, down)) {
            h.result = Some(combo);
        }
        true
    });
    if swallow {
        LRESULT(1)
    } else {
        CallNextHookEx(None, code, wparam, lparam)
    }
}

/// Entry point of the helper process (`padmap.exe --keycapture`). Prints the combination as
/// `Ctrl+Shift+K` on stdout. Returns the process exit code.
pub fn run_helper() -> i32 {
    // SAFETY: installs a hook procedure defined in this module; removed before returning.
    let hook = unsafe {
        match GetModuleHandleW(None).and_then(|m| SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), Some(m.into()), 0)) {
            Ok(h) => h,
            Err(_) => return 1,
        }
    };
    let parent: Option<HANDLE> = std::env::args()
        .find_map(|a| a.strip_prefix(PARENT_ARG).and_then(|p| p.parse::<u32>().ok()))
        // SAFETY: opens a handle only to wait on it; closed below.
        .and_then(|pid| unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }.ok());
    let deadline = Instant::now() + CHILD_TIMEOUT;
    let mut msg = MSG::default();
    let result = loop {
        // SAFETY: standard message pump; the hook is called while we wait for messages.
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
        }
        if let Some(r) = HELPER.with(|h| h.borrow_mut().result.take()) {
            break Some(r);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break None;
        }
        let handles = parent.map(|h| [h]);
        // SAFETY: waits for input/messages (hook calls arrive this way) or for PadMap to exit.
        let woke = unsafe {
            MsgWaitForMultipleObjects(handles.as_ref().map(|h| &h[..]), false, left.as_millis().min(500) as u32, QS_ALLINPUT)
        };
        if parent.is_some() && woke == WAIT_OBJECT_0 {
            break None;
        }
    };
    // SAFETY: the handles came from SetWindowsHookExW and OpenProcess.
    unsafe {
        let _ = UnhookWindowsHookEx(hook);
        if let Some(h) = parent {
            let _ = CloseHandle(h);
        }
    }
    match result {
        Some(combo) => {
            let names: Vec<&str> = combo.into_iter().map(Key::name).collect();
            println!("{}", names.join("+"));
            0
        }
        None => 2,
    }
}

// ---------------------------------------------------------------------------
// PadMap side
// ---------------------------------------------------------------------------

static CHILD: Mutex<Option<Child>> = Mutex::new(None);

/// Starts recording; `on_done` runs on the UI thread with the combination.
/// Replaces any recording in progress.
pub fn start(on_done: OnDone) -> std::io::Result<()> {
    stop();
    let generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    let exe = std::env::current_exe()?;
    let mut child = Command::new(exe)
        .arg(CHILD_ARG)
        .arg(format!("{PARENT_ARG}{}", std::process::id()))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()?;
    let stdout = child.stdout.take();
    if let Ok(mut slot) = CHILD.lock() {
        *slot = Some(child);
    }
    if let Some(stdout) = stdout {
        std::thread::Builder::new().name("padmap-keycapture".into()).spawn(move || {
            let mut line = String::new();
            // EOF (helper timed out or failed) leaves `line` empty: report that too, so the UI
            // leaves its "Press the combination…" state.
            let _ = BufReader::new(stdout).read_line(&mut line);
            let names: Vec<String> = line.trim().split('+').filter(|s| !s.is_empty()).map(str::to_owned).collect();
            let _ = slint::invoke_from_event_loop(move || {
                // Cancelled or replaced meanwhile: not ours to report.
                if GENERATION.load(Ordering::SeqCst) == generation {
                    on_done(names);
                }
            });
        })?;
    }
    Ok(())
}

/// Cancels a recording in progress (no callback).
pub fn stop() {
    GENERATION.fetch_add(1, Ordering::SeqCst);
    let child = CHILD.lock().ok().and_then(|mut c| c.take());
    if let Some(mut child) = child {
        let _ = child.kill();
        let _ = child.wait();
    }
}

pub fn is_recording() -> bool {
    CHILD.lock().is_ok_and(|c| c.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(n: &str) -> Key {
        Key::from_name(n).unwrap()
    }

    #[test]
    fn modifiers_then_key() {
        let mut t = ComboTracker::default();
        assert_eq!(t.feed(k("Ctrl"), true), None);
        assert_eq!(t.feed(k("Alt"), true), None);
        assert_eq!(t.feed(k("R"), true), Some(vec![k("Ctrl"), k("Alt"), k("R")]));
    }

    #[test]
    fn single_key_and_function_keys() {
        let mut t = ComboTracker::default();
        assert_eq!(t.feed(k("F13"), true), Some(vec![k("F13")]));
    }

    #[test]
    fn modifier_only_combination_on_release() {
        let mut t = ComboTracker::default();
        t.feed(k("Shift"), true);
        t.feed(k("Win"), true);
        assert_eq!(t.feed(k("Win"), false), None);
        assert_eq!(t.feed(k("Shift"), false), Some(vec![k("Shift"), k("Win")]));
    }

    #[test]
    fn autorepeat_of_modifier_is_not_duplicated() {
        let mut t = ComboTracker::default();
        t.feed(k("Ctrl"), true);
        t.feed(k("Ctrl"), true);
        assert_eq!(t.feed(k("Left"), true), Some(vec![k("Ctrl"), k("Left")]));
    }
}
