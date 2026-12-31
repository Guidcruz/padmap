//! Small Win32 helpers: window chrome, single instance, bringing the window to the front.

use std::path::Path;
use windows::core::w;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
};
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentThreadId};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, EnumThreadWindows, FindWindowExW, GetSystemMetrics, GetWindowTextW, IsIconic,
    LoadImageW, PostMessageW, SendMessageW, SetForegroundWindow, ShowWindow, ASFW_ANY, HWND_MESSAGE, ICON_BIG,
    ICON_SMALL, IMAGE_ICON, LR_DEFAULTCOLOR, LR_SHARED, SM_CXICON, SM_CXSMICON, SW_RESTORE, WM_SETICON,
};

/// Resource id of the application icon (see build.rs); 2 is the paused tray icon.
pub const ICON_APP: u16 = 1;
pub const ICON_PAUSED: u16 = 2;

/// COLORREF (0x00BBGGRR) of the title bar: #0c0e11.
const CAPTION: u32 = 0x0011_0E0C;
/// COLORREF of the title text: #e8eaed.
const CAPTION_TEXT: u32 = 0x00ED_EAE8;

struct Search {
    title: Vec<u16>,
    found: Vec<HWND>,
}

unsafe extern "system" fn collect(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
    // SAFETY: lparam is the `Search` passed by `style_main_window`, alive during enumeration.
    let search = &mut *(lparam.0 as *mut Search);
    let mut buf = [0u16; 64];
    let n = GetWindowTextW(hwnd, &mut buf);
    if n > 0 && buf[..n as usize] == search.title[..] {
        search.found.push(hwnd);
    }
    windows::core::BOOL(1)
}

/// Dark title bar in the app's sidebar colour (Windows 11; Windows 10 gets the dark theme only)
/// and the application icon on the title bar / taskbar.
pub fn style_main_window(title: &str) {
    let mut search = Search { title: title.encode_utf16().collect(), found: Vec::new() };
    // SAFETY: enumeration of this thread's windows; `search` outlives the call.
    unsafe {
        let _ = EnumThreadWindows(GetCurrentThreadId(), Some(collect), LPARAM(&mut search as *mut _ as isize));
    }
    let icon = |metric| {
        // SAFETY: loads an icon resource from our own executable. LR_SHARED returns the same
        // handle every time (this runs for every window PadMap creates), so nothing leaks.
        unsafe {
            let size = GetSystemMetrics(metric);
            let hinst = GetModuleHandleW(None).ok()?;
            let name = windows::core::PCWSTR(ICON_APP as usize as *const u16);
            LoadImageW(Some(hinst.into()), name, IMAGE_ICON, size, size, LR_DEFAULTCOLOR | LR_SHARED).ok()
        }
    };
    let (big, small) = (icon(SM_CXICON), icon(SM_CXSMICON));
    for hwnd in search.found {
        // Title bar and taskbar icon (winit windows have none by default).
        // SAFETY: WM_SETICON with icon handles loaded above.
        unsafe {
            if let Some(h) = big {
                SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_BIG as usize)), Some(LPARAM(h.0 as isize)));
            }
            if let Some(h) = small {
                SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_SMALL as usize)), Some(LPARAM(h.0 as isize)));
            }
        }
        let dark: i32 = 1;
        // SAFETY: attribute values are plain integers of the documented size. Failures are
        // harmless (older Windows versions ignore unknown attributes).
        unsafe {
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as *const _, 4);
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_CAPTION_COLOR, &CAPTION as *const _ as *const _, 4);
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_TEXT_COLOR, &CAPTION_TEXT as *const _ as *const _, 4);
        }
    }
}

/// Small-icon size of the current display scale (16 px at 100 %, 24 at 150 %...).
pub fn small_icon_size() -> u32 {
    // SAFETY: plain query.
    u32::try_from(unsafe { GetSystemMetrics(SM_CXSMICON) }).unwrap_or(16).max(16)
}

/// "Cascadia Mono" when installed (Windows 11 / Terminal), otherwise "Consolas".
pub fn mono_font_family() -> &'static str {
    let system = std::env::var_os("WINDIR").map(|w| Path::new(&w).join("Fonts").join("CascadiaMono.ttf"));
    let user = dirs::data_local_dir().map(|d| d.join("Microsoft").join("Windows").join("Fonts").join("CascadiaMono.ttf"));
    if [system, user].into_iter().flatten().any(|p| p.exists()) {
        "Cascadia Mono"
    } else {
        "Consolas"
    }
}

// ---------------------------------------------------------------------------
// Single instance
// ---------------------------------------------------------------------------

/// Held for the life of the first instance.
pub struct InstanceGuard(HANDLE);

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        // SAFETY: the handle came from CreateMutexW.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// `Some` for the first PadMap of this user session, `None` when one is already running.
pub fn acquire_single_instance() -> Option<InstanceGuard> {
    // SAFETY: named mutex in the session namespace; the name is a static string.
    unsafe {
        let handle = CreateMutexW(None, false, w!(r"Local\PadMap.SingleInstance")).ok()?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(handle);
            return None;
        }
        Some(InstanceGuard(handle))
    }
}

/// Asks the running instance to show its window.
pub fn signal_first_instance() {
    // SAFETY: looks up the first instance's message-only window and posts it a message.
    unsafe {
        if let Ok(hwnd) = FindWindowExW(Some(HWND_MESSAGE), None, crate::hotkey::WINDOW_CLASS, None) {
            // Let the other process take the foreground.
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            let _ = PostMessageW(Some(hwnd), crate::hotkey::WM_APP_SHOW, WPARAM(0), LPARAM(0));
        }
    }
}

/// Whether the foreground window belongs to this process.
pub fn foreground_is_ours() -> bool {
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    // SAFETY: plain queries.
    unsafe {
        let hwnd = GetForegroundWindow();
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        !hwnd.0.is_null() && pid == GetCurrentProcessId()
    }
}

/// The foreground window when it is a regular application window of another program
/// (not PadMap, not the taskbar / notification area), as a raw handle.
pub fn external_foreground() -> Option<isize> {
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetClassNameW, GetForegroundWindow, GetWindowTextLengthW, GetWindowThreadProcessId,
    };
    // SAFETY: plain queries on the foreground window.
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() || GetWindowTextLengthW(hwnd) == 0 {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == GetCurrentProcessId() {
            return None;
        }
        let mut class = [0u16; 64];
        let n = GetClassNameW(hwnd, &mut class) as usize;
        let class = String::from_utf16_lossy(&class[..n]);
        const SHELL: [&str; 4] =
            ["Shell_TrayWnd", "Shell_SecondaryTrayWnd", "NotifyIconOverflowWindow", "TopLevelWindowForOverflowXamlIsland"];
        if SHELL.contains(&class.as_str()) {
            return None;
        }
        Some(hwnd.0 as isize)
    }
}

// ---------------------------------------------------------------------------
// Minimize: hand the focus back to the program the user came from
// ---------------------------------------------------------------------------

use std::sync::atomic::{AtomicIsize, Ordering};

/// Window that should get the focus when PadMap is minimized (0 = none).
static FOCUS_TARGET: AtomicIsize = AtomicIsize::new(0);

pub fn set_focus_target(hwnd: Option<isize>) {
    FOCUS_TARGET.store(hwnd.unwrap_or(0), Ordering::Relaxed);
}

/// Window procedure hook of the main window. On "minimize" it first gives the focus to the
/// program the user came from — while PadMap still owns the foreground, so Windows allows it —
/// and then minimizes without activating anything else. Left to itself, Windows activates the
/// next non-minimized window (often the taskbar's search host): a full-screen game that
/// minimized itself when the user switched to PadMap would then not get its keys back.
unsafe extern "system" fn minimize_hook(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::UI::Shell::DefSubclassProc;
    use windows::Win32::UI::WindowsAndMessaging::{SC_MINIMIZE, SW_SHOWMINNOACTIVE, WM_SYSCOMMAND};
    if msg == WM_SYSCOMMAND && (wparam.0 & 0xFFF0) == SC_MINIMIZE as usize {
        let target = FOCUS_TARGET.load(Ordering::Relaxed);
        if target != 0 && give_focus_to(target) {
            let exe = crate::profiles::foreground_exe().unwrap_or_else(|| "?".into());
            crate::log!("minimize: focus given to {exe}");
            let _ = ShowWindow(hwnd, SW_SHOWMINNOACTIVE);
            return windows::Win32::Foundation::LRESULT(0);
        }
    }
    DefSubclassProc(hwnd, msg, wparam, lparam)
}

/// Installs [`minimize_hook`] on this thread's window titled `title` (idempotent).
pub fn install_minimize_hook(title: &str) {
    use windows::Win32::UI::Shell::SetWindowSubclass;
    let mut search = Search { title: title.encode_utf16().collect(), found: Vec::new() };
    // SAFETY: enumeration of this thread's windows; the hook is a static function.
    unsafe {
        let _ = EnumThreadWindows(GetCurrentThreadId(), Some(collect), LPARAM(&mut search as *mut _ as isize));
        for hwnd in search.found {
            let _ = SetWindowSubclass(hwnd, Some(minimize_hook), 1, 0);
        }
    }
}

/// Gives the keyboard focus back to `hwnd` (restoring it if minimized). True on success.
pub fn give_focus_to(hwnd: isize) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{IsWindow, IsWindowVisible};
    let hwnd = HWND(hwnd as *mut _);
    // SAFETY: the handle is checked with IsWindow first; the calls only change activation.
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() || !IsWindowVisible(hwnd).as_bool() {
            return false;
        }
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        SetForegroundWindow(hwnd).as_bool()
    }
}

/// Restores and focuses this thread's window titled `title`.
pub fn bring_to_front(title: &str) {
    let mut search = Search { title: title.encode_utf16().collect(), found: Vec::new() };
    // SAFETY: enumeration of this thread's windows; `search` outlives the call.
    unsafe {
        let _ = EnumThreadWindows(GetCurrentThreadId(), Some(collect), LPARAM(&mut search as *mut _ as isize));
        for hwnd in search.found {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd);
        }
    }
}
