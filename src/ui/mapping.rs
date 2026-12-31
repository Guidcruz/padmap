//! "Mapping" screen: device tabs, profiles, binding list and the binding editor (detect input,
//! record shortcut, trigger modes, test).

use super::{with_state, AppWindow, BindingRow, MapUi, State, TabItem};
use crate::config::{
    Action, AxisDirection, Binding, Device, DeviceKind, Input, Mode, MouseAction, Profile,
};
use crate::devices::RawInput;
use crate::engine::Command;
use crate::{i18n, keycapture};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

/// Seconds before "Test" fires, to give time to focus another window.
const TEST_DELAY_SECS: u32 = 3;
/// Axis movement needed by "Detect": half of the axis' travel.
const DETECT_CENTERED: f32 = 0.5;
const DETECT_FULL_RANGE: f32 = 1.0;

/// XInput axis codes 4 and 5 are the analog triggers (0..1).
fn is_xinput_trigger(xinput: bool, code: u32) -> bool {
    xinput && (code == 4 || code == 5)
}

/// Suggested threshold for a freshly detected axis, by controller kind.
fn suggested_threshold(kind: DeviceKind, full_range: bool, trigger: bool) -> f32 {
    match (kind, full_range || trigger) {
        (DeviceKind::Wheel, true) => 0.25,
        (DeviceKind::Gamepad, true) => 0.4,
        (_, true) => 0.3,
        (_, false) => 0.5,
    }
}

const MOUSE_ACTIONS: [MouseAction; 5] =
    [MouseAction::Left, MouseAction::Right, MouseAction::Middle, MouseAction::ScrollUp, MouseAction::ScrollDown];

/// Neutral names stored as `label` for XInput inputs (shown when the pad is disconnected).
fn xinput_neutral_label(code: u32) -> Option<&'static str> {
    Some(match code {
        4 => "Menu",
        5 => "View",
        6 => "LS",
        7 => "RS",
        8 => "LB",
        9 => "RB",
        10 => "Xbox",
        12 => "A",
        13 => "B",
        14 => "X",
        15 => "Y",
        _ => return None,
    })
}

#[derive(Default)]
pub(super) struct MapState {
    device_id: Option<String>,
    profile_id: Option<String>,
    /// Index of the binding being edited (None + `editing` = new binding).
    row: Option<usize>,
    editing: bool,
    input: Option<Input>,
    keys: Vec<String>,
    /// Axis values when "Detect" started (to measure movement from rest).
    detect_rest: Option<HashMap<u32, f32>>,
    recording: bool,
    test_timer: Option<slint::Timer>,
    test_left: u32,
    error: String,
    test_status: String,
    /// Another binding of the profile already uses the editor's input (its index).
    conflict: Option<usize>,
}

/// Same physical input (button code, axis code + direction, or hat direction).
fn same_input(a: &Input, b: &Input) -> bool {
    match (a, b) {
        (Input::Button { code: x, .. }, Input::Button { code: y, .. }) => x == y,
        (Input::Axis { code: x, direction: dx, .. }, Input::Axis { code: y, direction: dy, .. }) => x == y && dx == dy,
        (Input::Hat { direction: x }, Input::Hat { direction: y }) => x == y,
        _ => false,
    }
}

impl State {
    pub(super) fn map_wire(w: &AppWindow) {
        let g = w.global::<MapUi>();
        g.on_select_tab(|i| {
            with_state(|st| st.map_select_tab(i));
        });
        g.on_select_profile(|i| {
            with_state(|st| st.map_select_profile(i));
        });
        g.on_new_profile(|| {
            with_state(State::map_new_profile);
        });
        g.on_rename_profile(|name| {
            with_state(|st| st.map_rename_profile(&name));
        });
        g.on_duplicate_profile(|| {
            with_state(State::map_duplicate_profile);
        });
        g.on_delete_profile(|| {
            with_state(State::map_delete_profile);
        });
        g.on_activate_profile(|| {
            with_state(State::map_activate_profile);
        });
        g.on_new_binding(|| {
            with_state(State::map_new_binding);
        });
        g.on_select_row(|i| {
            with_state(|st| st.map_select_row(i));
        });
        g.on_detect(|| {
            with_state(State::map_start_detect);
        });
        g.on_cancel_detect(|| {
            with_state(|st| {
                st.map_stop_detect();
                st.map_sync_editor();
            });
        });
        g.on_record(|| {
            with_state(State::map_start_record);
        });
        g.on_cancel_record(|| {
            with_state(|st| {
                st.map_stop_record();
                st.map_sync_editor();
            });
        });
        g.on_clear_keys(|| {
            with_state(|st| {
                st.map.keys.clear();
                st.map_sync_editor();
            });
        });
        g.on_test(|| {
            with_state(State::map_test);
        });
        g.on_remove(|| {
            with_state(State::map_remove);
        });
        g.on_save(|| {
            with_state(|st| st.map_save(false));
        });
        g.on_save_replace(|| {
            with_state(|st| st.map_save(true));
        });
    }

    // ----- lookups -----

    fn map_device(&self) -> Option<&Device> {
        self.config.device_by_id(self.map.device_id.as_deref()?)
    }

    fn map_profile(&self) -> Option<&Profile> {
        self.map_device()?.profile(self.map.profile_id.as_deref()?)
    }

    fn map_profile_mut(&mut self) -> Option<&mut Profile> {
        let (did, pid) = (self.map.device_id.clone()?, self.map.profile_id.clone()?);
        self.config.devices.iter_mut().find(|d| d.id == did)?.profiles.iter_mut().find(|p| p.id == pid)
    }

    fn map_device_mut(&mut self) -> Option<&mut Device> {
        let did = self.map.device_id.clone()?;
        self.config.devices.iter_mut().find(|d| d.id == did)
    }

    /// Profile the shown device is using right now: the automatic rule's one when it applies,
    /// otherwise its saved active profile.
    fn map_effective_profile_id(&self) -> Option<String> {
        let d = self.map_device()?;
        match self.auto_profile_for(d) {
            Some(name) => d.profiles.iter().find(|p| p.name == name).map(|p| p.id.clone()),
            None => Some(d.active_profile.clone()),
        }
    }

    /// The profile in use changed (automatic rule, tray, a "switch profile" button): show it,
    /// unless a mapping is being edited.
    pub(super) fn map_follow_active(&mut self) {
        if !self.map.editing {
            self.map.profile_id = None;
        }
    }

    fn map_xinput(&self) -> bool {
        self.map.device_id.as_ref().and_then(|id| self.connected.get(id)).is_some_and(|i| i.xinput)
    }

    /// Display label of a binding's input, also for disconnected controllers.
    fn binding_input_label(&self, device_id: &str, input: &Input) -> String {
        if !self.connected.contains_key(device_id) {
            match input {
                Input::Button { label: Some(l), .. } => return l.clone(),
                Input::Axis { label: Some(l), direction, .. } => {
                    let sign = if *direction == AxisDirection::Positive { "+" } else { "−" };
                    return format!("{l} {sign}");
                }
                _ => {}
            }
        }
        self.input_label(device_id, input)
    }

    // ----- navigation -----

    /// Opens the Mapping screen on a controller (from "Map buttons").
    pub(super) fn map_open_device(&mut self, device_id: &str) {
        self.map_cancel_modes();
        self.map.device_id = Some(device_id.to_owned());
        self.map.profile_id = None;
        self.map_close_editor();
        self.map_sync_all();
    }

    /// Leaving the screen stops detection/recording (they suspend the mapping).
    pub(super) fn map_on_page(&mut self, page: i32) {
        if page != 1 {
            self.map_cancel_modes();
            self.map_sync_editor();
        }
    }

    /// Stops detection/recording (used when the window is destroyed).
    pub(super) fn map_cancel_modes_public(&mut self) {
        self.map_cancel_modes();
        self.map.test_timer = None;
    }

    fn map_cancel_modes(&mut self) {
        self.map_stop_detect();
        self.map_stop_record();
    }

    fn map_close_editor(&mut self) {
        self.map_cancel_modes();
        self.map.editing = false;
        self.map.row = None;
        self.map.input = None;
        self.map.keys.clear();
        self.map.error.clear();
        self.map.conflict = None;
    }

    fn map_tab_ids(&self) -> Vec<String> {
        self.sorted_devices().into_iter().map(|d| d.id.clone()).collect()
    }

    fn map_select_tab(&mut self, i: i32) {
        let ids = self.map_tab_ids();
        if let Some(id) = usize::try_from(i).ok().and_then(|i| ids.get(i)) {
            if self.map.device_id.as_ref() != Some(id) {
                self.map.device_id = Some(id.clone());
                self.map.profile_id = None;
                self.map_close_editor();
            }
        }
        self.map_sync_all();
    }

    fn map_select_profile(&mut self, i: i32) {
        let id = self
            .map_device()
            .and_then(|d| usize::try_from(i).ok().and_then(|i| d.profiles.get(i)))
            .map(|p| p.id.clone());
        if id.is_some() && id != self.map.profile_id {
            self.map.profile_id = id;
            self.map_close_editor();
        }
        self.map_sync_all();
    }

    // ----- profiles -----

    fn map_unique_name(&self, base: &str, except: Option<&str>) -> String {
        let Some(d) = self.map_device() else { return base.to_owned() };
        let taken = |n: &str| d.profiles.iter().any(|p| p.name == n && Some(p.id.as_str()) != except);
        if !taken(base) {
            return base.to_owned();
        }
        (2..).map(|n| format!("{base} ({n})")).find(|n| !taken(n)).unwrap_or_else(|| base.to_owned())
    }

    fn map_new_profile_id(&self) -> String {
        let Some(d) = self.map_device() else { return "p-1".into() };
        (1..)
            .map(|n: u32| format!("p-{n}"))
            .find(|id| d.profiles.iter().all(|p| &p.id != id))
            .unwrap_or_else(|| "p-x".into())
    }

    fn map_add_profile(&mut self, name: String, bindings: Vec<Binding>) {
        let id = self.map_new_profile_id();
        let name = self.map_unique_name(&name, None);
        if let Some(d) = self.map_device_mut() {
            d.profiles.push(Profile { id: id.clone(), name, bindings });
            self.map.profile_id = Some(id);
            self.map_close_editor();
            self.commit();
        }
    }

    fn map_new_profile(&mut self) {
        let n = self.map_device().map_or(1, |d| d.profiles.len() + 1);
        self.map_add_profile(i18n::new_profile_name(n), Vec::new());
    }

    fn map_duplicate_profile(&mut self) {
        let Some(p) = self.map_profile().cloned() else { return };
        self.map_add_profile(i18n::copy_name(&p.name), p.bindings);
    }

    fn map_rename_profile(&mut self, name: &str) {
        let name = name.trim();
        if name.is_empty() {
            self.map_sync_all();
            return;
        }
        let pid = self.map.profile_id.clone();
        let name = self.map_unique_name(name, pid.as_deref());
        let Some(old) = self.map_profile().map(|p| p.name.clone()) else { return };
        if let Some(p) = self.map_profile_mut() {
            p.name = name.clone();
        }
        // Keep auto rules pointing at the renamed profile unless another controller still has
        // a profile with the old name.
        let old_still_used = self.config.devices.iter().any(|d| d.profiles.iter().any(|p| p.name == old));
        if !old_still_used {
            for r in self.config.auto_rules.iter_mut().filter(|r| r.profile_name == old) {
                r.profile_name = name.clone();
            }
        }
        self.commit();
    }

    fn map_delete_profile(&mut self) {
        let Some(pid) = self.map.profile_id.clone() else { return };
        let Some(d) = self.map_device_mut() else { return };
        if d.profiles.len() <= 1 {
            return;
        }
        d.profiles.retain(|p| p.id != pid);
        if d.active_profile == pid {
            d.active_profile = d.profiles[0].id.clone();
        }
        // "Switch profile" actions pointing at the deleted profile become "no action".
        for p in &mut d.profiles {
            for b in &mut p.bindings {
                if matches!(&b.action, Action::SwitchProfile { profile } if *profile == pid) {
                    b.action = Action::None;
                }
            }
        }
        let active = d.active_profile.clone();
        self.map.profile_id = Some(active);
        self.map_close_editor();
        self.commit();
    }

    fn map_activate_profile(&mut self) {
        if let (Some(device_id), Some(profile_id)) = (self.map.device_id.clone(), self.map.profile_id.clone()) {
            self.engine.send(Command::SwitchProfile { device_id, profile_id });
        }
    }

    // ----- bindings -----

    fn map_new_binding(&mut self) {
        if self.map_profile().is_none() {
            return;
        }
        self.map_close_editor();
        self.map.editing = true;
        self.map_sync_all();
        // Fresh defaults for the form.
        if let Some(w) = &self.window {
            let g = w.global::<MapUi>();
            g.set_ed_action(0);
            g.set_ed_text(SharedString::new());
            g.set_ed_mouse(0);
            g.set_ed_target(-1);
            g.set_ed_mode(0);
            g.set_ed_threshold(0.5);
            g.set_ed_delay(400);
            g.set_ed_interval(100);
            g.set_ed_rate(10);
        }
    }

    fn map_select_row(&mut self, i: i32) {
        let Some(idx) = usize::try_from(i).ok() else { return };
        let Some(b) = self.map_profile().and_then(|p| p.bindings.get(idx)).cloned() else { return };
        self.map_close_editor();
        self.map.editing = true;
        self.map.row = Some(idx);
        self.map.input = Some(b.input.clone());
        self.map_check_conflict();
        self.map_sync_all();
        self.map_load_form(&b);
    }

    /// Other profiles of the current device (targets for "Switch profile").
    fn map_targets(&self) -> Vec<(String, String)> {
        let current = self.map.profile_id.as_deref();
        self.map_device()
            .map(|d| {
                d.profiles.iter().filter(|p| Some(p.id.as_str()) != current).map(|p| (p.id.clone(), p.name.clone())).collect()
            })
            .unwrap_or_default()
    }

    /// Fills the editor form from a saved binding.
    fn map_load_form(&mut self, b: &Binding) {
        let targets = self.map_targets();
        let Some(w) = &self.window else { return };
        let g = w.global::<MapUi>();
        let (action, text, mouse, target) = match &b.action {
            Action::None | Action::Macro { .. } => (0, String::new(), 0, -1),
            Action::Keys { keys } => {
                self.map.keys = keys.clone();
                (0, String::new(), 0, -1)
            }
            Action::Text { text } => (1, text.clone(), 0, -1),
            Action::Mouse { mouse } => (2, String::new(), MOUSE_ACTIONS.iter().position(|m| m == mouse).unwrap_or(0), -1),
            Action::SwitchProfile { profile } => {
                let t = targets.iter().position(|(id, _)| id == profile).map_or(-1, |i| i as i32);
                (3, String::new(), 0, t)
            }
        };
        g.set_ed_action(action);
        g.set_ed_text(text.into());
        g.set_ed_mouse(mouse as i32);
        g.set_ed_target(target);
        let (mode, delay, interval, rate) = match b.mode {
            Mode::Press => (0, 400, 100, 10),
            Mode::Hold => (1, 400, 100, 10),
            Mode::Toggle => (2, 400, 100, 10),
            Mode::Repeat { initial_delay_ms, interval_ms } => (3, initial_delay_ms, interval_ms, 10),
            Mode::Turbo { rate_per_sec } => (4, 400, 100, rate_per_sec),
        };
        g.set_ed_mode(mode);
        g.set_ed_delay(delay as i32);
        g.set_ed_interval(interval as i32);
        g.set_ed_rate(rate as i32);
        if let Input::Axis { threshold, .. } = b.input {
            g.set_ed_threshold(threshold);
        }
        self.map_sync_editor();
    }

    /// Builds the action described by the form (None + message when incomplete).
    fn map_form_action(&self) -> Result<Action, &'static str> {
        let Some(w) = &self.window else { return Ok(Action::None) };
        let g = w.global::<MapUi>();
        match g.get_ed_action() {
            1 => {
                let text = g.get_ed_text().to_string();
                if text.is_empty() {
                    Err(i18n::err_no_text())
                } else {
                    Ok(Action::Text { text })
                }
            }
            2 => Ok(Action::Mouse {
                mouse: MOUSE_ACTIONS.get(g.get_ed_mouse() as usize).copied().unwrap_or(MouseAction::Left),
            }),
            3 => {
                let targets = self.map_targets();
                match usize::try_from(g.get_ed_target()).ok().and_then(|i| targets.get(i)) {
                    Some((id, _)) => Ok(Action::SwitchProfile { profile: id.clone() }),
                    None => Err(i18n::err_no_target()),
                }
            }
            _ if self.map.keys.is_empty() => Ok(Action::None),
            _ => Ok(Action::Keys { keys: self.map.keys.clone() }),
        }
    }

    fn map_form_mode(&self) -> Mode {
        let Some(w) = &self.window else { return Mode::Press };
        let g = w.global::<MapUi>();
        let pos = |v: i32, min: u32| u32::try_from(v).unwrap_or(min).max(min);
        match g.get_ed_mode() {
            1 => Mode::Hold,
            2 => Mode::Toggle,
            3 => Mode::Repeat { initial_delay_ms: pos(g.get_ed_delay(), 100), interval_ms: pos(g.get_ed_interval(), 20) },
            4 => Mode::Turbo { rate_per_sec: pos(g.get_ed_rate(), 1).min(crate::config::MAX_TURBO_RATE) },
            _ => Mode::Press,
        }
    }

    /// Index of another binding in the profile that uses `input`.
    fn map_find_conflict(&self, input: &Input) -> Option<usize> {
        let p = self.map_profile()?;
        p.bindings.iter().enumerate().find(|(i, b)| Some(*i) != self.map.row && same_input(&b.input, input)).map(|(i, _)| i)
    }

    /// Warns (without blocking) when the chosen input is already mapped in this profile.
    fn map_check_conflict(&mut self) {
        self.map.conflict = self.map.input.as_ref().and_then(|i| self.map_find_conflict(i));
        self.map.error = match self.map.conflict.and_then(|c| self.map_profile().and_then(|p| p.bindings.get(c))) {
            Some(b) => {
                let current = i18n::action_text(&b.action, |pid| {
                    self.map_device().and_then(|d| d.profile(pid)).map(|p| p.name.clone())
                });
                i18n::err_duplicate_input(&current)
            }
            None => String::new(),
        };
    }

    /// Saves the editor. With a conflicting input, only `replace` (the "Replace" button) saves,
    /// removing the other binding instead of creating a duplicate.
    fn map_save(&mut self, replace: bool) {
        self.map_cancel_modes();
        let Some(mut input) = self.map.input.clone() else {
            self.map.error = i18n::err_no_input().to_owned();
            return self.map_sync_editor();
        };
        if self.map_find_conflict(&input).is_some() && !replace {
            self.map_check_conflict();
            return self.map_sync_editor();
        }
        // "Replace": drop every other binding of the profile that uses this input.
        while let Some(c) = self.map_find_conflict(&input) {
            if let Some(p) = self.map_profile_mut() {
                p.bindings.remove(c);
            }
            if let Some(r) = self.map.row.as_mut() {
                if c < *r {
                    *r -= 1;
                }
            }
        }
        let action = match self.map_form_action() {
            Ok(a) => a,
            Err(e) => {
                self.map.error = e.to_owned();
                return self.map_sync_editor();
            }
        };
        if let (Input::Axis { threshold, .. }, Some(w)) = (&mut input, &self.window) {
            let t = w.global::<MapUi>().get_ed_threshold();
            *threshold = ((t * 20.0).round() / 20.0).clamp(0.05, 0.95);
        }
        let binding = Binding { input, action, mode: self.map_form_mode() };
        let row = self.map.row;
        let Some(p) = self.map_profile_mut() else { return };
        let idx = match row.filter(|i| *i < p.bindings.len()) {
            Some(i) => {
                p.bindings[i] = binding;
                i
            }
            None => {
                p.bindings.push(binding);
                p.bindings.len() - 1
            }
        };
        self.map.row = Some(idx);
        self.map.error.clear();
        self.map.conflict = None;
        self.commit();
    }

    fn map_remove(&mut self) {
        let Some(row) = self.map.row else { return };
        if let Some(p) = self.map_profile_mut() {
            if row < p.bindings.len() {
                p.bindings.remove(row);
            }
        }
        self.map_close_editor();
        self.commit();
    }

    // ----- detect input -----

    fn map_start_detect(&mut self) {
        let Some(id) = self.map.device_id.clone() else { return };
        if !self.connected.contains_key(&id) {
            return;
        }
        self.map_stop_record();
        let rest = self.live.get(&id).map(|l| l.axes.clone()).unwrap_or_default();
        self.map.detect_rest = Some(rest);
        self.engine.send(Command::SetSuspended(true));
        self.map_sync_editor();
    }

    fn map_stop_detect(&mut self) {
        if self.map.detect_rest.take().is_some() && !self.map.recording {
            self.engine.send(Command::SetSuspended(false));
        }
    }

    /// Called for every raw input while the window is open.
    pub(super) fn map_on_input(&mut self, device_id: &str, input: RawInput) {
        if self.map.device_id.as_deref() != Some(device_id) {
            return;
        }
        let Some(rest) = &self.map.detect_rest else { return };
        let xinput = self.map_xinput();
        let kind = self.map_device().map_or(DeviceKind::Generic, |d| d.kind);
        let detected = match input {
            RawInput::Button { code, pressed: true } => Some(Input::Button {
                code,
                label: if xinput { xinput_neutral_label(code).map(str::to_owned) } else { None },
            }),
            RawInput::Hat { direction, pressed: true } => Some(Input::Hat { direction }),
            RawInput::Axis { code, value } => {
                let trigger = is_xinput_trigger(xinput, code);
                let r = rest.get(&code).copied().unwrap_or(0.0);
                let label = if xinput {
                    Some(["LX", "LY", "RX", "RY", "LT", "RT"].get(code as usize).copied().unwrap_or("Axis").to_owned())
                } else {
                    None
                };
                if trigger {
                    (value >= DETECT_CENTERED).then(|| Input::Axis {
                        code,
                        direction: AxisDirection::Positive,
                        threshold: suggested_threshold(kind, false, true),
                        full_range: false,
                        label,
                    })
                } else if r.abs() > 0.5 {
                    // Rests at one end (pedal): needs half of the full travel.
                    ((value - r).abs() >= DETECT_FULL_RANGE).then(|| Input::Axis {
                        code,
                        direction: if r < 0.0 { AxisDirection::Positive } else { AxisDirection::Negative },
                        threshold: suggested_threshold(kind, true, false),
                        full_range: true,
                        label,
                    })
                } else {
                    (value.abs() >= DETECT_CENTERED).then(|| Input::Axis {
                        code,
                        direction: if value > 0.0 { AxisDirection::Positive } else { AxisDirection::Negative },
                        threshold: suggested_threshold(kind, false, false),
                        full_range: false,
                        label,
                    })
                }
            }
            _ => None,
        };
        if let Some(inp) = detected {
            if let (Input::Axis { threshold, .. }, Some(w)) = (&inp, &self.window) {
                w.global::<MapUi>().set_ed_threshold(*threshold);
            }
            self.map.input = Some(inp);
            self.map.error.clear();
            self.map_check_conflict();
            self.map_stop_detect();
            self.map_sync_editor();
        }
    }

    // ----- record shortcut -----

    fn map_start_record(&mut self) {
        self.map_stop_detect();
        let started = keycapture::start(|keys| {
            with_state(|st| {
                // Empty: the recording ended without a combination; keep the previous keys.
                if !keys.is_empty() {
                    st.map.keys = keys;
                }
                st.map_stop_record();
                st.map_sync_editor();
            });
        });
        match started {
            Ok(()) => {
                self.map.recording = true;
                self.engine.send(Command::SetSuspended(true));
            }
            Err(e) => crate::log!("keyboard hook failed: {e}"),
        }
        self.map_sync_editor();
    }

    fn map_stop_record(&mut self) {
        if self.map.recording {
            keycapture::stop();
            self.map.recording = false;
            if self.map.detect_rest.is_none() {
                self.engine.send(Command::SetSuspended(false));
            }
        }
    }

    // ----- test -----

    fn map_test(&mut self) {
        self.map_cancel_modes();
        let action = match self.map_form_action() {
            Ok(Action::SwitchProfile { .. }) => {
                self.map.error = i18n::err_cannot_test_switch().to_owned();
                return self.map_sync_editor();
            }
            Ok(a) => a,
            Err(e) => {
                self.map.error = e.to_owned();
                return self.map_sync_editor();
            }
        };
        self.map.error.clear();
        self.map.test_left = TEST_DELAY_SECS;
        self.map.test_status = i18n::test_countdown(TEST_DELAY_SECS);
        let timer = slint::Timer::default();
        timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
            let action = action.clone();
            with_state(move |st| st.map_test_tick(action));
        });
        self.map.test_timer = Some(timer);
        self.map_sync_editor();
    }

    fn map_test_tick(&mut self, action: Action) {
        self.map.test_left = self.map.test_left.saturating_sub(1);
        if self.map.test_left > 0 {
            self.map.test_status = i18n::test_countdown(self.map.test_left);
        } else if self.map.test_status != i18n::test_fired() {
            self.engine.send(Command::FireOnce(Box::new(action)));
            self.map.test_status = i18n::test_fired().to_owned();
        } else {
            self.map.test_status.clear();
            self.map.test_timer = None;
        }
        self.map_sync_editor();
    }

    // ----- model sync -----

    pub(super) fn map_sync_all(&mut self) {
        // Resolve the device / profile being shown.
        let ids = self.map_tab_ids();
        if self.map.device_id.as_ref().is_none_or(|id| !ids.contains(id)) {
            self.map.device_id = ids.first().cloned();
            self.map.profile_id = None;
            self.map_close_editor();
        }
        let active = self.map_effective_profile_id();
        if self.map_profile().is_none() {
            self.map.profile_id = active.clone();
            self.map_close_editor();
        }
        if self.map.row.is_some_and(|r| self.map_profile().is_none_or(|p| r >= p.bindings.len())) {
            self.map_close_editor();
        }

        let Some(w) = &self.window else { return };
        let g = w.global::<MapUi>();
        let tabs: Vec<TabItem> = self
            .sorted_devices()
            .into_iter()
            .map(|d| TabItem {
                label: format!("#{} {}", d.slot, if d.alias.is_empty() { &d.name } else { &d.alias }).into(),
                connected: self.connected.contains_key(&d.id),
            })
            .collect();
        let tab = self.map.device_id.as_ref().and_then(|id| ids.iter().position(|x| x == id)).map_or(-1, |i| i as i32);
        g.set_tabs(ModelRc::new(VecModel::from(tabs)));
        g.set_tab(tab);

        let device = self.map_device();
        let profiles: Vec<SharedString> =
            device.map(|d| d.profiles.iter().map(|p| p.name.as_str().into()).collect()).unwrap_or_default();
        let pidx = device
            .and_then(|d| d.profiles.iter().position(|p| Some(&p.id) == self.map.profile_id.as_ref()))
            .map_or(-1, |i| i as i32);
        g.set_profiles(ModelRc::new(VecModel::from(profiles)));
        g.set_profile(pidx);
        let profile_active = self.map.profile_id.is_some() && self.map.profile_id == active;
        g.set_profile_active(profile_active);
        g.set_profile_auto(profile_active && device.is_some_and(|d| self.auto_profile_for(d).is_some()));
        g.set_can_delete_profile(device.is_some_and(|d| d.profiles.len() > 1));

        let device_id = self.map.device_id.clone().unwrap_or_default();
        let rows: Vec<BindingRow> = self
            .map_profile()
            .map(|p| {
                p.bindings
                    .iter()
                    .map(|b| {
                        let keys: Vec<SharedString> = match &b.action {
                            Action::Keys { keys } => keys.iter().map(|k| i18n::key_label(k).into()).collect(),
                            _ => Vec::new(),
                        };
                        let action = i18n::action_text(&b.action, |pid| {
                            self.map_device().and_then(|d| d.profile(pid)).map(|p| p.name.clone())
                        });
                        BindingRow {
                            input: self.binding_input_label(&device_id, &b.input).into(),
                            keys: ModelRc::new(VecModel::from(keys)),
                            action: action.into(),
                            has_action: !matches!(b.action, Action::None),
                            mode: i18n::mode_text(&b.mode, &b.input).into(),
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        g.set_rows(ModelRc::new(Rc::new(VecModel::from(rows))));
        g.set_row(self.map.row.map_or(-1, |r| r as i32));
        self.map_sync_editor();
    }

    pub(super) fn map_sync_editor(&self) {
        let Some(w) = &self.window else { return };
        let g = w.global::<MapUi>();
        let device_id = self.map.device_id.clone().unwrap_or_default();
        g.set_ed_open(self.map.editing);
        g.set_ed_new(self.map.editing && self.map.row.is_none());
        g.set_device_connected(self.connected.contains_key(&device_id));
        g.set_ed_has_input(self.map.input.is_some());
        g.set_ed_input(
            self.map.input.as_ref().map(|i| self.binding_input_label(&device_id, i)).unwrap_or_default().into(),
        );
        g.set_ed_axis(matches!(self.map.input, Some(Input::Axis { .. })));
        let keys: Vec<SharedString> = self.map.keys.iter().map(|k| i18n::key_label(k).into()).collect();
        g.set_ed_keys(ModelRc::new(VecModel::from(keys)));
        let targets: Vec<SharedString> = self.map_targets().into_iter().map(|(_, n)| n.into()).collect();
        g.set_ed_targets(ModelRc::new(VecModel::from(targets)));
        g.set_detecting(self.map.detect_rest.is_some());
        g.set_recording(self.map.recording);
        g.set_ed_error(self.map.error.as_str().into());
        g.set_test_status(self.map.test_status.as_str().into());
        g.set_ed_conflict(self.map.conflict.is_some());
    }
}
