//! "Settings" and "About" screens, the global pause shortcut and live language switching.

use super::{with_state, AboutUi, AppWindow, SetUi, State};
use crate::config::{self, Language};
use crate::engine::Command;
use crate::{autostart, hotkey, i18n, keycapture};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::path::Path;
use windows::core::{w, HSTRING};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

/// Paths longer than this are shortened in the middle on the About screen.
const PATH_MAX_CHARS: usize = 60;

fn language_index(l: Language) -> i32 {
    match l {
        Language::Auto => 0,
        Language::PtBr => 1,
        Language::En => 2,
    }
}

fn language_from_index(i: i32) -> Language {
    match i {
        1 => Language::PtBr,
        2 => Language::En,
        _ => Language::Auto,
    }
}

/// "C:\Users\…\PadMap" style shortening that keeps both ends visible.
pub fn elide_middle(s: &str, max: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max || max < 5 {
        return s.to_owned();
    }
    let keep = max - 1;
    let head = keep / 2;
    let tail = keep - head;
    let mut out: String = chars[..head].iter().collect();
    out.push('…');
    out.extend(&chars[chars.len() - tail..]);
    out
}

/// Current calendar year.
pub fn current_year() -> i64 {
    crate::backup::today().0
}

/// Opens a folder in Explorer, creating it first if needed.
pub fn open_folder(path: &Path) -> bool {
    if std::fs::create_dir_all(path).is_err() {
        return false;
    }
    // SAFETY: plain ShellExecuteW call with owned wide strings.
    let r = unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(path.as_os_str()), None, None, SW_SHOWNORMAL) };
    // Values above 32 mean success.
    r.0 as isize > 32
}

/// Called by the global hotkey (see hotkey.rs).
pub(super) fn on_pause_hotkey() {
    crate::log!("pause shortcut received");
    with_state(State::toggle_pause);
}

fn on_hotkey_recorded(keys: Vec<String>) {
    with_state(|st| st.settings_hotkey_recorded(keys));
}

fn open_config_dir() {
    with_state(|st| {
        let ok = config::config_dir().map(|d| open_folder(&d)).unwrap_or(false);
        st.settings_message = if ok { String::new() } else { i18n::err_open_folder().to_owned() };
        st.settings_sync();
    });
}

impl State {
    /// Registers the pause shortcut from the config. Called once at start-up.
    pub(super) fn init_hotkey(&mut self) {
        let result = hotkey::init(on_pause_hotkey, super::show_window).and_then(|()| hotkey::register(&self.config.settings.pause_hotkey));
        self.hotkey_error = match result {
            Ok(()) => String::new(),
            Err(e) => {
                crate::log!("pause hotkey not registered: {e}");
                i18n::hotkey_error(e).to_owned()
            }
        };
    }

    pub(super) fn settings_wire(w: &AppWindow) {
        let g = w.global::<SetUi>();
        g.on_set_start_with_windows(|on| {
            with_state(|st| st.set_start_with_windows(on));
        });
        g.on_set_start_minimized(|on| {
            with_state(|st| {
                st.config.settings.start_minimized = on;
                st.commit();
            });
        });
        g.on_set_close_to_tray(|on| {
            with_state(|st| {
                st.config.settings.close_to_tray = on;
                st.commit();
            });
        });
        g.on_set_notify_devices(|on| {
            with_state(|st| {
                st.config.settings.notify_device_changes = on;
                st.commit();
            });
        });
        g.on_set_vibrate_switch(|on| {
            with_state(|st| {
                st.config.settings.vibrate_on_profile_switch = on;
                st.commit();
            });
        });
        g.on_record_hotkey(|| {
            with_state(State::start_hotkey_recording);
        });
        g.on_cancel_hotkey(|| {
            with_state(|st| {
                st.stop_hotkey_recording();
                st.settings_sync();
            });
        });
        g.on_clear_hotkey(|| {
            with_state(|st| {
                hotkey::unregister();
                st.config.settings.pause_hotkey.clear();
                st.hotkey_error.clear();
                st.commit();
            });
        });
        g.on_set_language(|i| {
            with_state(|st| st.set_language(language_from_index(i)));
        });
        g.on_open_config_dir(open_config_dir);
        w.global::<AboutUi>().on_open_config_dir(open_config_dir);
    }

    fn set_start_with_windows(&mut self, on: bool) {
        self.settings_message = match autostart::set_enabled(on) {
            Ok(()) => String::new(),
            Err(e) => i18n::err_autostart(&e.to_string()),
        };
        // Always show what the registry really says.
        self.config.settings.start_with_windows = autostart::is_enabled();
        self.commit();
    }

    fn set_language(&mut self, lang: Language) {
        if self.config.settings.language == lang {
            return;
        }
        self.config.settings.language = lang;
        self.save();
        self.apply_language();
    }

    /// Applies the configured language to Slint texts and to every Rust-generated text.
    pub(super) fn apply_language(&mut self) {
        let lang = i18n::resolve(self.config.settings.language);
        i18n::set_current(lang);
        if self.window.is_some() {
            if let Err(e) = slint::select_bundled_translation(i18n::slint_code(lang)) {
                crate::log!("translation not applied: {e:?}");
            }
        }
        if !self.hotkey_error.is_empty() {
            // Re-translate the pending error.
            self.init_hotkey();
        }
        self.sync_all();
        self.map_sync_all();
        self.settings_sync();
        self.tray_sync();
    }

    fn start_hotkey_recording(&mut self) {
        // The current shortcut must not pause the mapping while a new one is typed.
        hotkey::unregister();
        match keycapture::start(on_hotkey_recorded) {
            Ok(()) => {
                self.hotkey_recording = true;
                self.engine.send(Command::SetSuspended(true));
            }
            Err(e) => {
                crate::log!("keyboard capture failed: {e}");
                let _ = hotkey::register(&self.config.settings.pause_hotkey);
            }
        }
        self.settings_sync();
    }

    /// Leaving the Settings screen cancels a shortcut recording in progress.
    pub(super) fn stop_hotkey_recording_public(&mut self) {
        if self.hotkey_recording {
            self.stop_hotkey_recording();
            self.settings_sync();
        }
    }

    fn stop_hotkey_recording(&mut self) {
        if self.hotkey_recording {
            keycapture::stop();
            self.hotkey_recording = false;
            self.engine.send(Command::SetSuspended(false));
            let _ = hotkey::register(&self.config.settings.pause_hotkey);
        }
    }

    fn settings_hotkey_recorded(&mut self, keys: Vec<String>) {
        self.stop_hotkey_recording();
        if keys.is_empty() {
            // The recording ended without a combination: the old shortcut is back in place.
            return self.settings_sync();
        }
        let combo = keys.join("+");
        match hotkey::parse(&combo).and_then(|_| hotkey::register(&combo)) {
            Ok(()) => {
                self.config.settings.pause_hotkey = combo;
                self.hotkey_error.clear();
                self.commit();
            }
            Err(e) => {
                // Keep the previous shortcut working.
                let _ = hotkey::register(&self.config.settings.pause_hotkey);
                self.hotkey_error = i18n::hotkey_error(e).to_owned();
                self.settings_sync();
            }
        }
    }

    /// Display form of the pause shortcut ("Ctrl+Alt+P", localized key names).
    pub(super) fn hotkey_display(&self) -> Vec<String> {
        self.config
            .settings
            .pause_hotkey
            .split('+')
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .map(i18n::key_label)
            .collect()
    }

    pub(super) fn settings_sync(&self) {
        let Some(w) = &self.window else { return };
        let s = &self.config.settings;
        let g = w.global::<SetUi>();
        g.set_start_with_windows(s.start_with_windows);
        g.set_start_minimized(s.start_minimized);
        g.set_close_to_tray(s.close_to_tray);
        g.set_notify_devices(s.notify_device_changes);
        g.set_vibrate_switch(s.vibrate_on_profile_switch);
        let keys: Vec<SharedString> = self.hotkey_display().into_iter().map(Into::into).collect();
        g.set_hotkey_keys(ModelRc::new(VecModel::from(keys)));
        g.set_hotkey_recording(self.hotkey_recording);
        g.set_hotkey_error(self.hotkey_error.as_str().into());
        g.set_language(language_index(s.language));
        g.set_message(self.settings_message.as_str().into());
        let dir = config::config_dir().map(|d| d.display().to_string()).unwrap_or_default();
        g.set_config_dir(dir.as_str().into());
        w.set_pause_hotkey(self.hotkey_display().join("+").into());

        self.transfer_sync(&g);
        self.auto_sync(&g);

        let about = w.global::<AboutUi>();
        about.set_version(env!("CARGO_PKG_VERSION").into());
        about.set_year(current_year().to_string().into());
        about.set_config_dir(elide_middle(&dir, PATH_MAX_CHARS).into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn middle_elision_keeps_both_ends() {
        let p = r"C:\Users\someone-with-a-very-long-name\AppData\Roaming\PadMap";
        let e = elide_middle(p, 30);
        assert_eq!(e.chars().count(), 30);
        assert!(e.starts_with(r"C:\Users\"));
        assert!(e.ends_with("PadMap"));
        assert!(e.contains('…'));
        assert_eq!(elide_middle("short", 30), "short");
    }
}
