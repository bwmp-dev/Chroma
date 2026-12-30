use std::path::Path;

use library::config::{Field, field_for_error};
use protocol::REPLAY_SECONDS;

use super::{Draft, Edit, Problem, Settings, Work};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Step {
    #[default]
    Welcome,
    Shortcuts,
    Storage,
}

/// The first run, which can also be opened again. Its changes wait until it is finished.
#[derive(Default)]
pub struct Setup {
    step: Step,
    /// Whether to start with Windows, if the user changed it.
    pub autostart: Option<bool>,
    first_run: bool,
}

impl Setup {
    /// What the first run turns on by itself, so discarding it loses nothing of the user's.
    pub(super) fn suggestion(&self) -> Option<Edit> {
        self.first_run.then_some(Edit::KeepScreenshots(true))
    }
}

pub fn is_first_run(config: &Path) -> bool {
    !config.exists()
}

impl Settings {
    pub(super) fn open_setup(&mut self) {
        if self.setup.is_none() && !self.has_pending() && self.saving.is_empty() {
            self.problem = None;
            self.setup = Some(Setup::default());
        }
    }

    pub(super) fn open_first_setup(&mut self) {
        let setup = Setup {
            first_run: true,
            ..Setup::default()
        };
        // The settings aren't read yet.
        let suggestion = setup.suggestion().map(|edit| Draft { edit, send: false });
        self.drafts.extend(suggestion);
        self.setup = Some(setup);
    }

    pub fn setup_step(&self) -> Option<Step> {
        self.setup.as_ref().map(|setup| setup.step)
    }

    pub(super) fn back_in_setup(&mut self) -> Vec<Work> {
        let Some(setup) = &mut self.setup else {
            return Vec::new();
        };
        if self.applying || self.browsing {
            return Vec::new();
        }
        self.problem = None;
        self.recording = None;
        setup.step = match setup.step {
            Step::Storage => Step::Shortcuts,
            Step::Shortcuts => Step::Welcome,
            Step::Welcome => {
                self.leave();
                return self.after_setup();
            }
        };
        Vec::new()
    }

    pub(super) fn continue_setup(&mut self) -> Vec<Work> {
        let (Some(step), Some(form)) = (self.setup_step(), self.form()) else {
            return Vec::new();
        };
        if self.applying || self.browsing {
            return Vec::new();
        }
        self.problem = None;
        self.recording = None;
        let next = match step {
            Step::Welcome => {
                let seconds = form.replay_length.trim().parse::<u32>();
                if form.screenshots_only {
                    // The hidden box can't be corrected.
                    self.drafts
                        .retain(|draft| !matches!(draft.edit, Edit::ReplayLength(_)));
                } else if !seconds.is_ok_and(|seconds| REPLAY_SECONDS.contains(&seconds)) {
                    let text = format!(
                        "Enter a replay length between {} and {} seconds.",
                        REPLAY_SECONDS.start(),
                        REPLAY_SECONDS.end()
                    );
                    let field = Some(Field::ReplayLength);
                    self.problem = Some(Problem { field, text });
                    return Vec::new();
                }
                Step::Shortcuts
            }
            Step::Shortcuts => {
                let keys = form.shortcuts.each_ref().map(|text| text.trim());
                let (optional, extra) =
                    self.saved.as_ref().map_or_else(Default::default, |config| {
                        (config.optional_hotkeys(), &config.save_shortcuts[..])
                    });
                if let Err(text) = protocol::validate_shortcuts(keys, optional, extra) {
                    let field = field_for_error(&text);
                    self.problem = Some(Problem { field, text });
                    return Vec::new();
                }
                Step::Storage
            }
            Step::Storage => return self.finish_setup(),
        };
        self.setup.as_mut().expect("setup is open").step = next;
        Vec::new()
    }

    fn finish_setup(&mut self) -> Vec<Work> {
        self.drafts.iter_mut().for_each(|draft| draft.send = true);
        let mut work = self.save();
        if work.is_empty() {
            // The settings file is still needed, or setup would open again.
            self.config_reads += 1;
            work.push(Work::Save(Vec::new()));
        }
        self.applying = true;
        work
    }

    pub(super) fn setup_saved(&mut self) -> Vec<Work> {
        // Something was changed while the rest was being saved, which needs another "Finish setup".
        if !self.drafts.is_empty() {
            return Vec::new();
        }
        let Some(setup) = self.setup.take() else {
            return Vec::new();
        };
        let mut work = self.after_setup();
        let changed = setup.autostart.filter(|on| self.autostart != Some(*on));
        if let Some(on) = changed {
            self.saving_autostart = Some(on);
            work.push(Work::SaveAutostart(on));
        }
        work
    }

    /// Returns to the section it was opened from, or leaves the settings after the first run.
    fn after_setup(&self) -> Vec<Work> {
        match self.section {
            Some(_) => Vec::new(),
            None => vec![Work::ShowLibrary],
        }
    }
}

#[cfg(test)]
mod tests {
    use protocol::Config;

    use super::super::{Event, Form, Section, ShortcutKey};
    use super::*;

    fn opened(section: Option<Section>) -> Settings {
        let mut settings = Settings::default();
        settings.handle(Event::Open);
        settings.handle(Event::AutostartLoaded(settings.autostart_reads, false));
        if let Some(section) = section {
            settings.handle(Event::Show(section));
        }
        let config = Box::new(Config::default());
        settings.handle(Event::ConfigLoaded(settings.config_reads, Ok(config)));
        settings.handle(Event::Checked(Ok(Vec::new())));
        settings.handle(Event::OpenSetup);
        assert_eq!(settings.setup_step(), Some(Step::Welcome));
        settings
    }

    fn edit(settings: &mut Settings, edit: Edit) {
        assert!(settings.handle(Event::Edit(edit)).is_empty());
    }

    fn advance(settings: &mut Settings) {
        assert!(settings.handle(Event::SetupContinue).is_empty());
    }

    #[test]
    fn cancelling_setup_saves_nothing() {
        let mut settings = opened(None);
        settings.handle(Event::SetupAutostart(true));
        edit(&mut settings, Edit::Mic(true));
        advance(&mut settings);
        settings.handle(Event::Record(ShortcutKey::Main(1)));
        assert!(
            settings
                .handle(Event::Recorded(Some("F8".into())))
                .is_empty()
        );
        advance(&mut settings);
        // These are saved at once outside of setup.
        edit(&mut settings, Edit::Notify(false));
        settings.handle(Event::Browse);
        assert!(settings.handle(Event::SetupBack).is_empty());
        assert_eq!(settings.setup_step(), Some(Step::Storage));
        let chosen = Event::Browsed(Some("elsewhere".into()));
        assert!(settings.handle(chosen).is_empty());
        assert!(settings.has_pending());

        settings.handle(Event::SetupBack);
        settings.handle(Event::SetupBack);
        assert_eq!(settings.handle(Event::SetupBack), [Work::ShowLibrary]);
        assert_eq!(settings.setup_step(), None);
        assert!(!settings.has_pending() && settings.drafts.is_empty());
    }

    #[test]
    fn the_first_run_suggests_keeping_screenshots() {
        let first_run = || {
            let mut settings = Settings::default();
            settings.handle(Event::Open);
            settings.handle(Event::FirstRun);
            let config = Box::new(Config::default());
            settings.handle(Event::ConfigLoaded(settings.config_reads, Ok(config)));
            assert!(settings.form().unwrap().keep_screenshots);
            assert!(!settings.has_pending());
            settings
        };
        let mut settings = first_run();
        advance(&mut settings);
        advance(&mut settings);
        let edits = vec![Edit::KeepScreenshots(true)];
        assert_eq!(settings.handle(Event::SetupContinue), [Work::Save(edits)]);

        let mut settings = first_run();
        edit(&mut settings, Edit::KeepScreenshots(false));
        assert!(!settings.form().unwrap().keep_screenshots);

        let mut settings = first_run();
        edit(&mut settings, Edit::Mic(true));
        assert!(settings.has_pending());
        settings.handle(Event::SetupBack);
        assert!(settings.drafts.is_empty());

        assert!(!opened(None).form().unwrap().keep_screenshots);
    }

    #[test]
    fn setup_does_not_open_when_settings_exist() {
        let folder = tempfile::tempdir().unwrap();
        let config = folder.path().join("config.json");
        assert!(is_first_run(&config));
        std::fs::write(&config, "damaged").unwrap();
        assert!(!is_first_run(&config));
    }

    #[test]
    fn a_replay_length_outside_5_to_600_stays_on_its_step() {
        let mut settings = opened(None);
        for length in ["4", "601", "", "ten"] {
            edit(&mut settings, Edit::ReplayLength(length.into()));
            advance(&mut settings);
            assert_eq!(settings.setup_step(), Some(Step::Welcome));
            assert!(settings.problem(Field::ReplayLength).is_some(), "{length}");
        }
        for length in ["5", "600"] {
            edit(&mut settings, Edit::ReplayLength(length.into()));
            advance(&mut settings);
            assert_eq!(settings.setup_step(), Some(Step::Shortcuts), "{length}");
            settings.handle(Event::SetupBack);
        }
        edit(&mut settings, Edit::ReplayLength("4".into()));
        edit(&mut settings, Edit::ScreenshotsOnly(true));
        advance(&mut settings);
        assert_eq!(settings.setup_step(), Some(Step::Shortcuts));
        let form = settings.form().unwrap();
        assert_eq!(
            form.replay_length,
            Form::from(&Config::default()).replay_length
        );
    }

    #[test]
    fn a_shortcut_used_twice_stays_on_its_step() {
        let mut settings = opened(None);
        advance(&mut settings);
        let taken = settings.form().unwrap().shortcuts[1].clone();
        edit(&mut settings, Edit::Shortcut(2, taken));
        advance(&mut settings);
        assert_eq!(settings.setup_step(), Some(Step::Shortcuts));
        assert!(settings.problem(Field::Shortcut(2)).is_some());
    }

    #[test]
    fn a_shortcut_that_also_records_or_saves_stays_on_its_step() {
        let mut settings = opened(None);
        let saved = settings.saved.as_mut().unwrap();
        saved.record_hotkey = Some("F7".into());
        saved.save_shortcuts = vec![protocol::SaveShortcut {
            hotkey: "F8".into(),
            seconds: None,
        }];
        advance(&mut settings);
        for taken in ["F7", "F8"] {
            edit(&mut settings, Edit::Shortcut(1, taken.into()));
            advance(&mut settings);
            assert_eq!(settings.setup_step(), Some(Step::Shortcuts), "{taken}");
        }
        edit(&mut settings, Edit::Shortcut(1, "F9".into()));
        advance(&mut settings);
        assert_eq!(settings.setup_step(), Some(Step::Storage));
    }

    #[test]
    fn finishing_saves_everything_once_even_without_changes() {
        let mut settings = opened(None);
        advance(&mut settings);
        advance(&mut settings);
        assert_eq!(
            settings.handle(Event::SetupContinue),
            [Work::Save(Vec::new())]
        );
        assert!(settings.handle(Event::SetupContinue).is_empty());
        let work = settings.handle(Event::Saved(Ok(Box::default())));
        assert!(work.contains(&Work::ShowLibrary));

        let mut settings = opened(Some(Section::Saving));
        settings.handle(Event::SetupAutostart(true));
        edit(&mut settings, Edit::Mic(true));
        advance(&mut settings);
        advance(&mut settings);
        edit(&mut settings, Edit::Notify(false));
        let edits = vec![Edit::Mic(true), Edit::Notify(false)];
        assert_eq!(settings.handle(Event::SetupContinue), [Work::Save(edits)]);
        let work = settings.handle(Event::Saved(Ok(Box::default())));
        assert!(work.contains(&Work::SaveAutostart(true)));
        assert!(!work.contains(&Work::ShowLibrary));
        assert_eq!(settings.section(), Some(Section::Saving));
        assert_eq!(settings.setup_step(), None);
    }

    #[test]
    fn a_change_while_finishing_keeps_setup_open() {
        for first in [None, Some(Edit::Mic(true))] {
            let mut settings = opened(None);
            if let Some(first) = first {
                edit(&mut settings, first);
            }
            advance(&mut settings);
            advance(&mut settings);
            settings.handle(Event::SetupContinue);
            edit(&mut settings, Edit::Notify(false));
            assert!(settings.handle(Event::SetupContinue).is_empty());

            let work = settings.handle(Event::Saved(Ok(Box::default())));
            assert!(!work.contains(&Work::ShowLibrary));
            assert_eq!(settings.setup_step(), Some(Step::Storage));
            assert_eq!(
                settings.handle(Event::SetupContinue),
                [Work::Save(vec![Edit::Notify(false)])]
            );
        }
    }

    #[test]
    fn a_refused_save_keeps_setup_and_its_changes() {
        let mut settings = opened(None);
        edit(&mut settings, Edit::Mic(true));
        advance(&mut settings);
        advance(&mut settings);
        settings.handle(Event::SetupContinue);
        settings.handle(Event::Saved(Err("The disk is full".into())));
        assert_eq!(settings.setup_step(), Some(Step::Storage));
        assert!(settings.form().unwrap().mic && settings.has_pending());
        assert_eq!(settings.problem.as_ref().unwrap().text, "The disk is full");
        assert_eq!(settings.handle(Event::SetupContinue).len(), 1);
    }
}
