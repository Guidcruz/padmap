//! Shows what the automatic-profile watcher sees: the foreground program every 500 ms for 10 s,
//! and which rule of the saved configuration (read only) it matches.
//! `cargo run --example fg_probe`, then switch between programs.

fn main() {
    let rules = padmap::config::config_path()
        .ok()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|text| padmap::config::parse(&text).ok())
        .map(|c| c.auto_rules)
        .unwrap_or_default();
    println!("rules: {rules:?}");
    for _ in 0..20 {
        let exe = padmap::profiles::foreground_exe();
        let rule = exe.as_deref().and_then(|e| padmap::profiles::match_rule(&rules, e));
        println!(
            "foreground {exe:?} (PadMap: {}) last external {:?} → rule {rule:?}",
            padmap::win::foreground_is_ours(),
            padmap::win::external_foreground().and_then(padmap::profiles::window_exe),
        );
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}
