//! Phase 1 diagnostic: tries three vibration paths one after another so we can tell which one
//! reaches the motors. Usage: `cargo run --bin rumble_test`

use gilrs::ff::{BaseEffect, BaseEffectType, EffectBuilder, Replay, Ticks};
use gilrs::Gilrs;
use std::thread::sleep;
use std::time::{Duration, Instant};
use windows::Gaming::Input::{Gamepad, GamepadVibration};
use windows::Win32::UI::Input::XboxController::{
    XInputGetState, XInputSetState, XINPUT_STATE, XINPUT_VIBRATION,
};

const BUZZ: Duration = Duration::from_millis(1000);
const GAP: Duration = Duration::from_millis(2000);

fn announce(n: u32, what: &str) {
    println!("\n[{n}] {what} — vibrando em 1 s...");
    sleep(Duration::from_millis(1000));
}

fn test_wgi() {
    announce(1, "Windows.Gaming.Input Gamepad.SetVibration");
    // The WGI list fills asynchronously after first use.
    let start = Instant::now();
    let pad = loop {
        if let Ok(list) = Gamepad::Gamepads() {
            if list.Size().unwrap_or(0) > 0 {
                break list.GetAt(0).ok();
            }
        }
        if start.elapsed() > Duration::from_secs(3) {
            break None;
        }
        sleep(Duration::from_millis(100));
    };
    let Some(pad) = pad else {
        println!("    nenhum Gamepad no WGI");
        return;
    };
    let on = GamepadVibration { LeftMotor: 0.8, RightMotor: 0.8, LeftTrigger: 0.0, RightTrigger: 0.0 };
    println!("    SetVibration -> {:?}", pad.SetVibration(on));
    sleep(BUZZ);
    let _ = pad.SetVibration(GamepadVibration::default());
}

fn test_xinput() {
    announce(2, "XInputSetState");
    let mut found = false;
    for i in 0..4u32 {
        let mut st = XINPUT_STATE::default();
        // SAFETY: valid out-pointer.
        if unsafe { XInputGetState(i, &mut st) } != 0 {
            continue;
        }
        found = true;
        let on = XINPUT_VIBRATION { wLeftMotorSpeed: 50_000, wRightMotorSpeed: 50_000 };
        // SAFETY: valid pointer to a local struct.
        let r = unsafe { XInputSetState(i, &on) };
        println!("    slot {i}: XInputSetState -> {r}");
        sleep(BUZZ);
        unsafe { XInputSetState(i, &XINPUT_VIBRATION::default()) };
    }
    if !found {
        println!("    nenhum controle XInput");
    }
}

fn test_gilrs() {
    announce(3, "gilrs force feedback");
    let mut gilrs = match Gilrs::new() {
        Ok(g) => g,
        Err(e) => {
            println!("    gilrs falhou: {e}");
            return;
        }
    };
    // Let gilrs pick up the connection event.
    while gilrs.next_event_blocking(Some(Duration::from_millis(500))).is_some() {}
    let ids: Vec<_> = gilrs.gamepads().map(|(id, _)| id).collect();
    if ids.is_empty() {
        println!("    nenhum controle no gilrs");
        return;
    }
    let effect = EffectBuilder::new()
        .add_effect(BaseEffect {
            kind: BaseEffectType::Strong { magnitude: 60_000 },
            scheduling: Replay { play_for: Ticks::from_ms(1000), ..Default::default() },
            envelope: Default::default(),
        })
        .gamepads(&ids)
        .finish(&mut gilrs);
    match effect {
        Ok(e) => {
            println!("    play -> {:?}", e.play());
            sleep(BUZZ + Duration::from_millis(200));
        }
        Err(e) => println!("    efeito falhou: {e}"),
    }
}

fn main() {
    println!("Teste de vibração: anote quais números (1, 2, 3) você sentiu vibrar.");
    test_wgi();
    sleep(GAP);
    test_xinput();
    sleep(GAP);
    test_gilrs();
    println!("\nfim.");
}
