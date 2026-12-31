//! "Start with Windows": the `PadMap` value under
//! `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, pointing at this executable with
//! `--autostart`.

use std::io;
use std::path::{Path, PathBuf};
use winreg::enums::{HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE};
use winreg::RegKey;

pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
pub const VALUE_NAME: &str = "PadMap";
pub const AUTOSTART_ARG: &str = "--autostart";

/// Command line stored in the registry for `exe`.
pub fn command_for(exe: &Path) -> String {
    format!("\"{}\" {AUTOSTART_ARG}", exe.display())
}

/// Registry value currently stored under `key` (None when absent).
pub fn read_in(key: &str) -> io::Result<Option<String>> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let run = match hkcu.open_subkey_with_flags(key, KEY_QUERY_VALUE) {
        Ok(k) => k,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    match run.get_value::<String, _>(VALUE_NAME) {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Adds (`Some(exe)`) or removes (`None`) the value under `key`.
pub fn write_in(key: &str, exe: Option<&Path>) -> io::Result<()> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    match exe {
        Some(exe) => {
            let (run, _) = hkcu.create_subkey_with_flags(key, KEY_SET_VALUE)?;
            run.set_value(VALUE_NAME, &command_for(exe))
        }
        None => {
            let run = match hkcu.open_subkey_with_flags(key, KEY_SET_VALUE) {
                Ok(k) => k,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(e) => return Err(e),
            };
            match run.delete_value(VALUE_NAME) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                other => other,
            }
        }
    }
}

/// Whether Windows will start PadMap at sign-in (the real registry state).
pub fn is_enabled() -> bool {
    matches!(read_in(RUN_KEY), Ok(Some(_)))
}

/// Turns "Start with Windows" on (for the running executable) or off.
pub fn set_enabled(enabled: bool) -> io::Result<()> {
    if enabled {
        let exe = std::env::current_exe()?;
        write_in(RUN_KEY, Some(&exe))
    } else {
        write_in(RUN_KEY, None)
    }
}

/// Executable of a stored command line (`"C:\…\padmap.exe" --autostart`).
fn stored_exe(command: &str) -> Option<PathBuf> {
    let rest = command.trim().strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(PathBuf::from(&rest[..end]))
}

/// "Start with Windows" is on but points at an executable that no longer exists (PadMap was
/// moved): registers the running one instead. An existing other copy keeps its entry.
/// Returns the new command line when it was rewritten.
pub fn repair() -> io::Result<Option<String>> {
    repair_in(RUN_KEY, &std::env::current_exe()?)
}

fn repair_in(key: &str, exe: &Path) -> io::Result<Option<String>> {
    let Some(command) = read_in(key)? else { return Ok(None) };
    if stored_exe(&command).is_some_and(|p| p.exists()) {
        return Ok(None);
    }
    write_in(key, Some(exe))?;
    Ok(Some(command_for(exe)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A throw-away key, never the real Run key.
    fn test_key() -> String {
        format!(r"Software\PadMapTest-{}", std::process::id())
    }

    fn cleanup(key: &str) {
        let _ = RegKey::predef(HKEY_CURRENT_USER).delete_subkey_all(key);
    }

    #[test]
    fn command_line_is_quoted_with_flag() {
        let c = command_for(Path::new(r"C:\Program Files\PadMap\padmap.exe"));
        assert_eq!(c, r#""C:\Program Files\PadMap\padmap.exe" --autostart"#);
    }

    #[test]
    fn write_read_remove_roundtrip() {
        let key = test_key();
        cleanup(&key);
        assert_eq!(read_in(&key).unwrap(), None);
        let exe = Path::new(r"C:\Tools\padmap.exe");
        write_in(&key, Some(exe)).unwrap();
        assert_eq!(read_in(&key).unwrap(), Some(command_for(exe)));
        write_in(&key, None).unwrap();
        assert_eq!(read_in(&key).unwrap(), None);
        // Removing twice is fine.
        write_in(&key, None).unwrap();
        cleanup(&key);
    }

    #[test]
    fn stored_command_is_parsed() {
        let p = stored_exe(r#""C:\Gui Racing Apps\PadMap\PadMap.exe" --autostart"#);
        assert_eq!(p, Some(PathBuf::from(r"C:\Gui Racing Apps\PadMap\PadMap.exe")));
        assert_eq!(stored_exe("padmap.exe --autostart"), None);
    }

    #[test]
    fn repair_rewrites_only_a_missing_executable() {
        let key = test_key() + "-repair";
        cleanup(&key);
        let me = std::env::current_exe().unwrap();
        // Nothing registered: nothing to repair.
        assert_eq!(repair_in(&key, &me).unwrap(), None);
        // Points at a file that exists: left alone.
        write_in(&key, Some(&me)).unwrap();
        assert_eq!(repair_in(&key, Path::new(r"C:\elsewhere\padmap.exe")).unwrap(), None);
        // Points at a moved/deleted file: now the running executable.
        write_in(&key, Some(Path::new(r"C:\Users\Nobody\Downloads\gone\PadMap.exe"))).unwrap();
        assert_eq!(repair_in(&key, &me).unwrap(), Some(command_for(&me)));
        assert_eq!(read_in(&key).unwrap(), Some(command_for(&me)));
        cleanup(&key);
    }
}
