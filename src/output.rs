//! Keyboard and mouse simulation through `SendInput`, plus the table of neutral key names.
//!
//! Keys are sent by **scan code** (`KEYEVENTF_SCANCODE`, with `KEYEVENTF_EXTENDEDKEY` where the
//! key needs it) because many games read the physical key and ignore virtual-key-only input.
//! A few keys that have no usable scan code (Pause, media keys) fall back to their virtual key.

use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, KEYEVENTF_UNICODE, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL, MOUSEINPUT, MOUSE_EVENT_FLAGS, VIRTUAL_KEY,
};

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// Tag stored in `dwExtraInfo` so PadMap can recognise (and ignore) its own injected input.
pub const INJECTED_TAG: usize = 0x5041_444D; // "PADM"

/// One wheel notch.
const WHEEL_DELTA: i32 = 120;

// ---------------------------------------------------------------------------
// Key table
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyDef {
    /// Neutral identifier stored in the config ("Ctrl", "A", "F13", "Left"...).
    pub name: &'static str,
    /// Set 1 scan code (0 = none, use `vk`).
    pub scan: u16,
    pub extended: bool,
    pub vk: u16,
    pub modifier: bool,
}

/// Index into [`KEYS`]; cheap to copy and hash.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Key(u16);

impl Key {
    pub fn def(self) -> &'static KeyDef {
        &KEYS[self.0 as usize]
    }

    pub fn name(self) -> &'static str {
        self.def().name
    }

    pub fn is_modifier(self) -> bool {
        self.def().modifier
    }

    /// Looks a key up by its neutral name (case-insensitive, a few aliases accepted).
    pub fn from_name(name: &str) -> Option<Key> {
        let n = name.trim();
        let canonical = ALIASES
            .iter()
            .find(|(alias, _)| alias.eq_ignore_ascii_case(n))
            .map(|(_, c)| *c)
            .unwrap_or(n);
        KEYS.iter()
            .position(|k| k.name.eq_ignore_ascii_case(canonical))
            .map(|i| Key(i as u16))
    }

    /// Looks a key up by scan code and extended flag (used when recording a shortcut).
    pub fn from_scan(scan: u16, extended: bool) -> Option<Key> {
        KEYS.iter()
            .position(|k| k.scan != 0 && k.scan == scan && k.extended == extended)
            .map(|i| Key(i as u16))
    }

    /// Looks a key up by virtual key (fallback for keys without scan codes).
    pub fn from_vk(vk: u16) -> Option<Key> {
        KEYS.iter().position(|k| k.vk == vk).map(|i| Key(i as u16))
    }

    pub fn all() -> impl Iterator<Item = Key> {
        (0..KEYS.len() as u16).map(Key)
    }
}

const fn k(name: &'static str, scan: u16, vk: u16) -> KeyDef {
    KeyDef { name, scan, extended: false, vk, modifier: false }
}
const fn x(name: &'static str, scan: u16, vk: u16) -> KeyDef {
    KeyDef { name, scan, extended: true, vk, modifier: false }
}
const fn m(name: &'static str, scan: u16, extended: bool, vk: u16) -> KeyDef {
    KeyDef { name, scan, extended, vk, modifier: true }
}
/// Virtual-key-only key.
const fn v(name: &'static str, vk: u16) -> KeyDef {
    KeyDef { name, scan: 0, extended: false, vk, modifier: false }
}

#[rustfmt::skip]
pub static KEYS: &[KeyDef] = &[
    // Modifiers (left-hand by default).
    m("Ctrl", 0x1D, false, 0xA2), m("Shift", 0x2A, false, 0xA0), m("Alt", 0x38, false, 0xA4),
    m("Win", 0x5B, true, 0x5B),
    m("RightCtrl", 0x1D, true, 0xA3), m("RightShift", 0x36, false, 0xA1), m("RightAlt", 0x38, true, 0xA5),
    m("RightWin", 0x5C, true, 0x5C),
    // Letters.
    k("A", 0x1E, 0x41), k("B", 0x30, 0x42), k("C", 0x2E, 0x43), k("D", 0x20, 0x44), k("E", 0x12, 0x45),
    k("F", 0x21, 0x46), k("G", 0x22, 0x47), k("H", 0x23, 0x48), k("I", 0x17, 0x49), k("J", 0x24, 0x4A),
    k("K", 0x25, 0x4B), k("L", 0x26, 0x4C), k("M", 0x32, 0x4D), k("N", 0x31, 0x4E), k("O", 0x18, 0x4F),
    k("P", 0x19, 0x50), k("Q", 0x10, 0x51), k("R", 0x13, 0x52), k("S", 0x1F, 0x53), k("T", 0x14, 0x54),
    k("U", 0x16, 0x55), k("V", 0x2F, 0x56), k("W", 0x11, 0x57), k("X", 0x2D, 0x58), k("Y", 0x15, 0x59),
    k("Z", 0x2C, 0x5A),
    // Digit row.
    k("1", 0x02, 0x31), k("2", 0x03, 0x32), k("3", 0x04, 0x33), k("4", 0x05, 0x34), k("5", 0x06, 0x35),
    k("6", 0x07, 0x36), k("7", 0x08, 0x37), k("8", 0x09, 0x38), k("9", 0x0A, 0x39), k("0", 0x0B, 0x30),
    // Function keys.
    k("F1", 0x3B, 0x70), k("F2", 0x3C, 0x71), k("F3", 0x3D, 0x72), k("F4", 0x3E, 0x73),
    k("F5", 0x3F, 0x74), k("F6", 0x40, 0x75), k("F7", 0x41, 0x76), k("F8", 0x42, 0x77),
    k("F9", 0x43, 0x78), k("F10", 0x44, 0x79), k("F11", 0x57, 0x7A), k("F12", 0x58, 0x7B),
    k("F13", 0x64, 0x7C), k("F14", 0x65, 0x7D), k("F15", 0x66, 0x7E), k("F16", 0x67, 0x7F),
    k("F17", 0x68, 0x80), k("F18", 0x69, 0x81), k("F19", 0x6A, 0x82), k("F20", 0x6B, 0x83),
    k("F21", 0x6C, 0x84), k("F22", 0x6D, 0x85), k("F23", 0x6E, 0x86), k("F24", 0x76, 0x87),
    // Editing / whitespace.
    k("Esc", 0x01, 0x1B), k("Tab", 0x0F, 0x09), k("CapsLock", 0x3A, 0x14), k("Space", 0x39, 0x20),
    k("Enter", 0x1C, 0x0D), k("Backspace", 0x0E, 0x08), x("Menu", 0x5D, 0x5D),
    // Navigation (extended).
    x("Insert", 0x52, 0x2D), x("Delete", 0x53, 0x2E), x("Home", 0x47, 0x24), x("End", 0x4F, 0x23),
    x("PageUp", 0x49, 0x21), x("PageDown", 0x51, 0x22),
    x("Up", 0x48, 0x26), x("Down", 0x50, 0x28), x("Left", 0x4B, 0x25), x("Right", 0x4D, 0x27),
    x("PrintScreen", 0x37, 0x2C), k("ScrollLock", 0x46, 0x91), v("Pause", 0x13),
    // Punctuation (physical US positions; ABNT2 extras last).
    k("Minus", 0x0C, 0xBD), k("Equals", 0x0D, 0xBB), k("LeftBracket", 0x1A, 0xDB),
    k("RightBracket", 0x1B, 0xDD), k("Backslash", 0x2B, 0xDC), k("Semicolon", 0x27, 0xBA),
    k("Quote", 0x28, 0xDE), k("Backquote", 0x29, 0xC0), k("Comma", 0x33, 0xBC), k("Period", 0x34, 0xBE),
    k("Slash", 0x35, 0xBF), k("IntlBackslash", 0x56, 0xE2), k("AbntC1", 0x73, 0xC1),
    // Numeric keypad.
    x("NumLock", 0x45, 0x90),
    k("Num0", 0x52, 0x60), k("Num1", 0x4F, 0x61), k("Num2", 0x50, 0x62), k("Num3", 0x51, 0x63),
    k("Num4", 0x4B, 0x64), k("Num5", 0x4C, 0x65), k("Num6", 0x4D, 0x66), k("Num7", 0x47, 0x67),
    k("Num8", 0x48, 0x68), k("Num9", 0x49, 0x69),
    k("NumMultiply", 0x37, 0x6A), k("NumAdd", 0x4E, 0x6B), k("NumSubtract", 0x4A, 0x6D),
    k("NumDecimal", 0x53, 0x6E), x("NumDivide", 0x35, 0x6F), x("NumEnter", 0x1C, 0x0D),
    // Media keys: sent by virtual key, which every app understands.
    v("VolumeMute", 0xAD), v("VolumeDown", 0xAE), v("VolumeUp", 0xAF),
    v("MediaNext", 0xB0), v("MediaPrev", 0xB1), v("MediaStop", 0xB2), v("MediaPlayPause", 0xB3),
];

static ALIASES: &[(&str, &str)] = &[
    ("Control", "Ctrl"), ("LCtrl", "Ctrl"), ("RCtrl", "RightCtrl"), ("LShift", "Shift"),
    ("RShift", "RightShift"), ("LAlt", "Alt"), ("RAlt", "RightAlt"), ("AltGr", "RightAlt"),
    ("Windows", "Win"), ("LWin", "Win"), ("RWin", "RightWin"), ("Escape", "Esc"), ("Return", "Enter"),
    ("Del", "Delete"), ("Ins", "Insert"), ("PgUp", "PageUp"), ("PgDn", "PageDown"),
    ("ArrowUp", "Up"), ("ArrowDown", "Down"), ("ArrowLeft", "Left"), ("ArrowRight", "Right"),
    ("PrtSc", "PrintScreen"), ("Apps", "Menu"),
    // The printed symbols, as people tend to type them in config.json.
    ("-", "Minus"), ("=", "Equals"), ("[", "LeftBracket"), ("]", "RightBracket"), ("\\", "Backslash"),
    (";", "Semicolon"), ("'", "Quote"), ("`", "Backquote"), (",", "Comma"), (".", "Period"), ("/", "Slash"),
];

// ---------------------------------------------------------------------------
// Output abstraction
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutEvent {
    Key { key: Key, down: bool },
    Mouse { button: MouseButton, down: bool },
    /// Positive = away from the user (scroll up), in notches.
    Wheel(i32),
    Text(String),
}

/// Sink for simulated input; the engine is generic over it so it can be unit-tested.
pub trait Output {
    fn send(&mut self, ev: OutEvent);
}

/// Injected events since the last [`take_stats`] (for the diagnostic log).
static SENT: AtomicU32 = AtomicU32::new(0);
/// Calls rejected by Windows since the last [`take_stats`].
static BLOCKED: AtomicU32 = AtomicU32::new(0);
/// Set on every rejection; the engine reports the first one per program.
static BLOCKED_FLAG: AtomicBool = AtomicBool::new(false);
static LAST_ERROR: AtomicU32 = AtomicU32::new(0);

/// (sent, blocked, last Win32 error) since the previous call.
pub fn take_stats() -> (u32, u32, u32) {
    (SENT.swap(0, Ordering::Relaxed), BLOCKED.swap(0, Ordering::Relaxed), LAST_ERROR.load(Ordering::Relaxed))
}

/// Win32 error of the last rejected `SendInput`.
pub fn last_error() -> u32 {
    LAST_ERROR.load(Ordering::Relaxed)
}

/// True once after `SendInput` was rejected (typically UIPI: elevated foreground window).
pub fn take_blocked() -> bool {
    BLOCKED_FLAG.swap(false, Ordering::Relaxed)
}

/// Real implementation backed by `SendInput`.
#[derive(Debug, Default)]
pub struct SendInputOutput;

impl Output for SendInputOutput {
    fn send(&mut self, ev: OutEvent) {
        let inputs = match ev {
            OutEvent::Key { key, down } => vec![key_input(key.def(), down)],
            OutEvent::Mouse { button, down } => vec![mouse_button_input(button, down)],
            OutEvent::Wheel(notches) => vec![mouse_input(MOUSEEVENTF_WHEEL, (notches * WHEEL_DELTA) as u32)],
            OutEvent::Text(text) => text_inputs(&text),
        };
        if inputs.is_empty() {
            return;
        }
        // SAFETY: `inputs` is a valid slice of fully-initialised INPUT structs.
        let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
        SENT.fetch_add(sent, Ordering::Relaxed);
        if sent as usize != inputs.len() {
            // Typically UIPI: the foreground window belongs to an elevated process.
            // SAFETY: plain query of the thread's last error.
            let err = unsafe { windows::Win32::Foundation::GetLastError() }.0;
            LAST_ERROR.store(err, Ordering::Relaxed);
            BLOCKED.fetch_add(1, Ordering::Relaxed);
            BLOCKED_FLAG.store(true, Ordering::Relaxed);
        }
    }
}

fn keyboard(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: INJECTED_TAG },
        },
    }
}

fn key_input(def: &KeyDef, down: bool) -> INPUT {
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if !down {
        flags |= KEYEVENTF_KEYUP;
    }
    if def.scan == 0 {
        // Media keys need the extended flag to be recognised as such by some apps.
        if (0xA6..=0xB7).contains(&def.vk) {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        return keyboard(def.vk, 0, flags);
    }
    flags |= KEYEVENTF_SCANCODE;
    if def.extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    keyboard(0, def.scan, flags)
}

fn mouse_input(flags: MOUSE_EVENT_FLAGS, data: u32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT { dx: 0, dy: 0, mouseData: data, dwFlags: flags, time: 0, dwExtraInfo: INJECTED_TAG },
        },
    }
}

fn mouse_button_input(button: MouseButton, down: bool) -> INPUT {
    let flags = match (button, down) {
        (MouseButton::Left, true) => MOUSEEVENTF_LEFTDOWN,
        (MouseButton::Left, false) => MOUSEEVENTF_LEFTUP,
        (MouseButton::Right, true) => MOUSEEVENTF_RIGHTDOWN,
        (MouseButton::Right, false) => MOUSEEVENTF_RIGHTUP,
        (MouseButton::Middle, true) => MOUSEEVENTF_MIDDLEDOWN,
        (MouseButton::Middle, false) => MOUSEEVENTF_MIDDLEUP,
    };
    mouse_input(flags, 0)
}

/// Types arbitrary text with `KEYEVENTF_UNICODE`; line breaks and tabs become real key presses.
fn text_inputs(text: &str) -> Vec<INPUT> {
    let mut out = Vec::with_capacity(text.len() * 2);
    let special = |name: &str, out: &mut Vec<INPUT>| {
        if let Some(key) = Key::from_name(name) {
            out.push(key_input(key.def(), true));
            out.push(key_input(key.def(), false));
        }
    };
    for ch in text.replace("\r\n", "\n").chars() {
        match ch {
            '\n' | '\r' => special("Enter", &mut out),
            '\t' => special("Tab", &mut out),
            _ => {
                let mut buf = [0u16; 2];
                for unit in ch.encode_utf16(&mut buf) {
                    out.push(keyboard(0, *unit, KEYEVENTF_UNICODE));
                    out.push(keyboard(0, *unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
                }
            }
        }
    }
    out
}

/// Test double that records everything it is asked to send.
#[cfg(test)]
#[derive(Debug, Default)]
pub struct RecordingOutput {
    pub events: Vec<OutEvent>,
}

#[cfg(test)]
impl Output for RecordingOutput {
    fn send(&mut self, ev: OutEvent) {
        self.events.push(ev);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_unique() {
        let mut names: Vec<_> = KEYS.iter().map(|k| k.name.to_ascii_lowercase()).collect();
        names.sort();
        let before = names.len();
        names.dedup();
        assert_eq!(before, names.len());
    }

    #[test]
    fn scan_codes_are_unique_per_extended_flag() {
        let mut seen = std::collections::HashSet::new();
        for k in KEYS.iter().filter(|k| k.scan != 0) {
            assert!(seen.insert((k.scan, k.extended)), "duplicate scan code for {}", k.name);
        }
    }

    #[test]
    fn aliases_resolve() {
        for (alias, target) in ALIASES {
            assert_eq!(Key::from_name(alias), Key::from_name(target), "{alias}");
            assert!(Key::from_name(target).is_some(), "{target}");
        }
        assert_eq!(Key::from_name("alt").map(Key::name), Some("Alt"));
        assert!(Key::from_name("NoSuchKey").is_none());
    }

    #[test]
    fn arrows_and_navigation_are_extended() {
        for n in ["Up", "Down", "Left", "Right", "Insert", "Delete", "Home", "End", "PageUp", "PageDown"] {
            assert!(Key::from_name(n).unwrap().def().extended, "{n}");
        }
        assert!(!Key::from_name("Num4").unwrap().def().extended);
    }

    #[test]
    fn scan_lookup_roundtrip() {
        for key in Key::all().filter(|k| k.def().scan != 0) {
            assert_eq!(Key::from_scan(key.def().scan, key.def().extended), Some(key));
        }
    }

    #[test]
    fn modifiers_flagged() {
        for n in ["Ctrl", "Shift", "Alt", "Win", "RightAlt"] {
            assert!(Key::from_name(n).unwrap().is_modifier());
        }
        assert!(!Key::from_name("A").unwrap().is_modifier());
    }

    #[test]
    fn key_input_flags() {
        let left = key_input(Key::from_name("Left").unwrap().def(), false);
        // SAFETY: we built it as a keyboard input.
        let ki = unsafe { left.Anonymous.ki };
        assert_eq!(ki.wScan, 0x4B);
        assert_eq!(ki.wVk.0, 0);
        assert!(ki.dwFlags.contains(KEYEVENTF_SCANCODE | KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP));
        assert_eq!(ki.dwExtraInfo, INJECTED_TAG);
    }

    #[test]
    fn text_handles_surrogates_and_newlines() {
        // "a😀\n" → a (2) + surrogate pair (4) + Enter (2)
        assert_eq!(text_inputs("a😀\n").len(), 8);
        assert_eq!(text_inputs("x\r\ny").len(), 6);
    }
}
