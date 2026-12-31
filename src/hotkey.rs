//! Global "pause mapping" shortcut through `RegisterHotKey`.
//!
//! The hotkey is bound to a hidden message-only window created on the UI thread: the Slint
//! (winit) event loop dispatches messages for every window of that thread, so `WM_HOTKEY`
//! reaches [`wndproc`] without a separate message loop.

use crate::output::Key;
use std::cell::Cell;
use std::fmt;
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, RegisterClassW, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE, WM_HOTKEY,
    WNDCLASSW,
};

const HOTKEY_ID: i32 = 1;
/// Posted by a second PadMap instance: "show your window".
pub const WM_APP_SHOW: u32 = 0x8000 + 1;
/// Class of the hidden window (also used by a second instance to find the first one).
pub const WINDOW_CLASS: windows::core::PCWSTR = w!("PadMapMessageWindow");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyError {
    /// A name in the combination is not a known key.
    UnknownKey,
    /// The combination has no regular key (only modifiers) or more than one.
    NeedsOneKey,
    /// Without Ctrl, Alt or Win the shortcut would steal a normal key everywhere.
    NeedsModifier,
    /// Another program already registered this combination.
    InUse,
    /// The hidden window could not be created.
    Unavailable,
}

impl fmt::Display for HotkeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

/// Parses "Ctrl+Alt+P" into RegisterHotKey arguments.
pub fn parse(combo: &str) -> Result<(HOT_KEY_MODIFIERS, u32), HotkeyError> {
    let mut mods = MOD_NOREPEAT;
    let mut strong_modifier = false;
    let mut key: Option<Key> = None;
    for part in combo.split('+').map(str::trim).filter(|p| !p.is_empty()) {
        let k = Key::from_name(part).ok_or(HotkeyError::UnknownKey)?;
        if k.is_modifier() {
            match k.name() {
                "Ctrl" | "RightCtrl" => {
                    mods |= MOD_CONTROL;
                    strong_modifier = true;
                }
                "Alt" | "RightAlt" => {
                    mods |= MOD_ALT;
                    strong_modifier = true;
                }
                "Win" | "RightWin" => {
                    mods |= MOD_WIN;
                    strong_modifier = true;
                }
                _ => mods |= MOD_SHIFT,
            }
        } else if key.replace(k).is_some() {
            return Err(HotkeyError::NeedsOneKey);
        }
    }
    let key = key.ok_or(HotkeyError::NeedsOneKey)?;
    if !strong_modifier {
        return Err(HotkeyError::NeedsModifier);
    }
    Ok((mods, u32::from(key.def().vk)))
}

thread_local! {
    static WINDOW: Cell<Option<HWND>> = const { Cell::new(None) };
    static ON_HOTKEY: Cell<Option<fn()>> = const { Cell::new(None) };
    static ON_SHOW: Cell<Option<fn()>> = const { Cell::new(None) };
    static REGISTERED: Cell<bool> = const { Cell::new(false) };
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_HOTKEY && wparam.0 as i32 == HOTKEY_ID {
        if let Some(cb) = ON_HOTKEY.with(Cell::get) {
            // Run outside the window procedure, on the next event-loop turn.
            slint::Timer::single_shot(std::time::Duration::ZERO, cb);
        }
        return LRESULT(0);
    }
    if msg == WM_APP_SHOW {
        if let Some(cb) = ON_SHOW.with(Cell::get) {
            slint::Timer::single_shot(std::time::Duration::ZERO, cb);
        }
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// Creates the hidden window. Call once on the UI thread. `on_show` handles the request of a
/// second PadMap instance to bring this one to the front.
pub fn init(on_hotkey: fn(), on_show: fn()) -> Result<(), HotkeyError> {
    ON_HOTKEY.with(|c| c.set(Some(on_hotkey)));
    ON_SHOW.with(|c| c.set(Some(on_show)));
    if WINDOW.with(Cell::get).is_some() {
        return Ok(());
    }
    // SAFETY: registering a window class with a static name and creating a message-only window.
    let hwnd = unsafe {
        let hinst = GetModuleHandleW(None).map_err(|_| HotkeyError::Unavailable)?;
        let class = WINDOW_CLASS;
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: hinst.into(), lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc);
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class,
            w!("PadMap"),
            WINDOW_STYLE::default(),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hinst.into()),
            None,
        )
        .map_err(|_| HotkeyError::Unavailable)?
    };
    WINDOW.with(|c| c.set(Some(hwnd)));
    Ok(())
}

/// Registers `combo` as the pause shortcut, replacing the previous one. Empty = none.
pub fn register(combo: &str) -> Result<(), HotkeyError> {
    unregister();
    if combo.trim().is_empty() {
        return Ok(());
    }
    let (mods, vk) = parse(combo)?;
    let hwnd = WINDOW.with(Cell::get).ok_or(HotkeyError::Unavailable)?;
    // SAFETY: hwnd is our message-only window.
    unsafe { RegisterHotKey(Some(hwnd), HOTKEY_ID, mods, vk) }.map_err(|_| HotkeyError::InUse)?;
    REGISTERED.with(|r| r.set(true));
    Ok(())
}

pub fn unregister() {
    if REGISTERED.with(|r| r.replace(false)) {
        if let Some(hwnd) = WINDOW.with(Cell::get) {
            // SAFETY: unregistering our own hotkey id.
            unsafe {
                let _ = UnregisterHotKey(Some(hwnd), HOTKEY_ID);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_default_shortcut() {
        let (mods, vk) = parse("Ctrl+Alt+P").unwrap();
        assert_eq!(mods, MOD_NOREPEAT | MOD_CONTROL | MOD_ALT);
        assert_eq!(vk, 0x50);
    }

    #[test]
    fn right_modifiers_and_function_keys() {
        let (mods, vk) = parse("RightCtrl+Shift+F13").unwrap();
        assert_eq!(mods, MOD_NOREPEAT | MOD_CONTROL | MOD_SHIFT);
        assert_eq!(vk, 0x7C);
    }

    #[test]
    fn rejects_bad_combinations() {
        assert_eq!(parse("P"), Err(HotkeyError::NeedsModifier));
        assert_eq!(parse("Shift+P"), Err(HotkeyError::NeedsModifier));
        assert_eq!(parse("Ctrl+Alt"), Err(HotkeyError::NeedsOneKey));
        assert_eq!(parse("Ctrl+A+B"), Err(HotkeyError::NeedsOneKey));
        assert_eq!(parse("Ctrl+Banana"), Err(HotkeyError::UnknownKey));
    }
}
