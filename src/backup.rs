//! Export / import of `.padmap.json` backups: format, validation, summary and the
//! "merge with current" / "replace everything" rules. Pure functions (no UI, no files).

use crate::config::{self, Action, AutoRule, Config, Device, DeviceKind, Profile, Settings, CONFIG_VERSION};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;

pub const BACKUP_KIND: &str = "padmap-backup";
pub const FILE_SUFFIX: &str = ".padmap.json";

/// What the user chose to include in an export.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Includes {
    /// Every profile with its mappings (and the automatic profile rules).
    pub profiles: bool,
    /// Controller nicknames and types.
    pub devices: bool,
    /// General settings.
    pub settings: bool,
}

impl Default for Includes {
    fn default() -> Self {
        Includes { profiles: true, devices: true, settings: true }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Backup {
    pub kind: String,
    pub version: u32,
    /// YYYY-MM-DD
    #[serde(default)]
    pub exported: String,
    pub includes: Includes,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<Settings>,
    #[serde(default)]
    pub devices: Vec<Device>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_rules: Option<Vec<AutoRule>>,
}

#[derive(Debug)]
pub enum BackupError {
    Json(serde_json::Error),
    /// Not a PadMap backup (missing or wrong `kind`).
    NotABackup,
    /// Made by a newer PadMap.
    NewerVersion(u32),
    /// Nothing selected / nothing inside.
    Empty,
    Invalid(Vec<config::ValidationError>),
}

impl fmt::Display for BackupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BackupError::Json(e) => write!(f, "{e}"),
            BackupError::NotABackup => write!(f, "not a PadMap backup"),
            BackupError::NewerVersion(v) => write!(f, "made by a newer PadMap (format {v})"),
            BackupError::Empty => write!(f, "empty backup"),
            BackupError::Invalid(errs) => {
                let list: Vec<String> = errs.iter().map(ToString::to_string).collect();
                write!(f, "{}", list.join("; "))
            }
        }
    }
}

/// Counts shown before applying an import.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Summary {
    pub devices: usize,
    pub profiles: usize,
    pub bindings: usize,
    pub settings: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportMode {
    Merge,
    Replace,
}

// ---------------------------------------------------------------------------
// Dates
// ---------------------------------------------------------------------------

/// Today's date in the local time zone: (year, month, day).
pub fn today() -> (i64, u32, u32) {
    // SAFETY: plain query of the local clock.
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    (i64::from(t.wYear), u32::from(t.wMonth), u32::from(t.wDay))
}

pub fn iso_date((y, m, d): (i64, u32, u32)) -> String {
    format!("{y:04}-{m:02}-{d:02}")
}

/// `padmap-backup-YYYY-MM-DD.padmap.json`
pub fn suggested_file_name(date: &str) -> String {
    format!("padmap-backup-{date}{FILE_SUFFIX}")
}

// ---------------------------------------------------------------------------
// Export
// ---------------------------------------------------------------------------

pub fn export(cfg: &Config, inc: Includes, date: &str) -> Backup {
    let devices = if inc.profiles || inc.devices {
        cfg.devices
            .iter()
            .map(|d| {
                let mut d = d.clone();
                if !inc.profiles {
                    d.profiles.clear();
                    d.active_profile.clear();
                }
                if !inc.devices {
                    d.alias.clear();
                    d.kind = DeviceKind::default();
                }
                d
            })
            .collect()
    } else {
        Vec::new()
    };
    Backup {
        kind: BACKUP_KIND.to_owned(),
        version: CONFIG_VERSION,
        exported: date.to_owned(),
        includes: inc,
        settings: inc.settings.then(|| cfg.settings.clone()),
        devices,
        auto_rules: inc.profiles.then(|| cfg.auto_rules.clone()),
    }
}

pub fn to_json(b: &Backup) -> Result<String, serde_json::Error> {
    serde_json::to_string_pretty(b).map(|s| s + "\n")
}

// ---------------------------------------------------------------------------
// Import: parse & validate
// ---------------------------------------------------------------------------

pub fn parse(text: &str) -> Result<Backup, BackupError> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let value: serde_json::Value = serde_json::from_str(text).map_err(BackupError::Json)?;
    if value.get("kind").and_then(|k| k.as_str()) != Some(BACKUP_KIND) {
        return Err(BackupError::NotABackup);
    }
    let version = value.get("version").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
    if version > CONFIG_VERSION {
        return Err(BackupError::NewerVersion(version));
    }
    let mut b: Backup = serde_json::from_value(value).map_err(BackupError::Json)?;
    if !b.includes.profiles && !b.includes.devices && !b.includes.settings {
        return Err(BackupError::Empty);
    }
    for d in &mut b.devices {
        d.vendor_id = d.vendor_id.to_ascii_uppercase();
        d.product_id = d.product_id.to_ascii_uppercase();
    }
    // Same structural rules as the configuration file.
    let probe = Config { devices: b.devices.clone(), ..Config::default() };
    probe.validate().map_err(BackupError::Invalid)?;
    Ok(b)
}

pub fn summary(b: &Backup) -> Summary {
    let profiles = if b.includes.profiles { b.devices.iter().map(|d| d.profiles.len()).sum() } else { 0 };
    let bindings = if b.includes.profiles {
        b.devices.iter().flat_map(|d| &d.profiles).map(|p| p.bindings.len()).sum()
    } else {
        0
    };
    Summary { devices: b.devices.len(), profiles, bindings, settings: b.settings.is_some() }
}

// ---------------------------------------------------------------------------
// Import: apply
// ---------------------------------------------------------------------------

/// The saved device a backup device corresponds to (same VID:PID, preferably same order).
fn find_match(devices: &[Device], d: &Device) -> Option<usize> {
    let same = |x: &&Device| x.vendor_id == d.vendor_id && x.product_id == d.product_id;
    let exact = devices.iter().position(|x| same(&x) && x.match_index == d.match_index);
    exact.or_else(|| devices.iter().position(|x| same(&x)))
}

fn rewrite_switch_targets(profile: &mut Profile, map: &HashMap<String, String>) {
    for b in &mut profile.bindings {
        if let Action::SwitchProfile { profile } = &mut b.action {
            if let Some(new) = map.get(profile.as_str()) {
                *profile = new.clone();
            }
        }
    }
}

fn unique_profile_id(existing: &[Profile]) -> String {
    (1..)
        .map(|n: u32| format!("p-{n}"))
        .find(|id| existing.iter().all(|p| &p.id != id))
        .unwrap_or_else(|| "p-x".into())
}

/// Merges `incoming` profiles into `target` by name and remaps their switch targets.
fn merge_profiles(target: &mut Device, incoming: &[Profile]) {
    let mut id_map: HashMap<String, String> = HashMap::new();
    let mut touched: Vec<String> = Vec::new();
    for p in incoming {
        match target.profiles.iter_mut().find(|t| t.name == p.name) {
            Some(t) => {
                t.bindings = p.bindings.clone();
                id_map.insert(p.id.clone(), t.id.clone());
                touched.push(t.id.clone());
            }
            None => {
                let id = if target.profiles.iter().any(|t| t.id == p.id) {
                    unique_profile_id(&target.profiles)
                } else {
                    p.id.clone()
                };
                id_map.insert(p.id.clone(), id.clone());
                touched.push(id.clone());
                target.profiles.push(Profile { id, name: p.name.clone(), bindings: p.bindings.clone() });
            }
        }
    }
    // Only the profiles that came from the file point at file ids.
    for p in target.profiles.iter_mut().filter(|p| touched.contains(&p.id)) {
        rewrite_switch_targets(p, &id_map);
    }
}

/// Returns the configuration after importing `b` into `current`.
pub fn apply(current: &Config, b: &Backup, mode: ImportMode) -> Result<Config, BackupError> {
    let mut cfg = current.clone();
    let inc = b.includes;

    if let Some(s) = &b.settings {
        cfg.settings = s.clone();
    }

    match mode {
        ImportMode::Replace => {
            if inc.profiles {
                let mut devices = Vec::new();
                for d in &b.devices {
                    let mut d = d.clone();
                    if !inc.devices {
                        // Keep the nickname/type the user already gave this controller.
                        if let Some(i) = find_match(&current.devices, &d) {
                            d.alias = current.devices[i].alias.clone();
                            d.kind = current.devices[i].kind;
                        }
                    }
                    devices.push(d);
                }
                cfg.devices = devices;
                cfg.auto_rules = b.auto_rules.clone().unwrap_or_default();
            } else if inc.devices {
                for d in &b.devices {
                    if let Some(i) = find_match(&cfg.devices, d) {
                        cfg.devices[i].alias = d.alias.clone();
                        cfg.devices[i].kind = d.kind;
                    }
                }
            }
        }
        ImportMode::Merge => {
            for d in &b.devices {
                match find_match(&cfg.devices, d) {
                    Some(i) => {
                        let target = &mut cfg.devices[i];
                        if inc.devices {
                            target.alias = d.alias.clone();
                            target.kind = d.kind;
                        }
                        if inc.profiles {
                            merge_profiles(target, &d.profiles);
                        }
                    }
                    None if inc.profiles || inc.devices => {
                        let mut new = d.clone();
                        new.id = cfg.next_device_id();
                        if cfg.devices.iter().any(|x| x.slot == new.slot) || new.slot == 0 {
                            new.slot = cfg.next_free_slot();
                        }
                        cfg.devices.push(new);
                    }
                    None => {}
                }
            }
            if let Some(rules) = &b.auto_rules {
                for r in rules {
                    let dup = cfg.auto_rules.iter().any(|x| {
                        x.process.eq_ignore_ascii_case(&r.process) && x.profile_name == r.profile_name
                    });
                    if !dup {
                        cfg.auto_rules.push(r.clone());
                    }
                }
            }
        }
    }

    cfg.normalize();
    cfg.validate().map_err(BackupError::Invalid)?;
    Ok(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Binding, Input, Mode};

    fn binding(code: u32, keys: &[&str]) -> Binding {
        Binding {
            input: Input::Button { code, label: None },
            action: Action::Keys { keys: keys.iter().map(|s| s.to_string()).collect() },
            mode: Mode::Press,
        }
    }

    fn device(id: &str, slot: u32, pid: &str, profiles: Vec<Profile>) -> Device {
        Device {
            id: id.into(),
            slot,
            alias: format!("alias {id}"),
            kind: DeviceKind::Gamepad,
            name: "Pad".into(),
            vendor_id: "045E".into(),
            product_id: pid.into(),
            match_index: 0,
            active_profile: profiles.first().map(|p| p.id.clone()).unwrap_or_default(),
            profiles,
        }
    }

    fn profile(id: &str, name: &str, bindings: Vec<Binding>) -> Profile {
        Profile { id: id.into(), name: name.into(), bindings }
    }

    fn sample() -> Config {
        let mut c = Config::default();
        c.devices.push(device("dev-1", 1, "0B12", vec![profile("default", "Padrão", vec![binding(12, &["P"])])]));
        c.auto_rules.push(AutoRule { process: "game.exe".into(), profile_name: "Padrão".into() });
        c.settings.pause_hotkey = "Ctrl+Alt+F9".into();
        c
    }

    #[test]
    fn dates() {
        let (y, m, d) = today();
        assert!(y >= 2024 && (1..=12).contains(&m) && (1..=31).contains(&d));
        assert_eq!(iso_date((2026, 10, 2)), "2026-10-02");
        assert_eq!(suggested_file_name("2026-10-02"), "padmap-backup-2026-10-02.padmap.json");
    }

    #[test]
    fn export_parse_roundtrip_and_summary() {
        let b = export(&sample(), Includes::default(), "2026-10-02");
        let parsed = parse(&to_json(&b).unwrap()).unwrap();
        assert_eq!(parsed, b);
        assert_eq!(summary(&parsed), Summary { devices: 1, profiles: 1, bindings: 1, settings: true });
    }

    #[test]
    fn export_respects_choices() {
        let b = export(&sample(), Includes { profiles: false, devices: true, settings: false }, "d");
        assert!(b.settings.is_none() && b.auto_rules.is_none());
        assert!(b.devices[0].profiles.is_empty());
        assert_eq!(b.devices[0].alias, "alias dev-1");
        let b = export(&sample(), Includes { profiles: true, devices: false, settings: false }, "d");
        assert_eq!(b.devices[0].alias, "");
    }

    #[test]
    fn rejects_foreign_newer_and_broken_files() {
        assert!(matches!(parse("{}"), Err(BackupError::NotABackup)));
        assert!(matches!(parse("not json"), Err(BackupError::Json(_))));
        let mut b = export(&sample(), Includes::default(), "d");
        b.version = CONFIG_VERSION + 1;
        assert!(matches!(parse(&to_json(&b).unwrap()), Err(BackupError::NewerVersion(_))));
        let mut b = export(&sample(), Includes::default(), "d");
        b.devices.push(b.devices[0].clone()); // duplicate id and slot
        assert!(matches!(parse(&to_json(&b).unwrap()), Err(BackupError::Invalid(_))));
        let b = export(&sample(), Includes { profiles: false, devices: false, settings: false }, "d");
        assert!(matches!(parse(&to_json(&b).unwrap()), Err(BackupError::Empty)));
    }

    #[test]
    fn replace_takes_file_devices_and_settings() {
        let mut other = Config::default();
        other.devices.push(device("dev-1", 1, "0B12", vec![profile("x", "Jogo", vec![binding(13, &["Q"])])]));
        other.devices.push(device("dev-2", 2, "02FF", vec![profile("default", "Padrão", vec![])]));
        other.settings.pause_hotkey = "Ctrl+Shift+F1".into();
        let b = export(&other, Includes::default(), "d");
        let out = apply(&sample(), &b, ImportMode::Replace).unwrap();
        assert_eq!(out.devices.len(), 2);
        assert_eq!(out.devices[0].profiles[0].name, "Jogo");
        assert_eq!(out.settings.pause_hotkey, "Ctrl+Shift+F1");
        assert!(out.auto_rules.is_empty());
    }

    #[test]
    fn replace_without_device_info_keeps_current_alias() {
        let b = export(&sample(), Includes { profiles: true, devices: false, settings: false }, "d");
        let out = apply(&sample(), &b, ImportMode::Replace).unwrap();
        assert_eq!(out.devices[0].alias, "alias dev-1");
        assert_eq!(out.settings, sample().settings, "settings untouched when not included");
    }

    #[test]
    fn merge_replaces_same_name_and_adds_new_profiles_with_remapped_targets() {
        let mut other = Config::default();
        let mut game = profile("default", "Jogo", vec![binding(13, &["Q"])]);
        // "Jogo" switches to the incoming "Padrão" (id "p-2" in the file).
        game.bindings.push(Binding {
            input: Input::Button { code: 8, label: None },
            action: Action::SwitchProfile { profile: "p-2".into() },
            mode: Mode::Press,
        });
        other.devices.push(device(
            "dev-9",
            4,
            "0B12",
            vec![game, profile("p-2", "Padrão", vec![binding(12, &["Z"])])],
        ));
        let b = export(&other, Includes { profiles: true, devices: false, settings: false }, "d");
        let out = apply(&sample(), &b, ImportMode::Merge).unwrap();
        let d = &out.devices[0];
        assert_eq!(out.devices.len(), 1, "matched by VID:PID");
        assert_eq!(d.profiles.len(), 2);
        let padrao = d.profiles.iter().find(|p| p.name == "Padrão").unwrap();
        assert_eq!(padrao.id, "default", "existing id kept");
        assert_eq!(padrao.bindings[0], binding(12, &["Z"]), "same-name profile replaced");
        let jogo = d.profiles.iter().find(|p| p.name == "Jogo").unwrap();
        assert_ne!(jogo.id, "default", "new profile got a free id");
        let target = jogo.bindings.iter().find_map(|b| match &b.action {
            Action::SwitchProfile { profile } => Some(profile.clone()),
            _ => None,
        });
        assert_eq!(target.as_deref(), Some("default"), "switch target remapped");
        assert_eq!(out.auto_rules.len(), 1);
    }

    #[test]
    fn merge_adds_unknown_device_on_free_slot() {
        let mut other = Config::default();
        other.devices.push(device("dev-1", 1, "1234", vec![profile("default", "Padrão", vec![])]));
        let b = export(&other, Includes::default(), "d");
        let out = apply(&sample(), &b, ImportMode::Merge).unwrap();
        assert_eq!(out.devices.len(), 2);
        assert_eq!(out.devices[1].slot, 2);
        assert_eq!(out.devices[1].id, "dev-2");
        assert_eq!(out.auto_rules.len(), 1, "rules deduplicated");
    }
}
