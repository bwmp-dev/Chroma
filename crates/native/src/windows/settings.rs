use std::collections::BTreeMap;
use std::path::PathBuf;

use library::platform;
use windows_reactor::*;

use super::shell::{CAPTION_SIZE, Message, SECONDARY_OPACITY, Shell};

const POWER_GLYPH: &str = "\u{E7E8}";
const FOLDER_GLYPH: &str = "\u{E8B7}";

/// What an error is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Action {
    Startup,
    OpenFolder,
}

/// What the settings page shows. `Shell` owns it, so leaving the page loses no result.
#[derive(Default)]
pub struct Settings {
    /// `None` until read.
    autostart: Option<bool>,
    /// The position being saved, shown until the result is known.
    saving_autostart: Option<bool>,
    /// `None` until read.
    clips_dir: Option<Result<PathBuf, String>>,
    /// Raised each time the page opens, so replies to earlier reads are ignored.
    reads: u32,
    /// Whether startup was changed after the latest read began.
    autostart_changed: bool,
    /// The latest error of each action.
    errors: BTreeMap<Action, String>,
}

pub enum Event {
    /// `reads` when it was asked for, and whether it is on.
    AutostartLoaded(u32, bool),
    Toggle(bool),
    AutostartSaved(Result<(), String>),
    FolderLoaded(Result<PathBuf, String>),
    OpenFolder,
    FolderOpened(Result<(), String>),
    DismissError(Action),
}

/// What `Shell` must do in the background after an event.
#[derive(Debug, PartialEq)]
pub enum Work {
    SaveAutostart(bool),
    OpenFolder(PathBuf),
}

impl Settings {
    /// Starts a new read of the startup setting, returning the number its reply must carry.
    pub fn open(&mut self) -> u32 {
        self.autostart_changed = false;
        self.reads += 1;
        self.reads
    }

    pub fn handle(&mut self, event: Event) -> Option<Work> {
        match event {
            Event::AutostartLoaded(read, enabled) => {
                if read == self.reads && !self.autostart_changed {
                    self.autostart = Some(enabled);
                }
            }
            Event::Toggle(enabled) if !self.autostart_locked() => {
                self.saving_autostart = Some(enabled);
                return Some(Work::SaveAutostart(enabled));
            }
            Event::Toggle(_) => {}
            Event::AutostartSaved(result) => {
                self.autostart_changed = true;
                let saved = self.saving_autostart.take();
                if result.is_ok() {
                    self.autostart = saved;
                }
                self.finish(Action::Startup, result);
            }
            Event::FolderLoaded(folder) => self.clips_dir = Some(folder),
            Event::OpenFolder => {
                if let Some(Ok(folder)) = &self.clips_dir {
                    return Some(Work::OpenFolder(folder.clone()));
                }
            }
            Event::FolderOpened(result) => self.finish(Action::OpenFolder, result),
            Event::DismissError(action) => _ = self.errors.remove(&action),
        }
        None
    }

    fn finish(&mut self, action: Action, result: Result<(), String>) {
        let Err(e) = result else {
            self.errors.remove(&action);
            return;
        };
        let text = match action {
            Action::Startup => format!("Couldn't change startup: {e}"),
            Action::OpenFolder => format!("Couldn't open the clips folder: {e}"),
        };
        self.errors.insert(action, text);
    }

    pub fn errors(&self) -> impl Iterator<Item = (Action, &str)> {
        self.errors
            .iter()
            .map(|(action, error)| (*action, error.as_str()))
    }

    fn autostart_on(&self) -> bool {
        self.saving_autostart.or(self.autostart).unwrap_or(false)
    }

    fn autostart_locked(&self) -> bool {
        self.autostart.is_none() || self.saving_autostart.is_some()
    }

    fn folder_text(&self) -> String {
        match &self.clips_dir {
            None => "Loading…".into(),
            Some(Ok(folder)) => folder.display().to_string(),
            Some(Err(e)) => format!("Couldn't read the clips folder: {e}"),
        }
    }
}

pub fn page(settings: &Settings, context: &ViewContext<Shell>) -> View {
    let on = settings.autostart_on();
    let state = match settings.autostart {
        None => "Loading…",
        Some(_) if on => "On",
        Some(_) => "Off",
    };
    // Windows Settings shows the state before the switch; ToggleSwitch puts it after.
    let autostart = StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(12.0)
        .children((
            TextBlock::new()
                .text(state)
                .vertical_alignment(VerticalAlignment::Center),
            ToggleSwitch::new()
                .automation_name(platform::STARTUP_LABEL)
                .on_content("")
                .off_content("")
                .min_width(0.0)
                // The control keeps this gap before its own label even when that is empty.
                .margin(Thickness::new(0.0, 0.0, -12.0, 0.0))
                .is_on(on)
                .is_enabled(!settings.autostart_locked())
                .on_toggled(context.callback(|on| Message::Settings(Event::Toggle(on)))),
        ));
    let open_folder = Button::new()
        .content("Open folder")
        .is_enabled(matches!(settings.clips_dir, Some(Ok(_))))
        .on_click(context.callback(|()| Message::Settings(Event::OpenFolder)));
    StackPanel::new()
        .spacing(4.0)
        .children((
            setting_row(
                POWER_GLYPH,
                platform::STARTUP_LABEL,
                platform::STARTUP_HINT,
                autostart,
            ),
            setting_row(
                FOLDER_GLYPH,
                "Clips folder",
                &settings.folder_text(),
                open_folder,
            ),
        ))
        .into()
}

/// A full-width row laid out like the ones in Windows Settings.
fn setting_row(icon: &str, title: &str, description: &str, control: impl Into<View>) -> View {
    let text = StackPanel::new()
        .grid_column(1)
        .vertical_alignment(VerticalAlignment::Center)
        .children((
            TextBlock::new()
                .text(title)
                .text_wrapping(TextWrapping::Wrap),
            TextBlock::new()
                .text(description)
                .font_size(CAPTION_SIZE)
                .opacity(SECONDARY_OPACITY)
                .text_wrapping(TextWrapping::Wrap),
        ));
    Border::new()
        .background(ThemeBrush::CardBackground)
        .border_brush(ThemeBrush::CardStroke)
        .border_thickness(1.0)
        .corner_radius(4.0)
        .padding(Thickness::new(16.0, 12.0, 16.0, 12.0))
        .min_height(68.0)
        .content(
            Grid::new()
                .columns([GridLength::Pixel(42.0), GridLength::STAR, GridLength::Auto])
                .vertical_alignment(VerticalAlignment::Center)
                .children((
                    FontIcon::new()
                        .glyph(icon)
                        .font_size(20.0)
                        .horizontal_alignment(HorizontalAlignment::Left)
                        .vertical_alignment(VerticalAlignment::Center),
                    text,
                    Border::new()
                        .grid_column(2)
                        .margin(Thickness::new(24.0, 0.0, 0.0, 0.0))
                        .vertical_alignment(VerticalAlignment::Center)
                        .content(control),
                )),
        )
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loaded(autostart: bool) -> Settings {
        let mut settings = Settings::default();
        let read = settings.open();
        settings.handle(Event::AutostartLoaded(read, autostart));
        settings
    }

    fn errors(settings: &Settings) -> Vec<&str> {
        settings.errors().map(|(_, error)| error).collect()
    }

    #[test]
    fn one_action_keeps_the_error_of_another() {
        let mut settings = loaded(false);
        settings.handle(Event::Toggle(true));
        settings.handle(Event::AutostartSaved(Err("denied".into())));
        settings.handle(Event::FolderOpened(Ok(())));
        assert_eq!(errors(&settings), ["Couldn't change startup: denied"]);
        settings.handle(Event::FolderOpened(Err("missing".into())));
        assert_eq!(errors(&settings).len(), 2);
        settings.handle(Event::DismissError(Action::Startup));
        assert_eq!(
            errors(&settings),
            ["Couldn't open the clips folder: missing"]
        );
    }

    #[test]
    fn replies_from_older_reads_are_ignored() {
        let mut settings = Settings::default();
        let older = settings.open();
        let newer = settings.open();
        settings.handle(Event::AutostartLoaded(newer, true));
        settings.handle(Event::AutostartLoaded(older, false));
        assert!(settings.autostart_on());
    }

    #[test]
    fn a_read_from_before_a_change_is_ignored() {
        let mut settings = loaded(false);
        let read = settings.open();
        settings.handle(Event::Toggle(true));
        settings.handle(Event::AutostartSaved(Ok(())));
        settings.handle(Event::AutostartLoaded(read, false));
        assert!(settings.autostart_on());
    }

    // The settings page takes no part in these, so they hold whichever page is open.
    #[test]
    fn a_saved_switch_keeps_its_new_position() {
        let mut settings = loaded(false);
        assert!(!settings.autostart_on() && !settings.autostart_locked());
        assert_eq!(
            settings.handle(Event::Toggle(true)),
            Some(Work::SaveAutostart(true))
        );
        assert!(settings.autostart_on() && settings.autostart_locked());
        settings.handle(Event::AutostartSaved(Ok(())));
        assert!(settings.autostart_on() && !settings.autostart_locked());
    }

    #[test]
    fn a_failed_save_restores_the_switch() {
        for before in [false, true] {
            let mut settings = loaded(before);
            settings.handle(Event::Toggle(!before));
            settings.handle(Event::AutostartSaved(Err("denied".into())));
            assert_eq!(settings.autostart_on(), before);
            assert!(!settings.autostart_locked());
            assert_eq!(errors(&settings), ["Couldn't change startup: denied"]);
        }
    }

    #[test]
    fn the_switch_is_locked_until_loaded_and_while_saving() {
        let mut settings = Settings::default();
        assert!(settings.autostart_locked());
        assert_eq!(settings.handle(Event::Toggle(true)), None);

        let mut settings = loaded(false);
        settings.handle(Event::Toggle(true));
        assert_eq!(settings.handle(Event::Toggle(false)), None);
        assert!(settings.autostart_on());
    }

    #[test]
    fn an_error_is_kept_until_a_success_or_dismissal() {
        let failed = || {
            let mut settings = loaded(false);
            settings.handle(Event::Toggle(true));
            settings.handle(Event::AutostartSaved(Err("denied".into())));
            settings.handle(Event::Toggle(true));
            assert_eq!(errors(&settings).len(), 1);
            settings
        };
        let mut settings = failed();
        settings.handle(Event::AutostartSaved(Ok(())));
        assert!(errors(&settings).is_empty());
        let mut settings = failed();
        settings.handle(Event::DismissError(Action::Startup));
        assert!(errors(&settings).is_empty());
    }

    #[test]
    fn the_folder_opens_once_known() {
        let mut settings = Settings::default();
        assert_eq!(settings.folder_text(), "Loading…");
        assert_eq!(settings.handle(Event::OpenFolder), None);

        settings.handle(Event::FolderLoaded(Err("not JSON".into())));
        assert_eq!(
            settings.folder_text(),
            "Couldn't read the clips folder: not JSON"
        );
        assert_eq!(settings.handle(Event::OpenFolder), None);

        let folder = PathBuf::from("clips");
        settings.handle(Event::FolderLoaded(Ok(folder.clone())));
        assert_eq!(settings.folder_text(), "clips");
        assert_eq!(
            settings.handle(Event::OpenFolder),
            Some(Work::OpenFolder(folder))
        );
        settings.handle(Event::FolderOpened(Err("missing".into())));
        assert_eq!(
            errors(&settings),
            ["Couldn't open the clips folder: missing"]
        );
    }
}
