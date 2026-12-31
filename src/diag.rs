//! Small diagnostic log in `%APPDATA%\PadMap\padmap.log` (also in release builds), so problems
//! seen while playing can be investigated afterwards. Size-capped: when it grows past
//! [`MAX_BYTES`] it is moved to `padmap.old.log` and a new file is started.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

pub const FILE_NAME: &str = "padmap.log";
const OLD_FILE_NAME: &str = "padmap.old.log";
const MAX_BYTES: u64 = 512 * 1024;

struct Log {
    path: PathBuf,
    file: File,
    written: u64,
}

static LOG: Mutex<Option<Log>> = Mutex::new(None);

fn open(path: &PathBuf) -> Option<(File, u64)> {
    if fs::metadata(path).map(|m| m.len()).unwrap_or(0) > MAX_BYTES {
        let _ = fs::rename(path, path.with_file_name(OLD_FILE_NAME));
    }
    let file = OpenOptions::new().create(true).append(true).open(path).ok()?;
    let written = file.metadata().map(|m| m.len()).unwrap_or(0);
    Some((file, written))
}

/// Opens the log file. Without it, [`write`] does nothing.
pub fn init() {
    let Ok(dir) = crate::config::config_dir() else { return };
    let _ = fs::create_dir_all(&dir);
    let path = dir.join(FILE_NAME);
    if let (Some((file, written)), Ok(mut slot)) = (open(&path), LOG.lock()) {
        *slot = Some(Log { path, file, written });
    }
}

/// Appends one timestamped line (local time).
pub fn write(msg: &str) {
    let Ok(mut slot) = LOG.lock() else { return };
    if let Some(log) = slot.as_mut() {
        append(log, msg);
    }
}

/// Logs panics before the process goes away: release builds abort on panic and have no
/// console, so otherwise "PadMap closed by itself" leaves no trace.
pub fn install_panic_hook() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // try_lock: the panic may have happened while this thread was writing the log.
        if let Ok(mut slot) = LOG.try_lock() {
            if let Some(log) = slot.as_mut() {
                let thread = std::thread::current().name().unwrap_or("?").to_owned();
                append(log, &format!("panic in thread {thread}: {info}"));
            }
        }
        default(info);
    }));
}

fn append(log: &mut Log, msg: &str) {
    // SAFETY: plain query of the local clock.
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    // Milliseconds: enough to see how long a command took from the UI to the input thread.
    let line = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03} {msg}\n",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
    );
    if log.file.write_all(line.as_bytes()).is_ok() {
        log.written += line.len() as u64;
    }
    if log.written > MAX_BYTES {
        if let Some((file, written)) = open(&log.path) {
            log.file = file;
            log.written = written;
        }
    }
}
