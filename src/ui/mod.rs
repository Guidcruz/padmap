//! Bridge between the Slint window and the application state.
//!
//! All state lives in [`State`], outside the window, so the window can be destroyed when it is
//! closed to the tray and rebuilt later. The input thread wakes the UI through
//! [`on_engine_notify`]; while a window is open a ~30 Hz timer also drains the raw input stream
//! for the input monitor.

slint::include_modules!();

mod auto;
mod mapping;
mod settings;
mod shell;
mod transfer;

pub use shell::create_tray;

use crate::config::{self, Config, DeviceKind, HatDirection, Input};
use crate::devices::{DeviceInfo, RawInput};
use crate::engine::{Command, EngineEvent, EngineHandle};
use crate::i18n;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Input monitor refresh period (≤ 30 updates per second).
const REFRESH: Duration = Duration::from_millis(33);
/// How long a card stays highlighted after its controller sent input.
const FLASH: Duration = Duration::from_millis(350);
const LOG_LINES: usize = 8;
const IDENTIFY_RUMBLE_MS: u32 = 700;

const HATS: [HatDirection; 4] = [HatDirection::Up, HatDirection::Down, HatDirection::Left, HatDirection::Right];

/// Live state of one connected controller, as seen by the monitor.
#[derive(Default)]
struct Live {
    buttons: HashMap<u32, bool>,
    axes: HashMap<u32, f32>,
    hat: [bool; 4],
    last_input: Option<Instant>,
}

/// What the monitor's models currently show (to rebuild them only when the layout changes).
#[derive(PartialEq, Eq, Clone)]
struct MonitorShape {
    device_id: String,
    button_codes: Vec<u32>,
    hats: bool,
    axis_codes: Vec<u32>,
}

pub struct State {
    config: Config,
    config_path: Option<PathBuf>,
    engine: EngineHandle,
    connected: HashMap<String, DeviceInfo>,
    live: HashMap<String, Live>,
    log: VecDeque<String>,
    paused: bool,
    /// Pause requests sent to the input thread and not confirmed yet.
    pause_pending: u32,
    auto_profile: Option<String>,
    /// Devices switched by hand while the automatic rule was on: the engine then leaves them on
    /// that profile until the rule changes (or they reconnect).
    auto_overridden: HashSet<String>,
    selected_id: Option<String>,

    window: Option<AppWindow>,
    refresh_timer: Option<slint::Timer>,
    devices_model: Rc<VecModel<DeviceCard>>,
    buttons_model: Rc<VecModel<MonButton>>,
    axes_model: Rc<VecModel<MonAxis>>,
    log_model: Rc<VecModel<SharedString>>,
    monitor_shape: Option<MonitorShape>,
    map: mapping::MapState,
    hotkey_error: String,
    hotkey_recording: bool,
    /// Error shown at the top of the Settings screen.
    settings_message: String,
    tray: Option<crate::tray::Tray>,
    /// Notification to show once the tray icon exists (title, body).
    pending_notice: Option<(String, String)>,
    started: Instant,
    /// A validated backup waiting for "merge" / "replace".
    pending_import: Option<crate::backup::Backup>,
    import_status: String,
    import_failed: bool,
    rule_error: String,
    open_programs: Vec<String>,
    /// Foreground-program watcher (only while automatic rules exist).
    auto_timer: Option<slint::Timer>,
    /// Remembers the program in use, for handing the focus back (see track_foreground).
    focus_timer: Option<slint::Timer>,
    /// Profile name currently forced by an automatic rule.
    auto_applied: Option<String>,
    /// Window state seen by the last refresh tick (to detect restore / reactivation).
    was_minimized: bool,
    was_foreground: bool,
    /// The program that had the focus before PadMap (gets it back when PadMap is minimized).
    last_external: Option<isize>,
    /// Attempts left to hand the focus back after minimizing.
    focus_retries: u8,
}

thread_local! {
    /// The application state, owned by the UI (main) thread.
    static STATE: RefCell<Option<Rc<RefCell<State>>>> = const { RefCell::new(None) };
}

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    let rc = STATE.with(|s| s.borrow().clone())?;
    // A callback can fire while the state is already borrowed (e.g. during a model update):
    // skip instead of panicking.
    let mut st = rc.try_borrow_mut().ok()?;
    Some(f(&mut st))
}

/// Installs the application state. Must be called on the UI thread before the event loop runs.
pub fn install(
    config: Config,
    config_path: Option<PathBuf>,
    engine: EngineHandle,
    paused: bool,
    pending_notice: Option<(String, String)>,
) {
    let state = State {
        config,
        config_path,
        engine,
        connected: HashMap::new(),
        live: HashMap::new(),
        log: VecDeque::new(),
        paused,
        pause_pending: 0,
        auto_profile: None,
        auto_overridden: HashSet::new(),
        selected_id: None,
        window: None,
        refresh_timer: None,
        devices_model: Rc::new(VecModel::default()),
        buttons_model: Rc::new(VecModel::default()),
        axes_model: Rc::new(VecModel::default()),
        log_model: Rc::new(VecModel::default()),
        monitor_shape: None,
        map: mapping::MapState::default(),
        hotkey_error: String::new(),
        hotkey_recording: false,
        settings_message: String::new(),
        tray: None,
        pending_notice,
        started: Instant::now(),
        pending_import: None,
        import_status: String::new(),
        import_failed: false,
        rule_error: String::new(),
        open_programs: Vec::new(),
        auto_timer: None,
        focus_timer: None,
        auto_applied: None,
        was_minimized: false,
        was_foreground: true,
        last_external: None,
        focus_retries: 0,
    };
    STATE.with(|s| *s.borrow_mut() = Some(Rc::new(RefCell::new(state))));
    with_state(|st| {
        st.init_hotkey();
        st.auto_restart();
        let timer = slint::Timer::default();
        timer.start(slint::TimerMode::Repeated, Duration::from_millis(500), || {
            with_state(State::track_foreground);
        });
        st.focus_timer = Some(timer);
    });
}


/// Called (via `invoke_from_event_loop`) when the input thread queued a non-input event.
pub fn on_engine_notify() {
    with_state(State::drain_events);
}

/// Opens the main window, or brings it to the front if it already exists.
pub fn show_window() {
    show_window_on(None);
}

/// Like [`show_window`], optionally switching to a page (3 = About).
pub fn show_window_on(page: Option<i32>) {
    let created = with_state(|st| {
        if let Some(w) = &st.window {
            if let Some(p) = page {
                w.set_page(p);
            }
            let _ = w.show();
            crate::win::bring_to_front("PadMap");
            return Ok(false);
        }
        let r = st.create_window().map(|_| true);
        if let (Some(p), Some(w)) = (page, &st.window) {
            w.set_page(p);
        }
        r
    });
    match created {
        Some(Ok(true)) => {
            // The native window only exists once the event loop has processed the show request.
            for delay in [50u64, 300, 1000] {
                slint::Timer::single_shot(Duration::from_millis(delay), || {
                    crate::win::style_main_window("PadMap");
                    crate::win::install_minimize_hook("PadMap");
                });
            }
        }
        Some(Ok(false)) | None => {}
        Some(Err(e)) => crate::log!("could not create the window: {e}"),
    }
}

/// Stops the input thread (releasing every key) before the process exits.
pub fn shutdown() {
    let state = STATE.with(|s| s.borrow_mut().take());
    if let Some(rc) = state {
        if let Ok(mut st) = rc.try_borrow_mut() {
            st.refresh_timer = None;
            st.window = None;
            st.tray = None;
            st.auto_timer = None;
            st.focus_timer = None;
            crate::hotkey::unregister();
            crate::keycapture::stop();
            st.engine.shutdown();
        }
    }
}

fn kind_index(k: DeviceKind) -> i32 {
    match k {
        DeviceKind::Gamepad => 0,
        DeviceKind::Wheel => 1,
        DeviceKind::Joystick => 2,
        DeviceKind::Arcade => 3,
        DeviceKind::Generic => 4,
    }
}

fn kind_from_index(i: i32) -> DeviceKind {
    match i {
        0 => DeviceKind::Gamepad,
        1 => DeviceKind::Wheel,
        2 => DeviceKind::Joystick,
        3 => DeviceKind::Arcade,
        _ => DeviceKind::Generic,
    }
}

fn hat_index(d: HatDirection) -> usize {
    HATS.iter().position(|h| *h == d).unwrap_or(0)
}

impl State {
    // ----- window lifecycle -----

    fn create_window(&mut self) -> Result<(), slint::PlatformError> {
        let w = AppWindow::new()?;
        // Translations live in Slint's global context, which exists once a component does.
        let lang = i18n::current();
        if let Err(e) = slint::select_bundled_translation(i18n::slint_code(lang)) {
            crate::log!("translation not applied: {e:?}");
        }
        w.global::<Theme>().set_mono(crate::win::mono_font_family().into());

        w.set_devices(ModelRc::from(self.devices_model.clone()));
        w.set_mon_buttons(ModelRc::from(self.buttons_model.clone()));
        w.set_mon_axes(ModelRc::from(self.axes_model.clone()));
        w.set_mon_log(ModelRc::from(self.log_model.clone()));

        w.on_rescan(|| {
            with_state(|st| st.engine.send(Command::Rescan));
        });
        w.on_select_device(|i| {
            with_state(|st| st.select_index(i));
        });
        w.on_rename_device(|id, alias| {
            with_state(|st| st.rename(&id, &alias));
        });
        w.on_set_device_kind(|id, k| {
            with_state(|st| st.set_kind(&id, kind_from_index(k)));
        });
        w.on_identify_device(|id| {
            with_state(|st| {
                st.selected_id = Some(id.to_string());
                st.engine.send(Command::Rumble { device_id: id.to_string(), ms: IDENTIFY_RUMBLE_MS });
                st.sync_monitor();
            });
        });
        w.on_map_device(|id| {
            with_state(|st| {
                st.map_open_device(&id);
                if let Some(w) = &st.window {
                    w.set_page(1);
                }
            });
        });
        w.on_page_changed(|page| {
            with_state(|st| {
                st.map_on_page(page);
                if page == 2 {
                    st.refresh_open_programs();
                } else {
                    st.stop_hotkey_recording_public();
                }
            });
        });
        State::map_wire(&w);
        State::settings_wire(&w);
        State::transfer_wire(&w);
        State::auto_wire(&w);
        w.on_forget_device(|id| {
            with_state(|st| st.forget(&id));
        });
        w.on_toggle_pause(|| {
            with_state(State::toggle_pause);
        });
        w.window().on_close_requested(|| {
            let to_tray = with_state(|st| st.config.settings.close_to_tray && st.tray.is_some()).unwrap_or(false);
            if to_tray {
                // Drop the component outside of its own callback.
                slint::Timer::single_shot(Duration::ZERO, || {
                    with_state(State::destroy_window);
                });
            } else {
                let _ = slint::quit_event_loop();
            }
            slint::CloseRequestResponse::HideWindow
        });

        self.window = Some(w);
        self.sync_all();
        self.map_sync_all();
        self.settings_sync();

        let timer = slint::Timer::default();
        timer.start(slint::TimerMode::Repeated, REFRESH, || {
            with_state(State::refresh_tick);
        });
        self.refresh_timer = Some(timer);
        self.engine.send(Command::SetMonitor(true));

        if let Some(w) = &self.window {
            w.show()?;
        }
        Ok(())
    }

    // ----- engine events -----

    fn drain_events(&mut self) {
        let mut devices_dirty = false;
        let mut monitor_dirty = false;
        while let Ok(ev) = self.engine.events.try_recv() {
            match ev {
                EngineEvent::DeviceCreated(d) => {
                    if self.config.device_by_id(&d.id).is_none() {
                        self.config.devices.push(*d);
                        self.save();
                    }
                    devices_dirty = true;
                }
                EngineEvent::DeviceRenamed { device_id, name, kind } => {
                    if let Some(d) = self.config.devices.iter_mut().find(|d| d.id == device_id) {
                        d.name = name;
                        // A kind the user picked meanwhile wins.
                        if d.kind == DeviceKind::Generic {
                            d.kind = kind;
                        }
                        self.save();
                    }
                    devices_dirty = true;
                }
                EngineEvent::DeviceConnected { device_id, info } => {
                    if self.selected_id.as_ref().is_none_or(|s| !self.connected.contains_key(s)) {
                        self.selected_id = Some(device_id.clone());
                    }
                    if !self.connected.contains_key(&device_id) {
                        self.notify_device(&device_id, true);
                        // Reattached: the engine applies the automatic rule to it again.
                        self.auto_overridden.remove(&device_id);
                    }
                    self.live.entry(device_id.clone()).or_default();
                    self.connected.insert(device_id, info);
                    devices_dirty = true;
                    monitor_dirty = true;
                }
                EngineEvent::DeviceDisconnected { device_id, .. } => {
                    self.notify_device(&device_id, false);
                    self.connected.remove(&device_id);
                    self.live.remove(&device_id);
                    devices_dirty = true;
                    monitor_dirty = true;
                }
                EngineEvent::ProfileSwitched { device_id, profile_id } => {
                    if self.auto_profile.is_some() {
                        self.auto_overridden.insert(device_id.clone());
                    }
                    if let Some(d) = self.config.devices.iter_mut().find(|d| d.id == device_id) {
                        d.active_profile = profile_id;
                        self.save();
                    }
                    self.map_follow_active();
                    devices_dirty = true;
                }
                EngineEvent::AutoProfile(name) => {
                    // A new rule (or none) applies to every controller again.
                    self.auto_overridden.clear();
                    self.auto_profile = name;
                    self.map_follow_active();
                    devices_dirty = true;
                }
                EngineEvent::Paused(p) => {
                    // The window already shows the requested state (see toggle_pause); only the
                    // answer to the last request may correct it.
                    self.pause_pending = self.pause_pending.saturating_sub(1);
                    if self.pause_pending == 0 && p != self.paused {
                        self.show_paused(p);
                    }
                }
                EngineEvent::Input { device_id, input } => {
                    self.on_input(&device_id, input);
                    self.map_on_input(&device_id, input);
                    monitor_dirty = true;
                }
                EngineEvent::Fired { device_id, input, action } => {
                    self.on_fired(&device_id, &input, &action);
                    monitor_dirty = true;
                }
                EngineEvent::OutputBlocked { exe, elevated } => {
                    self.notify(i18n::notify_blocked_title(), &i18n::notify_blocked(&exe, elevated), true);
                }
                EngineEvent::Stopped => {}
            }
        }
        if devices_dirty {
            self.tray_sync();
        }
        if self.window.is_some() {
            if devices_dirty {
                self.sync_devices();
                self.sync_status();
            }
            if monitor_dirty || devices_dirty {
                self.sync_monitor();
            }
            if devices_dirty {
                self.map_sync_all();
            }
        }
    }

    fn slot_of(&self, device_id: &str) -> u32 {
        self.config.device_by_id(device_id).map_or(0, |d| d.slot)
    }

    fn input_label(&self, device_id: &str, input: &Input) -> String {
        let xinput = self.connected.get(device_id).is_some_and(|i| i.xinput);
        let device = self.config.device_by_id(device_id);
        let kind = device.map_or(DeviceKind::Generic, |d| d.kind);
        let vid = device.map_or("", |d| d.vendor_id.as_str());
        let pid = device.map_or("", |d| d.product_id.as_str());
        match input {
            Input::Button { code, .. } => i18n::button_label(xinput, vid, pid, *code),
            Input::Axis { code, direction, .. } => {
                let sign = if *direction == config::AxisDirection::Positive { "+" } else { "−" };
                format!("{} {sign}", i18n::axis_label(xinput, kind, vid, *code))
            }
            Input::Hat { direction } => i18n::hat_label(*direction),
        }
    }

    fn push_log(&mut self, line: String) {
        self.log.push_front(line);
        self.log.truncate(LOG_LINES);
    }

    fn on_input(&mut self, device_id: &str, input: RawInput) {
        let live = self.live.entry(device_id.to_owned()).or_default();
        live.last_input = Some(Instant::now());
        let press = match input {
            RawInput::Button { code, pressed } => {
                live.buttons.insert(code, pressed);
                pressed.then_some(Input::Button { code, label: None })
            }
            RawInput::Axis { code, value } => {
                live.axes.insert(code, value);
                None
            }
            RawInput::Hat { direction, pressed } => {
                live.hat[hat_index(direction)] = pressed;
                pressed.then_some(Input::Hat { direction })
            }
        };
        if let Some(inp) = press {
            let line = format!("#{} {} {}", self.slot_of(device_id), self.input_label(device_id, &inp), i18n::pressed());
            self.push_log(line);
        }
    }

    fn on_fired(&mut self, device_id: &str, input: &Input, action: &config::Action) {
        let device = self.config.device_by_id(device_id);
        let text = i18n::action_text(action, |pid| {
            device.and_then(|d| d.profile(pid)).map(|p| p.name.clone())
        });
        let head = format!("#{} {}", self.slot_of(device_id), self.input_label(device_id, input));
        // Append to the matching "pressed" line when it is the latest one.
        if let Some(first) = self.log.front_mut() {
            if first.starts_with(&head) && !first.contains('→') {
                first.push_str(&format!(" → {text}"));
                return;
            }
        }
        self.push_log(format!("{head} → {text}"));
    }

    // ----- user actions -----

    fn save(&self) {
        if let Some(p) = &self.config_path {
            if let Err(e) = config::save(p, &self.config) {
                crate::log!("could not save config: {e}");
            }
        }
    }

    /// Saves the config and hands it to the input thread.
    fn commit(&mut self) {
        self.save();
        self.engine.send(Command::ReplaceConfig(Box::new(self.config.clone())));
        self.sync_devices();
        self.sync_status();
        self.sync_monitor();
        self.map_sync_all();
        self.settings_sync();
        self.tray_sync();
        self.auto_restart();
    }

    /// Pause / resume (button, tray menu, global shortcut). The window and the tray icon switch
    /// at once: the input thread only reads commands between two waits (up to ~0.1 s), and
    /// waiting for its answer made the button feel stuck.
    pub(super) fn toggle_pause(&mut self) {
        let paused = !self.paused;
        self.show_paused(paused);
        self.pause_pending += 1;
        self.engine.send(Command::SetPaused(paused));
    }

    fn show_paused(&mut self, paused: bool) {
        self.paused = paused;
        self.sync_status();
        self.tray_sync();
    }

    fn select_index(&mut self, i: i32) {
        let id = usize::try_from(i).ok().and_then(|i| self.devices_model.row_data(i)).map(|d| d.id.to_string());
        if id.is_some() {
            self.selected_id = id;
            self.sync_monitor();
        }
    }

    fn rename(&mut self, id: &str, alias: &str) {
        if let Some(d) = self.config.devices.iter_mut().find(|d| d.id == id) {
            d.alias = alias.trim().to_owned();
            self.commit();
        }
    }

    fn set_kind(&mut self, id: &str, kind: DeviceKind) {
        if let Some(d) = self.config.devices.iter_mut().find(|d| d.id == id) {
            if d.kind != kind {
                d.kind = kind;
                self.commit();
            }
        }
    }

    fn forget(&mut self, id: &str) {
        self.config.devices.retain(|d| d.id != id);
        if self.selected_id.as_deref() == Some(id) {
            self.selected_id = None;
        }
        self.connected.remove(id);
        self.live.remove(id);
        self.commit();
    }

    // ----- model sync -----

    fn sync_all(&mut self) {
        self.sync_devices();
        self.sync_status();
        self.sync_monitor();
    }

    /// The automatic rule's profile, when the rule currently drives this device (it has a
    /// profile with that name and was not switched by hand since).
    pub(super) fn auto_profile_for(&self, d: &config::Device) -> Option<&str> {
        let name = self.auto_profile.as_deref()?;
        (!self.auto_overridden.contains(&d.id) && d.profiles.iter().any(|p| p.name == name)).then_some(name)
    }

    /// Profile currently in use by a device (auto rule override included).
    fn effective_profile_name(&self, d: &config::Device) -> String {
        if let Some(name) = self.auto_profile_for(d) {
            return name.to_owned();
        }
        d.profile(&d.active_profile).map(|p| p.name.clone()).unwrap_or_default()
    }

    /// Profile name for display, marked when an automatic rule chose it.
    fn profile_shown(&self, d: &config::Device) -> String {
        let name = self.effective_profile_name(d);
        if self.auto_profile_for(d).is_some() {
            format!("{name} ({})", i18n::auto_tag())
        } else {
            name
        }
    }

    fn sorted_devices(&self) -> Vec<&config::Device> {
        let mut v: Vec<&config::Device> = self.config.devices.iter().collect();
        // Connected first, then by slot number.
        v.sort_by_key(|d| (!self.connected.contains_key(&d.id), d.slot));
        v
    }

    fn card(&self, d: &config::Device, now: Instant) -> DeviceCard {
        let info = self.connected.get(&d.id);
        let flash = self
            .live
            .get(&d.id)
            .and_then(|l| l.last_input)
            .is_some_and(|t| now.duration_since(t) < FLASH);
        DeviceCard {
            id: d.id.clone().into(),
            slot: d.slot as i32,
            title: if d.alias.is_empty() { d.name.clone().into() } else { d.alias.clone().into() },
            alias: d.alias.clone().into(),
            name: d.name.clone().into(),
            connected: info.is_some(),
            status: i18n::connection_status(info.is_some(), info.is_some_and(|i| i.wireless)).into(),
            vidpid: format!("{}:{}", d.vendor_id, d.product_id).into(),
            counts: info.map(|i| i18n::input_counts(i.buttons, i.axes)).unwrap_or_default().into(),
            profile: i18n::profile_label(&self.profile_shown(d)).into(),
            kind: kind_index(d.kind),
            can_vibrate: info.is_some_and(|i| i.can_vibrate),
            flash,
        }
    }

    fn sync_devices(&mut self) {
        let now = Instant::now();
        let cards: Vec<DeviceCard> = self.sorted_devices().into_iter().map(|d| self.card(d, now)).collect();
        let selected = self
            .selected_id
            .as_ref()
            .and_then(|id| cards.iter().position(|c| c.id.as_str() == id))
            .map_or(-1, |i| i as i32);
        if self.devices_model.row_count() == cards.len() {
            for (i, c) in cards.into_iter().enumerate() {
                if self.devices_model.row_data(i).as_ref() != Some(&c) {
                    self.devices_model.set_row_data(i, c);
                }
            }
        } else {
            self.devices_model.set_vec(cards);
        }
        if let Some(w) = &self.window {
            w.set_selected_device(selected);
        }
    }

    fn sync_status(&self) {
        let Some(w) = &self.window else { return };
        let connected: Vec<&config::Device> =
            self.sorted_devices().into_iter().filter(|d| self.connected.contains_key(&d.id)).collect();
        // An automatic rule wins the status line; otherwise the first connected controller.
        let auto = connected.iter().find(|d| self.auto_profile_for(d).is_some());
        let profile = auto.or(connected.first()).map(|d| self.profile_shown(d));
        w.set_paused(self.paused);
        w.set_status_line(i18n::status_line(connected.len() as u32, profile.as_deref()).into());
    }

    fn monitor_shape(&self, device_id: &str, info: &DeviceInfo) -> MonitorShape {
        let button_codes = if info.xinput { i18n::XINPUT_BUTTON_ORDER.to_vec() } else { (0..info.buttons).collect() };
        let axis_codes = if info.xinput {
            (0..6).collect()
        } else {
            let vid = self.config.device_by_id(device_id).map_or("", |d| d.vendor_id.as_str());
            i18n::axis_order(vid, info.axes).into_iter().map(|i| (1 << 16) | i).collect()
        };
        MonitorShape { device_id: device_id.to_owned(), button_codes, hats: info.xinput || info.hats > 0, axis_codes }
    }

    /// Rebuilds or updates the input monitor models for the selected device.
    fn sync_monitor(&mut self) {
        let Some(w) = &self.window else { return };
        let selected = self.selected_id.clone().filter(|id| self.connected.contains_key(id));
        let Some(id) = selected else {
            w.set_monitor_active(false);
            self.monitor_shape = None;
            return;
        };
        let (Some(info), Some(device)) = (self.connected.get(&id), self.config.device_by_id(&id)) else { return };
        let shape = self.monitor_shape(&id, info);
        let live = self.live.get(&id);
        let xinput = info.xinput;
        let kind = device.kind;

        let buttons: Vec<MonButton> = shape
            .button_codes
            .iter()
            .map(|c| MonButton {
                label: i18n::button_short(xinput, &device.vendor_id, &device.product_id, *c).into(),
                pressed: live.and_then(|l| l.buttons.get(c)).copied().unwrap_or(false),
            })
            .chain(HATS.iter().filter(|_| shape.hats).map(|h| MonButton {
                label: i18n::hat_arrow(*h).into(),
                pressed: live.is_some_and(|l| l.hat[hat_index(*h)]),
            }))
            .collect();

        let axes: Vec<MonAxis> = shape
            .axis_codes
            .iter()
            .enumerate()
            .map(|(i, code)| {
                let v = live.and_then(|l| l.axes.get(code)).copied().unwrap_or(0.0);
                // XInput triggers are 0..1; wheel pedals and PlayStation triggers rest at -1 and
                // are shown filling up.
                let trigger = xinput && i >= 4;
                let pedal = !xinput
                    && ((kind == DeviceKind::Wheel && i > 0) || i18n::is_sony_trigger(&device.vendor_id, *code));
                let (value, centered) = if trigger {
                    (v, false)
                } else if pedal {
                    ((v + 1.0) / 2.0, false)
                } else {
                    (v, true)
                };
                MonAxis {
                    label: i18n::axis_label(xinput, kind, &device.vendor_id, *code).into(),
                    value,
                    centered,
                    text: format!("{v:+.2}").into(),
                }
            })
            .collect();

        let title = format!("#{} {}", device.slot, if device.alias.is_empty() { &device.name } else { &device.alias });
        w.set_monitor_title(title.into());
        w.set_monitor_active(true);

        if self.monitor_shape.as_ref() != Some(&shape) {
            self.buttons_model.set_vec(buttons);
            self.axes_model.set_vec(axes);
            self.monitor_shape = Some(shape);
        } else {
            for (i, b) in buttons.into_iter().enumerate() {
                if self.buttons_model.row_data(i).as_ref() != Some(&b) {
                    self.buttons_model.set_row_data(i, b);
                }
            }
            for (i, a) in axes.into_iter().enumerate() {
                if self.axes_model.row_data(i).as_ref() != Some(&a) {
                    self.axes_model.set_row_data(i, a);
                }
            }
        }

        let lines: Vec<SharedString> = self.log.iter().map(|l| l.as_str().into()).collect();
        if self.log_model.iter().ne(lines.iter().cloned()) {
            self.log_model.set_vec(lines);
        }
    }

    /// Repaints the whole window on the next frame.
    ///
    /// Works around the Slint software renderer on Windows: after the window was minimized or
    /// covered (e.g. by a full-screen game) Windows discards its pixels, but Slint keeps
    /// repainting only the parts that changed, so the rest of the window shows up transparent.
    fn force_repaint(&self) {
        if let Some(w) = &self.window {
            w.set_repaint_flip(!w.get_repaint_flip());
        }
    }

    /// Detects the window coming back (restored or reactivated) and repaints it fully.
    fn watch_window(&mut self) {
        let Some(w) = &self.window else { return };
        let minimized = w.window().is_minimized();
        let foreground = crate::win::foreground_is_ours();
        let restored = self.was_minimized && !minimized;
        let reactivated = !self.was_foreground && foreground;
        if restored {
            crate::log!("window restored");
        } else if minimized && !self.was_minimized {
            crate::log!("window minimized");
            self.focus_retries = 5;
        }
        // Minimizing PadMap should take you back to the program you came from. Windows instead
        // activates the next non-minimized window (or keeps the focus on the minimized PadMap);
        // a full-screen game that minimized itself when you switched to PadMap would then not
        // get your keys back — neither PadMap's nor a macro pad's.
        if minimized && self.focus_retries > 0 {
            self.focus_retries -= 1;
            let target = self.last_external;
            if target.is_some() && crate::win::external_foreground() != target {
                self.return_focus();
            } else {
                self.focus_retries = 0;
            }
        } else {
            if !minimized {
                self.focus_retries = 0;
            }
            self.track_foreground();
        }
        if restored || reactivated {
            self.force_repaint();
            // Some drivers clear the buffer once more right after restoring.
            slint::Timer::single_shot(Duration::from_millis(250), || {
                with_state(|st| st.force_repaint());
            });
        }
        self.was_minimized = minimized;
        self.was_foreground = foreground;
    }

    /// Remembers the program in use (the one PadMap hands the focus back to when minimized).
    /// Runs every 500 ms even without a window, so coming back from a game via the taskbar or
    /// the tray icon still knows about the game.
    pub(super) fn track_foreground(&mut self) {
        if let Some(h) = crate::win::external_foreground() {
            if self.last_external != Some(h) {
                self.last_external = Some(h);
                crate::win::set_focus_target(Some(h));
            }
        }
    }

    /// Gives the focus back to the program that had it before PadMap.
    pub(super) fn return_focus(&self) {
        let Some(h) = self.last_external else { return };
        if crate::win::give_focus_to(h) {
            let exe = crate::profiles::foreground_exe().unwrap_or_else(|| "?".into());
            crate::log!("focus returned to {exe}");
        }
    }

    /// ~30 Hz while the window is open: drain raw input and update highlights.
    fn refresh_tick(&mut self) {
        self.drain_events();
        self.watch_window();
        // Card highlights fade on their own.
        let now = Instant::now();
        for i in 0..self.devices_model.row_count() {
            let Some(mut c) = self.devices_model.row_data(i) else { continue };
            let lit = self
                .live
                .get(c.id.as_str())
                .and_then(|l| l.last_input)
                .is_some_and(|t| now.duration_since(t) < FLASH);
            if c.flash != lit {
                c.flash = lit;
                self.devices_model.set_row_data(i, c);
            }
        }
    }
}
