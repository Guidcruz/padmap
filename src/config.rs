//! Configuration model, defaults, validation, migration and atomic load/save.
//!
//! The file lives at `%APPDATA%\PadMap\config.json`. Every identifier stored here is
//! language-neutral (English); translated labels are produced by the UI layer.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Schema version written by this build.
pub const CONFIG_VERSION: u32 = 1;
pub const CONFIG_FILE_NAME: &str = "config.json";
pub const BROKEN_FILE_NAME: &str = "config.broken.json";
pub const APP_DIR_NAME: &str = "PadMap";

/// Axis release hysteresis: an axis bound with threshold `t` is released below `t - AXIS_HYSTERESIS`.
pub const AXIS_HYSTERESIS: f32 = 0.05;
pub const MAX_TURBO_RATE: u32 = 50;

// ---------------------------------------------------------------------------
// Model
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub version: u32,
    pub settings: Settings,
    pub devices: Vec<Device>,
    pub auto_rules: Vec<AutoRule>,
    pub last_backup: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            settings: Settings::default(),
            devices: Vec::new(),
            auto_rules: Vec::new(),
            last_backup: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub language: Language,
    pub start_with_windows: bool,
    pub start_minimized: bool,
    pub close_to_tray: bool,
    pub notify_device_changes: bool,
    pub vibrate_on_profile_switch: bool,
    pub pause_hotkey: String,
    pub auto_profile_switch: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            language: Language::Auto,
            start_with_windows: true,
            start_minimized: true,
            close_to_tray: true,
            notify_device_changes: true,
            vibrate_on_profile_switch: true,
            pause_hotkey: "Ctrl+Alt+P".to_owned(),
            auto_profile_switch: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Language {
    #[default]
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "pt-BR")]
    PtBr,
    #[serde(rename = "en")]
    En,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    pub slot: u32,
    #[serde(default)]
    pub alias: String,
    #[serde(default)]
    pub kind: DeviceKind,
    #[serde(default)]
    pub name: String,
    /// Four uppercase hex digits, e.g. "045E".
    pub vendor_id: String,
    pub product_id: String,
    /// Disambiguates identical controllers (same VID:PID) by connection order.
    #[serde(default)]
    pub match_index: u32,
    #[serde(default)]
    pub active_profile: String,
    #[serde(default)]
    pub profiles: Vec<Profile>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeviceKind {
    Gamepad,
    Wheel,
    Joystick,
    Arcade,
    #[default]
    Generic,
}

/// Vendors that only make sim-racing gear (MOZA, Fanatec).
const WHEEL_VENDORS: [u16; 2] = [0x346E, 0x0EB7];
/// Logitech wheels: G25, G27, Driving Force GT, G29 (PS), G920, G923 (PS/Xbox), G PRO.
const LOGITECH_WHEELS: [u16; 9] = [0xC299, 0xC29B, 0xC29A, 0xC24F, 0xC262, 0xC266, 0xC26E, 0xC272, 0xC268];
const LOGITECH: u16 = 0x046D;
/// Vendors whose game controllers are all gamepads (Sony, Nintendo). Windows often reports them
/// only as "HID-compliant game controller", so the name can't tell.
const PAD_VENDORS: [u16; 2] = [0x054C, 0x057E];

impl DeviceKind {
    /// Suggests a kind from vendor/product ids and the reported name. Purely cosmetic:
    /// detection never depends on it, and the user can change it.
    pub fn guess(name: &str, vid: u16, pid: u16) -> Self {
        if WHEEL_VENDORS.contains(&vid) || (vid == LOGITECH && LOGITECH_WHEELS.contains(&pid)) {
            return DeviceKind::Wheel;
        }
        if PAD_VENDORS.contains(&vid) {
            return DeviceKind::Gamepad;
        }
        Self::guess_from_name(name)
    }

    pub fn guess_from_name(name: &str) -> Self {
        let n = name.to_ascii_lowercase();
        const WHEEL: [&str; 9] = ["wheel", "g29", "g920", "g923", "racing", "volante", "moza", "fanatec", "simucube"];
        const PAD: [&str; 6] = ["xbox", "x-box", "xinput", "playstation", "dualshock", "dualsense"];
        if WHEEL.iter().any(|w| n.contains(w)) {
            DeviceKind::Wheel
        } else if PAD.iter().any(|w| n.contains(w)) || n.contains("wireless controller") {
            DeviceKind::Gamepad
        } else {
            DeviceKind::Generic
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub bindings: Vec<Binding>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Binding {
    pub input: Input,
    pub action: Action,
    #[serde(default)]
    pub mode: Mode,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Input {
    /// Raw gilrs button code (`Code::into_u32`).
    Button {
        code: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    Axis {
        code: u32,
        direction: AxisDirection,
        /// 0–1. Fraction of the half-axis (centred sticks), or of the full travel when
        /// `full_range` is set.
        threshold: f32,
        /// The axis rests at one end (pedals, some triggers): the threshold is measured over
        /// the whole -1..1 travel, starting from the end opposite to `direction`.
        #[serde(default, skip_serializing_if = "is_false")]
        full_range: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    /// D-pad / point-of-view hat.
    Hat { direction: HatDirection },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AxisDirection {
    Positive,
    Negative,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HatDirection {
    Up,
    Down,
    Left,
    Right,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Action {
    /// Unassigned binding ("No action").
    None,
    /// Key combination; neutral key names, modifiers first.
    Keys { keys: Vec<String> },
    Text { text: String },
    Mouse { mouse: MouseAction },
    /// Target is a profile id of the same device.
    SwitchProfile { profile: String },
    /// Reserved for a future release; accepted by the parser but not executed yet.
    Macro { steps: Vec<MacroStep> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseAction {
    Left,
    Right,
    Middle,
    ScrollUp,
    ScrollDown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MacroStep {
    KeyDown { key: String },
    KeyUp { key: String },
    Delay { ms: u32 },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Press,
    Hold,
    Toggle,
    Repeat { initial_delay_ms: u32, interval_ms: u32 },
    Turbo { rate_per_sec: u32 },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutoRule {
    pub process: String,
    pub profile_name: String,
}

impl Config {
    pub fn device_by_id(&self, id: &str) -> Option<&Device> {
        self.devices.iter().find(|d| d.id == id)
    }

    /// Lowest slot number (≥ 1) not used by any saved device.
    pub fn next_free_slot(&self) -> u32 {
        (1..).find(|s| self.devices.iter().all(|d| d.slot != *s)).unwrap_or(1)
    }

    /// A device id (`dev-N`) not used by any saved device.
    pub fn next_device_id(&self) -> String {
        (1..)
            .map(|n: u32| format!("dev-{n}"))
            .find(|id| self.devices.iter().all(|d| &d.id != id))
            .unwrap_or_else(|| "dev-0".to_owned())
    }
}

impl Device {
    pub fn profile(&self, id: &str) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.id == id)
    }
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum ConfigError {
    Io(io::Error),
    Parse(serde_json::Error),
    UnsupportedVersion(u32),
    Invalid(Vec<ValidationError>),
    NoConfigDir,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::Io(e) => write!(f, "I/O error: {e}"),
            ConfigError::Parse(e) => write!(f, "invalid JSON: {e}"),
            ConfigError::UnsupportedVersion(v) => write!(f, "unsupported config version {v}"),
            ConfigError::Invalid(errs) => {
                write!(f, "invalid configuration: ")?;
                for (i, e) in errs.iter().enumerate() {
                    if i > 0 {
                        write!(f, "; ")?;
                    }
                    write!(f, "{e}")?;
                }
                Ok(())
            }
            ConfigError::NoConfigDir => write!(f, "could not locate the %APPDATA% folder"),
        }
    }
}

impl std::error::Error for ConfigError {}

impl From<io::Error> for ConfigError {
    fn from(e: io::Error) -> Self {
        ConfigError::Io(e)
    }
}

impl From<serde_json::Error> for ConfigError {
    fn from(e: serde_json::Error) -> Self {
        ConfigError::Parse(e)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ValidationError {
    DuplicateDeviceId(String),
    DuplicateSlot(u32),
    ZeroSlot(String),
    BadHexId { device: String, value: String },
    DuplicateProfileId { device: String, profile: String },
    ThresholdOutOfRange { device: String, profile: String, value: f32 },
    EmptyKeys { device: String, profile: String },
    BadRepeat { device: String, profile: String },
    BadTurbo { device: String, profile: String, rate: u32 },
    UnknownSwitchTarget { device: String, profile: String, target: String },
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use ValidationError::*;
        match self {
            DuplicateDeviceId(id) => write!(f, "duplicate device id \"{id}\""),
            DuplicateSlot(s) => write!(f, "duplicate slot #{s}"),
            ZeroSlot(d) => write!(f, "device \"{d}\" has slot 0 (slots start at 1)"),
            BadHexId { device, value } => {
                write!(f, "device \"{device}\": \"{value}\" is not a 4-digit hex id")
            }
            DuplicateProfileId { device, profile } => {
                write!(f, "device \"{device}\": duplicate profile id \"{profile}\"")
            }
            ThresholdOutOfRange { device, profile, value } => write!(
                f,
                "device \"{device}\", profile \"{profile}\": threshold {value} outside 0–1"
            ),
            EmptyKeys { device, profile } => {
                write!(f, "device \"{device}\", profile \"{profile}\": empty key combination")
            }
            BadRepeat { device, profile } => write!(
                f,
                "device \"{device}\", profile \"{profile}\": repeat interval must be > 0"
            ),
            BadTurbo { device, profile, rate } => write!(
                f,
                "device \"{device}\", profile \"{profile}\": turbo rate {rate} outside 1–{MAX_TURBO_RATE}"
            ),
            UnknownSwitchTarget { device, profile, target } => write!(
                f,
                "device \"{device}\", profile \"{profile}\": switch target \"{target}\" does not exist"
            ),
        }
    }
}

// ---------------------------------------------------------------------------
// Validation & normalization
// ---------------------------------------------------------------------------

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_hex4(s: &str) -> bool {
    s.len() == 4 && s.chars().all(|c| c.is_ascii_hexdigit())
}

impl Config {
    /// Structural checks that cannot be fixed automatically.
    pub fn validate(&self) -> Result<(), Vec<ValidationError>> {
        let mut errs = Vec::new();
        let mut ids = std::collections::HashSet::new();
        let mut slots = std::collections::HashSet::new();

        for d in &self.devices {
            if !ids.insert(d.id.as_str()) {
                errs.push(ValidationError::DuplicateDeviceId(d.id.clone()));
            }
            if d.slot == 0 {
                errs.push(ValidationError::ZeroSlot(d.id.clone()));
            } else if !slots.insert(d.slot) {
                errs.push(ValidationError::DuplicateSlot(d.slot));
            }
            for v in [&d.vendor_id, &d.product_id] {
                if !is_hex4(v) {
                    errs.push(ValidationError::BadHexId { device: d.id.clone(), value: v.clone() });
                }
            }

            let mut pids = std::collections::HashSet::new();
            for p in &d.profiles {
                if !pids.insert(p.id.as_str()) {
                    errs.push(ValidationError::DuplicateProfileId {
                        device: d.id.clone(),
                        profile: p.id.clone(),
                    });
                }
            }

            for p in &d.profiles {
                let ctx = || (d.id.clone(), p.id.clone());
                for b in &p.bindings {
                    if let Input::Axis { threshold, .. } = b.input {
                        if !(0.0..=1.0).contains(&threshold) || threshold.is_nan() {
                            let (device, profile) = ctx();
                            errs.push(ValidationError::ThresholdOutOfRange {
                                device,
                                profile,
                                value: threshold,
                            });
                        }
                    }
                    match &b.action {
                        Action::Keys { keys } if keys.is_empty() => {
                            let (device, profile) = ctx();
                            errs.push(ValidationError::EmptyKeys { device, profile });
                        }
                        Action::SwitchProfile { profile: target } if d.profile(target).is_none() => {
                            let (device, profile) = ctx();
                            errs.push(ValidationError::UnknownSwitchTarget {
                                device,
                                profile,
                                target: target.clone(),
                            });
                        }
                        _ => {}
                    }
                    match b.mode {
                        Mode::Repeat { interval_ms: 0, .. } => {
                            let (device, profile) = ctx();
                            errs.push(ValidationError::BadRepeat { device, profile });
                        }
                        Mode::Turbo { rate_per_sec } if !(1..=MAX_TURBO_RATE).contains(&rate_per_sec) => {
                            let (device, profile) = ctx();
                            errs.push(ValidationError::BadTurbo { device, profile, rate: rate_per_sec });
                        }
                        _ => {}
                    }
                }
            }
        }

        if errs.is_empty() {
            Ok(())
        } else {
            Err(errs)
        }
    }

    /// Repairs harmless inconsistencies in place (e.g. lowercase hex ids, missing profiles).
    pub fn normalize(&mut self) {
        self.version = CONFIG_VERSION;
        for d in &mut self.devices {
            d.vendor_id = d.vendor_id.to_ascii_uppercase();
            d.product_id = d.product_id.to_ascii_uppercase();
            if d.profiles.is_empty() {
                d.profiles.push(Profile {
                    id: "default".to_owned(),
                    name: "Default".to_owned(),
                    bindings: Vec::new(),
                });
            }
            if d.profile(&d.active_profile).is_none() {
                d.active_profile = d.profiles[0].id.clone();
            }
        }
        self.auto_rules
            .retain(|r| !r.process.trim().is_empty() && !r.profile_name.trim().is_empty());
    }
}

// ---------------------------------------------------------------------------
// Migration
// ---------------------------------------------------------------------------

/// Upgrades a raw JSON document to the current schema. Files without `version` are treated as v1.
fn migrate(mut value: serde_json::Value) -> Result<serde_json::Value, ConfigError> {
    let version = value
        .get("version")
        .and_then(|v| v.as_u64())
        .map(|v| u32::try_from(v).unwrap_or(u32::MAX))
        .unwrap_or(CONFIG_VERSION);
    if version > CONFIG_VERSION || version == 0 {
        return Err(ConfigError::UnsupportedVersion(version));
    }
    // Future migrations: `if version < 2 { ... }`.
    if let Some(obj) = value.as_object_mut() {
        obj.insert("version".to_owned(), CONFIG_VERSION.into());
    }
    Ok(value)
}

/// Parses, migrates, normalizes and validates a configuration document.
pub fn parse(text: &str) -> Result<Config, ConfigError> {
    // Tolerate a UTF-8 BOM left by editors when the file is edited by hand.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let value: serde_json::Value = serde_json::from_str(text)?;
    let value = migrate(value)?;
    let mut cfg: Config = serde_json::from_value(value)?;
    cfg.normalize();
    cfg.validate().map_err(ConfigError::Invalid)?;
    Ok(cfg)
}

// ---------------------------------------------------------------------------
// Files
// ---------------------------------------------------------------------------

/// `%APPDATA%\PadMap`
pub fn config_dir() -> Result<PathBuf, ConfigError> {
    dirs::config_dir()
        .map(|d| d.join(APP_DIR_NAME))
        .ok_or(ConfigError::NoConfigDir)
}

pub fn config_path() -> Result<PathBuf, ConfigError> {
    Ok(config_dir()?.join(CONFIG_FILE_NAME))
}

/// Result of loading the configuration at startup.
#[derive(Debug)]
pub enum LoadOutcome {
    Loaded(Config),
    /// File did not exist; defaults were written.
    Created(Config),
    /// File was unreadable; it was renamed to `config.broken.json` and defaults were loaded.
    Recovered { config: Config, error: ConfigError, backup: PathBuf },
}

impl LoadOutcome {
    pub fn config(&self) -> &Config {
        match self {
            LoadOutcome::Loaded(c) | LoadOutcome::Created(c) => c,
            LoadOutcome::Recovered { config, .. } => config,
        }
    }

    pub fn into_config(self) -> Config {
        match self {
            LoadOutcome::Loaded(c) | LoadOutcome::Created(c) => c,
            LoadOutcome::Recovered { config, .. } => config,
        }
    }
}

/// Loads `path`, creating it with defaults if missing and quarantining it if corrupt.
/// Only fails on I/O problems that leave nothing usable (e.g. unreadable directory).
pub fn load_or_create(path: &Path) -> Result<LoadOutcome, ConfigError> {
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let cfg = Config::default();
            save(path, &cfg)?;
            return Ok(LoadOutcome::Created(cfg));
        }
        Err(e) if e.kind() == io::ErrorKind::InvalidData => {
            // Not UTF-8: treat as corrupt.
            return quarantine(path, ConfigError::Io(e));
        }
        Err(e) => return Err(e.into()),
    };
    match parse(&text) {
        Ok(cfg) => Ok(LoadOutcome::Loaded(cfg)),
        Err(e) => quarantine(path, e),
    }
}

fn quarantine(path: &Path, error: ConfigError) -> Result<LoadOutcome, ConfigError> {
    let backup = path.with_file_name(BROKEN_FILE_NAME);
    fs::rename(path, &backup)?;
    let cfg = Config::default();
    save(path, &cfg)?;
    Ok(LoadOutcome::Recovered { config: cfg, error, backup })
}

/// Atomic save: write `<path>.tmp`, flush to disk, then rename over the target.
pub fn save(path: &Path, cfg: &Config) -> Result<(), ConfigError> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let json = serde_json::to_string_pretty(cfg)?;
    let tmp = path.with_extension("json.tmp");
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(json.as_bytes())?;
        f.write_all(b"\n")?;
        f.sync_all()?;
    }
    // std::fs::rename uses MoveFileExW(MOVEFILE_REPLACE_EXISTING) on Windows.
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// Temporary directory removed on drop (no extra dev-dependencies).
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let p = std::env::temp_dir().join(format!(
                "padmap-test-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).expect("create temp dir");
            TempDir(p)
        }
        fn file(&self) -> PathBuf {
            self.0.join(CONFIG_FILE_NAME)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const SPEC_EXAMPLE: &str = r#"{
      "version": 1,
      "settings": {
        "language": "auto", "start_with_windows": true, "start_minimized": true,
        "close_to_tray": true, "notify_device_changes": true,
        "vibrate_on_profile_switch": true, "pause_hotkey": "Ctrl+Alt+P",
        "auto_profile_switch": true
      },
      "devices": [{
        "id": "dev-1", "slot": 1, "alias": "Controle da sala", "kind": "gamepad",
        "name": "Xbox Wireless Controller", "vendor_id": "045E", "product_id": "0B13",
        "match_index": 0, "active_profile": "edicao",
        "profiles": [{
          "id": "edicao", "name": "Edição de vídeo",
          "bindings": [
            { "input": { "type": "button", "code": 1, "label": "A" },
              "action": { "type": "keys", "keys": ["Alt", "R"] },
              "mode": { "type": "press" } },
            { "input": { "type": "axis", "code": 5, "direction": "positive", "threshold": 0.4 },
              "action": { "type": "keys", "keys": ["Shift"] },
              "mode": { "type": "hold" } },
            { "input": { "type": "hat", "direction": "left" },
              "action": { "type": "keys", "keys": ["Left"] },
              "mode": { "type": "turbo", "rate_per_sec": 10 } }
          ]
        }]
      }],
      "auto_rules": [{ "process": "Resolve.exe", "profile_name": "Edição de vídeo" }],
      "last_backup": null
    }"#;

    fn sample() -> Config {
        parse(SPEC_EXAMPLE).expect("spec example parses")
    }

    #[test]
    fn parses_spec_example() {
        let c = sample();
        assert_eq!(c.devices.len(), 1);
        let d = &c.devices[0];
        assert_eq!(d.kind, DeviceKind::Gamepad);
        let b = &d.profiles[0].bindings;
        assert_eq!(b.len(), 3);
        assert_eq!(b[0].input, Input::Button { code: 1, label: Some("A".into()) });
        assert_eq!(b[1].mode, Mode::Hold);
        assert_eq!(b[2].mode, Mode::Turbo { rate_per_sec: 10 });
        assert_eq!(c.auto_rules[0].process, "Resolve.exe");
    }

    #[test]
    fn roundtrip_preserves_everything() {
        let c = sample();
        let json = serde_json::to_string(&c).unwrap();
        assert_eq!(parse(&json).unwrap(), c);
    }

    #[test]
    fn all_action_and_mode_variants_roundtrip() {
        let mut c = sample();
        let p = &mut c.devices[0].profiles[0];
        let btn = Input::Button { code: 7, label: None };
        for (action, mode) in [
            (Action::None, Mode::Toggle),
            (Action::Text { text: "olá".into() }, Mode::Press),
            (Action::Mouse { mouse: MouseAction::ScrollDown }, Mode::Repeat { initial_delay_ms: 400, interval_ms: 50 }),
            (Action::SwitchProfile { profile: "edicao".into() }, Mode::Press),
            (Action::Macro { steps: vec![MacroStep::KeyDown { key: "A".into() }, MacroStep::Delay { ms: 20 }] }, Mode::Press),
        ] {
            p.bindings.push(Binding { input: btn.clone(), action, mode });
        }
        let json = serde_json::to_string_pretty(&c).unwrap();
        assert_eq!(parse(&json).unwrap(), c);
    }

    #[test]
    fn missing_fields_get_defaults() {
        let c = parse(r#"{ "settings": { "language": "en" } }"#).unwrap();
        assert_eq!(c.version, CONFIG_VERSION);
        assert_eq!(c.settings.language, Language::En);
        assert_eq!(c.settings.pause_hotkey, "Ctrl+Alt+P");
        assert!(c.devices.is_empty());
    }

    #[test]
    fn mode_defaults_to_press() {
        let c = parse(r#"{ "devices": [{ "id": "d", "slot": 1, "vendor_id": "045e", "product_id": "0b13",
            "profiles": [{ "id": "p", "name": "P", "bindings": [
              { "input": { "type": "hat", "direction": "up" }, "action": { "type": "none" } } ] }] }] }"#)
        .unwrap();
        let d = &c.devices[0];
        assert_eq!(d.profiles[0].bindings[0].mode, Mode::Press);
        // normalize(): uppercase hex + active profile fixed up.
        assert_eq!(d.vendor_id, "045E");
        assert_eq!(d.active_profile, "p");
    }

    #[test]
    fn normalize_adds_default_profile() {
        let c = parse(r#"{ "devices": [{ "id": "d", "slot": 1, "vendor_id": "045E", "product_id": "0B13" }] }"#).unwrap();
        assert_eq!(c.devices[0].profiles.len(), 1);
        assert_eq!(c.devices[0].active_profile, c.devices[0].profiles[0].id);
    }

    #[test]
    fn accepts_utf8_bom() {
        assert!(parse("\u{feff}{}").is_ok());
    }

    #[test]
    fn rejects_newer_version() {
        assert!(matches!(parse(r#"{ "version": 99 }"#), Err(ConfigError::UnsupportedVersion(99))));
        assert!(matches!(parse(r#"{ "version": 0 }"#), Err(ConfigError::UnsupportedVersion(0))));
    }

    #[test]
    fn rejects_unknown_enum_values() {
        assert!(matches!(parse(r#"{ "settings": { "language": "fr" } }"#), Err(ConfigError::Parse(_))));
    }

    #[test]
    fn validation_catches_errors() {
        let mut c = sample();
        let mut dup = c.devices[0].clone();
        dup.vendor_id = "XYZ".into();
        c.devices.push(dup);
        let b = &mut c.devices[0].profiles[0].bindings;
        b[1].input = Input::Axis { code: 5, direction: AxisDirection::Positive, threshold: 1.5, full_range: false, label: None };
        b[0].action = Action::Keys { keys: vec![] };
        b[2].mode = Mode::Turbo { rate_per_sec: 0 };
        b.push(Binding {
            input: Input::Button { code: 2, label: None },
            action: Action::SwitchProfile { profile: "nope".into() },
            mode: Mode::Repeat { initial_delay_ms: 0, interval_ms: 0 },
        });
        let errs = c.validate().unwrap_err();
        let has = |f: &dyn Fn(&ValidationError) -> bool| errs.iter().any(f);
        assert!(has(&|e| matches!(e, ValidationError::DuplicateDeviceId(_))));
        assert!(has(&|e| matches!(e, ValidationError::DuplicateSlot(1))));
        assert!(has(&|e| matches!(e, ValidationError::BadHexId { .. })));
        assert!(has(&|e| matches!(e, ValidationError::ThresholdOutOfRange { .. })));
        assert!(has(&|e| matches!(e, ValidationError::EmptyKeys { .. })));
        assert!(has(&|e| matches!(e, ValidationError::BadTurbo { .. })));
        assert!(has(&|e| matches!(e, ValidationError::BadRepeat { .. })));
        assert!(has(&|e| matches!(e, ValidationError::UnknownSwitchTarget { .. })));
    }

    #[test]
    fn creates_defaults_when_missing() {
        let t = TempDir::new();
        let out = load_or_create(&t.file()).unwrap();
        assert!(matches!(out, LoadOutcome::Created(_)));
        assert!(t.file().exists());
        assert_eq!(out.config(), &Config::default());
        // Second load reads the file back.
        assert!(matches!(load_or_create(&t.file()).unwrap(), LoadOutcome::Loaded(_)));
    }

    #[test]
    fn save_then_load_roundtrip_and_no_tmp_left() {
        let t = TempDir::new();
        let c = sample();
        save(&t.file(), &c).unwrap();
        save(&t.file(), &c).unwrap(); // overwrite an existing file
        assert!(!t.file().with_extension("json.tmp").exists());
        match load_or_create(&t.file()).unwrap() {
            LoadOutcome::Loaded(l) => assert_eq!(l, c),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn save_creates_missing_directory() {
        let t = TempDir::new();
        let path = t.0.join("nested").join(CONFIG_FILE_NAME);
        save(&path, &Config::default()).unwrap();
        assert!(path.exists());
    }

    #[test]
    fn corrupt_file_is_quarantined() {
        let t = TempDir::new();
        fs::write(t.file(), "{ this is not json").unwrap();
        match load_or_create(&t.file()).unwrap() {
            LoadOutcome::Recovered { config, backup, error } => {
                assert_eq!(config, Config::default());
                assert!(matches!(error, ConfigError::Parse(_)));
                assert_eq!(fs::read_to_string(&backup).unwrap(), "{ this is not json");
            }
            other => panic!("unexpected {other:?}"),
        }
        // A fresh default file replaced the broken one.
        assert!(matches!(load_or_create(&t.file()).unwrap(), LoadOutcome::Loaded(_)));
    }

    #[test]
    fn invalid_structure_is_quarantined_too() {
        let t = TempDir::new();
        fs::write(t.file(), r#"{ "devices": [{ "id": "d", "slot": 0, "vendor_id": "045E", "product_id": "0B13" }] }"#).unwrap();
        assert!(matches!(
            load_or_create(&t.file()).unwrap(),
            LoadOutcome::Recovered { error: ConfigError::Invalid(_), .. }
        ));
    }

    #[test]
    fn non_utf8_file_is_quarantined() {
        let t = TempDir::new();
        fs::write(t.file(), [0xff, 0xfe, 0x00, 0x7b]).unwrap();
        assert!(matches!(load_or_create(&t.file()).unwrap(), LoadOutcome::Recovered { .. }));
    }

    #[test]
    fn slot_and_id_allocation() {
        let mut c = sample();
        assert_eq!(c.next_free_slot(), 2);
        assert_eq!(c.next_device_id(), "dev-2");
        c.devices[0].slot = 3;
        assert_eq!(c.next_free_slot(), 1);
    }

    #[test]
    fn kind_guess() {
        assert_eq!(DeviceKind::guess_from_name("Logitech G29 Driving Force Racing Wheel"), DeviceKind::Wheel);
        assert_eq!(DeviceKind::guess_from_name("Xbox Wireless Controller"), DeviceKind::Gamepad);
        assert_eq!(DeviceKind::guess_from_name("DualSense Wireless Controller"), DeviceKind::Gamepad);
        assert_eq!(DeviceKind::guess_from_name("USB Joystick"), DeviceKind::Generic);
        assert_eq!(DeviceKind::guess("MOZA Windows Driver", 0x346E, 0x0004), DeviceKind::Wheel);
        assert_eq!(DeviceKind::guess("Some device", 0x046D, 0xC24F), DeviceKind::Wheel);
        assert_eq!(DeviceKind::guess("Some device", 0x046D, 0xC21D), DeviceKind::Generic);
        assert_eq!(DeviceKind::guess("HID-compliant game controller", 0x054C, 0x0CE6), DeviceKind::Gamepad);
        assert_eq!(DeviceKind::guess("HID-compliant game controller", 0x057E, 0x2009), DeviceKind::Gamepad);
    }
}
