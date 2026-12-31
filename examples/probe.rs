//! Phase 1 diagnostic: lists connected controllers and prints every input, together with the
//! process that currently has focus, to confirm that input keeps arriving in the background.
//!
//! Usage: `cargo run --bin probe -- [--seconds N] [--vibrate]`

use gilrs::ff::{BaseEffect, BaseEffectType, EffectBuilder, Replay, Ticks};
use gilrs::{EventType, GamepadId, Gilrs};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use windows::core::PWSTR;
use windows::Gaming::Input::RawGameController;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

/// Minimum change before an axis movement is printed again (keeps the log readable).
const AXIS_PRINT_STEP: f32 = 0.10;

struct Args {
    seconds: u64,
    vibrate: bool,
}

fn parse_args() -> Args {
    let mut a = Args { seconds: 60, vibrate: false };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--seconds" => {
                a.seconds = it.next().and_then(|s| s.parse().ok()).unwrap_or(a.seconds);
            }
            "--vibrate" => a.vibrate = true,
            other => eprintln!("ignoring unknown argument {other}"),
        }
    }
    a
}

/// Executable name of the foreground window's process, e.g. "notepad.exe".
fn foreground_process() -> String {
    // SAFETY: plain Win32 calls; the handle is closed before returning.
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return "<none>".into();
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return format!("<pid {pid}, access denied>");
        };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let res = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(handle);
        match res {
            Ok(()) => {
                let path = String::from_utf16_lossy(&buf[..len as usize]);
                path.rsplit('\\').next().unwrap_or(&path).to_owned()
            }
            Err(_) => format!("<pid {pid}>"),
        }
    }
}

/// Raw capabilities read straight from Windows.Gaming.Input (gilrs does not expose them).
struct RawInfo {
    buttons: i32,
    axes: i32,
    switches: i32,
    wireless: bool,
    non_roamable_id: String,
}

/// Returns raw info for every WGI controller matching VID:PID, in enumeration order.
fn raw_info(vid: u16, pid: u16) -> Vec<RawInfo> {
    let mut out = Vec::new();
    let Ok(list) = RawGameController::RawGameControllers() else {
        return out;
    };
    let n = list.Size().unwrap_or(0);
    // Index-based access: gilrs notes that iterating this collection can crash.
    for i in 0..n {
        let Ok(c) = list.GetAt(i) else { continue };
        if c.HardwareVendorId().ok() != Some(vid) || c.HardwareProductId().ok() != Some(pid) {
            continue;
        }
        out.push(RawInfo {
            buttons: c.ButtonCount().unwrap_or(-1),
            axes: c.AxisCount().unwrap_or(-1),
            switches: c.SwitchCount().unwrap_or(-1),
            wireless: c.IsWireless().unwrap_or(false),
            non_roamable_id: c.NonRoamableId().map(|h| h.to_string_lossy()).unwrap_or_default(),
        });
    }
    out
}

fn describe(gilrs: &Gilrs, id: GamepadId) {
    let g = gilrs.gamepad(id);
    let vid = g.vendor_id().unwrap_or(0);
    let pid = g.product_id().unwrap_or(0);
    println!("── gamepad {id} ─────────────────────────────");
    println!("  name        : {}", g.name());
    println!("  os_name     : {}", g.os_name());
    println!("  VID:PID     : {vid:04X}:{pid:04X}");
    println!("  mapping     : {:?}", g.mapping_source());
    println!("  power       : {:?}", g.power_info());
    println!("  ff (vibra)  : {}", g.is_ff_supported());
    println!("  uuid        : {:02x?}", g.uuid());
    let raws = raw_info(vid, pid);
    if raws.is_empty() {
        println!("  WGI raw     : not found (yet)");
    }
    for (i, r) in raws.iter().enumerate() {
        println!(
            "  WGI raw[{i}]  : {} buttons, {} axes, {} hats, wireless={}",
            r.buttons, r.axes, r.switches, r.wireless
        );
        println!("  NonRoamable : {}", r.non_roamable_id);
    }
}

fn vibrate(gilrs: &mut Gilrs, id: GamepadId) {
    if !gilrs.gamepad(id).is_ff_supported() {
        println!("  (vibration not supported on gamepad {id})");
        return;
    }
    let effect = EffectBuilder::new()
        .add_effect(BaseEffect {
            kind: BaseEffectType::Strong { magnitude: 45_000 },
            scheduling: Replay { play_for: Ticks::from_ms(400), ..Default::default() },
            envelope: Default::default(),
        })
        .gamepads(&[id])
        .finish(gilrs);
    match effect {
        Ok(e) => {
            if let Err(err) = e.play() {
                println!("  vibration failed: {err}");
            } else {
                // Keep the effect alive while it plays.
                std::thread::sleep(Duration::from_millis(450));
                println!("  vibrated gamepad {id}");
            }
        }
        Err(err) => println!("  vibration failed: {err}"),
    }
}

fn main() {
    let args = parse_args();
    let mut gilrs = match Gilrs::new() {
        Ok(g) => g,
        Err(gilrs::Error::NotImplemented(g)) => {
            eprintln!("gilrs: platform not supported, using dummy backend");
            g
        }
        Err(e) => {
            eprintln!("failed to initialise gilrs: {e}");
            std::process::exit(1);
        }
    };

    println!("PadMap probe — listening for {} s. Switch focus to another window and keep pressing.", args.seconds);
    for (id, _) in gilrs.gamepads() {
        describe(&gilrs, id);
    }

    let deadline = Instant::now() + Duration::from_secs(args.seconds);
    let mut last_axis: HashMap<(GamepadId, u32), f32> = HashMap::new();
    let mut counts: HashMap<GamepadId, u64> = HashMap::new();

    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        // Blocks until an event arrives or the deadline passes: no busy loop.
        let Some(ev) = gilrs.next_event_blocking(Some(remaining)) else {
            continue;
        };
        let id = ev.id;
        let line = match ev.event {
            EventType::Connected => {
                println!("[connect] gamepad {id}");
                describe(&gilrs, id);
                if args.vibrate {
                    vibrate(&mut gilrs, id);
                }
                continue;
            }
            EventType::Disconnected => format!("[disconnect] gamepad {id}"),
            EventType::ButtonPressed(b, c) => format!("#{id} button {:>5} {b:?} pressed", c.into_u32()),
            EventType::ButtonReleased(b, c) => format!("#{id} button {:>5} {b:?} released", c.into_u32()),
            EventType::ButtonRepeated(..) | EventType::ButtonChanged(..) => continue,
            EventType::AxisChanged(a, v, c) => {
                let key = (id, c.into_u32());
                let prev = last_axis.get(&key).copied().unwrap_or(0.0);
                let at_rest_edge = v == 0.0 || v.abs() >= 0.999;
                if (v - prev).abs() < AXIS_PRINT_STEP && !at_rest_edge {
                    continue;
                }
                if v == prev {
                    continue;
                }
                last_axis.insert(key, v);
                format!("#{id} axis   {:>5} {a:?} = {v:+.2}", c.into_u32())
            }
            EventType::Dropped => format!("#{id} [dropped event]"),
            EventType::ForceFeedbackEffectCompleted => continue,
            _ => format!("#{id} {:?}", ev.event),
        };
        *counts.entry(id).or_default() += 1;
        println!("{line:<48} (focus: {})", foreground_process());
    }

    println!("── done ──");
    for (id, n) in counts {
        println!("gamepad {id}: {n} input events");
    }
}
