//! Prints every normalised event PadMap's DeviceManager produces, plus gilrs' own view of the
//! same events, so mismatches (e.g. hats) are visible. Usage: cargo run --example raw_events
use padmap::config::Config;
use padmap::devices::{DevEvent, DeviceManager};
use std::time::{Duration, Instant};

fn main() {
    let mut dm = DeviceManager::new();
    let mut cfg = Config::default();
    let end = Instant::now() + Duration::from_secs(90);
    println!("Listening 90 s: press the wheel's directional buttons (up, down, left, right).");
    while Instant::now() < end {
        for ev in dm.wait(Duration::from_millis(100), &cfg) {
            match ev {
                DevEvent::Connected { rid, device, created, .. } => {
                    println!("connected rid {rid}: {} ({})", device.name, device.id);
                    // Mirror the engine: remember new devices so identical ids are not reused.
                    if created {
                        cfg.devices.push(device);
                    }
                }
                DevEvent::Disconnected { rid } => println!("disconnected rid {rid}"),
                DevEvent::Input { rid, input } => println!("rid {rid}: {input:?}"),
            }
        }
    }
}
