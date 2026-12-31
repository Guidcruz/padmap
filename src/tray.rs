//! Notification-area icon, its menu, tooltip and balloon notifications.
//!
//! Created on the UI thread (the Slint/winit event loop pumps its hidden window). Clicks and
//! menu picks are forwarded to the UI thread with `slint::invoke_from_event_loop`.

use crate::i18n;
use std::cell::Cell;
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_INFO, NIF_TIP, NIIF_INFO, NIIF_NOSOUND, NIIF_WARNING, NIM_MODIFY, NOTIFYICONDATAW,
};

pub const MENU_OPEN: &str = "open";
pub const MENU_PAUSE: &str = "pause";
pub const MENU_ABOUT: &str = "about";
pub const MENU_QUIT: &str = "quit";
/// Prefix of profile items: `profile:<device id>:<profile id>`.
pub const MENU_PROFILE: &str = "profile:";

const ICON_SIZE: u32 = 32;

/// What the menu shows for one connected controller.
pub struct TrayDevice {
    pub id: String,
    pub title: String,
    pub profiles: Vec<(String, String)>,
    pub active: String,
}

pub struct TrayModel {
    pub paused: bool,
    pub tooltip: String,
    pub devices: Vec<TrayDevice>,
}

pub struct Tray {
    icon: TrayIcon,
    paused: bool,
    tooltip: String,
    /// `uID` used by tray-icon for our NOTIFYICONDATA (found on first notification).
    uid: Cell<Option<u32>>,
}

/// The embedded .ico at the display's small-icon size; the procedural logo as a fallback.
fn make_icon(paused: bool) -> Option<Icon> {
    let id = if paused { crate::win::ICON_PAUSED } else { crate::win::ICON_APP };
    let size = crate::win::small_icon_size();
    Icon::from_resource(id, Some((size, size)))
        .or_else(|_| Icon::from_rgba(crate::icon::render(ICON_SIZE, paused), ICON_SIZE, ICON_SIZE))
        .ok()
}

fn wide<const N: usize>(s: &str) -> [u16; N] {
    let mut out = [0u16; N];
    for (dst, src) in out.iter_mut().take(N - 1).zip(s.encode_utf16()) {
        *dst = src;
    }
    out
}

fn build_menu(model: &TrayModel) -> Menu {
    let menu = Menu::new();
    let open = MenuItem::with_id(MENU_OPEN, i18n::tray_open(), true, None);
    let pause = MenuItem::with_id(MENU_PAUSE, i18n::tray_pause(model.paused), true, None);
    let profiles = Submenu::new(i18n::tray_active_profile(), !model.devices.is_empty());
    for (n, d) in model.devices.iter().enumerate() {
        if n > 0 {
            let _ = profiles.append(&PredefinedMenuItem::separator());
        }
        let _ = profiles.append(&MenuItem::new(&d.title, false, None));
        for (pid, name) in &d.profiles {
            let item = CheckMenuItem::with_id(format!("{MENU_PROFILE}{}:{pid}", d.id), name, true, *pid == d.active, None);
            let _ = profiles.append(&item);
        }
    }
    let about = MenuItem::with_id(MENU_ABOUT, i18n::tray_about(), true, None);
    let quit = MenuItem::with_id(MENU_QUIT, i18n::tray_quit(), true, None);
    let _ = menu.append_items(&[
        &open,
        &pause,
        &profiles,
        &PredefinedMenuItem::separator(),
        &about,
        &quit,
    ]);
    menu
}

impl Tray {
    /// Creates the icon. `on_open` runs for clicks on the icon, `on_menu` for menu picks (with
    /// the item id); both are called on the UI thread.
    pub fn create(model: &TrayModel, on_open: fn(), on_menu: fn(String)) -> Result<Tray, tray_icon::Error> {
        TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
            let open = matches!(
                e,
                TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. }
                    | TrayIconEvent::DoubleClick { button: MouseButton::Left, .. }
            );
            if open {
                let _ = slint::invoke_from_event_loop(on_open);
            }
        }));
        MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
            let id = e.id.0;
            let _ = slint::invoke_from_event_loop(move || on_menu(id));
        }));
        let mut builder = TrayIconBuilder::new()
            .with_id("padmap")
            .with_tooltip(&model.tooltip)
            .with_menu(Box::new(build_menu(model)))
            .with_menu_on_left_click(false);
        if let Some(icon) = make_icon(model.paused) {
            builder = builder.with_icon(icon);
        }
        let icon = builder.build()?;
        Ok(Tray { icon, paused: model.paused, tooltip: model.tooltip.clone(), uid: Cell::new(None) })
    }

    /// Refreshes menu, tooltip and (when the pause state changed) the icon.
    pub fn update(&mut self, model: &TrayModel) {
        self.icon.set_menu(Some(Box::new(build_menu(model))));
        let _ = self.icon.set_tooltip(Some(&model.tooltip));
        self.tooltip.clone_from(&model.tooltip);
        if model.paused != self.paused {
            self.paused = model.paused;
            let _ = self.icon.set_icon(make_icon(model.paused));
        }
    }

    /// Shows a balloon notification (a regular notification on Windows 10/11).
    pub fn notify(&self, title: &str, body: &str, warning: bool) {
        let hwnd = HWND(self.icon.window_handle() as _);
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            ..Default::default()
        };
        // tray-icon does not expose its icon id; find it once (only our icon lives on hwnd).
        let uid = match self.uid.get() {
            Some(u) => u,
            None => {
                let found = (0..32u32).find(|&u| {
                    let mut probe = nid;
                    probe.uID = u;
                    probe.uFlags = NIF_TIP;
                    probe.szTip = wide::<128>(&self.tooltip);
                    // SAFETY: valid NOTIFYICONDATAW; NIM_MODIFY fails for unknown ids.
                    unsafe { Shell_NotifyIconW(NIM_MODIFY, &probe).as_bool() }
                });
                match found {
                    Some(u) => {
                        self.uid.set(Some(u));
                        u
                    }
                    None => return,
                }
            }
        };
        nid.uID = uid;
        nid.uFlags = NIF_INFO;
        nid.szInfoTitle = wide::<64>(title);
        nid.szInfo = wide::<256>(body);
        nid.dwInfoFlags = (if warning { NIIF_WARNING } else { NIIF_INFO }) | NIIF_NOSOUND;
        // SAFETY: valid NOTIFYICONDATAW for our own icon.
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }
}
