//! Writes the procedural logo as raw RGBA (128×128) for a quick visual check.
fn main() {
    let dir = std::env::args().nth(1).unwrap_or_else(|| ".".into());
    for (name, paused) in [("icon", false), ("icon-paused", true)] {
        let px = padmap::icon::render(128, paused);
        std::fs::write(format!("{dir}/{name}.rgba"), px).expect("write");
    }
}
