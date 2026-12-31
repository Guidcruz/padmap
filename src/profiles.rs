//! Automatic profiles: which program is in the foreground, which programs are open, and which
//! rule (process → profile name) applies.

use crate::config::AutoRule;
use std::collections::BTreeSet;
use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, OpenProcessToken, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, GetWindow, GetWindowTextLengthW, GetWindowThreadProcessId, IsWindowVisible,
    GW_OWNER,
};

/// How often the foreground program is checked (only while rules exist).
pub const POLL_MS: u64 = 500;

/// Executable file name ("Resolve.exe") of a process, if it can be queried.
fn process_exe(pid: u32) -> Option<String> {
    // SAFETY: the handle is closed before returning.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let r = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(h);
        r.ok()?;
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        Some(path.rsplit('\\').next().unwrap_or(&path).to_owned())
    }
}

fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    // SAFETY: valid out-pointer.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

/// Whether a process runs elevated ("as administrator"). A token we may not even open is
/// treated as elevated: that is exactly what blocks PadMap's simulated input.
fn process_elevated(pid: u32) -> bool {
    // SAFETY: handles are closed before returning; TOKEN_ELEVATION has the documented size.
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return true };
        let mut token = HANDLE::default();
        let opened = OpenProcessToken(process, TOKEN_QUERY, &mut token);
        let _ = CloseHandle(process);
        if opened.is_err() {
            return true;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut _ as *mut _),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        );
        let _ = CloseHandle(token);
        ok.is_ok() && elevation.TokenIsElevated != 0
    }
}

/// Executable name of the foreground program and whether it runs as administrator.
pub fn foreground_info() -> Option<(String, bool)> {
    // SAFETY: plain query.
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        return None;
    }
    let pid = window_pid(hwnd);
    Some((process_exe(pid).unwrap_or_else(|| format!("pid {pid}")), process_elevated(pid)))
}

/// Whether PadMap itself runs as administrator.
pub fn self_elevated() -> bool {
    // SAFETY: plain query.
    process_elevated(unsafe { GetCurrentProcessId() })
}

/// Executable name of the program owning the foreground window.
pub fn foreground_exe() -> Option<String> {
    // SAFETY: plain query.
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        return None;
    }
    process_exe(window_pid(hwnd))
}

/// Executable name of the program owning a window (raw handle).
pub fn window_exe(hwnd: isize) -> Option<String> {
    process_exe(window_pid(HWND(hwnd as *mut _)))
}

unsafe extern "system" fn collect_window(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
    // SAFETY: lparam is the Vec<u32> passed by `open_programs`, alive during enumeration.
    let pids = &mut *(lparam.0 as *mut Vec<u32>);
    // Visible, titled, top-level application windows only.
    let owner = GetWindow(hwnd, GW_OWNER).unwrap_or_default();
    if IsWindowVisible(hwnd).as_bool() && GetWindowTextLengthW(hwnd) > 0 && owner.0.is_null() {
        pids.push(window_pid(hwnd));
    }
    windows::core::BOOL(1)
}

/// Programs with a visible window right now (for "choose an open program"), sorted, no PadMap.
pub fn open_programs() -> Vec<String> {
    let mut pids: Vec<u32> = Vec::new();
    // SAFETY: the callback only pushes into `pids`, which outlives the call.
    unsafe {
        let _ = EnumWindows(Some(collect_window), LPARAM(&mut pids as *mut _ as isize));
    }
    // SAFETY: plain query.
    let me = unsafe { GetCurrentProcessId() };
    let names: BTreeSet<String> = pids
        .into_iter()
        .filter(|p| *p != me)
        .filter_map(process_exe)
        .filter(|n| !n.eq_ignore_ascii_case("explorer.exe") && !n.eq_ignore_ascii_case("ApplicationFrameHost.exe"))
        .collect();
    let mut v: Vec<String> = names.into_iter().collect();
    v.sort_by_key(|n| n.to_ascii_lowercase());
    v
}

/// Normalises what the user typed: trims and appends ".exe" when missing.
pub fn normalize_process(name: &str) -> String {
    let n = name.trim();
    if n.is_empty() || n.to_ascii_lowercase().ends_with(".exe") {
        n.to_owned()
    } else {
        format!("{n}.exe")
    }
}

/// Profile name of the first rule matching `exe` (case-insensitive).
pub fn match_rule<'a>(rules: &'a [AutoRule], exe: &str) -> Option<&'a str> {
    rules.iter().find(|r| r.process.eq_ignore_ascii_case(exe)).map(|r| r.profile_name.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(p: &str, n: &str) -> AutoRule {
        AutoRule { process: p.into(), profile_name: n.into() }
    }

    #[test]
    fn rule_matching_is_case_insensitive_and_first_wins() {
        let rules = vec![rule("Resolve.exe", "Edição de vídeo"), rule("resolve.exe", "Outro"), rule("game.exe", "Jogo")];
        assert_eq!(match_rule(&rules, "RESOLVE.EXE"), Some("Edição de vídeo"));
        assert_eq!(match_rule(&rules, "game.exe"), Some("Jogo"));
        assert_eq!(match_rule(&rules, "notepad.exe"), None);
    }

    #[test]
    fn typed_names_get_exe_suffix() {
        assert_eq!(normalize_process("  Resolve "), "Resolve.exe");
        assert_eq!(normalize_process("game.EXE"), "game.EXE");
        assert_eq!(normalize_process(""), "");
    }

    #[test]
    fn foreground_and_open_programs_do_not_panic() {
        let _ = foreground_exe();
        let _ = open_programs();
    }
}
