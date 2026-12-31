//! Controller discovery, matching with saved devices, raw input normalisation and vibration.
//!
//! Two backends, chosen from the phase-1 tests:
//! - **XInput** for Xbox-class pads. Windows.Gaming.Input (used by gilrs) only delivers their
//!   input and rumble to the process that owns the foreground window, which PadMap never is.
//! - **gilrs** (Windows.Gaming.Input `RawGameController`) for everything else: wheels,
//!   joysticks, arcade sticks, generic pads. Those work in the background.
//!
//! Every input is reduced to [`RawInput`] with stable numeric codes:
//! - gilrs: `Code::into_u32()` with gilrs' mapping layer disabled (raw button/axis indices);
//! - XInput: button = bit index of `wButtons`, axes 0..=5 = LX, LY, RX, RY, LT, RT.
//!
//! D-pads/hats from both backends become [`RawInput::Hat`].

use crate::config::{Config, Device, DeviceKind, HatDirection, Profile};
use gilrs::{EventType, GamepadId, Gilrs, GilrsBuilder};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Gaming::Input::{RacingWheel, RawGameController};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Input::XboxController::{
    XInputGetCapabilities, XInputGetState, XInputSetState, XINPUT_CAPABILITIES, XINPUT_CAPS_WIRELESS,
    XINPUT_FLAG_GAMEPAD, XINPUT_STATE, XINPUT_VIBRATION,
};

/// Runtime id of a connected controller (valid until it disconnects).
pub type Rid = u32;

/// XInput has no events: poll this often while an Xbox-class pad is connected.
pub const XINPUT_POLL: Duration = Duration::from_millis(8);
/// How often empty XInput slots are probed for new pads (probing an empty slot is slow-ish).
const XINPUT_SCAN: Duration = Duration::from_secs(3);
/// gilrs reports an Xbox pad's real name and VID:PID a little after XInput sees it; wait this
/// long for it before falling back to XInput's generic identity.
const XINPUT_IDENTITY_GRACE: Duration = Duration::from_secs(2);
const HAT_PRESS: f32 = 0.5;

/// Fallback identity for XInput pads when the extended capabilities call is unavailable.
const XBOX_VID: u16 = 0x045E;
const XBOX_GENERIC_PID: u16 = 0x028E;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RawInput {
    Button { code: u32, pressed: bool },
    /// Normalised to -1..=1 (triggers 0..=1).
    Axis { code: u32, value: f32 },
    Hat { direction: HatDirection, pressed: bool },
}

#[derive(Debug, Clone)]
pub enum DevEvent {
    /// `created` = the controller was never seen before and `device` is a new config entry.
    /// `renamed` = a saved entry got the controller's product name (and maybe kind) in place of
    /// Windows' generic one, which earlier versions stored.
    Connected { rid: Rid, device: Device, created: bool, renamed: bool },
    Disconnected { rid: Rid },
    Input { rid: Rid, input: RawInput },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Gilrs(GamepadId),
    XInput(u32),
}

#[derive(Debug, Clone)]
pub struct Connected {
    pub rid: Rid,
    pub backend: Backend,
    pub vid: u16,
    pub pid: u16,
    pub device_id: String,
    pub info: DeviceInfo,
}

/// What the UI shows about a connected controller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    pub name: String,
    /// Read through XInput (Xbox-compatible): fixed button/axis layout with known names.
    pub xinput: bool,
    pub wireless: bool,
    pub buttons: u32,
    pub axes: u32,
    pub hats: u32,
    pub can_vibrate: bool,
}

pub fn hex4(v: u16) -> String {
    format!("{v:04X}")
}

// ---------------------------------------------------------------------------
// Matching (pure, unit-tested)
// ---------------------------------------------------------------------------

/// Picks the saved device for a controller with `vid:pid` that is the `order`-th identical
/// controller currently connected. `bound` lists device ids already in use.
pub fn match_saved<'a>(saved: &'a [Device], vid: &str, pid: &str, order: u32, bound: &[String]) -> Option<&'a Device> {
    let candidates = || {
        saved.iter().filter(|d| {
            d.vendor_id.eq_ignore_ascii_case(vid) && d.product_id.eq_ignore_ascii_case(pid) && !bound.contains(&d.id)
        })
    };
    candidates()
        .find(|d| d.match_index == order)
        .or_else(|| candidates().min_by_key(|d| d.match_index))
}

/// Product names of controllers that Windows reports only as "HID-compliant game controller"
/// (in the system language): PlayStation and Switch pads, and Xbox pads over Bluetooth.
pub fn known_name(vid: u16, pid: u16) -> Option<&'static str> {
    Some(match (vid, pid) {
        (0x054C, 0x05C4 | 0x09CC) => "DualShock 4 Wireless Controller",
        (0x054C, 0x0BA0) => "DualShock 4 USB Wireless Adaptor",
        (0x054C, 0x0CE6) => "DualSense Wireless Controller",
        (0x054C, 0x0DF2) => "DualSense Edge Wireless Controller",
        (0x057E, 0x2006) => "Joy-Con (L)",
        (0x057E, 0x2007) => "Joy-Con (R)",
        (0x057E, 0x2009) => "Nintendo Switch Pro Controller",
        (0x045E, 0x02E0 | 0x02FD | 0x0B13) => "Xbox Wireless Controller",
        (0x045E, 0x0B05) => "Xbox Elite Wireless Controller Series 2",
        _ => return None,
    })
}

/// Builds a config entry for a controller never seen before.
pub fn new_device(existing: &[Device], name: &str, vid: &str, pid: &str, order: u32, kind: DeviceKind) -> Device {
    let tmp = Config { devices: existing.to_vec(), ..Config::default() };
    let profile = Profile {
        id: "default".to_owned(),
        name: crate::i18n::default_profile_name().to_owned(),
        bindings: Vec::new(),
    };
    Device {
        id: tmp.next_device_id(),
        slot: tmp.next_free_slot(),
        alias: String::new(),
        kind,
        name: name.to_owned(),
        vendor_id: vid.to_owned(),
        product_id: pid.to_owned(),
        match_index: order,
        active_profile: profile.id.clone(),
        profiles: vec![profile],
    }
}

// ---------------------------------------------------------------------------
// XInput helpers
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Default)]
struct XInputCapabilitiesEx {
    caps: XINPUT_CAPABILITIES,
    vendor_id: u16,
    product_id: u16,
    product_version: u16,
    unk1: u16,
    unk2: u32,
}

type GetStateExFn = unsafe extern "system" fn(u32, *mut XINPUT_STATE) -> u32;
type GetCapsExFn = unsafe extern "system" fn(u32, u32, u32, *mut XInputCapabilitiesEx) -> u32;

/// Undocumented but long-stable xinput1_4 exports: ordinal 100 (state incl. Guide button) and
/// ordinal 108 (capabilities incl. VID/PID). Both are optional.
struct XInputEx {
    get_state: Option<GetStateExFn>,
    get_caps: Option<GetCapsExFn>,
}

impl XInputEx {
    fn load() -> Self {
        // SAFETY: loading a system DLL and transmuting exports to their known signatures.
        unsafe {
            let Ok(lib) = LoadLibraryW(w!("xinput1_4.dll")) else {
                return XInputEx { get_state: None, get_caps: None };
            };
            let ord = |n: usize| windows::core::PCSTR(n as *const u8);
            let get_state = GetProcAddress(lib, ord(100)).map(|f| std::mem::transmute::<_, GetStateExFn>(f));
            let get_caps = GetProcAddress(lib, ord(108)).map(|f| std::mem::transmute::<_, GetCapsExFn>(f));
            // The library stays loaded for the life of the process (XInputGetState already uses it).
            XInputEx { get_state, get_caps }
        }
    }

    fn state(&self, slot: u32) -> Option<XINPUT_STATE> {
        let mut st = XINPUT_STATE::default();
        // SAFETY: valid out-pointer; the function pointers come from xinput1_4.dll.
        let r = unsafe {
            match self.get_state {
                Some(f) => f(slot, &mut st),
                None => XInputGetState(slot, &mut st),
            }
        };
        (r == 0).then_some(st)
    }

    fn vid_pid(&self, slot: u32) -> (u16, u16) {
        if let Some(f) = self.get_caps {
            let mut caps = XInputCapabilitiesEx::default();
            // SAFETY: struct layout matches XINPUT_CAPABILITIES_EX.
            if unsafe { f(1, slot, 0, &mut caps) } == 0 && caps.vendor_id != 0 {
                return (caps.vendor_id, caps.product_id);
            }
        }
        (XBOX_VID, XBOX_GENERIC_PID)
    }
}

/// XInput `wButtons` bits → (code, is d-pad direction).
const XI_DPAD: [(u16, HatDirection); 4] = [
    (0x0001, HatDirection::Up),
    (0x0002, HatDirection::Down),
    (0x0004, HatDirection::Left),
    (0x0008, HatDirection::Right),
];

pub const XI_BUTTON_COUNT: u32 = 11; // Start, Back, LS, RS, LB, RB, Guide, A, B, X, Y
pub const XI_AXIS_COUNT: u32 = 6;

struct XiSlot {
    rid: Rid,
    packet: u32,
    buttons: u16,
    axes: [f32; 6],
}

fn xi_axes(st: &XINPUT_STATE) -> [f32; 6] {
    let g = &st.Gamepad;
    let stick = |v: i16| (f32::from(v) / 32767.0).clamp(-1.0, 1.0);
    [
        stick(g.sThumbLX),
        stick(g.sThumbLY),
        stick(g.sThumbRX),
        stick(g.sThumbRY),
        f32::from(g.bLeftTrigger) / 255.0,
        f32::from(g.bRightTrigger) / 255.0,
    ]
}

/// Diffs two XInput readings into raw inputs.
fn xi_diff(prev_buttons: u16, prev_axes: &[f32; 6], st: &XINPUT_STATE, out: &mut Vec<RawInput>) {
    let b = st.Gamepad.wButtons.0;
    let changed = b ^ prev_buttons;
    for bit in 0..16u32 {
        let mask = 1u16 << bit;
        if changed & mask == 0 {
            continue;
        }
        let pressed = b & mask != 0;
        match XI_DPAD.iter().find(|(m, _)| *m == mask) {
            Some((_, direction)) => out.push(RawInput::Hat { direction: *direction, pressed }),
            None => out.push(RawInput::Button { code: bit, pressed }),
        }
    }
    for (i, (&old, new)) in prev_axes.iter().zip(xi_axes(st)).enumerate() {
        if (old - new).abs() > f32::EPSILON {
            out.push(RawInput::Axis { code: i as u32, value: new });
        }
    }
}

// ---------------------------------------------------------------------------
// gilrs helpers
// ---------------------------------------------------------------------------

/// gilrs-core (WGI) packs codes as `kind << 16 | index`; kind 2 = hat ("switch"), split into an
/// X axis (even index) and a Y axis (odd index, -1 = up).
const GILRS_KIND_AXIS: u32 = 1;
const GILRS_KIND_SWITCH: u32 = 2;

/// gilrs' default filters are off (see [`DeviceManager::new`]); these replicate them, so axis
/// values (and the thresholds people tuned on them) stay exactly as before.
///
/// gilrs' `DEFAULT_DEADZONE` for raw controllers' axes, with its rescaling.
const AXIS_DEADZONE: f32 = 0.1;
/// gilrs' jitter filter: smaller changes are dropped.
const AXIS_JITTER: f32 = 0.01;

fn deadzone(v: f32) -> f32 {
    let magnitude = v.abs().min(1.0);
    if magnitude <= AXIS_DEADZONE {
        0.0
    } else {
        v * ((magnitude - AXIS_DEADZONE) / (1.0 - AXIS_DEADZONE)) / magnitude
    }
}

/// gilrs' jitter + deadzone filters for one axis event: the value to report, or `None` to drop
/// it. `last` is the value last reported for that axis.
fn filter_axis(raw: f32, last: Option<f32>) -> Option<f32> {
    // Like gilrs: the raw value is compared with the last reported one; 0 always goes through.
    if raw != 0.0 && last.is_some_and(|l| (raw - l).abs() < AXIS_JITTER) {
        return None;
    }
    let value = deadzone(raw);
    (last.unwrap_or(0.0) != value).then_some(value)
}

fn gilrs_hat(code: u32, value: f32, out: &mut Vec<RawInput>) {
    let (neg, pos) = if (code & 0xFFFF).is_multiple_of(2) {
        (HatDirection::Left, HatDirection::Right)
    } else {
        (HatDirection::Up, HatDirection::Down)
    };
    out.push(RawInput::Hat { direction: neg, pressed: value < -HAT_PRESS });
    out.push(RawInput::Hat { direction: pos, pressed: value > HAT_PRESS });
}

/// Button/axis/hat counts and wireless flag of the `order`-th WGI controller with this VID:PID.
fn wgi_info(vid: u16, pid: u16, order: usize) -> Option<(u32, u32, u32, bool)> {
    let list = RawGameController::RawGameControllers().ok()?;
    let n = list.Size().unwrap_or(0);
    let c = (0..n)
        .filter_map(|i| list.GetAt(i).ok())
        .filter(|c| c.HardwareVendorId().ok() == Some(vid) && c.HardwareProductId().ok() == Some(pid))
        .nth(order)?;
    let count = |r: windows::core::Result<i32>| r.ok().and_then(|v| u32::try_from(v).ok()).unwrap_or(0);
    Some((count(c.ButtonCount()), count(c.AxisCount()), count(c.SwitchCount()), c.IsWireless().unwrap_or(false)))
}

/// Current axis values (-1..=1, same scale as gilrs) of the `order`-th WGI controller with this
/// VID:PID. gilrs only reports axes once they move, so this seeds the real resting positions.
/// `None` until Windows has a first reading (timestamp 0 = all-zero placeholder data).
fn wgi_axes(vid: u16, pid: u16, order: usize) -> Option<Vec<f32>> {
    let list = RawGameController::RawGameControllers().ok()?;
    let n = list.Size().unwrap_or(0);
    let c = (0..n)
        .filter_map(|i| list.GetAt(i).ok())
        .filter(|c| c.HardwareVendorId().ok() == Some(vid) && c.HardwareProductId().ok() == Some(pid))
        .nth(order)?;
    let len = |r: windows::core::Result<i32>| r.ok().and_then(|v| usize::try_from(v).ok()).unwrap_or(0);
    let mut buttons = vec![false; len(c.ButtonCount())];
    let mut switches = vec![Default::default(); len(c.SwitchCount())];
    let mut axes = vec![0.0f64; len(c.AxisCount())];
    match c.GetCurrentReading(&mut buttons, &mut switches, &mut axes) {
        Ok(timestamp) if timestamp != 0 => {
            Some(axes.into_iter().map(|v| (v * 2.0 - 1.0).clamp(-1.0, 1.0) as f32).collect())
        }
        _ => None,
    }
}

/// A gilrs controller whose resting axis values still have to be read from WGI.
struct PendingSeed {
    rid: Rid,
    vid: u16,
    pid: u16,
    order: usize,
    until: Instant,
}

/// How long to keep trying to read a new controller's resting axis values.
const SEED_WINDOW: Duration = Duration::from_secs(2);

fn xinput_wireless(slot: u32) -> bool {
    let mut caps = XINPUT_CAPABILITIES::default();
    // SAFETY: valid out-pointer.
    let ok = unsafe { XInputGetCapabilities(slot, XINPUT_FLAG_GAMEPAD, &mut caps) } == 0;
    ok && caps.Flags.contains(XINPUT_CAPS_WIRELESS)
}

/// Windows says this raw controller is a racing wheel.
fn wgi_is_wheel(vid: u16, pid: u16) -> bool {
    let Ok(list) = RawGameController::RawGameControllers() else { return false };
    let n = list.Size().unwrap_or(0);
    (0..n).filter_map(|i| list.GetAt(i).ok()).any(|c| {
        c.HardwareVendorId().ok() == Some(vid)
            && c.HardwareProductId().ok() == Some(pid)
            && RacingWheel::FromGameController(&c).is_ok()
    })
}

// ---------------------------------------------------------------------------
// DeviceManager
// ---------------------------------------------------------------------------

/// An Xbox-class pad as reported by gilrs (input ignored; used for its name and VID:PID).
struct XboxClass {
    id: GamepadId,
    name: String,
    vid: u16,
    pid: u16,
    /// XInput slot this identity was given to.
    slot: Option<u32>,
}

pub struct DeviceManager {
    gilrs: Option<Gilrs>,
    xinput: XInputEx,
    xi_slots: [Option<XiSlot>; 4],
    /// XInput slots seen but not bound yet (waiting for gilrs' identity), with first-seen time.
    xi_pending: [Option<Instant>; 4],
    next_xi_scan: Instant,
    connected: Vec<Connected>,
    xbox_class: Vec<XboxClass>,
    next_rid: Rid,
    /// Gilrs pads seen at startup, reported on the first `wait`.
    startup: Vec<GamepadId>,
    /// `PADMAP_TRACE` set: log every raw gilrs event (diagnostics).
    trace: bool,
    pending_seed: Vec<PendingSeed>,
    /// Last value reported per gilrs axis (gamepad index, code), for [`filter_axis`].
    axis_last: HashMap<(usize, u32), f32>,
}

impl DeviceManager {
    pub fn new() -> Self {
        // Force feedback off: gilrs' FF thread re-sends "no vibration" to Xbox pads every 50 ms,
        // which cancels the XInput rumble PadMap uses (and WGI rumble does not work in the
        // background anyway).
        // Default filters off: with them, `next_event_blocking` restarts its full timeout after
        // every event it drops as jitter, so a wheel resting with a slightly noisy sensor kept
        // the input thread waiting for seconds (commands, tap releases, turbo and XInput polling
        // all stalled). `filter_axis` applies the same filters without that.
        let builder = GilrsBuilder::new()
            .add_included_mappings(false)
            .add_env_mappings(false)
            .with_force_feedback(false)
            .with_default_filters(false);
        let gilrs = match builder.build() {
            Ok(g) => Some(g),
            Err(gilrs::Error::NotImplemented(g)) => Some(g),
            Err(e) => {
                crate::log!("gilrs unavailable: {e}");
                None
            }
        };
        let startup = gilrs.as_ref().map(|g| g.gamepads().map(|(id, _)| id).collect()).unwrap_or_default();
        DeviceManager {
            gilrs,
            xinput: XInputEx::load(),
            xi_slots: Default::default(),
            xi_pending: [None; 4],
            next_xi_scan: Instant::now(),
            connected: Vec::new(),
            xbox_class: Vec::new(),
            next_rid: 1,
            startup,
            trace: std::env::var_os("PADMAP_TRACE").is_some(),
            pending_seed: Vec::new(),
            axis_last: HashMap::new(),
        }
    }

    pub fn connected(&self) -> &[Connected] {
        &self.connected
    }

    pub fn info(&self, rid: Rid) -> Option<DeviceInfo> {
        self.connected.iter().find(|c| c.rid == rid).map(|c| c.info.clone())
    }

    /// Probe empty XInput slots on the next `wait`.
    pub fn force_scan(&mut self) {
        self.next_xi_scan = Instant::now();
    }

    /// Controllers whose saved device was removed from `config` are dropped now and announced
    /// again (as new devices) on the next `wait`.
    pub fn rebind_missing(&mut self, config: &Config) -> Vec<DevEvent> {
        let mut out = Vec::new();
        let missing: Vec<Connected> = self
            .connected
            .iter()
            .filter(|c| config.device_by_id(&c.device_id).is_none())
            .cloned()
            .collect();
        for c in missing {
            self.connected.retain(|x| x.rid != c.rid);
            out.push(DevEvent::Disconnected { rid: c.rid });
            match c.backend {
                Backend::Gilrs(id) => self.startup.push(id),
                Backend::XInput(slot) => {
                    self.xi_slots[slot as usize] = None;
                    for x in self.xbox_class.iter_mut().filter(|x| x.slot == Some(slot)) {
                        x.slot = None;
                    }
                    self.next_xi_scan = Instant::now();
                }
            }
        }
        out
    }

    /// Longest the engine may sleep without missing XInput input.
    pub fn max_wait(&self) -> Duration {
        if self.xi_slots.iter().any(Option::is_some) {
            XINPUT_POLL
        } else {
            self.next_xi_scan.saturating_duration_since(Instant::now()).max(Duration::from_millis(1))
        }
    }

    /// Blocks up to `timeout` for input, then returns everything that happened.
    pub fn wait(&mut self, timeout: Duration, config: &Config) -> Vec<DevEvent> {
        let mut out = Vec::new();
        let mut created: Vec<Device> = Vec::new();

        for id in std::mem::take(&mut self.startup) {
            self.gilrs_connected(id, config, &mut created, &mut out);
        }

        if self.gilrs.is_some() {
            // Events that all get filtered out (a resting wheel's jitter) do not end the wait:
            // keep waiting until something is reported or the deadline passes.
            let deadline = Instant::now() + timeout;
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                let mut next = self.gilrs.as_mut().and_then(|g| g.next_event_blocking(Some(left)));
                if next.is_none() {
                    break;
                }
                while let Some(ev) = next {
                    self.gilrs_event(ev, config, &mut created, &mut out);
                    next = self.gilrs.as_mut().and_then(Gilrs::next_event);
                }
                if !out.is_empty() || left.is_zero() {
                    break;
                }
            }
        } else {
            std::thread::sleep(timeout);
        }

        self.poll_xinput(config, &mut created, &mut out);
        if !self.pending_seed.is_empty() {
            self.seed_axes(&mut out);
        }
        out
    }

    fn alloc_rid(&mut self) -> Rid {
        let r = self.next_rid;
        self.next_rid = self.next_rid.wrapping_add(1).max(1);
        r
    }

    /// Resolves a newly connected controller to a saved (or new) device.
    fn bind(
        &mut self,
        backend: Backend,
        name: &str,
        vid: u16,
        pid: u16,
        config: &Config,
        created: &mut Vec<Device>,
    ) -> DevEvent {
        let (v, p) = (hex4(vid), hex4(pid));
        let name = known_name(vid, pid).unwrap_or(name);
        let order = self.connected.iter().filter(|c| c.vid == vid && c.pid == pid).count() as u32;
        let bound: Vec<String> = self.connected.iter().map(|c| c.device_id.clone()).collect();
        let all: Vec<Device> = config.devices.iter().chain(created.iter()).cloned().collect();

        let (device, is_new, renamed) = match match_saved(&all, &v, &p, order, &bound) {
            Some(d) => {
                let mut d = d.clone();
                // Saved under Windows' generic name (and so as "generic"): fix it once.
                let renamed = known_name(vid, pid).is_some_and(|n| d.name != n);
                if renamed {
                    d.name = name.to_owned();
                    if d.kind == DeviceKind::Generic {
                        d.kind = DeviceKind::guess(name, vid, pid);
                    }
                }
                (d, false, renamed)
            }
            None => {
                let kind = match backend {
                    Backend::XInput(_) => DeviceKind::Gamepad,
                    Backend::Gilrs(_) if wgi_is_wheel(vid, pid) => DeviceKind::Wheel,
                    Backend::Gilrs(_) => DeviceKind::guess(name, vid, pid),
                };
                let d = new_device(&all, name, &v, &p, order, kind);
                created.push(d.clone());
                (d, true, false)
            }
        };
        let info = match backend {
            Backend::XInput(slot) => DeviceInfo {
                name: name.to_owned(),
                xinput: true,
                wireless: xinput_wireless(slot),
                buttons: XI_BUTTON_COUNT,
                axes: XI_AXIS_COUNT,
                hats: 1,
                can_vibrate: true,
            },
            Backend::Gilrs(_) => {
                let (buttons, axes, hats, wireless) = wgi_info(vid, pid, order as usize).unwrap_or((0, 0, 0, false));
                DeviceInfo { name: name.to_owned(), xinput: false, wireless, buttons, axes, hats, can_vibrate: false }
            }
        };
        let rid = self.alloc_rid();
        crate::log!("connected rid {rid} {name} {v}:{p} → {} (slot #{})", device.id, device.slot);
        self.connected.push(Connected { rid, backend, vid, pid, device_id: device.id.clone(), info });
        DevEvent::Connected { rid, device, created: is_new, renamed }
    }

    fn release(&mut self, backend: Backend) -> Option<DevEvent> {
        let i = self.connected.iter().position(|c| c.backend == backend)?;
        let c = self.connected.remove(i);
        crate::log!("disconnected rid {} ({})", c.rid, c.device_id);
        Some(DevEvent::Disconnected { rid: c.rid })
    }

    fn rid_of(&self, backend: Backend) -> Option<Rid> {
        self.connected.iter().find(|c| c.backend == backend).map(|c| c.rid)
    }

    // ----- gilrs -----

    fn gilrs_connected(&mut self, id: GamepadId, config: &Config, created: &mut Vec<Device>, out: &mut Vec<DevEvent>) {
        let Some(gilrs) = self.gilrs.as_mut() else { return };
        if self.connected.iter().any(|c| c.backend == Backend::Gilrs(id)) {
            return;
        }
        let pad = gilrs.gamepad(id);
        let (name, vid, pid) = (pad.name().to_owned(), pad.vendor_id().unwrap_or(0), pad.product_id().unwrap_or(0));
        // WGI only exposes rumble for its `Gamepad` class, i.e. Xbox-compatible pads, which we
        // read through XInput instead.
        if pad.is_ff_supported() {
            if !self.xbox_class.iter().any(|x| x.id == id) {
                self.xbox_class.push(XboxClass { id, name, vid, pid, slot: None });
            }
            self.next_xi_scan = Instant::now();
            return;
        }
        // Use raw codes: an empty mapping disables gilrs' default "driver" mapping, which would
        // otherwise turn some axes (pedals!) into buttons and flip hat axes.
        if let Err(e) = gilrs.set_mapping(usize::from(id), &gilrs::Mapping::new(), Some("PadMap raw")) {
            crate::log!("could not reset mapping for {name}: {e}");
        }
        let order = self.connected.iter().filter(|c| c.vid == vid && c.pid == pid).count();
        let ev = self.bind(Backend::Gilrs(id), &name, vid, pid, config, created);
        let rid = match &ev {
            DevEvent::Connected { rid, .. } => *rid,
            _ => 0,
        };
        out.push(ev);
        self.pending_seed.push(PendingSeed { rid, vid, pid, order, until: Instant::now() + SEED_WINDOW });
        self.seed_axes(out);
    }

    /// Emits the resting axis values of recently connected gilrs controllers once WGI has them.
    fn seed_axes(&mut self, out: &mut Vec<DevEvent>) {
        let now = Instant::now();
        let connected = &self.connected;
        let axis_last = &mut self.axis_last;
        self.pending_seed.retain(|p| {
            let Some(c) = connected.iter().find(|c| c.rid == p.rid) else { return false };
            match wgi_axes(p.vid, p.pid, p.order) {
                Some(values) => {
                    for (i, raw) in values.into_iter().enumerate() {
                        let code = (GILRS_KIND_AXIS << 16) | i as u32;
                        // Same scale as the events that follow.
                        let value = deadzone(raw);
                        if let Backend::Gilrs(id) = c.backend {
                            axis_last.insert((usize::from(id), code), value);
                        }
                        out.push(DevEvent::Input { rid: p.rid, input: RawInput::Axis { code, value } });
                    }
                    false
                }
                None => now < p.until,
            }
        });
    }

    fn gilrs_event(&mut self, ev: gilrs::Event, config: &Config, created: &mut Vec<Device>, out: &mut Vec<DevEvent>) {
        let id = ev.id;
        if self.trace {
            crate::trace!("gilrs {id}: {:?}", ev.event);
        }
        match ev.event {
            EventType::Connected => return self.gilrs_connected(id, config, created, out),
            EventType::Disconnected => {
                self.xbox_class.retain(|x| x.id != id);
                self.axis_last.retain(|(gamepad, _), _| *gamepad != usize::from(id));
                if let Some(e) = self.release(Backend::Gilrs(id)) {
                    out.push(e);
                }
                return;
            }
            _ => {}
        }
        let Some(rid) = self.rid_of(Backend::Gilrs(id)) else { return };
        let mut inputs = Vec::new();
        match ev.event {
            EventType::ButtonPressed(_, c) => inputs.push(RawInput::Button { code: c.into_u32(), pressed: true }),
            EventType::ButtonReleased(_, c) => inputs.push(RawInput::Button { code: c.into_u32(), pressed: false }),
            EventType::AxisChanged(_, raw, c) => {
                let code = c.into_u32();
                match code >> 16 {
                    GILRS_KIND_SWITCH => gilrs_hat(code, raw, &mut inputs),
                    GILRS_KIND_AXIS => {
                        let key = (usize::from(id), code);
                        if let Some(value) = filter_axis(raw, self.axis_last.get(&key).copied()) {
                            self.axis_last.insert(key, value);
                            inputs.push(RawInput::Axis { code, value });
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        out.extend(inputs.into_iter().map(|input| DevEvent::Input { rid, input }));
    }

    // ----- XInput -----

    fn poll_xinput(&mut self, config: &Config, created: &mut Vec<Device>, out: &mut Vec<DevEvent>) {
        let now = Instant::now();
        let scan = now >= self.next_xi_scan;
        if scan {
            self.next_xi_scan = now + XINPUT_SCAN;
        }
        for slot in 0..4u32 {
            let idx = slot as usize;
            if self.xi_slots[idx].is_none() && self.xi_pending[idx].is_none() && !scan {
                continue;
            }
            let state = self.xinput.state(slot);
            match (&mut self.xi_slots[idx], state) {
                (Some(s), Some(st)) => {
                    if st.dwPacketNumber == s.packet {
                        continue;
                    }
                    let mut inputs = Vec::new();
                    xi_diff(s.buttons, &s.axes, &st, &mut inputs);
                    s.packet = st.dwPacketNumber;
                    s.buttons = st.Gamepad.wButtons.0;
                    s.axes = xi_axes(&st);
                    let rid = s.rid;
                    out.extend(inputs.into_iter().map(|input| DevEvent::Input { rid, input }));
                }
                (Some(_), None) => {
                    self.xi_slots[idx] = None;
                    for x in self.xbox_class.iter_mut().filter(|x| x.slot == Some(slot)) {
                        x.slot = None;
                    }
                    if let Some(e) = self.release(Backend::XInput(slot)) {
                        out.push(e);
                    }
                }
                (None, Some(st)) => {
                    let first_seen = *self.xi_pending[idx].get_or_insert(now);
                    let (xi_vid, xi_pid) = self.xinput.vid_pid(slot);
                    // Prefer gilrs' identity (real product id and name), exact VID:PID first.
                    let free = |x: &&mut XboxClass| x.slot.is_none();
                    let pick = self
                        .xbox_class
                        .iter_mut()
                        .filter(free)
                        .min_by_key(|x| !(x.vid == xi_vid && x.pid == xi_pid));
                    let (name, vid, pid) = match pick {
                        Some(x) => {
                            x.slot = Some(slot);
                            (x.name.clone(), x.vid, x.pid)
                        }
                        None if now.duration_since(first_seen) >= XINPUT_IDENTITY_GRACE => {
                            ("Xbox Controller".to_owned(), xi_vid, xi_pid)
                        }
                        None => continue,
                    };
                    self.xi_pending[idx] = None;
                    let ev = self.bind(Backend::XInput(slot), &name, vid, pid, config, created);
                    let rid = match &ev {
                        DevEvent::Connected { rid, .. } => *rid,
                        _ => 0,
                    };
                    out.push(ev);
                    // Report whatever is already held so the engine starts from the real state.
                    let mut inputs = Vec::new();
                    xi_diff(0, &[0.0; 6], &st, &mut inputs);
                    out.extend(inputs.into_iter().map(|input| DevEvent::Input { rid, input }));
                    self.xi_slots[idx] =
                        Some(XiSlot { rid, packet: st.dwPacketNumber, buttons: st.Gamepad.wButtons.0, axes: xi_axes(&st) });
                }
                (None, None) => self.xi_pending[idx] = None,
            }
        }
    }

    /// Starts/stops vibration. Returns false when the controller cannot vibrate.
    pub fn rumble(&mut self, rid: Rid, on: bool) -> bool {
        let Some(c) = self.connected.iter().find(|c| c.rid == rid) else { return false };
        match c.backend {
            Backend::XInput(slot) => {
                let speed = if on { u16::MAX } else { 0 };
                let vib = XINPUT_VIBRATION { wLeftMotorSpeed: speed, wRightMotorSpeed: speed };
                // SAFETY: valid pointer to a local struct.
                unsafe { XInputSetState(slot, &vib) == 0 }
            }
            // WGI cannot rumble raw controllers (see module docs).
            Backend::Gilrs(_) => false,
        }
    }
}

impl Default for DeviceManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(id: &str, slot: u32, vid: &str, pid: &str, idx: u32) -> Device {
        let mut d = new_device(&[], "x", vid, pid, idx, DeviceKind::Generic);
        d.id = id.into();
        d.slot = slot;
        d
    }

    #[test]
    fn matches_by_vid_pid_and_order() {
        let saved = vec![dev("a", 1, "045E", "0B12", 0), dev("b", 2, "045E", "0B12", 1), dev("w", 3, "346E", "0004", 0)];
        assert_eq!(match_saved(&saved, "045E", "0B12", 0, &[]).unwrap().id, "a");
        assert_eq!(match_saved(&saved, "045e", "0b12", 1, &["a".into()]).unwrap().id, "b");
        assert_eq!(match_saved(&saved, "346E", "0004", 0, &[]).unwrap().id, "w");
        assert!(match_saved(&saved, "1234", "5678", 0, &[]).is_none());
    }

    #[test]
    fn order_falls_back_to_any_free_identical_device() {
        // Only the second pad was saved; a single connected pad still gets its mapping.
        let saved = vec![dev("b", 2, "045E", "0B12", 1)];
        assert_eq!(match_saved(&saved, "045E", "0B12", 0, &[]).unwrap().id, "b");
        // Already bound → nothing left.
        assert!(match_saved(&saved, "045E", "0B12", 1, &["b".into()]).is_none());
    }

    #[test]
    fn new_device_takes_next_free_slot() {
        let saved = vec![dev("dev-1", 1, "045E", "0B12", 0), dev("dev-3", 3, "346E", "0004", 0)];
        let d = new_device(&saved, "Pad", "1234", "ABCD", 0, DeviceKind::Generic);
        assert_eq!(d.slot, 2);
        assert_eq!(d.id, "dev-2");
        assert_eq!(d.profiles.len(), 1);
        assert_eq!(d.active_profile, d.profiles[0].id);
    }

    #[test]
    fn known_names_replace_the_generic_hid_name() {
        assert_eq!(known_name(0x054C, 0x0CE6), Some("DualSense Wireless Controller"));
        assert_eq!(known_name(0x045E, 0x0B13), Some("Xbox Wireless Controller"));
        // Wired Xbox pads and wheels already report a proper name.
        assert_eq!(known_name(0x045E, 0x0B12), None);
        assert_eq!(known_name(0x346E, 0x0004), None);
    }

    #[test]
    fn xinput_diff_maps_dpad_to_hat() {
        let mut st = XINPUT_STATE::default();
        st.Gamepad.wButtons.0 = 0x1000 | 0x0004; // A + DPadLeft
        st.Gamepad.bRightTrigger = 255;
        let mut out = Vec::new();
        xi_diff(0, &[0.0; 6], &st, &mut out);
        assert!(out.contains(&RawInput::Button { code: 12, pressed: true }));
        assert!(out.contains(&RawInput::Hat { direction: HatDirection::Left, pressed: true }));
        assert!(out.contains(&RawInput::Axis { code: 5, value: 1.0 }));
        assert!(!out.iter().any(|e| matches!(e, RawInput::Button { code: 2, .. })));
    }

    #[test]
    fn axis_filter_matches_gilrs_defaults() {
        // Deadzone: ±0.1 around the centre reads 0, the rest is rescaled to keep ±1.
        assert_eq!(deadzone(0.05), 0.0);
        assert_eq!(deadzone(-1.0), -1.0);
        assert!((deadzone(0.55) - 0.5).abs() < 1e-6);
        // First event goes through (0 only when it changes something).
        assert_eq!(filter_axis(-1.0, None), Some(-1.0));
        assert_eq!(filter_axis(0.05, None), None);
        // Jitter below 0.01 is dropped; a real move is not.
        assert_eq!(filter_axis(-0.995, Some(-1.0)), None);
        assert_eq!(filter_axis(-0.9, Some(-1.0)), Some(deadzone(-0.9)));
        // Returning to exactly 0 always goes through.
        assert_eq!(filter_axis(0.0, Some(0.005)), Some(0.0));
        assert_eq!(filter_axis(0.0, Some(0.0)), None);
    }

    #[test]
    fn gilrs_switch_axes_become_hat() {
        let mut out = Vec::new();
        gilrs_hat((GILRS_KIND_SWITCH << 16) | 1, -1.0, &mut out);
        assert_eq!(
            out,
            vec![
                RawInput::Hat { direction: HatDirection::Up, pressed: true },
                RawInput::Hat { direction: HatDirection::Down, pressed: false },
            ]
        );
        out.clear();
        gilrs_hat(GILRS_KIND_SWITCH << 16, 1.0, &mut out);
        assert_eq!(out[1], RawInput::Hat { direction: HatDirection::Right, pressed: true });
    }
}
