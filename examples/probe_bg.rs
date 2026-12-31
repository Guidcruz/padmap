//! Phase 1 diagnostic, take 2: reads controllers through XInput (Xbox-compatible pads) and
//! DirectInput in background/non-exclusive mode (wheels, joysticks, generic pads), printing
//! every input with the process that owns the foreground window.
//!
//! Usage: `cargo run --bin probe_bg -- [--seconds N]`

use std::time::{Duration, Instant};
use windows::core::{Interface, GUID, PCWSTR, PWSTR};
use windows::Win32::Devices::HumanInterfaceDevice::*;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    CreateEventW, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Input::XboxController::{XInputGetState, XINPUT_STATE};
use windows::Win32::UI::WindowsAndMessaging::*;

const POLL: Duration = Duration::from_millis(8);
const RESCAN: Duration = Duration::from_secs(2);
const AXIS_PRINT_STEP: f32 = 0.10;
const DIDFT_OPTIONAL: u32 = 0x8000_0000;

// ---------------------------------------------------------------------------
// Foreground process
// ---------------------------------------------------------------------------

fn foreground_process() -> String {
    // SAFETY: plain Win32 calls; the handle is closed before returning.
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return "<none>".into();
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return format!("<pid {pid}>");
        };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let r = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(h);
        match r {
            Ok(()) => {
                let p = String::from_utf16_lossy(&buf[..len as usize]);
                p.rsplit('\\').next().unwrap_or(&p).to_owned()
            }
            Err(_) => format!("<pid {pid}>"),
        }
    }
}

fn log(line: String) {
    println!("{line:<52} (focus: {})", foreground_process());
}

fn wstr(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

// ---------------------------------------------------------------------------
// XInput
// ---------------------------------------------------------------------------

const XI_BUTTONS: [(u16, &str); 14] = [
    (0x0001, "DPadUp"), (0x0002, "DPadDown"), (0x0004, "DPadLeft"), (0x0008, "DPadRight"),
    (0x0010, "Start"), (0x0020, "Back"), (0x0040, "LeftThumb"), (0x0080, "RightThumb"),
    (0x0100, "LB"), (0x0200, "RB"), (0x1000, "A"), (0x2000, "B"), (0x4000, "X"), (0x8000, "Y"),
];

#[derive(Default)]
struct XiSlot {
    connected: bool,
    packet: u32,
    buttons: u16,
    axes: [f32; 6],
}

fn xi_axes(s: &XINPUT_STATE) -> [f32; 6] {
    let g = &s.Gamepad;
    let st = |v: i16| (v as f32 / 32767.0).clamp(-1.0, 1.0);
    [
        st(g.sThumbLX), st(g.sThumbLY), st(g.sThumbRX), st(g.sThumbRY),
        g.bLeftTrigger as f32 / 255.0, g.bRightTrigger as f32 / 255.0,
    ]
}

const XI_AXIS_NAMES: [&str; 6] = ["LX", "LY", "RX", "RY", "LT", "RT"];

fn xi_update(slots: &mut [XiSlot; 4], check_disconnected: bool) {
    for (i, slot) in slots.iter_mut().enumerate() {
        if !slot.connected && !check_disconnected {
            continue;
        }
        let mut st = XINPUT_STATE::default();
        // SAFETY: valid out-pointer.
        let ok = unsafe { XInputGetState(i as u32, &mut st) } == 0;
        if ok != slot.connected {
            slot.connected = ok;
            log(format!("[xinput {i}] {}", if ok { "connected" } else { "disconnected" }));
            if !ok {
                *slot = XiSlot::default();
                continue;
            }
        }
        if !ok || st.dwPacketNumber == slot.packet {
            continue;
        }
        slot.packet = st.dwPacketNumber;
        let b = st.Gamepad.wButtons.0;
        for (mask, name) in XI_BUTTONS {
            if (b ^ slot.buttons) & mask != 0 {
                let what = if b & mask != 0 { "pressed" } else { "released" };
                log(format!("XI#{i} button {name} {what}"));
            }
        }
        slot.buttons = b;
        let axes = xi_axes(&st);
        for (k, v) in axes.iter().enumerate() {
            if axis_changed(slot.axes[k], *v) {
                log(format!("XI#{i} axis {} = {v:+.2}", XI_AXIS_NAMES[k]));
                slot.axes[k] = *v;
            }
        }
    }
}

fn axis_changed(prev: f32, v: f32) -> bool {
    let edge = v.abs() < 0.02 || v.abs() > 0.98;
    (v - prev).abs() >= AXIS_PRINT_STEP || (edge && (v - prev).abs() > 0.02)
}

// ---------------------------------------------------------------------------
// DirectInput
// ---------------------------------------------------------------------------

/// Our own joystick data format (DirectInput's c_dfDIJoystick2 is not exported by the crate).
#[repr(C)]
#[derive(Clone, Copy, PartialEq)]
struct JoyState {
    axes: [i32; 8],
    povs: [u32; 4],
    buttons: [u8; 128],
}

impl Default for JoyState {
    fn default() -> Self {
        Self { axes: [0; 8], povs: [u32::MAX; 4], buttons: [0; 128] }
    }
}

const AXIS_GUIDS: [GUID; 8] = [
    GUID_XAxis, GUID_YAxis, GUID_ZAxis, GUID_RxAxis, GUID_RyAxis, GUID_RzAxis, GUID_Slider, GUID_Slider,
];
const DI_AXIS_NAMES: [&str; 8] = ["X", "Y", "Z", "Rx", "Ry", "Rz", "Slider0", "Slider1"];

fn joy_format_objects() -> Vec<DIOBJECTDATAFORMAT> {
    let mut v = Vec::with_capacity(8 + 4 + 128);
    for (i, g) in AXIS_GUIDS.iter().enumerate() {
        v.push(DIOBJECTDATAFORMAT {
            pguid: g,
            dwOfs: (i * 4) as u32,
            dwType: DIDFT_AXIS | DIDFT_ANYINSTANCE | DIDFT_OPTIONAL,
            dwFlags: 0,
        });
    }
    for i in 0..4 {
        v.push(DIOBJECTDATAFORMAT {
            pguid: &GUID_POV,
            dwOfs: 32 + i * 4,
            dwType: DIDFT_POV | DIDFT_ANYINSTANCE | DIDFT_OPTIONAL,
            dwFlags: 0,
        });
    }
    for i in 0..128 {
        v.push(DIOBJECTDATAFORMAT {
            pguid: std::ptr::null(),
            dwOfs: 48 + i,
            dwType: DIDFT_BUTTON | DIDFT_ANYINSTANCE | DIDFT_OPTIONAL,
            dwFlags: 0,
        });
    }
    v
}

struct DiDevice {
    guid: GUID,
    name: String,
    dev: IDirectInputDevice8W,
    event: HANDLE,
    polled: bool,
    state: JoyState,
    printed_axes: [f32; 8],
}

fn header<T>(how: u32, obj: u32) -> DIPROPHEADER {
    DIPROPHEADER {
        dwSize: std::mem::size_of::<T>() as u32,
        dwHeaderSize: std::mem::size_of::<DIPROPHEADER>() as u32,
        dwObj: obj,
        dwHow: how,
    }
}

unsafe extern "system" fn enum_cb(inst: *mut DIDEVICEINSTANCEW, ctx: *mut core::ffi::c_void) -> windows::core::BOOL {
    // SAFETY: DirectInput passes a valid instance; ctx is the Vec we handed in.
    let list = &mut *(ctx as *mut Vec<DIDEVICEINSTANCEW>);
    list.push(*inst);
    windows::core::BOOL(DIENUM_CONTINUE as i32)
}

fn open_device(
    di: &IDirectInput8W,
    hwnd: HWND,
    inst: &DIDEVICEINSTANCEW,
    format: &mut DIDATAFORMAT,
) -> windows::core::Result<DiDevice> {
    // SAFETY: COM calls on valid interfaces with correctly sized structs.
    unsafe {
        let mut dev: Option<IDirectInputDevice8W> = None;
        di.CreateDevice(&inst.guidInstance, &mut dev, None)?;
        let dev = dev.ok_or_else(|| windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL))?;
        dev.SetDataFormat(format)?;
        dev.SetCooperativeLevel(hwnd, DISCL_BACKGROUND | DISCL_NONEXCLUSIVE)?;

        let mut range = DIPROPRANGE { diph: header::<DIPROPRANGE>(DIPH_DEVICE, 0), lMin: -32768, lMax: 32767 };
        let _ = dev.SetProperty(&DIPROP_RANGE, &mut range.diph);

        let mut caps = DIDEVCAPS { dwSize: std::mem::size_of::<DIDEVCAPS>() as u32, ..Default::default() };
        dev.GetCapabilities(&mut caps)?;

        let mut path = DIPROPGUIDANDPATH { diph: header::<DIPROPGUIDANDPATH>(DIPH_DEVICE, 0), ..Default::default() };
        let path = match dev.GetProperty(&DIPROP_GUIDANDPATH, &mut path.diph) {
            Ok(()) => wstr(&path.wszPath),
            Err(_) => String::new(),
        };

        let event = CreateEventW(None, false, false, PCWSTR::null())?;
        dev.SetEventNotification(event)?;
        let _ = dev.Acquire();

        let d1 = inst.guidProduct.data1;
        let name = wstr(&inst.tszProductName);
        let polled = caps.dwFlags & (DIDC_POLLEDDEVICE | DIDC_POLLEDDATAFORMAT) != 0;
        println!("── DirectInput device ─────────────────────");
        println!("  name     : {name}");
        println!("  VID:PID  : {:04X}:{:04X}", d1 & 0xFFFF, d1 >> 16);
        println!("  objects  : {} buttons, {} axes, {} hats", caps.dwButtons, caps.dwAxes, caps.dwPOVs);
        println!("  ff       : {}", caps.dwFlags & DIDC_FORCEFEEDBACK != 0);
        println!("  polled   : {polled}");
        println!("  xinput   : {}", path.to_ascii_lowercase().contains("ig_"));
        println!("  path     : {path}");

        Ok(DiDevice {
            guid: inst.guidInstance,
            name,
            dev,
            event,
            polled,
            state: JoyState::default(),
            printed_axes: [0.0; 8],
        })
    }
}

fn rescan(di: &IDirectInput8W, hwnd: HWND, devices: &mut Vec<DiDevice>, format: &mut DIDATAFORMAT) {
    let mut found: Vec<DIDEVICEINSTANCEW> = Vec::new();
    // SAFETY: the callback only writes into `found`, which outlives the call.
    let r = unsafe {
        di.EnumDevices(DI8DEVCLASS_GAMECTRL, Some(enum_cb), &mut found as *mut _ as *mut _, DIEDFL_ATTACHEDONLY)
    };
    if r.is_err() {
        return;
    }
    for inst in &found {
        if devices.iter().any(|d| d.guid == inst.guidInstance) {
            continue;
        }
        match open_device(di, hwnd, inst, format) {
            Ok(d) => devices.push(d),
            Err(e) => println!("  could not open {}: {e}", wstr(&inst.tszProductName)),
        }
    }
}

fn pov_name(v: u32) -> &'static str {
    if v == u32::MAX || v & 0xFFFF == 0xFFFF {
        return "centered";
    }
    match (v + 2250) / 4500 % 8 {
        0 => "up", 1 => "up-right", 2 => "right", 3 => "down-right",
        4 => "down", 5 => "down-left", 6 => "left", _ => "up-left",
    }
}

/// Reads one device; returns false if it is gone.
fn di_update(idx: usize, d: &mut DiDevice) -> bool {
    let mut s = JoyState::default();
    // SAFETY: buffer matches the data format size.
    let read = unsafe {
        let _ = d.dev.Poll();
        d.dev.GetDeviceState(std::mem::size_of::<JoyState>() as u32, &mut s as *mut _ as *mut _)
    };
    if let Err(e) = read {
        if e.code() == DIERR_INPUTLOST || e.code() == DIERR_NOTACQUIRED {
            // SAFETY: valid interface.
            if unsafe { d.dev.Acquire() }.is_ok() {
                return true;
            }
        }
        log(format!("[di {idx}] {} disconnected ({e})", d.name));
        return false;
    }
    if s == d.state {
        return true;
    }
    for b in 0..128 {
        let (old, new) = (d.state.buttons[b] & 0x80 != 0, s.buttons[b] & 0x80 != 0);
        if old != new {
            log(format!("DI#{idx} button {b} {}", if new { "pressed" } else { "released" }));
        }
    }
    for (a, axis_name) in DI_AXIS_NAMES.iter().enumerate() {
        let v = s.axes[a] as f32 / 32767.0;
        if axis_changed(d.printed_axes[a], v) && s.axes[a] != d.state.axes[a] {
            log(format!("DI#{idx} axis {axis_name} = {v:+.2}"));
            d.printed_axes[a] = v;
        }
    }
    for p in 0..4 {
        if pov_name(s.povs[p]) != pov_name(d.state.povs[p]) {
            log(format!("DI#{idx} hat {p} {}", pov_name(s.povs[p])));
        }
    }
    d.state = s;
    true
}

// ---------------------------------------------------------------------------
// Main loop
// ---------------------------------------------------------------------------

unsafe extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    DefWindowProcW(h, m, w, l)
}

fn hidden_window() -> windows::core::Result<(HWND, HINSTANCE)> {
    // SAFETY: standard window class registration with a static class name.
    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(PCWSTR::null())?.into();
        let class = windows::core::w!("PadMapProbeWindow");
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: hinst, lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc);
        // A real (never shown) top-level window: DirectInput rejects message-only windows.
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE::default(), class, windows::core::w!("PadMap probe"),
            WS_OVERLAPPED, 0, 0, 0, 0, None, None, Some(hinst), None,
        )?;
        Ok((hwnd, hinst))
    }
}

fn main() {
    let mut seconds = 60u64;
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        if a == "--seconds" {
            seconds = it.next().and_then(|s| s.parse().ok()).unwrap_or(seconds);
        }
    }

    let (hwnd, hinst) = match hidden_window() {
        Ok(v) => v,
        Err(e) => {
            eprintln!("could not create hidden window: {e}");
            std::process::exit(1);
        }
    };
    let di: IDirectInput8W = unsafe {
        let mut raw: *mut core::ffi::c_void = std::ptr::null_mut();
        if let Err(e) = DirectInput8Create(hinst, DIRECTINPUT_VERSION, &IDirectInput8W::IID, &mut raw, None) {
            eprintln!("DirectInput8Create failed: {e}");
            std::process::exit(1);
        }
        // SAFETY: DirectInput8Create returned an IDirectInput8W with one reference we now own.
        Interface::from_raw(raw)
    };

    let mut objects = joy_format_objects();
    let mut format = DIDATAFORMAT {
        dwSize: std::mem::size_of::<DIDATAFORMAT>() as u32,
        dwObjSize: std::mem::size_of::<DIOBJECTDATAFORMAT>() as u32,
        dwFlags: DIDF_ABSAXIS,
        dwDataSize: std::mem::size_of::<JoyState>() as u32,
        dwNumObjs: objects.len() as u32,
        rgodf: objects.as_mut_ptr(),
    };

    println!("PadMap probe_bg — XInput + DirectInput (background) for {seconds} s.");
    println!("Press buttons with this terminal focused, then click another window and press again.\n");

    let mut devices: Vec<DiDevice> = Vec::new();
    let mut xi: [XiSlot; 4] = Default::default();
    rescan(&di, hwnd, &mut devices, &mut format);
    xi_update(&mut xi, true);

    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut next_rescan = Instant::now() + RESCAN;

    while Instant::now() < deadline {
        let need_poll = xi.iter().any(|s| s.connected) || devices.iter().any(|d| d.polled);
        let until_rescan = next_rescan.saturating_duration_since(Instant::now());
        let timeout = if need_poll { POLL.min(until_rescan) } else { until_rescan };
        let handles: Vec<HANDLE> = devices.iter().map(|d| d.event).collect();
        // SAFETY: handles are valid events owned by `devices`.
        unsafe {
            MsgWaitForMultipleObjects(Some(&handles), false, timeout.as_millis() as u32, QS_ALLINPUT);
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        let mut i = 0;
        while i < devices.len() {
            if di_update(i, &mut devices[i]) {
                i += 1;
            } else {
                let d = devices.remove(i);
                // SAFETY: the event belongs to the removed device.
                unsafe {
                    let _ = d.dev.Unacquire();
                    let _ = CloseHandle(d.event);
                }
            }
        }

        let rescan_now = Instant::now() >= next_rescan;
        xi_update(&mut xi, rescan_now);
        if rescan_now {
            rescan(&di, hwnd, &mut devices, &mut format);
            next_rescan = Instant::now() + RESCAN;
        }
    }
    println!("── done ──");
}
