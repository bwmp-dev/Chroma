use std::mem;
use std::path::PathBuf;

use gtk::gio;
use gtk::prelude::*;
use library::recorder::{self, Capture, RecorderState};
use protocol::{HeardPhrase, Mode, SourceChoice, Status};

use super::source::{SourceButton, SourceMenu};

const SCREENSHOT_ICON: &str = "camera-photo-symbolic";

/// The recorder commands to offer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Commands {
    pub start: bool,
    /// Whether a clip can be saved now. `None` if the recorder never saves clips.
    pub save: Option<bool>,
    pub captures: Vec<Capture>,
}

impl Commands {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

pub struct Recorder {
    state: RecorderState,
    /// Raised when the recorder is started or its source changed, so a status asked for earlier is
    /// ignored.
    starts: u32,
    saving_clip: bool,
}

impl Default for Recorder {
    fn default() -> Self {
        Self {
            state: RecorderState::Connecting,
            starts: 0,
            saving_clip: false,
        }
    }
}

impl Recorder {
    /// What to pass to `apply` with a status asked for now.
    pub fn starts(&self) -> u32 {
        self.starts
    }

    pub fn starting(&mut self) {
        self.state = RecorderState::Connecting;
        self.starts += 1;
    }

    pub fn set_choice(&mut self, choice: SourceChoice) {
        if let RecorderState::Running(status) = &mut self.state {
            status.choice = choice;
            self.starts += 1;
        }
    }

    /// Returns whether it saved a new clip.
    pub fn apply(&mut self, starts: u32, state: RecorderState) -> bool {
        if starts != self.starts {
            return false;
        }
        let last_clip = self.last_clip().cloned();
        self.state = state;
        self.last_clip().is_some() && self.last_clip() != last_clip.as_ref()
    }

    /// Returns whether to save a clip, which is one at a time.
    pub fn save_clip(&mut self) -> bool {
        !mem::replace(&mut self.saving_clip, true)
    }

    pub fn clip_saved(&mut self) {
        self.saving_clip = false;
    }

    pub fn commands(&self) -> Commands {
        let RecorderState::Running(status) = &self.state else {
            return Commands {
                start: matches!(self.state, RecorderState::NotRunning),
                ..Commands::default()
            };
        };
        let capabilities = &status.capabilities;
        Commands {
            start: false,
            save: capabilities
                .replay
                .then_some(status.recording && !self.saving_clip),
            captures: recorder::captures(&capabilities.screenshot_modes).collect(),
        }
    }

    /// Why nothing is recorded, if that is a fault.
    pub fn problem(&self) -> Option<String> {
        match &self.state {
            RecorderState::Unreachable(e) => Some(format!("Recorder unreachable: {e}")),
            RecorderState::Running(status) => {
                let error = status.error.as_ref()?;
                Some(format!("Recording stopped: {error}"))
            }
            RecorderState::Connecting | RecorderState::NotRunning => None,
        }
    }

    /// Whether the running recorder can save clips.
    pub fn replay(&self) -> Option<bool> {
        Some(self.status()?.capabilities.replay)
    }

    fn status(&self) -> Option<&Status> {
        match &self.state {
            RecorderState::Running(status) => Some(status),
            _ => None,
        }
    }

    /// What is recorded for clips, if the recorder saves any.
    pub fn choice(&self) -> Option<&SourceChoice> {
        let status = self.status()?;
        status.capabilities.replay.then_some(&status.choice)
    }

    pub fn is_running(&self) -> bool {
        self.status().is_some()
    }

    /// The last thing heard while listening for phrases.
    pub fn heard(&self) -> Option<&HeardPhrase> {
        self.status()?.last_heard.as_ref()
    }

    fn last_clip(&self) -> Option<&PathBuf> {
        self.status()?.last_clip.as_ref()
    }
}

/// The capture's name capitalized as GNOME menus are.
pub fn capture_label(capture: Capture) -> &'static str {
    match capture.mode {
        _ if capture.save => "Save Screenshot as PNG…",
        Mode::Region if capture.delay_seconds > 0 => "Capture Region in 5 Seconds",
        Mode::Region => "Capture Region",
        Mode::LastRegion => "Capture Last Region",
        Mode::FullScreen => "Capture Full Screen",
        Mode::Controls => "Select Window or Control",
        Mode::Active => "Capture Active Window",
    }
}

pub struct CommandButtons {
    pub start: gtk::Button,
    pub save: gtk::Button,
    pub source: SourceButton,
    pub screenshot: gtk::MenuButton,
    /// Names the screenshot button where it is the only one.
    screenshot_label: Option<adw::ButtonContent>,
}

impl CommandButtons {
    pub fn new(captures: &gio::Menu, sources: &gio::Menu) -> Self {
        let button = |label, action| {
            gtk::Button::builder()
                .label(label)
                .action_name(action)
                .css_classes(["suggested-action"])
                .build()
        };
        Self {
            start: button("Start Recorder", "win.start-recorder"),
            save: button("Save Clip", "win.save-clip"),
            source: SourceButton::new(sources),
            screenshot: gtk::MenuButton::builder()
                .icon_name(SCREENSHOT_ICON)
                .always_show_arrow(true)
                .tooltip_text("Take Screenshot")
                .menu_model(captures)
                .build(),
            screenshot_label: None,
        }
    }

    /// Lets the buttons fill the row they are in.
    pub fn fill_row(&mut self) {
        let content = adw::ButtonContent::builder()
            .icon_name(SCREENSHOT_ICON)
            .build();
        self.screenshot.set_child(Some(&content));
        self.screenshot_label = Some(content);
        for button in [
            self.start.upcast_ref::<gtk::Widget>(),
            self.save.upcast_ref(),
            self.source.button.upcast_ref(),
            self.screenshot.upcast_ref(),
        ] {
            button.set_hexpand(true);
        }
    }

    pub fn show(&self, commands: &Commands, source: Option<&SourceMenu>, here: bool) {
        self.start.set_visible(here && commands.start);
        self.save.set_visible(here && commands.save.is_some());
        self.source.show(source.filter(|_| here));
        if let Some(content) = &self.screenshot_label {
            let alone = commands.save.is_none();
            content.set_label(if alone { "Screenshot" } else { "" });
            self.screenshot.set_hexpand(alone);
        }
        self.screenshot
            .set_visible(here && !commands.captures.is_empty());
    }
}

#[cfg(test)]
mod tests {
    use protocol::Capabilities;

    use super::*;

    fn status(recording: bool, replay: bool, screenshot_modes: Vec<Mode>) -> Status {
        Status {
            recording,
            capabilities: Capabilities {
                replay,
                screenshot_modes,
                ..Capabilities::default()
            },
            ..Status::default()
        }
    }

    fn running(status: Status) -> Recorder {
        let mut recorder = Recorder::default();
        recorder.apply(0, RecorderState::Running(Box::new(status)));
        recorder
    }

    #[test]
    fn a_status_from_before_the_recorder_started_is_ignored() {
        let mut recorder = Recorder::default();
        let before = recorder.starts();
        recorder.apply(before, RecorderState::NotRunning);
        assert!(recorder.commands().start);
        recorder.starting();
        recorder.apply(before, RecorderState::NotRunning);
        assert!(recorder.commands().is_empty());
        recorder.apply(recorder.starts(), RecorderState::NotRunning);
        assert!(recorder.commands().start);
    }

    #[test]
    fn a_status_from_before_the_source_changed_is_ignored() {
        let mut recorder = running(status(true, true, Vec::new()));
        let before = recorder.starts();
        recorder.set_choice(SourceChoice::Monitor);
        let state = || RecorderState::Running(Box::new(status(true, true, Vec::new())));
        recorder.apply(before, state());
        assert_eq!(recorder.choice(), Some(&SourceChoice::Monitor));
        recorder.apply(recorder.starts(), state());
        assert_eq!(recorder.choice(), Some(&SourceChoice::Auto));
        let screenshots = running(status(false, false, Vec::new()));
        assert_eq!(screenshots.choice(), None);
    }

    #[test]
    fn only_a_new_clip_calls_for_a_scan() {
        let state = |clip: Option<&str>| {
            RecorderState::Running(Box::new(Status {
                last_clip: clip.map(PathBuf::from),
                ..Status::default()
            }))
        };
        let mut recorder = Recorder::default();
        assert!(!recorder.apply(0, state(None)));
        assert!(recorder.apply(0, state(Some("a.mp4"))));
        assert!(!recorder.apply(0, state(Some("a.mp4"))));
        assert!(!recorder.apply(1, state(Some("b.mp4"))));
        assert!(recorder.apply(0, state(Some("b.mp4"))));
        assert!(!recorder.apply(0, RecorderState::NotRunning));
    }

    #[test]
    fn commands_follow_what_the_recorder_supports() {
        assert!(Recorder::default().commands().is_empty());

        let commands = running(status(true, true, vec![Mode::Region])).commands();
        assert!(!commands.start);
        assert_eq!(commands.save, Some(true));
        assert_eq!(
            commands
                .captures
                .iter()
                .map(|c| capture_label(*c))
                .collect::<Vec<_>>(),
            [
                "Capture Region",
                "Capture Region in 5 Seconds",
                "Save Screenshot as PNG…",
            ]
        );

        let paused = running(status(false, true, Vec::new())).commands();
        assert_eq!(paused.save, Some(false));
        assert!(paused.captures.is_empty());

        let screenshots = running(status(false, false, vec![Mode::Active]));
        assert_eq!(screenshots.commands().save, None);
        assert_eq!(screenshots.commands().captures.len(), 1);
        assert_eq!(screenshots.replay(), Some(false));
        assert_eq!(Recorder::default().replay(), None);
    }

    #[test]
    fn one_clip_is_saved_at_a_time() {
        let mut recorder = running(status(true, true, Vec::new()));
        assert!(recorder.save_clip());
        assert!(!recorder.save_clip());
        assert_eq!(recorder.commands().save, Some(false));
        recorder.clip_saved();
        assert_eq!(recorder.commands().save, Some(true));
        assert!(recorder.save_clip());
    }

    #[test]
    fn a_fault_is_named_until_it_is_over() {
        let mut recorder = running(Status {
            error: Some("no encoder".into()),
            ..Status::default()
        });
        assert_eq!(
            recorder.problem().as_deref(),
            Some("Recording stopped: no encoder")
        );
        recorder.apply(0, RecorderState::Unreachable("timed out".into()));
        assert_eq!(
            recorder.problem().as_deref(),
            Some("Recorder unreachable: timed out")
        );
        assert!(recorder.commands().is_empty());
        recorder.apply(0, RecorderState::NotRunning);
        assert_eq!(recorder.problem(), None);
    }

    #[test]
    fn every_capture_has_a_label() {
        let all = [
            Mode::Region,
            Mode::Controls,
            Mode::Active,
            Mode::LastRegion,
            Mode::FullScreen,
        ];
        let labels = recorder::captures(&all).map(capture_label);
        assert_eq!(
            labels.collect::<Vec<_>>(),
            [
                "Capture Region",
                "Capture Region in 5 Seconds",
                "Capture Last Region",
                "Capture Full Screen",
                "Select Window or Control",
                "Capture Active Window",
                "Save Screenshot as PNG…",
            ]
        );
    }
}
