//! Prints RawGameController::GetCurrentReading for each controller a few times after start-up.
use windows::Gaming::Input::{GameControllerSwitchPosition, RawGameController};

fn main() {
    for attempt in 0..6 {
        let list = RawGameController::RawGameControllers().expect("WGI");
        for i in 0..list.Size().unwrap_or(0) {
            let c = list.GetAt(i).expect("controller");
            let mut b = vec![false; c.ButtonCount().unwrap_or(0) as usize];
            let mut s = vec![GameControllerSwitchPosition::default(); c.SwitchCount().unwrap_or(0) as usize];
            let mut a = vec![0.0f64; c.AxisCount().unwrap_or(0) as usize];
            let ts = c.GetCurrentReading(&mut b, &mut s, &mut a);
            println!("t+{}ms {:04X}: ts={ts:?} axes={a:.3?}", attempt * 300, c.HardwareVendorId().unwrap_or(0));
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
}
