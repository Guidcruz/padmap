//! "Import and export" card: native file dialogs, validation, summary, merge / replace.

use super::{with_state, AppWindow, SetUi, State};
use crate::backup::{self, ImportMode, Includes};
use crate::{autostart, hotkey, i18n};
use slint::ComponentHandle;

impl State {
    pub(super) fn transfer_wire(w: &AppWindow) {
        let g = w.global::<SetUi>();
        g.on_export(|| {
            with_state(State::export_backup);
        });
        g.on_import(|| {
            with_state(State::pick_import);
        });
        g.on_import_merge(|| {
            with_state(|st| st.apply_import(ImportMode::Merge));
        });
        g.on_import_replace(|| {
            with_state(|st| st.apply_import(ImportMode::Replace));
        });
        g.on_import_cancel(|| {
            with_state(|st| {
                st.pending_import = None;
                st.settings_sync();
            });
        });
    }

    fn includes(&self) -> Includes {
        self.window.as_ref().map_or_else(Includes::default, |w| {
            let g = w.global::<SetUi>();
            Includes { profiles: g.get_inc_profiles(), devices: g.get_inc_devices(), settings: g.get_inc_settings() }
        })
    }

    fn set_import_status(&mut self, text: String, failed: bool) {
        self.import_status = text;
        self.import_failed = failed;
        self.settings_sync();
    }

    fn export_backup(&mut self) {
        let date = backup::iso_date(backup::today());
        let file = rfd::FileDialog::new()
            .set_title(i18n::dialog_export_title())
            .add_filter(i18n::dialog_filter_name(), &["json"])
            .set_file_name(backup::suggested_file_name(&date))
            .save_file();
        let Some(path) = file else { return };
        let b = backup::export(&self.config, self.includes(), &date);
        let written = backup::to_json(&b).map_err(|e| e.to_string()).and_then(|json| {
            std::fs::write(&path, json).map_err(|e| e.to_string())
        });
        match written {
            Ok(()) => {
                self.config.last_backup = Some(date);
                self.save();
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                self.set_import_status(i18n::export_done(&name), false);
            }
            Err(e) => self.set_import_status(i18n::export_error(&e), true),
        }
    }

    fn pick_import(&mut self) {
        let file = rfd::FileDialog::new()
            .set_title(i18n::dialog_import_title())
            .add_filter(i18n::dialog_filter_name(), &["json"])
            .pick_file();
        let Some(path) = file else { return };
        self.pending_import = None;
        match std::fs::read_to_string(&path) {
            Ok(text) => match backup::parse(&text) {
                Ok(b) => {
                    self.import_status.clear();
                    self.pending_import = Some(b);
                    self.settings_sync();
                }
                Err(e) => self.set_import_status(i18n::import_error(&e), true),
            },
            Err(e) => self.set_import_status(i18n::import_io_error(&e.to_string()), true),
        }
    }

    fn apply_import(&mut self, mode: ImportMode) {
        let Some(b) = self.pending_import.take() else { return };
        match backup::apply(&self.config, &b, mode) {
            Ok(cfg) => {
                self.config = cfg;
                if b.settings.is_some() {
                    // The file decides "Start with Windows", the shortcut and the language.
                    if let Err(e) = autostart::set_enabled(self.config.settings.start_with_windows) {
                        crate::log!("autostart after import: {e}");
                    }
                    self.config.settings.start_with_windows = autostart::is_enabled();
                    self.hotkey_error = match hotkey::register(&self.config.settings.pause_hotkey) {
                        Ok(()) => String::new(),
                        Err(e) => i18n::hotkey_error(e).to_owned(),
                    };
                }
                self.commit();
                if b.settings.is_some() {
                    self.apply_language();
                }
                self.set_import_status(i18n::import_done().to_owned(), false);
            }
            Err(e) => self.set_import_status(i18n::import_error(&e), true),
        }
    }

    pub(super) fn transfer_sync(&self, g: &SetUi) {
        let last = self.config.last_backup.as_deref().and_then(parse_iso).map(i18n::date_text).unwrap_or_default();
        g.set_last_backup(last.into());
        g.set_import_pending(self.pending_import.is_some());
        let summary = self
            .pending_import
            .as_ref()
            .map(|b| {
                let exported = parse_iso(&b.exported).map(i18n::date_text).unwrap_or_default();
                i18n::import_summary(&backup::summary(b), &exported)
            })
            .unwrap_or_default();
        g.set_import_summary(summary.into());
        g.set_import_status(self.import_status.as_str().into());
        g.set_import_failed(self.import_failed);
    }
}

/// "2026-10-02" → (2026, 10, 2)
fn parse_iso(s: &str) -> Option<(i64, u32, u32)> {
    let mut it = s.split('-');
    let y = it.next()?.parse().ok()?;
    let m = it.next()?.parse().ok()?;
    let d = it.next()?.parse().ok()?;
    Some((y, m, d))
}

#[cfg(test)]
mod tests {
    #[test]
    fn iso_dates_parse() {
        assert_eq!(super::parse_iso("2026-10-02"), Some((2026, 10, 2)));
        assert_eq!(super::parse_iso("bad"), None);
    }
}
