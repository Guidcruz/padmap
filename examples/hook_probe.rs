//! Installs a low-level keyboard hook for 15 s in its own process and prints every key it sees.
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

unsafe extern "system" fn proc_(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code >= 0 {
        let kb = &*(l.0 as *const KBDLLHOOKSTRUCT);
        println!("hook_probe: vk {:#x} scan {:#x} flags {:#x}", kb.vkCode, kb.scanCode, kb.flags.0);
    }
    CallNextHookEx(None, code, w, l)
}

fn main() {
    unsafe {
        let m = GetModuleHandleW(None).expect("module");
        let h = SetWindowsHookExW(WH_KEYBOARD_LL, Some(proc_), Some(m.into()), 0).expect("hook");
        println!("hook_probe: installed");
        let end = Instant::now() + Duration::from_secs(15);
        let mut msg = MSG::default();
        while Instant::now() < end {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {}
            MsgWaitForMultipleObjects(None, false, 50, QS_ALLINPUT);
        }
        let _ = UnhookWindowsHookEx(h);
    }
}
