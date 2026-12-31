//! Lists Windows.Gaming.Input controllers and which specialised classes they cast to.
use windows::Gaming::Input::{ArcadeStick, FlightStick, Gamepad, RacingWheel, RawGameController};

fn main() {
    for attempt in 0..20 {
        let list = RawGameController::RawGameControllers().expect("WGI");
        let n = list.Size().unwrap_or(0);
        if n > 0 || attempt == 19 {
            println!("after {} ms: {n} controllers", attempt * 100);
            for i in 0..n {
                let c = list.GetAt(i).expect("controller");
                println!(
                    "{:04X}:{:04X} {:?} wheel={} gamepad={} arcade={} flight={}",
                    c.HardwareVendorId().unwrap_or(0),
                    c.HardwareProductId().unwrap_or(0),
                    c.DisplayName().map(|h| h.to_string_lossy()).unwrap_or_default(),
                    RacingWheel::FromGameController(&c).is_ok(),
                    Gamepad::FromGameController(&c).is_ok(),
                    ArcadeStick::FromGameController(&c).is_ok(),
                    FlightStick::FromGameController(&c).is_ok(),
                );
            }
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}
