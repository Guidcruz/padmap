// Release builds have no console window; debug builds keep it for diagnostics.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use padmap::config::{self, Config, LoadOutcome};
use padmap::engine::{self, Notify};
use padmap::output::SendInputOutput;
use padmap::{autostart, i18n, keycapture, log, ui, win};
use std::path::Path;
use windows::core::BOOL;
use windows::Win32::System::Console::SetConsoleCtrlHandler;

/// Console Ctrl+C / close (debug builds): leave through the normal path so keys are released.
unsafe extern "system" fn console_handler(_ctrl: u32) -> BOOL {
    let _ = slint::invoke_from_event_loop(|| {
        let _ = slint::quit_event_loop();
    });
    // The process is killed when this returns for close events: give the UI time to stop.
    std::thread::sleep(std::time::Duration::from_millis(1500));
    BOOL(1)
}

struct Loaded {
    config: Config,
    /// The file did not exist (first run).
    first_run: bool,
    /// The file was damaged and quarantined: (notification title, body).
    notice: Option<(String, String)>,
}

fn load_config(path: &Path) -> Loaded {
    match config::load_or_create(path) {
        Ok(LoadOutcome::Loaded(config)) => Loaded { config, first_run: false, notice: None },
        Ok(LoadOutcome::Created(config)) => {
            log!("created default config at {}", path.display());
            Loaded { config, first_run: true, notice: None }
        }
        Ok(LoadOutcome::Recovered { config, error, backup }) => {
            log!("config was invalid ({error}); saved as {} and defaults loaded", backup.display());
            // Language comes from the (default) config, so resolve it before building the text.
            i18n::set_current(i18n::resolve(config.settings.language));
            let name = backup.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let notice = (i18n::notify_config_recovered_title().to_owned(), i18n::notify_config_recovered(&name));
            Loaded { config, first_run: false, notice: Some(notice) }
        }
        Err(e) => {
            log!("could not load config ({e}); running with defaults, changes will not be saved");
            Loaded { config: Config::default(), first_run: false, notice: None }
        }
    }
}

fn main() {
    // Helper mode for "Record shortcut" (see keycapture.rs): no UI, no config.
    if std::env::args().any(|a| a == keycapture::CHILD_ARG) {
        std::process::exit(keycapture::run_helper());
    }
    let autostart = std::env::args().any(|a| a == autostart::AUTOSTART_ARG);
    padmap::diag::init();
    padmap::diag::install_panic_hook();
    // Single instance: a second launch only brings the running PadMap to the front.
    let Some(_instance) = win::acquire_single_instance() else {
        if !autostart {
            win::signal_first_instance();
        }
        return;
    };
    let path = match config::config_path() {
        Ok(p) => Some(p),
        Err(e) => {
            log!("{e}");
            None
        }
    };
    let Loaded { config: mut cfg, first_run, notice } = match path.as_deref() {
        Some(p) => load_config(p),
        None => Loaded { config: Config::default(), first_run: false, notice: None },
    };
    // First run applies the default "Start with Windows" (not from development builds, which
    // would register target\debug\padmap.exe). Afterwards the registry is the source of truth.
    if first_run && !cfg!(debug_assertions) {
        if let Err(e) = autostart::set_enabled(cfg.settings.start_with_windows) {
            log!("could not set autostart: {e}");
        }
    }
    // Moved since "Start with Windows" was turned on: follow the executable.
    if !cfg!(debug_assertions) {
        match autostart::repair() {
            Ok(Some(command)) => log!("autostart pointed at a missing file; now {command}"),
            Ok(None) => {}
            Err(e) => log!("could not check autostart: {e}"),
        }
    }
    cfg.settings.start_with_windows = autostart::is_enabled();
    i18n::set_current(i18n::resolve(cfg.settings.language));
    log!(
        "PadMap {} starting (autostart: {autostart}, running as administrator: {})",
        env!("CARGO_PKG_VERSION"),
        padmap::profiles::self_elevated()
    );

    // The UI backend must exist before the input thread can wake it up.
    if let Err(e) = slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into())
        .select()
    {
        log!("could not initialise the UI backend: {e}");
        std::process::exit(1);
    }

    let notify: Notify = Box::new(|| {
        let _ = slint::invoke_from_event_loop(ui::on_engine_notify);
    });
    let handle = match engine::spawn(cfg.clone(), SendInputOutput, notify) {
        Ok(h) => h,
        Err(e) => {
            log!("could not start the input thread: {e}");
            std::process::exit(1);
        }
    };
    // SAFETY: registering a static handler function.
    let _ = unsafe { SetConsoleCtrlHandler(Some(console_handler), true) };

    ui::install(cfg.clone(), path, handle, false, notice);
    ui::create_tray();
    if !(autostart && cfg.settings.start_minimized) {
        ui::show_window();
    }

    if let Err(e) = slint::run_event_loop_until_quit() {
        log!("event loop error: {e}");
    }
    ui::shutdown();
    log!("stopped; all keys released");
}
