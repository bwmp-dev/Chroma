use std::path::PathBuf;

use adw::prelude::*;

/// What the settings page shows. The window owns it, so leaving the page loses no result.
#[derive(Default)]
pub struct Settings {
    /// `None` until read.
    autostart: Option<bool>,
    /// The position being saved, shown until the result is known.
    saving_autostart: Option<bool>,
    /// Raised each time the page opens, so replies to earlier reads are ignored.
    reads: u32,
    /// Whether startup was changed after the latest read began.
    autostart_changed: bool,
    /// `None` until read.
    clips_dir: Option<Result<PathBuf, String>>,
}

impl Settings {
    /// Starts a new read of the startup setting, returning the number its reply must carry.
    pub fn open(&mut self) -> u32 {
        self.autostart_changed = false;
        self.reads += 1;
        self.reads
    }

    pub fn autostart_loaded(&mut self, read: u32, enabled: bool) {
        if read == self.reads && !self.autostart_changed {
            self.autostart = Some(enabled);
        }
    }

    /// Returns whether to save the new position.
    pub fn toggle_autostart(&mut self, enabled: bool) -> bool {
        if self.autostart.is_none() || self.saving_autostart.is_some() {
            return false;
        }
        self.saving_autostart = Some(enabled);
        true
    }

    pub fn autostart_saved(&mut self, saved: bool) {
        self.autostart_changed = true;
        let position = self.saving_autostart.take();
        if saved {
            self.autostart = position;
        }
    }

    pub fn autostart_on(&self) -> bool {
        self.saving_autostart.or(self.autostart).unwrap_or(false)
    }

    pub fn autostart_known(&self) -> bool {
        self.autostart.is_some()
    }

    pub fn set_folder(&mut self, folder: Result<PathBuf, String>) {
        self.clips_dir = Some(folder);
    }

    pub fn folder(&self) -> Option<&PathBuf> {
        self.clips_dir.as_ref()?.as_ref().ok()
    }

    pub fn folder_text(&self) -> String {
        match &self.clips_dir {
            None => "Loading…".into(),
            Some(Ok(folder)) => folder.display().to_string(),
            Some(Err(e)) => format!("Couldn't read the clips folder: {e}"),
        }
    }
}

pub struct SettingsPage {
    page: adw::PreferencesPage,
    pub autostart: adw::SwitchRow,
    folder: adw::ActionRow,
    pub open_folder: gtk::Button,
}

impl SettingsPage {
    pub fn new() -> Self {
        let autostart = adw::SwitchRow::builder()
            .title("Start at Login")
            .subtitle("Start the recorder when you log in")
            .build();
        let open_folder = gtk::Button::builder()
            .icon_name("folder-open-symbolic")
            .tooltip_text("Open Folder")
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        let folder = adw::ActionRow::builder()
            .title("Clips Folder")
            .use_markup(false)
            .activatable_widget(&open_folder)
            .build();
        folder.add_suffix(&open_folder);
        let group = adw::PreferencesGroup::new();
        group.add(&autostart);
        group.add(&folder);
        let page = adw::PreferencesPage::new();
        page.add(&group);
        Self {
            page,
            autostart,
            folder,
            open_folder,
        }
    }

    pub fn widget(&self) -> &adw::PreferencesPage {
        &self.page
    }

    pub fn show(&self, on: bool, known: bool, folder: &str, openable: bool) {
        self.autostart.set_active(on);
        self.autostart.set_sensitive(known);
        self.folder.set_subtitle(folder);
        self.open_folder.set_sensitive(openable);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loaded(autostart: bool) -> Settings {
        let mut settings = Settings::default();
        let read = settings.open();
        settings.autostart_loaded(read, autostart);
        settings
    }

    #[test]
    fn replies_from_older_reads_are_ignored() {
        let mut settings = Settings::default();
        let older = settings.open();
        let newer = settings.open();
        settings.autostart_loaded(newer, true);
        settings.autostart_loaded(older, false);
        assert!(settings.autostart_on());
    }

    #[test]
    fn a_read_from_before_a_change_is_ignored() {
        let mut settings = loaded(false);
        let read = settings.open();
        settings.toggle_autostart(true);
        settings.autostart_saved(true);
        settings.autostart_loaded(read, false);
        assert!(settings.autostart_on());
    }

    #[test]
    fn a_failed_save_restores_the_switch() {
        for before in [false, true] {
            let mut settings = loaded(before);
            assert!(settings.toggle_autostart(!before));
            assert_eq!(settings.autostart_on(), !before);
            settings.autostart_saved(false);
            assert_eq!(settings.autostart_on(), before);
            assert!(settings.toggle_autostart(!before));
            settings.autostart_saved(true);
            assert_eq!(settings.autostart_on(), !before);
        }
    }

    #[test]
    fn the_switch_is_locked_until_loaded_and_while_saving() {
        let mut settings = Settings::default();
        assert!(!settings.autostart_known());
        assert!(!settings.toggle_autostart(true));
        assert!(!settings.autostart_on());

        let mut settings = loaded(false);
        assert!(settings.autostart_known());
        assert!(settings.toggle_autostart(true));
        assert!(!settings.toggle_autostart(false));
        assert!(settings.autostart_on());
    }

    #[test]
    fn the_folder_opens_once_known() {
        let mut settings = Settings::default();
        assert_eq!(settings.folder_text(), "Loading…");
        assert_eq!(settings.folder(), None);

        settings.set_folder(Err("not JSON".into()));
        assert_eq!(
            settings.folder_text(),
            "Couldn't read the clips folder: not JSON"
        );
        assert_eq!(settings.folder(), None);

        settings.set_folder(Ok("clips".into()));
        assert_eq!(settings.folder_text(), "clips");
        assert_eq!(settings.folder(), Some(&PathBuf::from("clips")));
    }
}
