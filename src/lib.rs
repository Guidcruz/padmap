//! PadMap core library: shared by the desktop app and the diagnostic binaries.

pub mod autostart;
pub mod backup;
pub mod config;
pub mod devices;
pub mod diag;
pub mod engine;
pub mod hotkey;
pub mod i18n;
pub mod icon;
pub mod keycapture;
pub mod output;
pub mod profiles;
pub mod tray;
pub mod ui;
pub mod win;

/// Diagnostics: always appended to `padmap.log` (see diag.rs), and echoed on stderr in
/// debug builds.
#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => {{
        let msg = format!($($arg)*);
        if cfg!(debug_assertions) {
            eprintln!("[padmap] {msg}");
        }
        $crate::diag::write(&msg);
    }};
}

/// High-volume tracing (`PADMAP_TRACE`), debug console only — never written to the log file.
#[macro_export]
macro_rules! trace {
    ($($arg:tt)*) => {
        if cfg!(debug_assertions) {
            eprintln!("[padmap] {}", format_args!($($arg)*));
        }
    };
}
