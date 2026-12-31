fn main() {
    let config = slint_build::CompilerConfiguration::new()
        .with_style("fluent-dark".into())
        // English is the source language; pt-BR comes from lang/pt_BR/LC_MESSAGES/padmap.po and
        // is compiled into the executable.
        .with_bundled_translations("lang")
        .with_default_translation_context(slint_build::DefaultTranslationContext::None);
    if let Err(e) = slint_build::compile_with_config("ui/app.slint", config) {
        panic!("Slint compilation failed: {e}");
    }
    println!("cargo:rerun-if-changed=lang");
    println!("cargo:rerun-if-changed=assets");

    embed_windows_resources();
}

/// Icon (ID 1 = application icon, ID 2 = paused tray icon) and the version information shown
/// in the executable's Properties › Details. Versions come from Cargo.toml.
fn embed_windows_resources() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let version = env!("CARGO_PKG_VERSION");
    let year = build_year();
    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/icon.ico")
        .set_icon_with_id("assets/icon-paused.ico", "2")
        .set("ProductName", "PadMap")
        // Task Manager shows FileDescription as the process name.
        .set("FileDescription", "PadMap")
        .set("CompanyName", "Guilherme Cruz")
        .set("LegalCopyright", &format!("© {year} Guilherme Cruz"))
        .set("OriginalFilename", "padmap.exe")
        .set("InternalName", "padmap")
        .set("FileVersion", version)
        .set("ProductVersion", version);
    if let Err(e) = res.compile() {
        panic!("could not embed Windows resources (icon / version info): {e}");
    }
}

/// Calendar year of the build (UTC), for the copyright notice.
fn build_year() -> i64 {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    // Days → civil year (Howard Hinnant's algorithm).
    let z = secs.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    yoe + era * 400 + i64::from(mp >= 10)
}
