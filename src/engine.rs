//! Mapping engine: turns normalized controller input into keyboard/mouse output.
//!
//! [`Mapper`] is a pure state machine (time is passed in, output goes through the [`Output`]
//! trait) so every mode can be unit-tested. [`spawn`] runs it on its own thread together with
//! [`DeviceManager`], independent of any window.

use crate::config::{
    Action, AxisDirection, Binding, Config, Device, DeviceKind, HatDirection, Input, Mode, MouseAction,
    AXIS_HYSTERESIS,
};
use crate::devices::{DevEvent, DeviceInfo, DeviceManager, RawInput, Rid};
use crate::output::{Key, MouseButton, OutEvent, Output};
use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How long a "tap" keeps keys down. Many games sample input once per frame, so an instant
/// down/up pair can be missed.
pub const TAP_HOLD: Duration = Duration::from_millis(30);
/// Wait used while nothing needs timing; bounds the latency of commands such as Pause.
const IDLE_WAIT: Duration = Duration::from_millis(100);

// ---------------------------------------------------------------------------
// Compiled bindings
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum RtAction {
    None,
    Keys(Vec<Key>),
    Text(String),
    Click(MouseButton),
    Wheel(i32),
    SwitchProfile(String),
}

impl RtAction {
    fn compile(action: &Action) -> RtAction {
        match action {
            Action::None | Action::Macro { .. } => RtAction::None,
            Action::Keys { keys } => {
                let mut parsed: Vec<Key> = keys
                    .iter()
                    .filter_map(|name| {
                        let k = Key::from_name(name);
                        if k.is_none() {
                            crate::log!("unknown key name {name:?} ignored");
                        }
                        k
                    })
                    .collect();
                // Modifiers first, otherwise keep the user's order.
                parsed.sort_by_key(|k| !k.is_modifier());
                parsed.dedup();
                if parsed.is_empty() {
                    RtAction::None
                } else {
                    RtAction::Keys(parsed)
                }
            }
            Action::Text { text } => RtAction::Text(text.clone()),
            Action::Mouse { mouse } => match mouse {
                MouseAction::Left => RtAction::Click(MouseButton::Left),
                MouseAction::Right => RtAction::Click(MouseButton::Right),
                MouseAction::Middle => RtAction::Click(MouseButton::Middle),
                MouseAction::ScrollUp => RtAction::Wheel(1),
                MouseAction::ScrollDown => RtAction::Wheel(-1),
            },
            Action::SwitchProfile { profile } => RtAction::SwitchProfile(profile.clone()),
        }
    }

    /// Actions that can be held down (keys, mouse buttons). Others always behave as a tap.
    fn holdable(&self) -> bool {
        matches!(self, RtAction::Keys(_) | RtAction::Click(_))
    }
}

#[derive(Debug)]
struct RtBinding {
    input: Input,
    /// The binding's action as configured (for the monitor log).
    source: Action,
    action: RtAction,
    mode: Mode,
    /// Input currently past its threshold / pressed.
    active: bool,
    /// Keys or mouse button currently held by this binding.
    holding: bool,
    /// Toggle mode latch.
    toggled: bool,
    /// When the current tap must be released.
    release_at: Option<Instant>,
    /// Next repeat / turbo fire.
    next_fire: Option<Instant>,
}

impl RtBinding {
    fn new(b: &Binding) -> Self {
        RtBinding {
            input: b.input.clone(),
            source: b.action.clone(),
            action: RtAction::compile(&b.action),
            mode: b.mode.clone(),
            active: false,
            holding: false,
            toggled: false,
            release_at: None,
            next_fire: None,
        }
    }

    fn deadline(&self) -> Option<Instant> {
        match (self.release_at, self.next_fire) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }
}

/// Last known state of every input of one device.
#[derive(Debug, Default, Clone)]
pub struct InputState {
    pub buttons: HashMap<u32, bool>,
    pub axes: HashMap<u32, f32>,
    pub hat: [bool; 4],
}

fn hat_index(d: HatDirection) -> usize {
    match d {
        HatDirection::Up => 0,
        HatDirection::Down => 1,
        HatDirection::Left => 2,
        HatDirection::Right => 3,
    }
}

impl InputState {
    fn apply(&mut self, raw: &RawInput) {
        match *raw {
            RawInput::Button { code, pressed } => {
                self.buttons.insert(code, pressed);
            }
            RawInput::Axis { code, value } => {
                self.axes.insert(code, value);
            }
            RawInput::Hat { direction, pressed } => self.hat[hat_index(direction)] = pressed,
        }
    }
}

/// Whether `input` is active given the device state; `was_active` enables axis hysteresis.
pub fn input_active(input: &Input, state: &InputState, was_active: bool) -> bool {
    match input {
        Input::Button { code, .. } => state.buttons.get(code).copied().unwrap_or(false),
        Input::Axis { code, direction, threshold, full_range, .. } => {
            let v = state.axes.get(code).copied().unwrap_or(0.0);
            let v = match direction {
                AxisDirection::Positive => v,
                AxisDirection::Negative => -v,
            };
            // Pedals: -1 (released) .. 1 (floored) becomes 0..1 of the travel.
            let v = if *full_range { (v + 1.0) / 2.0 } else { v };
            if was_active {
                v >= threshold - AXIS_HYSTERESIS
            } else {
                v >= *threshold
            }
        }
        Input::Hat { direction } => state.hat[hat_index(*direction)],
    }
}

fn input_matches(input: &Input, raw: &RawInput) -> bool {
    match (input, raw) {
        (Input::Button { code, .. }, RawInput::Button { code: c, .. }) => code == c,
        (Input::Axis { code, .. }, RawInput::Axis { code: c, .. }) => code == c,
        (Input::Hat { direction }, RawInput::Hat { direction: d, .. }) => direction == d,
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Held-output bookkeeping
// ---------------------------------------------------------------------------

/// Reference counts of keys/buttons held down, so two bindings sharing a key (e.g. Shift)
/// never release it under each other, and so everything can be released at once.
#[derive(Debug, Default)]
struct Held {
    keys: HashMap<Key, u32>,
    mouse: HashMap<MouseButton, u32>,
}

impl Held {
    fn press<O: Output>(&mut self, out: &mut O, action: &RtAction) {
        match action {
            RtAction::Keys(keys) => {
                for &key in keys {
                    let n = self.keys.entry(key).or_insert(0);
                    *n += 1;
                    if *n == 1 {
                        out.send(OutEvent::Key { key, down: true });
                    }
                }
            }
            RtAction::Click(button) => {
                let n = self.mouse.entry(*button).or_insert(0);
                *n += 1;
                if *n == 1 {
                    out.send(OutEvent::Mouse { button: *button, down: true });
                }
            }
            _ => {}
        }
    }

    fn release<O: Output>(&mut self, out: &mut O, action: &RtAction) {
        match action {
            RtAction::Keys(keys) => {
                // Reverse order: R up, then Alt up.
                for &key in keys.iter().rev() {
                    if let Some(n) = self.keys.get_mut(&key) {
                        *n -= 1;
                        if *n == 0 {
                            self.keys.remove(&key);
                            out.send(OutEvent::Key { key, down: false });
                        }
                    }
                }
            }
            RtAction::Click(button) => {
                if let Some(n) = self.mouse.get_mut(button) {
                    *n -= 1;
                    if *n == 0 {
                        self.mouse.remove(button);
                        out.send(OutEvent::Mouse { button: *button, down: false });
                    }
                }
            }
            _ => {}
        }
    }

    /// Final safety net: sends key-up for anything still marked as held.
    fn release_everything<O: Output>(&mut self, out: &mut O) {
        let mut keys: Vec<Key> = self.keys.drain().map(|(k, _)| k).collect();
        // Non-modifiers first, modifiers last.
        keys.sort_by_key(|k| k.is_modifier());
        for key in keys {
            out.send(OutEvent::Key { key, down: false });
        }
        for (button, _) in self.mouse.drain() {
            out.send(OutEvent::Mouse { button, down: false });
        }
    }

    fn is_empty(&self) -> bool {
        self.keys.is_empty() && self.mouse.is_empty()
    }
}

// ---------------------------------------------------------------------------
// Mapper
// ---------------------------------------------------------------------------

/// Something the mapper did that the owner of the configuration must know about.
#[derive(Debug, Clone, PartialEq)]
pub enum MapperEffect {
    /// A `switch_profile` binding changed the device's active profile.
    ProfileSwitched { device_id: String, profile_id: String },
    /// A binding fired (for the input monitor / log).
    Fired { device_id: String, input: Input, action: Action },
}

#[derive(Debug)]
struct DevState {
    device: Device,
    /// Profile currently compiled (may differ from `device.active_profile` under an auto rule).
    profile_id: String,
    /// Auto-rule override by profile *name*.
    override_name: Option<String>,
    input: InputState,
    bindings: Vec<RtBinding>,
}

impl DevState {
    fn effective_profile(&self) -> String {
        if let Some(name) = &self.override_name {
            if let Some(p) = self.device.profiles.iter().find(|p| &p.name == name) {
                return p.id.clone();
            }
        }
        self.device.active_profile.clone()
    }

    fn compile(&mut self) {
        self.profile_id = self.effective_profile();
        self.bindings = self
            .device
            .profile(&self.profile_id)
            .map(|p| p.bindings.iter().map(RtBinding::new).collect())
            .unwrap_or_default();
        self.resync();
    }

    /// Marks bindings whose input is already held as active *without firing*, so nothing
    /// triggers until the input is released and pressed again.
    fn resync(&mut self) {
        for b in &mut self.bindings {
            b.active = input_active(&b.input, &self.input, false);
            b.holding = false;
            b.toggled = false;
            b.release_at = None;
            b.next_fire = None;
        }
    }
}

pub struct Mapper<O: Output> {
    out: O,
    held: Held,
    devices: HashMap<Rid, DevState>,
    paused: bool,
    suspended: bool,
    /// Tap started by the UI's "Test" button, released at the given instant.
    pending_test: Option<(RtAction, Instant)>,
}

impl<O: Output> Mapper<O> {
    pub fn new(out: O) -> Self {
        Mapper {
            out,
            held: Held::default(),
            devices: HashMap::new(),
            paused: false,
            suspended: false,
            pending_test: None,
        }
    }

    #[cfg(test)]
    pub fn output(&mut self) -> &mut O {
        &mut self.out
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    fn enabled(&self) -> bool {
        !self.paused && !self.suspended
    }

    pub fn attach(&mut self, rid: Rid, device: Device, override_name: Option<String>) {
        let mut st = DevState {
            device,
            profile_id: String::new(),
            override_name,
            input: InputState::default(),
            bindings: Vec::new(),
        };
        st.compile();
        self.devices.insert(rid, st);
    }

    pub fn detach(&mut self, rid: Rid) {
        self.release_device(rid);
        self.devices.remove(&rid);
    }

    /// Replaces the saved device data (e.g. after the UI edited it), keeping live input state.
    /// Only a change to the profiles recompiles (and releases what the device holds): renaming
    /// it or changing a setting must not let go of a toggled key in the middle of a game.
    pub fn update_device(&mut self, rid: Rid, device: Device) {
        let Some(st) = self.devices.get_mut(&rid) else { return };
        if st.device.profiles == device.profiles && st.device.active_profile == device.active_profile {
            st.device = device;
            return;
        }
        self.release_device(rid);
        if let Some(st) = self.devices.get_mut(&rid) {
            st.device = device;
            st.compile();
        }
    }

    pub fn set_override(&mut self, profile_name: Option<String>) {
        let rids: Vec<Rid> = self.devices.keys().copied().collect();
        for rid in rids {
            self.release_device(rid);
            if let Some(st) = self.devices.get_mut(&rid) {
                st.override_name = profile_name.clone();
                st.compile();
            }
        }
    }

    pub fn active_profile(&self, rid: Rid) -> Option<&str> {
        self.devices.get(&rid).map(|s| s.profile_id.as_str())
    }

    pub fn set_paused(&mut self, paused: bool) {
        if paused != self.paused {
            self.release_all();
            self.paused = paused;
        }
    }

    /// Used while the UI is detecting an input or recording a shortcut.
    pub fn set_suspended(&mut self, suspended: bool) {
        if suspended != self.suspended {
            self.release_all();
            self.suspended = suspended;
        }
    }

    /// Releases everything this device's bindings hold and forgets pending timers.
    pub fn release_device(&mut self, rid: Rid) {
        let Some(st) = self.devices.get_mut(&rid) else { return };
        for b in &mut st.bindings {
            if b.holding {
                self.held.release(&mut self.out, &b.action);
            }
        }
        st.resync();
    }

    /// Releases every key and mouse button PadMap is holding, across all devices.
    pub fn release_all(&mut self) {
        let rids: Vec<Rid> = self.devices.keys().copied().collect();
        for rid in rids {
            self.release_device(rid);
        }
        if let Some((act, _)) = self.pending_test.take() {
            self.held.release(&mut self.out, &act);
        }
        self.held.release_everything(&mut self.out);
    }

    pub fn holds_anything(&self) -> bool {
        !self.held.is_empty()
    }

    /// Feeds one input change. Returns effects the caller must handle.
    pub fn handle_input(&mut self, rid: Rid, raw: RawInput, now: Instant) -> Vec<MapperEffect> {
        let mut effects = Vec::new();
        let enabled = self.enabled();
        let Some(st) = self.devices.get_mut(&rid) else { return effects };
        st.input.apply(&raw);

        let mut switch_to: Option<String> = None;
        for b in st.bindings.iter_mut().filter(|b| input_matches(&b.input, &raw)) {
            let now_active = input_active(&b.input, &st.input, b.active);
            if now_active == b.active {
                continue;
            }
            b.active = now_active;
            if !enabled {
                continue;
            }
            if now_active {
                effects.push(MapperEffect::Fired {
                    device_id: st.device.id.clone(),
                    input: b.input.clone(),
                    action: b.source.clone(),
                });
                if let RtAction::SwitchProfile(target) = &b.action {
                    switch_to = Some(target.clone());
                    continue;
                }
                on_activate(b, &mut self.held, &mut self.out, now);
            } else {
                on_deactivate(b, &mut self.held, &mut self.out);
            }
        }

        if let Some(target) = switch_to {
            if let Some(e) = self.switch_profile(rid, &target) {
                effects.push(e);
            }
        }
        effects
    }

    /// Changes the saved active profile of a device (from a binding or from the UI).
    pub fn switch_profile(&mut self, rid: Rid, profile_id: &str) -> Option<MapperEffect> {
        let exists = self.devices.get(&rid).is_some_and(|st| st.device.profile(profile_id).is_some());
        if !exists {
            return None;
        }
        self.release_device(rid);
        let st = self.devices.get_mut(&rid)?;
        st.device.active_profile = profile_id.to_owned();
        // An explicit switch wins over the auto rule until the rule changes again.
        st.override_name = None;
        st.compile();
        Some(MapperEffect::ProfileSwitched { device_id: st.device.id.clone(), profile_id: profile_id.to_owned() })
    }

    /// Runs the action of one binding once, as if its input had been tapped ("Test" button).
    pub fn fire_once(&mut self, action: &Action, now: Instant) -> Option<Instant> {
        let act = RtAction::compile(action);
        match &act {
            RtAction::Keys(_) | RtAction::Click(_) => {
                // A second test before the first one ended: release it, or its keys stay down.
                if let Some((previous, _)) = self.pending_test.take() {
                    self.held.release(&mut self.out, &previous);
                }
                self.held.press(&mut self.out, &act);
                self.pending_test = Some((act, now + TAP_HOLD));
                Some(now + TAP_HOLD)
            }
            _ => {
                fire_instant(&act, &mut self.out);
                None
            }
        }
    }

    /// Advances timers (tap releases, repeat, turbo).
    pub fn tick(&mut self, now: Instant) {
        if let Some((act, at)) = self.pending_test.take() {
            if now >= at {
                self.held.release(&mut self.out, &act);
            } else {
                self.pending_test = Some((act, at));
            }
        }
        for st in self.devices.values_mut() {
            for b in &mut st.bindings {
                if b.release_at.is_some_and(|t| now >= t) {
                    b.release_at = None;
                    if b.holding {
                        b.holding = false;
                        self.held.release(&mut self.out, &b.action);
                    }
                }
                if b.next_fire.is_some_and(|t| now >= t) {
                    fire_periodic(b, &mut self.held, &mut self.out, now);
                }
            }
        }
    }

    /// Earliest instant at which [`tick`](Self::tick) has work to do.
    pub fn next_deadline(&self) -> Option<Instant> {
        let test = self.pending_test.as_ref().map(|(_, t)| *t);
        self.devices
            .values()
            .flat_map(|st| st.bindings.iter().filter_map(RtBinding::deadline))
            .chain(test)
            .min()
    }
}

/// Instant actions that never stay held.
fn fire_instant<O: Output>(action: &RtAction, out: &mut O) {
    match action {
        RtAction::Text(t) => out.send(OutEvent::Text(t.clone())),
        RtAction::Wheel(n) => out.send(OutEvent::Wheel(*n)),
        _ => {}
    }
}

/// Starts a tap: press now, release after `hold`.
fn tap<O: Output>(b: &mut RtBinding, held: &mut Held, out: &mut O, now: Instant, hold: Duration) {
    if !b.action.holdable() {
        fire_instant(&b.action, out);
        return;
    }
    if b.holding {
        // Previous tap still down (very fast turbo): release first so the game sees an edge.
        held.release(out, &b.action);
    }
    held.press(out, &b.action);
    b.holding = true;
    b.release_at = Some(now + hold);
}

fn turbo_period(rate: u32) -> Duration {
    Duration::from_secs_f64(1.0 / f64::from(rate.max(1)))
}

fn on_activate<O: Output>(b: &mut RtBinding, held: &mut Held, out: &mut O, now: Instant) {
    match b.mode.clone() {
        Mode::Press => tap(b, held, out, now, TAP_HOLD),
        Mode::Hold => {
            if b.action.holdable() {
                if !b.holding {
                    held.press(out, &b.action);
                    b.holding = true;
                }
            } else {
                fire_instant(&b.action, out);
            }
        }
        Mode::Toggle => {
            if !b.action.holdable() {
                fire_instant(&b.action, out);
            } else if b.toggled {
                b.toggled = false;
                if b.holding {
                    held.release(out, &b.action);
                    b.holding = false;
                }
            } else {
                b.toggled = true;
                if !b.holding {
                    held.press(out, &b.action);
                    b.holding = true;
                }
            }
        }
        Mode::Repeat { initial_delay_ms, .. } => {
            tap(b, held, out, now, TAP_HOLD);
            b.next_fire = Some(now + Duration::from_millis(u64::from(initial_delay_ms)));
        }
        Mode::Turbo { rate_per_sec } => {
            let period = turbo_period(rate_per_sec);
            tap(b, held, out, now, (period / 2).min(TAP_HOLD));
            b.next_fire = Some(now + period);
        }
    }
}

fn on_deactivate<O: Output>(b: &mut RtBinding, held: &mut Held, out: &mut O) {
    b.next_fire = None;
    match b.mode {
        // Toggle keeps its latch; Press lets its tap finish on its own timer.
        Mode::Toggle | Mode::Press => {}
        Mode::Hold | Mode::Repeat { .. } | Mode::Turbo { .. } => {
            if b.holding {
                held.release(out, &b.action);
                b.holding = false;
            }
            b.release_at = None;
        }
    }
}

fn fire_periodic<O: Output>(b: &mut RtBinding, held: &mut Held, out: &mut O, now: Instant) {
    if !b.active {
        b.next_fire = None;
        return;
    }
    match b.mode {
        Mode::Repeat { interval_ms, .. } => {
            let interval = Duration::from_millis(u64::from(interval_ms.max(1)));
            tap(b, held, out, now, TAP_HOLD.min(interval / 2));
            b.next_fire = Some(now + interval);
        }
        Mode::Turbo { rate_per_sec } => {
            let period = turbo_period(rate_per_sec);
            tap(b, held, out, now, (period / 2).min(TAP_HOLD));
            b.next_fire = Some(now + period);
        }
        _ => b.next_fire = None,
    }
}

// ---------------------------------------------------------------------------
// Engine thread
// ---------------------------------------------------------------------------

/// Requests from the UI / main thread.
#[derive(Debug)]
pub enum Command {
    SetPaused(bool),
    /// Suspend while detecting an input or recording a shortcut.
    SetSuspended(bool),
    /// Stream raw input to the UI (only while a window shows the input monitor).
    SetMonitor(bool),
    /// New configuration (devices / profiles edited, a device forgotten...).
    ReplaceConfig(Box<Config>),
    SwitchProfile { device_id: String, profile_id: String },
    /// Auto rule matched (`Some(profile name)`) or ended (`None`).
    SetAutoProfile(Option<String>),
    Rumble { device_id: String, ms: u32 },
    /// "Detect again": probe XInput slots now and re-announce connected controllers.
    Rescan,
    /// Fire an action once, as if tapped ("Test" button).
    FireOnce(Box<Action>),
    Shutdown,
}

/// Notifications for the UI / main thread.
#[derive(Debug, Clone)]
pub enum EngineEvent {
    /// A controller never seen before was saved as a new device.
    DeviceCreated(Box<Device>),
    /// A saved device got its product name (and kind, if it was "generic") in place of
    /// Windows' generic one.
    DeviceRenamed { device_id: String, name: String, kind: DeviceKind },
    DeviceConnected { device_id: String, info: DeviceInfo },
    DeviceDisconnected { device_id: String, name: String },
    ProfileSwitched { device_id: String, profile_id: String },
    /// Profile actually in use changed because of an auto rule (`None` = back to normal).
    AutoProfile(Option<String>),
    Paused(bool),
    /// Raw input (only while the monitor is on).
    Input { device_id: String, input: RawInput },
    /// Windows rejected PadMap's simulated keys in this foreground program.
    OutputBlocked { exe: String, elevated: bool },
    /// A binding fired (only while the monitor is on).
    Fired { device_id: String, input: Input, action: Action },
    Stopped,
}

/// Called (from the input thread) after a non-input event was queued, so the UI thread can
/// wake up without polling. Input events are drained by the UI's own refresh timer.
pub type Notify = Box<dyn Fn() + Send>;

pub struct EngineHandle {
    pub commands: Sender<Command>,
    pub events: Receiver<EngineEvent>,
    thread: Option<JoinHandle<()>>,
}

impl EngineHandle {
    /// Asks the thread to release everything and stop, then waits for it.
    pub fn shutdown(&mut self) {
        let _ = self.commands.send(Command::Shutdown);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }

    pub fn send(&self, cmd: Command) {
        let _ = self.commands.send(cmd);
    }
}

impl Drop for EngineHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub fn spawn<O: Output + Send + 'static>(config: Config, out: O, notify: Notify) -> std::io::Result<EngineHandle> {
    let (cmd_tx, cmd_rx) = mpsc::channel();
    let (ev_tx, ev_rx) = mpsc::channel();
    let thread = std::thread::Builder::new()
        .name("padmap-input".into())
        .spawn(move || Engine::new(config, out, ev_tx, notify).run(cmd_rx))?;
    Ok(EngineHandle { commands: cmd_tx, events: ev_rx, thread: Some(thread) })
}

/// How long the identify / profile-switch rumble lasts.
const PROFILE_RUMBLE_MS: u64 = 150;

struct Engine<O: Output> {
    config: Config,
    mapper: Mapper<O>,
    devices: DeviceManager,
    auto_profile: Option<String>,
    /// Rid → config device id, for connected devices.
    bound: HashMap<Rid, String>,
    rumble_until: Vec<(Rid, Instant)>,
    monitor: bool,
    events: Sender<EngineEvent>,
    notify: Notify,
    /// Button/hat presses and axis events per controller since the last activity line.
    activity: HashMap<Rid, (u32, u32)>,
    next_summary: Instant,
    /// Last time an activity line was written (quiet periods only get a periodic heartbeat).
    last_logged: Instant,
    /// Programs already reported as rejecting PadMap's keys (one notice each).
    blocked_reported: Vec<String>,
}

/// How often the diagnostic log gets an "input activity" line (only when something happened).
const SUMMARY_EVERY: Duration = Duration::from_secs(10);
/// Without button presses or keys, axis noise is only reported this often.
const HEARTBEAT_EVERY: Duration = Duration::from_secs(300);

impl<O: Output> Engine<O> {
    fn new(config: Config, out: O, events: Sender<EngineEvent>, notify: Notify) -> Self {
        Engine {
            config,
            mapper: Mapper::new(out),
            devices: DeviceManager::new(),
            auto_profile: None,
            bound: HashMap::new(),
            rumble_until: Vec::new(),
            monitor: false,
            events,
            notify,
            activity: HashMap::new(),
            next_summary: Instant::now() + SUMMARY_EVERY,
            last_logged: Instant::now(),
            blocked_reported: Vec::new(),
        }
    }

    /// Writes what happened in the last period to the diagnostic log, and reports programs that
    /// reject simulated input (usually because they run as administrator).
    fn diagnostics(&mut self, now: Instant) {
        if crate::output::take_blocked() {
            let (exe, elevated) = crate::profiles::foreground_info().unwrap_or_else(|| ("?".into(), false));
            let err = crate::output::last_error();
            crate::log!("Windows rejected simulated input to {exe} (elevated: {elevated}, error {err})");
            if !self.blocked_reported.contains(&exe) {
                self.blocked_reported.push(exe.clone());
                self.emit(EngineEvent::OutputBlocked { exe, elevated });
            }
        }
        if now < self.next_summary {
            return;
        }
        self.next_summary = now + SUMMARY_EVERY;
        let (sent, blocked, _) = crate::output::take_stats();
        let presses: u32 = self.activity.values().map(|(p, _)| p).sum();
        let busy = presses > 0 || sent > 0 || blocked > 0;
        if !busy && now.duration_since(self.last_logged) < HEARTBEAT_EVERY {
            // Only axis noise (e.g. a wheel's steering jitter): keep counting quietly.
            return;
        }
        self.last_logged = now;
        let mut per_device: Vec<String> = self
            .activity
            .drain()
            .map(|(rid, (p, a))| {
                // A controller unplugged since then is no longer bound: name it by its rid.
                let who = self.bound.get(&rid).cloned().unwrap_or_else(|| format!("rid {rid}"));
                format!("{who}: {p} presses, {a} axis")
            })
            .collect();
        per_device.sort();
        let fg = crate::profiles::foreground_info().map_or_else(|| "?".to_owned(), |(e, el)| {
            if el { format!("{e} (admin)") } else { e }
        });
        crate::log!(
            "activity: [{}], keys sent {sent}, rejected {blocked}, paused {}, foreground {fg}",
            per_device.join(", "),
            self.mapper.is_paused()
        );
    }

    /// Queues an event for the UI and wakes it.
    fn emit(&self, ev: EngineEvent) {
        let _ = self.events.send(ev);
        (self.notify)();
    }

    fn rid_of(&self, device_id: &str) -> Option<Rid> {
        self.bound.iter().find(|(_, id)| *id == device_id).map(|(rid, _)| *rid)
    }

    fn rumble(&mut self, rid: Rid, ms: u64) {
        if self.devices.rumble(rid, true) {
            self.rumble_until.retain(|(r, _)| *r != rid);
            self.rumble_until.push((rid, Instant::now() + Duration::from_millis(ms)));
        }
    }

    fn profile_switched(&mut self, rid: Rid, device_id: String, profile_id: String) {
        if let Some(d) = self.config.devices.iter_mut().find(|d| d.id == device_id) {
            d.active_profile = profile_id.clone();
        }
        if self.config.settings.vibrate_on_profile_switch {
            self.rumble(rid, PROFILE_RUMBLE_MS);
        }
        self.emit(EngineEvent::ProfileSwitched { device_id, profile_id });
    }

    /// Returns false when the thread must stop.
    fn handle_command(&mut self, cmd: Command) -> bool {
        match cmd {
            Command::Shutdown => return false,
            Command::SetPaused(p) => {
                crate::log!("mapping {}", if p { "paused" } else { "resumed" });
                self.mapper.set_paused(p);
                self.emit(EngineEvent::Paused(p));
            }
            Command::SetSuspended(s) => self.mapper.set_suspended(s),
            Command::SetMonitor(m) => self.monitor = m,
            Command::ReplaceConfig(cfg) => {
                self.config = *cfg;
                let bound: Vec<(Rid, String)> = self.bound.iter().map(|(r, id)| (*r, id.clone())).collect();
                for (rid, id) in bound {
                    if let Some(dev) = self.config.device_by_id(&id) {
                        self.mapper.update_device(rid, dev.clone());
                    }
                }
                // Devices removed from the config ("Forget this controller") but still plugged in
                // are announced again as brand-new controllers.
                let events = self.devices.rebind_missing(&self.config);
                self.apply_device_events(events, Instant::now());
            }
            Command::SwitchProfile { device_id, profile_id } => match self.rid_of(&device_id) {
                Some(rid) => {
                    if let Some(MapperEffect::ProfileSwitched { .. }) = self.mapper.switch_profile(rid, &profile_id) {
                        self.profile_switched(rid, device_id, profile_id);
                    }
                }
                None => {
                    if let Some(d) = self.config.devices.iter_mut().find(|d| d.id == device_id) {
                        d.active_profile = profile_id.clone();
                        self.emit(EngineEvent::ProfileSwitched { device_id, profile_id });
                    }
                }
            },
            Command::SetAutoProfile(name) => {
                if name != self.auto_profile {
                    crate::log!("automatic profile: {}", name.as_deref().unwrap_or("off"));
                    self.auto_profile = name.clone();
                    self.mapper.set_override(name.clone());
                    self.emit(EngineEvent::AutoProfile(name));
                }
            }
            Command::Rumble { device_id, ms } => {
                if let Some(rid) = self.rid_of(&device_id) {
                    self.rumble(rid, u64::from(ms));
                }
            }
            Command::Rescan => {
                self.devices.force_scan();
                let connected: Vec<(Rid, String)> = self.bound.iter().map(|(r, id)| (*r, id.clone())).collect();
                for (rid, device_id) in connected {
                    if let Some(info) = self.devices.info(rid) {
                        self.emit(EngineEvent::DeviceConnected { device_id, info });
                    }
                }
            }
            Command::FireOnce(action) => {
                self.mapper.fire_once(&action, Instant::now());
            }
        }
        true
    }

    fn apply_device_events(&mut self, dev_events: Vec<DevEvent>, now: Instant) {
        for ev in dev_events {
            match ev {
                DevEvent::Connected { rid, device, created, renamed } => {
                    if created {
                        self.config.devices.push(device.clone());
                        self.emit(EngineEvent::DeviceCreated(Box::new(device.clone())));
                    } else if renamed {
                        if let Some(d) = self.config.devices.iter_mut().find(|d| d.id == device.id) {
                            d.name.clone_from(&device.name);
                            d.kind = device.kind;
                        }
                        self.emit(EngineEvent::DeviceRenamed {
                            device_id: device.id.clone(),
                            name: device.name.clone(),
                            kind: device.kind,
                        });
                    }
                    if let Some(info) = self.devices.info(rid) {
                        self.emit(EngineEvent::DeviceConnected { device_id: device.id.clone(), info });
                    }
                    self.bound.insert(rid, device.id.clone());
                    self.mapper.attach(rid, device, self.auto_profile.clone());
                }
                DevEvent::Disconnected { rid } => {
                    self.mapper.detach(rid);
                    self.rumble_until.retain(|(r, _)| *r != rid);
                    if let Some(id) = self.bound.remove(&rid) {
                        let name = self.config.device_by_id(&id).map(|d| d.name.clone()).unwrap_or_default();
                        self.emit(EngineEvent::DeviceDisconnected { device_id: id, name });
                    }
                }
                DevEvent::Input { rid, input } => {
                    let counts = self.activity.entry(rid).or_default();
                    match input {
                        RawInput::Axis { .. } => counts.1 += 1,
                        RawInput::Button { pressed: true, .. } | RawInput::Hat { pressed: true, .. } => counts.0 += 1,
                        _ => {}
                    }
                    let effects = self.mapper.handle_input(rid, input, now);
                    if self.monitor {
                        if let Some(id) = self.bound.get(&rid) {
                            // Input events are drained by the UI timer: no wake-up per event.
                            let _ = self.events.send(EngineEvent::Input { device_id: id.clone(), input });
                        }
                    }
                    for effect in effects {
                        match effect {
                            MapperEffect::ProfileSwitched { device_id, profile_id } => {
                                self.profile_switched(rid, device_id, profile_id);
                            }
                            MapperEffect::Fired { device_id, input, action } => {
                                if self.monitor {
                                    let _ = self.events.send(EngineEvent::Fired { device_id, input, action });
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    fn run(mut self, commands: Receiver<Command>) {
        loop {
            // 1. Commands (never block on them).
            loop {
                match commands.try_recv() {
                    Ok(cmd) => {
                        if !self.handle_command(cmd) {
                            return self.stop();
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return self.stop(),
                }
            }

            // 2. Wait for input or the next timer, whichever comes first.
            let now = Instant::now();
            let mut wait = self.devices.max_wait().min(IDLE_WAIT);
            let deadlines = self.mapper.next_deadline().into_iter().chain(self.rumble_until.iter().map(|(_, t)| *t));
            for t in deadlines {
                wait = wait.min(t.saturating_duration_since(now));
            }
            let dev_events = self.devices.wait(wait, &self.config);

            // 3. Apply input.
            let now = Instant::now();
            self.apply_device_events(dev_events, now);

            // 4. Timers.
            self.mapper.tick(now);
            self.diagnostics(now);
            let expired: Vec<Rid> = self.rumble_until.iter().filter(|(_, t)| now >= *t).map(|(r, _)| *r).collect();
            self.rumble_until.retain(|(_, t)| now < *t);
            for rid in expired {
                self.devices.rumble(rid, false);
            }
        }
    }

    fn stop(mut self) {
        self.mapper.release_all();
        for (rid, _) in std::mem::take(&mut self.rumble_until) {
            self.devices.rumble(rid, false);
        }
        self.emit(EngineEvent::Stopped);
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Profile;
    use crate::output::RecordingOutput;

    const RID: Rid = 1;

    fn key(n: &str) -> Key {
        Key::from_name(n).unwrap()
    }
    fn down(n: &str) -> OutEvent {
        OutEvent::Key { key: key(n), down: true }
    }
    fn up(n: &str) -> OutEvent {
        OutEvent::Key { key: key(n), down: false }
    }
    fn keys(k: &[&str]) -> Action {
        Action::Keys { keys: k.iter().map(|s| s.to_string()).collect() }
    }
    fn btn(code: u32) -> Input {
        Input::Button { code, label: None }
    }
    fn axis(code: u32, direction: AxisDirection, threshold: f32) -> Input {
        Input::Axis { code, direction, threshold, full_range: false, label: None }
    }
    fn bind(input: Input, action: Action, mode: Mode) -> Binding {
        Binding { input, action, mode }
    }

    fn device(profiles: Vec<(&str, &str, Vec<Binding>)>) -> Device {
        let mut d = crate::devices::new_device(&[], "Test pad", "045E", "0B12", 0, crate::config::DeviceKind::Gamepad);
        d.profiles = profiles
            .into_iter()
            .map(|(id, name, bindings)| Profile { id: id.into(), name: name.into(), bindings })
            .collect();
        d.active_profile = d.profiles[0].id.clone();
        d
    }

    fn mapper(bindings: Vec<Binding>) -> Mapper<RecordingOutput> {
        let mut m = Mapper::new(RecordingOutput::default());
        m.attach(RID, device(vec![("p1", "One", bindings)]), None);
        m
    }

    /// Drains and returns what was sent so far.
    fn sent(m: &mut Mapper<RecordingOutput>) -> Vec<OutEvent> {
        std::mem::take(&mut m.output().events)
    }

    fn press(m: &mut Mapper<RecordingOutput>, code: u32, pressed: bool, t: Instant) -> Vec<MapperEffect> {
        m.handle_input(RID, RawInput::Button { code, pressed }, t)
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// Advances time in 1 ms steps, like the engine loop waking on deadlines.
    fn run_until(m: &mut Mapper<RecordingOutput>, t: &mut Instant, until: Instant) {
        while *t < until {
            *t += ms(1);
            m.tick(*t);
        }
    }

    fn count(ev: &[OutEvent], e: &OutEvent) -> usize {
        ev.iter().filter(|x| *x == e).count()
    }

    #[test]
    fn press_taps_combo_with_modifiers_first_and_reverse_release() {
        // Stored with the modifier last on purpose: modifiers must still go first.
        let mut m = mapper(vec![bind(btn(1), keys(&["R", "Alt"]), Mode::Press)]);
        let t0 = Instant::now();
        press(&mut m, 1, true, t0);
        assert_eq!(sent(&mut m), vec![down("Alt"), down("R")]);
        // Releasing the button early does not cut the tap short.
        press(&mut m, 1, false, t0 + ms(5));
        assert!(sent(&mut m).is_empty());
        assert_eq!(m.next_deadline(), Some(t0 + TAP_HOLD));
        m.tick(t0 + TAP_HOLD);
        assert_eq!(sent(&mut m), vec![up("R"), up("Alt")]);
        assert!(!m.holds_anything());
        assert_eq!(m.next_deadline(), None);
    }

    #[test]
    fn hold_keeps_keys_down_while_pressed() {
        let mut m = mapper(vec![bind(btn(1), keys(&["Shift"]), Mode::Hold)]);
        let t0 = Instant::now();
        press(&mut m, 1, true, t0);
        m.tick(t0 + ms(500));
        assert_eq!(sent(&mut m), vec![down("Shift")]);
        press(&mut m, 1, false, t0 + ms(600));
        assert_eq!(sent(&mut m), vec![up("Shift")]);
    }

    #[test]
    fn toggle_latches_on_first_press_and_releases_on_second() {
        let mut m = mapper(vec![bind(btn(1), keys(&["W"]), Mode::Toggle)]);
        let t0 = Instant::now();
        press(&mut m, 1, true, t0);
        press(&mut m, 1, false, t0 + ms(50));
        assert_eq!(sent(&mut m), vec![down("W")]);
        press(&mut m, 1, true, t0 + ms(500));
        press(&mut m, 1, false, t0 + ms(550));
        assert_eq!(sent(&mut m), vec![up("W")]);
        assert!(!m.holds_anything());
    }

    #[test]
    fn repeat_waits_initial_delay_then_repeats_at_interval() {
        let mode = Mode::Repeat { initial_delay_ms: 400, interval_ms: 100 };
        let mut m = mapper(vec![bind(btn(1), keys(&["Down"]), mode)]);
        let t0 = Instant::now();
        let mut t = t0;
        press(&mut m, 1, true, t0);
        run_until(&mut m, &mut t, t0 + ms(399));
        assert_eq!(count(&sent(&mut m), &down("Down")), 1, "only the first tap before the delay");
        run_until(&mut m, &mut t, t0 + ms(700));
        // Taps at 400, 500, 600, 700.
        assert_eq!(count(&sent(&mut m), &down("Down")), 4);
        press(&mut m, 1, false, t);
        run_until(&mut m, &mut t, t0 + ms(1200));
        assert_eq!(count(&sent(&mut m), &down("Down")), 0, "stops after release");
        assert!(!m.holds_anything());
    }

    #[test]
    fn turbo_fires_at_requested_rate_and_releases_between_taps() {
        let mut m = mapper(vec![bind(btn(1), keys(&["Space"]), Mode::Turbo { rate_per_sec: 10 })]);
        let t0 = Instant::now();
        let mut t = t0;
        press(&mut m, 1, true, t0);
        run_until(&mut m, &mut t, t0 + ms(999));
        let ev = sent(&mut m);
        assert_eq!(count(&ev, &down("Space")), 10);
        assert_eq!(count(&ev, &up("Space")), 10, "every tap is released before the next one");
        press(&mut m, 1, false, t);
        assert!(!m.holds_anything());
    }

    #[test]
    fn turbo_at_max_rate_alternates_down_up() {
        let mut m = mapper(vec![bind(btn(1), keys(&["Space"]), Mode::Turbo { rate_per_sec: 50 })]);
        let t0 = Instant::now();
        let mut t = t0;
        press(&mut m, 1, true, t0);
        run_until(&mut m, &mut t, t0 + ms(200));
        let ev = sent(&mut m);
        assert!(count(&ev, &down("Space")) >= 10);
        for pair in ev.chunks(2) {
            assert_eq!(pair[0], down("Space"));
            if pair.len() == 2 {
                assert_eq!(pair[1], up("Space"));
            }
        }
    }

    #[test]
    fn axis_hysteresis_prevents_flicker() {
        let mut m = mapper(vec![bind(axis(5, AxisDirection::Positive, 0.4), keys(&["Shift"]), Mode::Hold)]);
        let t0 = Instant::now();
        let feed = |m: &mut Mapper<RecordingOutput>, v: f32| {
            m.handle_input(RID, RawInput::Axis { code: 5, value: v }, t0);
        };
        feed(&mut m, 0.39);
        assert!(sent(&mut m).is_empty(), "below threshold");
        feed(&mut m, 0.40);
        assert_eq!(sent(&mut m), vec![down("Shift")]);
        // Noise around the threshold must not release it...
        for v in [0.38, 0.41, 0.36, 0.39, 0.351] {
            feed(&mut m, v);
        }
        assert!(sent(&mut m).is_empty(), "within hysteresis band");
        // ...only dropping below threshold - 0.05 does.
        feed(&mut m, 0.34);
        assert_eq!(sent(&mut m), vec![up("Shift")]);
        // And re-activation needs the full threshold again.
        feed(&mut m, 0.38);
        assert!(sent(&mut m).is_empty());
    }

    #[test]
    fn full_range_pedal_threshold_is_fraction_of_travel() {
        let pedal = Input::Axis { code: 2, direction: AxisDirection::Positive, threshold: 0.25, full_range: true, label: None };
        let mut m = mapper(vec![bind(pedal, keys(&["W"]), Mode::Hold)]);
        let t0 = Instant::now();
        // Released pedal rests at -1: nothing.
        m.handle_input(RID, RawInput::Axis { code: 2, value: -1.0 }, t0);
        m.handle_input(RID, RawInput::Axis { code: 2, value: -0.6 }, t0); // 20% of travel
        assert!(sent(&mut m).is_empty());
        m.handle_input(RID, RawInput::Axis { code: 2, value: -0.5 }, t0); // 25%
        assert_eq!(sent(&mut m), vec![down("W")]);
        // Hysteresis is also in travel units: release below 20%.
        m.handle_input(RID, RawInput::Axis { code: 2, value: -0.58 }, t0); // 21%
        assert!(sent(&mut m).is_empty());
        m.handle_input(RID, RawInput::Axis { code: 2, value: -0.62 }, t0); // 19%
        assert_eq!(sent(&mut m), vec![up("W")]);
    }

    #[test]
    fn negative_axis_direction() {
        let mut m = mapper(vec![bind(axis(0, AxisDirection::Negative, 0.5), keys(&["A"]), Mode::Hold)]);
        let t0 = Instant::now();
        m.handle_input(RID, RawInput::Axis { code: 0, value: 0.9 }, t0);
        assert!(sent(&mut m).is_empty());
        m.handle_input(RID, RawInput::Axis { code: 0, value: -0.6 }, t0);
        assert_eq!(sent(&mut m), vec![down("A")]);
    }

    #[test]
    fn hat_directions() {
        let mut m = mapper(vec![bind(Input::Hat { direction: HatDirection::Left }, keys(&["Left"]), Mode::Hold)]);
        let t0 = Instant::now();
        m.handle_input(RID, RawInput::Hat { direction: HatDirection::Right, pressed: true }, t0);
        assert!(sent(&mut m).is_empty());
        m.handle_input(RID, RawInput::Hat { direction: HatDirection::Left, pressed: true }, t0);
        m.handle_input(RID, RawInput::Hat { direction: HatDirection::Left, pressed: false }, t0);
        assert_eq!(sent(&mut m), vec![down("Left"), up("Left")]);
    }

    #[test]
    fn shared_key_is_reference_counted() {
        let mut m = mapper(vec![
            bind(btn(1), keys(&["Shift"]), Mode::Hold),
            bind(btn(2), keys(&["Shift", "A"]), Mode::Hold),
        ]);
        let t0 = Instant::now();
        press(&mut m, 1, true, t0);
        press(&mut m, 2, true, t0);
        assert_eq!(sent(&mut m), vec![down("Shift"), down("A")]);
        press(&mut m, 2, false, t0);
        // Shift stays down: button 1 still holds it.
        assert_eq!(sent(&mut m), vec![up("A")]);
        press(&mut m, 1, false, t0);
        assert_eq!(sent(&mut m), vec![up("Shift")]);
    }

    #[test]
    fn release_all_frees_everything_including_toggles_and_taps() {
        let mut m = mapper(vec![
            bind(btn(1), keys(&["Ctrl", "C"]), Mode::Hold),
            bind(btn(2), keys(&["W"]), Mode::Toggle),
            bind(btn(3), Action::Mouse { mouse: MouseAction::Left }, Mode::Hold),
            bind(btn(4), keys(&["Space"]), Mode::Turbo { rate_per_sec: 10 }),
            bind(btn(5), keys(&["E"]), Mode::Press),
        ]);
        let t0 = Instant::now();
        for c in 1..=5 {
            press(&mut m, c, true, t0);
        }
        press(&mut m, 2, false, t0);
        sent(&mut m);
        assert!(m.holds_anything());
        m.release_all();
        let ev = sent(&mut m);
        for e in [up("Ctrl"), up("C"), up("W"), up("Space"), up("E")] {
            assert!(ev.contains(&e), "missing {e:?}");
        }
        assert!(ev.contains(&OutEvent::Mouse { button: MouseButton::Left, down: false }));
        assert!(!m.holds_anything());
        assert_eq!(m.next_deadline(), None, "no turbo/tap timers survive");
        // Buttons still physically held do not re-fire.
        m.tick(t0 + ms(1000));
        assert!(sent(&mut m).is_empty());
    }

    #[test]
    fn pause_releases_and_blocks_until_input_is_pressed_again() {
        let mut m = mapper(vec![bind(btn(1), keys(&["Shift"]), Mode::Hold)]);
        let t0 = Instant::now();
        press(&mut m, 1, true, t0);
        sent(&mut m);
        m.set_paused(true);
        assert_eq!(sent(&mut m), vec![up("Shift")]);
        press(&mut m, 1, false, t0);
        press(&mut m, 1, true, t0);
        assert!(sent(&mut m).is_empty(), "nothing fires while paused");
        m.set_paused(false);
        assert!(sent(&mut m).is_empty(), "held button does not fire on resume");
        press(&mut m, 1, false, t0);
        press(&mut m, 1, true, t0);
        assert_eq!(sent(&mut m), vec![down("Shift")]);
    }

    #[test]
    fn suspend_for_detection_releases_everything() {
        let mut m = mapper(vec![bind(btn(1), keys(&["Shift"]), Mode::Hold)]);
        let t0 = Instant::now();
        press(&mut m, 1, true, t0);
        sent(&mut m);
        m.set_suspended(true);
        assert_eq!(sent(&mut m), vec![up("Shift")]);
        press(&mut m, 1, false, t0);
        press(&mut m, 1, true, t0);
        assert!(sent(&mut m).is_empty());
    }

    #[test]
    fn switch_profile_binding_releases_and_switches() {
        let p1 = vec![
            bind(btn(1), keys(&["Shift"]), Mode::Hold),
            bind(btn(9), Action::SwitchProfile { profile: "p2".into() }, Mode::Press),
        ];
        let p2 = vec![bind(btn(9), keys(&["X"]), Mode::Press), bind(btn(1), keys(&["B"]), Mode::Hold)];
        let mut m = Mapper::new(RecordingOutput::default());
        m.attach(RID, device(vec![("p1", "One", p1), ("p2", "Two", p2)]), None);
        let t0 = Instant::now();
        press(&mut m, 1, true, t0);
        sent(&mut m);
        let fx = press(&mut m, 9, true, t0);
        assert!(fx.contains(&MapperEffect::ProfileSwitched { device_id: "dev-1".into(), profile_id: "p2".into() }));
        assert_eq!(sent(&mut m), vec![up("Shift")]);
        assert_eq!(m.active_profile(RID), Some("p2"));
        // Buttons 9 and 1 are still held: the new profile must not fire them.
        m.tick(t0 + ms(100));
        assert!(sent(&mut m).is_empty());
        press(&mut m, 9, false, t0);
        press(&mut m, 9, true, t0);
        assert_eq!(sent(&mut m), vec![down("X")]);
    }

    #[test]
    fn auto_profile_override_by_name_and_back() {
        let mut m = Mapper::new(RecordingOutput::default());
        m.attach(
            RID,
            device(vec![
                ("p1", "Normal", vec![bind(btn(1), keys(&["A"]), Mode::Hold)]),
                ("p2", "Edição de vídeo", vec![bind(btn(1), keys(&["B"]), Mode::Hold)]),
            ]),
            None,
        );
        let t0 = Instant::now();
        m.set_override(Some("Edição de vídeo".into()));
        assert_eq!(m.active_profile(RID), Some("p2"));
        m.set_override(Some("Unknown profile".into()));
        assert_eq!(m.active_profile(RID), Some("p1"), "devices without that profile keep theirs");
        m.set_override(None);
        press(&mut m, 1, true, t0);
        assert_eq!(sent(&mut m), vec![down("A")]);
    }

    #[test]
    fn detach_releases_device_keys() {
        let mut m = mapper(vec![bind(btn(1), keys(&["Alt"]), Mode::Hold)]);
        let t0 = Instant::now();
        press(&mut m, 1, true, t0);
        sent(&mut m);
        m.detach(RID);
        assert_eq!(sent(&mut m), vec![up("Alt")]);
        assert!(!m.holds_anything());
    }

    #[test]
    fn instant_actions_text_wheel_and_click() {
        let mut m = mapper(vec![
            bind(btn(1), Action::Text { text: "olá".into() }, Mode::Hold),
            bind(btn(2), Action::Mouse { mouse: MouseAction::ScrollDown }, Mode::Turbo { rate_per_sec: 10 }),
            bind(btn(3), Action::Mouse { mouse: MouseAction::Right }, Mode::Press),
            bind(btn(4), Action::None, Mode::Press),
        ]);
        let t0 = Instant::now();
        press(&mut m, 1, true, t0);
        press(&mut m, 4, true, t0);
        assert_eq!(sent(&mut m), vec![OutEvent::Text("olá".into())]);
        press(&mut m, 2, true, t0);
        m.tick(t0 + ms(100));
        assert_eq!(sent(&mut m), vec![OutEvent::Wheel(-1), OutEvent::Wheel(-1)]);
        press(&mut m, 2, false, t0 + ms(100));
        press(&mut m, 3, true, t0 + ms(100));
        m.tick(t0 + ms(100) + TAP_HOLD);
        assert_eq!(
            sent(&mut m),
            vec![
                OutEvent::Mouse { button: MouseButton::Right, down: true },
                OutEvent::Mouse { button: MouseButton::Right, down: false },
            ]
        );
    }

    #[test]
    fn fire_once_for_test_button() {
        let mut m = Mapper::new(RecordingOutput::default());
        let t0 = Instant::now();
        assert_eq!(m.fire_once(&keys(&["Ctrl", "S"]), t0), Some(t0 + TAP_HOLD));
        m.tick(t0 + TAP_HOLD);
        assert_eq!(sent(&mut m), vec![down("Ctrl"), down("S"), up("S"), up("Ctrl")]);
    }

    #[test]
    fn second_test_before_the_first_ends_leaves_nothing_held() {
        let mut m = Mapper::new(RecordingOutput::default());
        let t0 = Instant::now();
        m.fire_once(&keys(&["Ctrl", "S"]), t0);
        m.fire_once(&keys(&["A"]), t0 + ms(10));
        m.tick(t0 + ms(10) + TAP_HOLD);
        assert!(!m.holds_anything());
        let ev = sent(&mut m);
        assert!(ev.contains(&up("Ctrl")) && ev.contains(&up("S")) && ev.contains(&up("A")));
    }

    #[test]
    fn renaming_a_device_keeps_toggled_keys_down() {
        let mut m = mapper(vec![bind(btn(1), keys(&["W"]), Mode::Toggle)]);
        let t0 = Instant::now();
        press(&mut m, 1, true, t0);
        press(&mut m, 1, false, t0);
        sent(&mut m);
        let mut d = device(vec![("p1", "One", vec![bind(btn(1), keys(&["W"]), Mode::Toggle)])]);
        d.alias = "Wheel".into();
        m.update_device(RID, d.clone());
        assert!(sent(&mut m).is_empty(), "same profiles: nothing released");
        assert!(m.holds_anything());
        // A real change to the mappings does recompile and release.
        d.profiles[0].bindings[0].action = keys(&["S"]);
        m.update_device(RID, d);
        assert_eq!(sent(&mut m), vec![up("W")]);
    }

    #[test]
    fn unknown_keys_are_ignored() {
        let mut m = mapper(vec![bind(btn(1), keys(&["Nope", "K"]), Mode::Hold)]);
        press(&mut m, 1, true, Instant::now());
        assert_eq!(sent(&mut m), vec![down("K")]);
    }
}
