use std::path::Path;

use library::config::{Field, field_for_error};
use library::platform;
use protocol::REPLAY_SECONDS;
use windows_reactor::*;

use super::super::shell::{Message, Shell, title};
use super::rows::{beside, caption, card, error, row, switch, text};
use super::{Draft, Edit, Event, Form, Problem, Settings, Work, saving, system};

const POWER_GLYPH: &str = "\u{E7E8}";
const SOUND_GLYPH: &str = "\u{E767}";
const MIC_GLYPH: &str = "\u{E720}";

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
    pub(super) autostart: Option<bool>,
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
                let seconds = form.replay_length.trim().parse();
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
                let (record, extra) = self.saved.as_ref().map_or((None, &[][..]), |config| {
                    (config.record_hotkey.as_deref(), &config.save_shortcuts[..])
                });
                if let Err(text) = protocol::validate_shortcuts(keys, record, extra) {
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

pub fn heading(step: Step) -> View {
    title(match step {
        Step::Welcome => "Set up Chroma",
        Step::Shortcuts => "Capture shortcuts",
        Step::Storage => "Your library",
    })
    .into()
}

pub fn rows(
    step: Step,
    settings: &Settings,
    form: &Form,
    context: &ViewContext<Shell>,
) -> Vec<View> {
    let description = match step {
        Step::Welcome => "Choose how Chroma runs in the tray. Changes apply when you finish setup.",
        Step::Shortcuts if form.screenshots_only => "Choose how to take screenshots.",
        Step::Shortcuts => "Choose how to save the last few moments or take a screenshot.",
        Step::Storage => {
            "Chroma uses the selected folder in place. Editing or deleting a recording changes the \
             original file."
        }
    };
    let description = text(description).margin(Thickness::new(0.0, 0.0, 0.0, 12.0));
    let mut rows = vec![description.into()];
    match step {
        Step::Welcome => rows.extend(welcome_rows(settings, form, context)),
        Step::Shortcuts => rows.extend(saving::shortcut_rows(settings, form, context)),
        Step::Storage => rows.extend(saving::storage_rows(settings, form, context)),
    }
    rows
}

fn welcome_rows(settings: &Settings, form: &Form, context: &ViewContext<Shell>) -> Vec<View> {
    let toggle = |icon, name: &str, description: &str, on, event: fn(bool) -> Event| {
        let change = context.callback(move |on| Message::Settings(event(on)));
        row(
            icon,
            name,
            description,
            None,
            switch(name, on, None, true, change),
        )
    };
    let autostart = settings.setup.as_ref().and_then(|setup| setup.autostart);
    let mut rows = vec![
        toggle(
            POWER_GLYPH,
            platform::STARTUP_LABEL,
            if form.screenshots_only {
                "Start screenshot shortcuts in the tray when you sign in."
            } else {
                "Start the replay recorder and screenshot shortcuts when you sign in."
            },
            autostart.unwrap_or_else(|| settings.autostart_on()),
            Event::SetupAutostart,
        ),
        system::screenshots_only_row(form, context),
    ];
    if !form.screenshots_only {
        rows.extend([
            saving::replay_row(settings, form, context),
            toggle(
                SOUND_GLYPH,
                "System audio",
                "Include playback from your computer.",
                form.system_audio,
                |on| Event::Edit(Edit::SystemAudio(on)),
            ),
            toggle(
                MIC_GLYPH,
                "Microphone",
                "Include your voice in saved clips.",
                form.mic,
                |on| Event::Edit(Edit::Mic(on)),
            ),
        ]);
    }
    rows
}

pub fn bar(step: Step, settings: &Settings, running: bool, context: &ViewContext<Shell>) -> View {
    let number = match step {
        Step::Welcome => 1,
        Step::Shortcuts => 2,
        Step::Storage => 3,
    };
    let mut lines: Vec<View> = vec![text(format!("Step {number} of 3")).into()];
    if let Some(problem) = &settings.problem {
        lines.push(
            error(&problem.text)
                .automation_live_setting(AutomationLiveSetting::Assertive)
                .into(),
        );
    }
    if step == Step::Storage {
        let consequence = settings.consequence(running);
        if !consequence.is_empty() {
            lines.push(caption(consequence).into());
        }
    }
    let back = if step == Step::Welcome {
        "Cancel"
    } else {
        "Back"
    };
    let forward = match step {
        Step::Storage if settings.applying => "Finishing…",
        Step::Storage => "Finish setup",
        _ => "Continue",
    };
    let buttons = beside(vec![
        Button::new()
            .content(back)
            .on_click(context.callback(|()| Message::Settings(Event::SetupBack)))
            .into(),
        Button::new()
            .element_ref(&settings.buttons.forward)
            .style(ButtonStyle::Accent)
            .content(forward)
            .on_click(context.callback(|()| Message::Settings(Event::SetupContinue)))
            .into(),
    ]);
    let bar = Grid::new()
        .columns([GridLength::STAR, GridLength::Auto])
        .column_spacing(24.0)
        .children((
            StackPanel::new()
                .vertical_alignment(VerticalAlignment::Center)
                .children(lines),
            buttons
                .grid_column(1)
                .vertical_alignment(VerticalAlignment::Center),
        ));
    card().content(bar).into()
}

#[cfg(test)]
mod tests {
    use protocol::Config;

    use super::super::{Section, ShortcutKey};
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
