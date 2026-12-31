//! "Automatic profiles" card and the foreground-program watcher.

use super::{with_state, AppWindow, AutoRuleRow, SetUi, State};
use crate::config::AutoRule;
use crate::engine::Command;
use crate::{i18n, profiles};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::collections::BTreeSet;
use std::time::Duration;

impl State {
    pub(super) fn auto_wire(w: &AppWindow) {
        let g = w.global::<SetUi>();
        g.on_set_auto_enabled(|on| {
            with_state(|st| {
                st.config.settings.auto_profile_switch = on;
                st.commit();
            });
        });
        g.on_add_rule(|| {
            with_state(State::add_rule);
        });
        g.on_remove_rule(|i| {
            with_state(|st| {
                if let Some(i) = usize::try_from(i).ok().filter(|i| *i < st.config.auto_rules.len()) {
                    st.config.auto_rules.remove(i);
                    st.commit();
                }
            });
        });
        g.on_pick_program(|i| {
            with_state(|st| {
                if let (Some(name), Some(w)) = (usize::try_from(i).ok().and_then(|i| st.open_programs.get(i)), &st.window) {
                    w.global::<SetUi>().set_new_process(name.as_str().into());
                }
            });
        });
    }

    /// Distinct profile names across all controllers (rules match profiles by name).
    fn all_profile_names(&self) -> Vec<String> {
        let names: BTreeSet<&str> =
            self.config.devices.iter().flat_map(|d| d.profiles.iter().map(|p| p.name.as_str())).collect();
        names.into_iter().map(str::to_owned).collect()
    }

    /// Refreshes the "open programs" list (when the Settings screen opens).
    pub(super) fn refresh_open_programs(&mut self) {
        self.open_programs = profiles::open_programs();
        if let Some(w) = &self.window {
            let g = w.global::<SetUi>();
            let list: Vec<SharedString> = self.open_programs.iter().map(|s| s.as_str().into()).collect();
            g.set_open_programs(ModelRc::new(VecModel::from(list)));
            g.set_picked_program(-1);
        }
    }

    fn add_rule(&mut self) {
        let Some(w) = &self.window else { return };
        let g = w.global::<SetUi>();
        let process = profiles::normalize_process(&g.get_new_process());
        let names = self.all_profile_names();
        let Some(profile_name) = usize::try_from(g.get_new_profile()).ok().and_then(|i| names.get(i)).cloned() else {
            return;
        };
        if process.is_empty() {
            return;
        }
        let exists = self
            .config
            .auto_rules
            .iter()
            .any(|r| r.process.eq_ignore_ascii_case(&process) && r.profile_name == profile_name);
        if exists {
            self.rule_error = i18n::rule_exists().to_owned();
            return self.settings_sync();
        }
        self.rule_error.clear();
        self.config.auto_rules.push(AutoRule { process, profile_name });
        g.set_new_process(SharedString::new());
        g.set_new_profile(-1);
        g.set_picked_program(-1);
        self.commit();
    }

    /// Starts or stops the foreground watcher according to the settings and rules.
    pub(super) fn auto_restart(&mut self) {
        let wanted = self.config.settings.auto_profile_switch && !self.config.auto_rules.is_empty();
        if wanted {
            if self.auto_timer.is_none() {
                let timer = slint::Timer::default();
                timer.start(slint::TimerMode::Repeated, Duration::from_millis(profiles::POLL_MS), || {
                    with_state(State::auto_tick);
                });
                self.auto_timer = Some(timer);
            }
            self.auto_tick();
        } else {
            self.auto_timer = None;
            if self.auto_applied.take().is_some() {
                self.engine.send(Command::SetAutoProfile(None));
            }
        }
    }

    fn auto_tick(&mut self) {
        // Looking at PadMap itself (say, its input monitor in the middle of a race) keeps the
        // rule of the program you came from, instead of switching profiles back and forth.
        let exe = if crate::win::foreground_is_ours() {
            self.last_external.and_then(profiles::window_exe)
        } else {
            profiles::foreground_exe()
        };
        let wanted = exe.and_then(|exe| profiles::match_rule(&self.config.auto_rules, &exe).map(str::to_owned));
        if wanted != self.auto_applied {
            self.auto_applied = wanted.clone();
            self.engine.send(Command::SetAutoProfile(wanted));
        }
    }

    pub(super) fn auto_sync(&self, g: &SetUi) {
        g.set_auto_enabled(self.config.settings.auto_profile_switch);
        let rules: Vec<AutoRuleRow> = self
            .config
            .auto_rules
            .iter()
            .map(|r| AutoRuleRow { process: r.process.as_str().into(), profile: r.profile_name.as_str().into() })
            .collect();
        g.set_rules(ModelRc::new(VecModel::from(rules)));
        let names: Vec<SharedString> = self.all_profile_names().into_iter().map(Into::into).collect();
        g.set_profile_names(ModelRc::new(VecModel::from(names)));
        g.set_rule_error(self.rule_error.as_str().into());
    }
}
