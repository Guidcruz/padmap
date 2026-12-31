//! Prints which buttons/switches of each raw WGI controller are reported as pressed right now
//! (1-based, as shown in PadMap), sampled a few times.
use windows::Gaming::Input::{GameControllerSwitchPosition, RawGameController};

fn main() {
    for attempt in 0..8 {
        let list = RawGameController::RawGameControllers().expect("WGI");
        let mut printed = false;
        for i in 0..list.Size().unwrap_or(0) {
            let c = list.GetAt(i).expect("controller");
            let mut b = vec![false; c.ButtonCount().unwrap_or(0) as usize];
            let mut s = vec![GameControllerSwitchPosition::default(); c.SwitchCount().unwrap_or(0) as usize];
            let mut a = vec![0.0f64; c.AxisCount().unwrap_or(0) as usize];
            let Ok(ts) = c.GetCurrentReading(&mut b, &mut s, &mut a) else { continue };
            if ts == 0 {
                continue;
            }
            let pressed: Vec<usize> = b.iter().enumerate().filter(|(_, p)| **p).map(|(i, _)| i + 1).collect();
            println!(
                "{:04X}:{:04X} pressed buttons (as shown in PadMap): {:?}  hats: {:?}",
                c.HardwareVendorId().unwrap_or(0),
                c.HardwareProductId().unwrap_or(0),
                pressed,
                s
            );
            printed = true;
        }
        if printed && attempt >= 2 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(400));
    }
}
