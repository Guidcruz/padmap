//! Window lifecycle (close to tray destroys the window), tray icon/menu and notifications.

use super::{with_state, State};
use crate::engine::Command;
use crate::i18n;
use crate::tray::{self, Tray, TrayDevice, TrayModel};
use std::time::Duration;

/// Connection notifications are skipped right after start-up (initial enumeration).
const NOTIFY_GRACE: Duration = Duration::from_secs(5);

/// Creates the tray icon. Call on the UI thread after [`super::install`].
pub fn create_tray() {
    with_state(|st| {
        let model = st.tray_model();
        match Tray::create(&model, on_tray_open, on_tray_menu) {
            Ok(t) => st.tray = Some(t),
            Err(e) => crate::log!("tray icon unavailable: {e}"),
        }
        if let Some((title, body)) = st.pending_notice.take() {
            st.notify(&title, &body, true);
        }
    });
}

fn on_tray_open() {
    super::show_window_on(None);
}

fn on_tray_menu(id: String) {
    match id.as_str() {
        tray::MENU_OPEN => super::show_window_on(None),
        tray::MENU_ABOUT => super::show_window_on(Some(3)),
        tray::MENU_PAUSE => {
            with_state(State::toggle_pause);
        }
        tray::MENU_QUIT => {
            let _ = slint::quit_event_loop();
        }
        other => {
            if let Some(rest) = other.strip_prefix(tray::MENU_PROFILE) {
                if let Some((device_id, profile_id)) = rest.split_once(':') {
                    let (device_id, profile_id) = (device_id.to_owned(), profile_id.to_owned());
                    with_state(|st| st.engine.send(Command::SwitchProfile { device_id, profile_id }));
                }
            }
        }
    }
}

impl State {
    pub(super) fn tray_model(&self) -> TrayModel {
        let connected: Vec<&crate::config::Device> =
            self.sorted_devices().into_iter().filter(|d| self.connected.contains_key(&d.id)).collect();
        let auto = connected.iter().find(|d| self.auto_profile_for(d).is_some());
        let profile = auto.or(connected.first()).map(|d| self.profile_shown(d));
        TrayModel {
            paused: self.paused,
            tooltip: i18n::tray_tooltip(self.paused, profile.as_deref()),
            devices: connected
                .iter()
                .map(|d| TrayDevice {
                    id: d.id.clone(),
                    title: format!("#{} {}", d.slot, if d.alias.is_empty() { &d.name } else { &d.alias }),
                    profiles: d.profiles.iter().map(|p| (p.id.clone(), p.name.clone())).collect(),
                    active: d
                        .profiles
                        .iter()
                        .find(|p| p.name == self.effective_profile_name(d))
                        .map(|p| p.id.clone())
                        .unwrap_or_else(|| d.active_profile.clone()),
                })
                .collect(),
        }
    }

    /// Refreshes the tray menu, tooltip and icon from the current state.
    pub(super) fn tray_sync(&mut self) {
        let model = self.tray_model();
        if let Some(t) = self.tray.as_mut() {
            t.update(&model);
        }
    }

    pub(super) fn notify(&self, title: &str, body: &str, warning: bool) {
        if let Some(t) = &self.tray {
            t.notify(title, body, warning);
        }
    }

    /// Connect / disconnect notification, if enabled and not during start-up.
    pub(super) fn notify_device(&self, device_id: &str, connected: bool) {
        if !self.config.settings.notify_device_changes || self.started.elapsed() < NOTIFY_GRACE {
            return;
        }
        let Some(d) = self.config.device_by_id(device_id) else { return };
        let title = if connected { i18n::notify_connected() } else { i18n::notify_disconnected() };
        let name = if d.alias.is_empty() { &d.name } else { &d.alias };
        self.notify(title, &format!("#{} {name}", d.slot), false);
    }

    /// "Close to tray": the window component is dropped to free its memory; the event loop,
    /// the tray icon and the input thread keep running. `show_window` rebuilds it.
    pub(super) fn destroy_window(&mut self) {
        self.map_cancel_modes_public();
        self.stop_hotkey_recording_public();
        self.refresh_timer = None;
        self.monitor_shape = None;
        self.engine.send(Command::SetMonitor(false));
        if crate::win::foreground_is_ours() {
            self.return_focus();
        }
        if let Some(w) = self.window.take() {
            let _ = slint::ComponentHandle::hide(&w);
        }
    }
}
