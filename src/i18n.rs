//! Language detection and the UI texts that originate in Rust code (tray menu, monitor labels,
//! messages). Texts inside `.slint` files use `@tr` and the bundled `.po` translation instead.

use crate::config::{Action, DeviceKind, HatDirection, Language, MouseAction};
use std::sync::atomic::{AtomicU8, Ordering};
use windows::Win32::Globalization::GetUserDefaultUILanguage;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    En,
    PtBr,
}

/// LANGID primary language for Portuguese (pt-BR and pt-PT alike).
const LANG_PORTUGUESE: u16 = 0x16;

static CURRENT: AtomicU8 = AtomicU8::new(0);

/// Windows UI language → PadMap language (any Portuguese → pt-BR, everything else → English).
pub fn detect_system() -> Lang {
    // SAFETY: no arguments, no side effects.
    let langid = unsafe { GetUserDefaultUILanguage() };
    from_langid(langid)
}

fn from_langid(langid: u16) -> Lang {
    if langid & 0x3FF == LANG_PORTUGUESE {
        Lang::PtBr
    } else {
        Lang::En
    }
}

pub fn resolve(setting: Language) -> Lang {
    match setting {
        Language::Auto => detect_system(),
        Language::PtBr => Lang::PtBr,
        Language::En => Lang::En,
    }
}

pub fn set_current(lang: Lang) {
    CURRENT.store(lang as u8, Ordering::Relaxed);
}

pub fn current() -> Lang {
    if CURRENT.load(Ordering::Relaxed) == Lang::PtBr as u8 {
        Lang::PtBr
    } else {
        Lang::En
    }
}

/// Language code for `slint::select_bundled_translation` ("" = source language, English).
pub fn slint_code(lang: Lang) -> &'static str {
    match lang {
        Lang::En => "",
        Lang::PtBr => "pt_BR",
    }
}

/// Picks the text for the current language.
fn t(en: &'static str, pt: &'static str) -> &'static str {
    match current() {
        Lang::En => en,
        Lang::PtBr => pt,
    }
}

fn plural(n: u32, en1: &str, en: &str, pt1: &str, pt: &str) -> String {
    let word = match (current(), n == 1) {
        (Lang::En, true) => en1,
        (Lang::En, false) => en,
        (Lang::PtBr, true) => pt1,
        (Lang::PtBr, false) => pt,
    };
    format!("{n} {word}")
}

pub fn default_profile_name() -> &'static str {
    t("Default", "Padrão")
}

/// "14 buttons · 6 axes".
pub fn input_counts(buttons: u32, axes: u32) -> String {
    format!(
        "{} · {}",
        plural(buttons, "button", "buttons", "botão", "botões"),
        plural(axes, "axis", "axes", "eixo", "eixos")
    )
}

pub fn connection_status(connected: bool, wireless: bool) -> String {
    match (connected, wireless) {
        (false, _) => t("Disconnected", "Desconectado").to_owned(),
        (true, true) => t("Connected · Wireless", "Conectado · Sem fio").to_owned(),
        (true, false) => t("Connected · USB", "Conectado · USB").to_owned(),
    }
}

/// Sidebar status line: "2 controllers · profile Default".
pub fn status_line(connected: u32, profile: Option<&str>) -> String {
    let count = plural(connected, "controller", "controllers", "controle", "controles");
    match profile {
        Some(p) => format!("{count} · {} {p}", t("profile", "perfil")),
        None => count,
    }
}

/// Marks a profile chosen by an automatic rule: "Edição (automático)".
pub fn auto_tag() -> &'static str {
    t("automatic", "automático")
}

pub fn profile_label(profile: &str) -> String {
    format!("{} {profile}", t("Profile:", "Perfil:"))
}

/// Names of XInput buttons by code (bit index of `wButtons`).
fn xinput_button(code: u32) -> Option<&'static str> {
    Some(match code {
        4 => "Menu",
        5 => "View",
        6 => t("Left stick", "Analógico esq."),
        7 => t("Right stick", "Analógico dir."),
        8 => "LB",
        9 => "RB",
        10 => "Xbox",
        12 => "A",
        13 => "B",
        14 => "X",
        15 => "Y",
        _ => return None,
    })
}

/// XInput button codes in display order.
pub const XINPUT_BUTTON_ORDER: [u32; 11] = [12, 13, 14, 15, 8, 9, 5, 4, 6, 7, 10];

/// Sony pads (DualShock 4, DualSense) read raw: buttons and axes in HID order, the same layout
/// SDL's controller database lists for them.
const SONY_VID: &str = "054C";

fn is_sony(vid: &str) -> bool {
    vid.eq_ignore_ascii_case(SONY_VID)
}

/// (label, monitor label) of a Sony pad's raw button. The monitor's symbols exist in Segoe UI,
/// Cascadia Mono and Consolas alike (unlike △ and ✕).
fn sony_button(pid: &str, index: u32) -> Option<(&'static str, &'static str)> {
    let dualsense = ["0CE6", "0DF2"].iter().any(|p| pid.eq_ignore_ascii_case(p));
    Some(match index {
        0 => (t("Square", "Quadrado"), "□"),
        1 => (t("Cross", "X"), "×"),
        2 => (t("Circle", "Círculo"), "○"),
        3 => (t("Triangle", "Triângulo"), "Δ"),
        4 => ("L1", "L1"),
        5 => ("R1", "R1"),
        6 => ("L2", "L2"),
        7 => ("R2", "R2"),
        8 if dualsense => ("Create", "Create"),
        8 => ("Share", "Share"),
        9 => ("Options", "Opt"),
        10 => ("L3", "L3"),
        11 => ("R3", "R3"),
        12 => ("PS", "PS"),
        13 => ("Touchpad", "Touch"),
        14 => (t("Mute", "Mudo"), "Mic"),
        _ => return None,
    })
}

pub fn button_label(xinput: bool, vid: &str, pid: &str, code: u32) -> String {
    if xinput {
        if let Some(n) = xinput_button(code) {
            return n.to_owned();
        }
    } else if is_sony(vid) {
        if let Some((n, _)) = sony_button(pid, code & 0xFFFF) {
            return n.to_owned();
        }
    }
    // gilrs raw button codes are 0-based indices; people count from 1.
    format!("{} {}", t("Button", "Botão"), (code & 0xFFFF) + 1)
}

/// Short label for a monitor cell ("A", "LS", "12").
pub fn button_short(xinput: bool, vid: &str, pid: &str, code: u32) -> String {
    if xinput {
        match code {
            6 => return "LS".into(),
            7 => return "RS".into(),
            _ => {
                if let Some(n) = xinput_button(code) {
                    return n.to_owned();
                }
            }
        }
    } else if is_sony(vid) {
        if let Some((_, n)) = sony_button(pid, code & 0xFFFF) {
            return n.to_owned();
        }
    }
    format!("{}", (code & 0xFFFF) + 1)
}

/// Display order of a raw controller's axis indices. Sony pads report the right stick's Y after
/// the triggers; show both sticks first, then L2/R2, like XInput.
pub fn axis_order(vid: &str, axes: u32) -> Vec<u32> {
    if is_sony(vid) && axes == 6 {
        vec![0, 1, 2, 5, 3, 4]
    } else {
        (0..axes).collect()
    }
}

/// A Sony pad's L2/R2 axis: rests at -1 like a pedal.
pub fn is_sony_trigger(vid: &str, code: u32) -> bool {
    is_sony(vid) && matches!(code & 0xFFFF, 3 | 4)
}

/// MOZA bases report steering on axis 0, throttle on 2 and brake on 5 (measured on an R5).
const MOZA_VID: &str = "346E";

pub fn axis_label(xinput: bool, kind: DeviceKind, vid: &str, code: u32) -> String {
    if xinput {
        let n = match code {
            0 => t("Left stick X", "Analógico esq. X"),
            1 => t("Left stick Y", "Analógico esq. Y"),
            2 => t("Right stick X", "Analógico dir. X"),
            3 => t("Right stick Y", "Analógico dir. Y"),
            4 => t("Left trigger", "Gatilho esq."),
            5 => t("Right trigger", "Gatilho dir."),
            _ => "",
        };
        if !n.is_empty() {
            return n.to_owned();
        }
    }
    let index = code & 0xFFFF;
    if is_sony(vid) {
        let n = match index {
            0 => t("Left stick X", "Analógico esq. X"),
            1 => t("Left stick Y", "Analógico esq. Y"),
            2 => t("Right stick X", "Analógico dir. X"),
            3 => t("Left trigger (L2)", "Gatilho esq. (L2)"),
            4 => t("Right trigger (R2)", "Gatilho dir. (R2)"),
            5 => t("Right stick Y", "Analógico dir. Y"),
            _ => "",
        };
        if !n.is_empty() {
            return n.to_owned();
        }
    }
    if kind == DeviceKind::Wheel && vid.eq_ignore_ascii_case(MOZA_VID) {
        let n = match index {
            0 => t("Steering", "Direção"),
            2 => t("Throttle", "Acelerador"),
            5 => t("Brake", "Freio"),
            _ => "",
        };
        return if n.is_empty() { format!("{} {}", t("Axis", "Eixo"), index + 1) } else { n.to_owned() };
    }
    if kind == DeviceKind::Wheel {
        let n = match index {
            0 => t("Steering", "Direção"),
            1 => t("Throttle", "Acelerador"),
            2 => t("Brake", "Freio"),
            3 => t("Clutch", "Embreagem"),
            _ => "",
        };
        if !n.is_empty() {
            return n.to_owned();
        }
    }
    format!("{} {}", t("Axis", "Eixo"), index + 1)
}

pub fn hat_label(d: HatDirection) -> String {
    let dir = match d {
        HatDirection::Up => t("up", "cima"),
        HatDirection::Down => t("down", "baixo"),
        HatDirection::Left => t("left", "esquerda"),
        HatDirection::Right => t("right", "direita"),
    };
    format!("D-pad {dir}")
}

pub fn hat_arrow(d: HatDirection) -> &'static str {
    match d {
        HatDirection::Up => "↑",
        HatDirection::Down => "↓",
        HatDirection::Left => "←",
        HatDirection::Right => "→",
    }
}

pub fn pressed() -> &'static str {
    t("pressed", "pressionado")
}

/// Display name of a neutral key id ("Space" → "Espaço").
pub fn key_label(name: &str) -> String {
    let s = match name {
        "Space" => t("Space", "Espaço"),
        "Up" => "↑",
        "Down" => "↓",
        "Left" => "←",
        "Right" => "→",
        "Delete" => "Del",
        "Insert" => "Ins",
        "PageUp" => "PgUp",
        "PageDown" => "PgDn",
        "PrintScreen" => "PrtSc",
        "CapsLock" => "Caps Lock",
        "ScrollLock" => "Scroll Lock",
        "NumLock" => "Num Lock",
        "RightCtrl" => t("Right Ctrl", "Ctrl dir."),
        "RightShift" => t("Right Shift", "Shift dir."),
        "RightAlt" => "AltGr",
        "RightWin" => t("Right Win", "Win dir."),
        "Minus" => "-",
        "Equals" => "=",
        "LeftBracket" => "[",
        "RightBracket" => "]",
        "Backslash" => "\\",
        "Semicolon" => ";",
        "Quote" => "'",
        "Backquote" => "`",
        "Comma" => ",",
        "Period" => ".",
        "Slash" => "/",
        "IntlBackslash" => "\\ |",
        "AbntC1" => "/ ?",
        "NumMultiply" => "Num *",
        "NumAdd" => "Num +",
        "NumSubtract" => "Num -",
        "NumDecimal" => "Num .",
        "NumDivide" => "Num /",
        "NumEnter" => "Num Enter",
        "VolumeMute" => t("Mute", "Mudo"),
        "VolumeDown" => "Volume -",
        "VolumeUp" => "Volume +",
        "MediaNext" => t("Next track", "Próxima faixa"),
        "MediaPrev" => t("Previous track", "Faixa anterior"),
        "MediaStop" => t("Stop", "Parar"),
        "MediaPlayPause" => t("Play/Pause", "Reproduzir/Pausar"),
        other => {
            return match other.strip_prefix("Num") {
                Some(d) if d.len() == 1 => format!("Num {d}"),
                _ => other.to_owned(),
            }
        }
    };
    s.to_owned()
}

pub fn mouse_label(m: MouseAction) -> &'static str {
    match m {
        MouseAction::Left => t("Left click", "Clique esquerdo"),
        MouseAction::Right => t("Right click", "Clique direito"),
        MouseAction::Middle => t("Middle click", "Clique do meio"),
        MouseAction::ScrollUp => t("Scroll up", "Rolar para cima"),
        MouseAction::ScrollDown => t("Scroll down", "Rolar para baixo"),
    }
}

/// One-line description of an action, for the monitor log.
pub fn action_text(action: &Action, profile_name: impl Fn(&str) -> Option<String>) -> String {
    match action {
        Action::None => t("No action", "Sem ação").to_owned(),
        Action::Keys { keys } => keys.iter().map(|k| key_label(k)).collect::<Vec<_>>().join("+"),
        Action::Text { text } => format!("{} “{text}”", t("Text", "Texto")),
        Action::Mouse { mouse } => mouse_label(*mouse).to_owned(),
        Action::SwitchProfile { profile } => {
            let name = profile_name(profile).unwrap_or_else(|| profile.clone());
            format!("{} {name}", t("Profile:", "Perfil:"))
        }
        Action::Macro { .. } => "Macro".to_owned(),
    }
}

/// Row text for a trigger mode: "Hold · 40%", "Turbo · 10/s".
pub fn mode_text(mode: &crate::config::Mode, input: &crate::config::Input) -> String {
    use crate::config::{Input, Mode};
    let mut s = match mode {
        Mode::Press => t("Press", "Pressionar").to_owned(),
        Mode::Hold => t("Hold", "Segurar").to_owned(),
        Mode::Toggle => t("Toggle", "Alternar").to_owned(),
        Mode::Repeat { initial_delay_ms, interval_ms } => {
            format!("{} · {initial_delay_ms}/{interval_ms} ms", t("Repeat", "Repetir"))
        }
        Mode::Turbo { rate_per_sec } => format!("Turbo · {rate_per_sec}/s"),
    };
    if let Input::Axis { threshold, .. } = input {
        s.push_str(&format!(" · {}%", (threshold * 100.0).round() as i32));
    }
    s
}

pub fn new_profile_name(n: usize) -> String {
    format!("{} {n}", t("Profile", "Perfil"))
}

pub fn copy_name(name: &str) -> String {
    format!("{name} {}", t("(copy)", "(cópia)"))
}

pub fn err_no_input() -> &'static str {
    t("Choose the input first (use “Detect”).", "Escolha a entrada primeiro (use “Detectar”).")
}

pub fn err_duplicate_input(current_action: &str) -> String {
    format!(
        "{} → {current_action}. {}",
        t("This input is already mapped in this profile", "Esta entrada já tem um mapeamento neste perfil"),
        t("Click “Replace” to swap it for this one.", "Clique em “Substituir” para trocar pelo novo.")
    )
}

pub fn err_no_text() -> &'static str {
    t("Type the text to send.", "Digite o texto a enviar.")
}

pub fn err_no_target() -> &'static str {
    t("Choose the profile to switch to.", "Escolha o perfil de destino.")
}

pub fn err_cannot_test_switch() -> &'static str {
    t("Profile switching can't be tested here.", "A troca de perfil não pode ser testada aqui.")
}

pub fn err_save_failed(detail: &str) -> String {
    format!("{} {detail}", t("Could not save the configuration:", "Não foi possível salvar a configuração:"))
}

/// "Firing in 3…" countdown for the Test button.
pub fn test_countdown(secs: u32) -> String {
    format!(
        "{} {secs}… {}",
        t("Firing in", "Disparando em"),
        t("(focus the target window)", "(coloque o foco na janela de destino)")
    )
}

pub fn test_fired() -> &'static str {
    t("Fired!", "Disparado!")
}

/// Explains why a pause shortcut was rejected.
pub fn hotkey_error(e: crate::hotkey::HotkeyError) -> &'static str {
    use crate::hotkey::HotkeyError::*;
    match e {
        UnknownKey => t("This shortcut has an unsupported key.", "Este atalho tem uma tecla não suportada."),
        NeedsOneKey => t(
            "Use modifiers plus exactly one other key (e.g. Ctrl+Alt+P).",
            "Use modificadores e exatamente uma outra tecla (ex.: Ctrl+Alt+P).",
        ),
        NeedsModifier => t(
            "Include Ctrl, Alt or Win, or the key would stop working in other programs.",
            "Inclua Ctrl, Alt ou Win; senão a tecla deixaria de funcionar nos outros programas.",
        ),
        InUse => t(
            "Another program is already using this shortcut. Choose a different one.",
            "Outro programa já usa este atalho. Escolha outro.",
        ),
        Unavailable => t("Global shortcuts are unavailable right now.", "Atalhos globais indisponíveis no momento."),
    }
}

pub fn err_autostart(detail: &str) -> String {
    format!(
        "{} {detail}",
        t("Could not change “Start with Windows”:", "Não foi possível alterar “Iniciar com o Windows”:")
    )
}

pub fn err_open_folder() -> &'static str {
    t("Could not open the configuration folder.", "Não foi possível abrir a pasta de configuração.")
}

// --- Import / export --------------------------------------------------------------

pub fn dialog_export_title() -> &'static str {
    t("Export PadMap configuration", "Exportar configuração do PadMap")
}

pub fn dialog_import_title() -> &'static str {
    t("Import PadMap configuration", "Importar configuração do PadMap")
}

pub fn dialog_filter_name() -> &'static str {
    t("PadMap backup", "Backup do PadMap")
}

/// Date shown as "02/10/2026" (pt-BR) or "2026-10-02" (en).
pub fn date_text((y, m, d): (i64, u32, u32)) -> String {
    match current() {
        Lang::PtBr => format!("{d:02}/{m:02}/{y}"),
        Lang::En => format!("{y:04}-{m:02}-{d:02}"),
    }
}

/// "2 controllers, 3 profiles, 14 mappings + general settings."
pub fn import_summary(s: &crate::backup::Summary, exported: &str) -> String {
    let mut parts = vec![plural(s.devices as u32, "controller", "controllers", "controle", "controles")];
    if s.profiles > 0 || s.bindings > 0 {
        parts.push(plural(s.profiles as u32, "profile", "profiles", "perfil", "perfis"));
        parts.push(plural(s.bindings as u32, "mapping", "mappings", "mapeamento", "mapeamentos"));
    }
    let mut text = parts.join(", ");
    if s.settings {
        text.push_str(t(" + general settings", " + configurações gerais"));
    }
    let head = t("This file has", "Este arquivo tem");
    let ask = t("How do you want to apply it?", "Como você quer aplicar?");
    if exported.is_empty() {
        format!("{head} {text}. {ask}")
    } else {
        format!("{head} {text} ({} {exported}). {ask}", t("exported on", "exportado em"))
    }
}

pub fn import_error(e: &crate::backup::BackupError) -> String {
    use crate::backup::BackupError::*;
    let why = match e {
        Json(_) => t("the file is not valid JSON.", "o arquivo não é um JSON válido.").to_owned(),
        NotABackup => t("this is not a PadMap backup.", "este arquivo não é um backup do PadMap.").to_owned(),
        NewerVersion(_) => t(
            "it was made by a newer PadMap. Update PadMap first.",
            "ele foi feito por um PadMap mais novo. Atualize o PadMap primeiro.",
        )
        .to_owned(),
        Empty => t("the file has nothing to import.", "o arquivo não tem nada para importar.").to_owned(),
        Invalid(_) => format!("{} ({e})", t("its content is inconsistent", "o conteúdo está inconsistente")),
    };
    format!("{} {why}", t("Could not import:", "Não foi possível importar:"))
}

pub fn import_io_error(detail: &str) -> String {
    format!("{} {detail}", t("Could not read the file:", "Não foi possível ler o arquivo:"))
}

pub fn export_error(detail: &str) -> String {
    format!("{} {detail}", t("Could not export:", "Não foi possível exportar:"))
}

pub fn export_done(file: &str) -> String {
    format!("{} {file}", t("Exported to", "Exportado para"))
}

pub fn import_done() -> &'static str {
    t("Configuration imported.", "Configuração importada.")
}

pub fn rule_exists() -> &'static str {
    t("This program already has a rule for that profile.", "Este programa já tem uma regra para esse perfil.")
}

// --- Tray menu & notifications -------------------------------------------------

pub fn tray_open() -> &'static str {
    t("Open PadMap", "Abrir PadMap")
}

pub fn tray_pause(paused: bool) -> &'static str {
    if paused {
        t("Resume mapping", "Retomar mapeamento")
    } else {
        t("Pause mapping", "Pausar mapeamento")
    }
}

pub fn tray_active_profile() -> &'static str {
    t("Active profile", "Perfil ativo")
}

pub fn tray_about() -> &'static str {
    t("About", "Sobre")
}

pub fn tray_quit() -> &'static str {
    t("Quit", "Sair")
}

/// Tray tooltip: "PadMap · Mapping active · profile Default".
pub fn tray_tooltip(paused: bool, profile: Option<&str>) -> String {
    let state = if paused { t("Paused", "Pausado") } else { t("Mapping active", "Mapeamento ativo") };
    match profile {
        Some(p) if !paused => format!("PadMap · {state} · {} {p}", t("profile", "perfil")),
        _ => format!("PadMap · {state}"),
    }
}

pub fn notify_connected() -> &'static str {
    t("Controller connected", "Controle conectado")
}

pub fn notify_disconnected() -> &'static str {
    t("Controller disconnected", "Controle desconectado")
}

pub fn notify_blocked_title() -> &'static str {
    t("Keys blocked by Windows", "Teclas bloqueadas pelo Windows")
}

pub fn notify_blocked(exe: &str, elevated: bool) -> String {
    if elevated {
        match current() {
            Lang::En => format!(
                "{exe} runs as administrator, so Windows does not let PadMap send keys to it. Start {exe} without administrator rights, or run PadMap as administrator."
            ),
            Lang::PtBr => format!(
                "O {exe} está rodando como administrador, então o Windows não deixa o PadMap enviar teclas para ele. Abra o {exe} sem administrador ou rode o PadMap como administrador."
            ),
        }
    } else {
        match current() {
            Lang::En => format!("Windows rejected the keys PadMap sent to {exe}."),
            Lang::PtBr => format!("O Windows recusou as teclas que o PadMap enviou para {exe}."),
        }
    }
}

pub fn notify_config_recovered_title() -> &'static str {
    t("Configuration reset", "Configuração restaurada")
}

pub fn notify_config_recovered(backup: &str) -> String {
    format!(
        "{} {backup}",
        t(
            "The configuration file was damaged and defaults were loaded. The old file was kept as",
            "O arquivo de configuração estava corrompido e os valores padrão foram carregados. O arquivo antigo foi guardado como",
        )
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plurals_and_labels() {
        set_current(Lang::PtBr);
        assert_eq!(input_counts(1, 6), "1 botão · 6 eixos");
        assert_eq!(button_label(false, "", "", 0), "Botão 1");
        assert_eq!(button_label(true, "045E", "0B12", 12), "A");
        assert_eq!(button_label(false, "054C", "0CE6", 0), "Quadrado");
        assert_eq!(button_label(false, "054C", "0CE6", 8), "Create");
        assert_eq!(button_label(false, "054C", "09CC", 8), "Share");
        assert_eq!(button_label(false, "054C", "0CE6", 15), "Botão 16");
        assert_eq!(button_short(false, "054C", "0CE6", 3), "Δ");
        assert_eq!(axis_label(false, DeviceKind::Gamepad, "054C", (1 << 16) | 3), "Gatilho esq. (L2)");
        assert!(is_sony_trigger("054c", (1 << 16) | 4));
        assert!(!is_sony_trigger("054C", (1 << 16) | 5));
        assert_eq!(axis_order("054C", 6), [0, 1, 2, 5, 3, 4]);
        assert_eq!(axis_order("346E", 8), (0..8).collect::<Vec<_>>());
        assert_eq!(key_label("Space"), "Espaço");
        assert_eq!(key_label("Num5"), "Num 5");
        assert_eq!(key_label("NumLock"), "Num Lock");
        assert_eq!(axis_label(false, DeviceKind::Wheel, "346E", (1 << 16) | 5), "Freio");
        assert_eq!(axis_label(false, DeviceKind::Wheel, "346E", (1 << 16) | 1), "Eixo 2");
        assert_eq!(axis_label(false, DeviceKind::Wheel, "046D", (1 << 16) | 1), "Acelerador");
        set_current(Lang::En);
        assert_eq!(input_counts(14, 1), "14 buttons · 1 axis");
        assert_eq!(key_label("Space"), "Space");
        assert_eq!(status_line(2, Some("Default")), "2 controllers · profile Default");
    }

    #[test]
    fn portuguese_variants_map_to_pt_br() {
        assert_eq!(from_langid(0x0416), Lang::PtBr); // pt-BR
        assert_eq!(from_langid(0x0816), Lang::PtBr); // pt-PT
        assert_eq!(from_langid(0x0409), Lang::En); // en-US
        assert_eq!(from_langid(0x0C0A), Lang::En); // es-ES
    }
}
