use std::path::Path;
use std::time::Duration;

use library::platform;
use library::update::{self, Product, Ready, Release, chroma_native};

use super::{Event, Section, Settings, Work};

pub const CHECK_INTERVAL: Duration = Duration::from_hours(12);

pub const PRODUCT: Product = chroma_native(env!("CARGO_PKG_VERSION"));

#[derive(Default)]
pub struct Updates {
    pub offer: Option<Release>,
    /// The verified installer, until `Settings::install_update` runs it.
    ready: Option<Ready>,
    pub busy: bool,
    pub message: Option<String>,
}

pub enum UpdateEvent {
    /// The user pressed the button of the row, or it is time to check again.
    Check,
    Checked(Result<Option<Release>, String>),
    #[cfg_attr(
        target_os = "linux",
        allow(dead_code, reason = "a package is updated the way it was installed")
    )]
    Install,
    Prepared(Result<Ready, String>),
    ViewRelease,
    /// Only a failure is shown.
    PageOpened(Result<(), String>),
}

impl Updates {
    pub fn is_available(&self) -> bool {
        self.offer.is_some()
    }

    pub fn note(&self) -> Option<String> {
        let release = self.offer.as_ref()?;
        Some(format!(
            "{} {} is available.",
            PRODUCT.name, release.version
        ))
    }

    pub(super) fn handle(&mut self, event: UpdateEvent) -> Option<Work> {
        match event {
            UpdateEvent::Check if !self.busy && self.offer.is_none() => {
                self.busy = true;
                self.message = Some("Checking GitHub for updates…".into());
                Some(Work::CheckForUpdate)
            }
            UpdateEvent::Checked(result) => {
                self.busy = false;
                self.message = match result {
                    Ok(None) => Some("You’re up to date.".into()),
                    Ok(offer) => {
                        self.offer = offer;
                        return None;
                    }
                    Err(e) => Some(e),
                };
                Some(Work::WaitToCheckForUpdate)
            }
            UpdateEvent::Install if !self.busy => {
                let offer = self.offer.clone().filter(Release::can_install)?;
                self.busy = true;
                self.message = Some("Downloading and verifying the installer…".into());
                Some(Work::PrepareUpdate(offer))
            }
            UpdateEvent::Prepared(Ok(ready)) => {
                self.ready = Some(ready);
                Some(Work::InstallUpdate)
            }
            UpdateEvent::Prepared(Err(e)) => {
                self.busy = false;
                self.message = Some(e);
                None
            }
            UpdateEvent::ViewRelease => {
                let page = self.offer.as_ref()?.page.clone();
                Some(Work::OpenRelease(page))
            }
            UpdateEvent::PageOpened(result) => {
                self.message = result.err();
                None
            }
            UpdateEvent::Check | UpdateEvent::Install => None,
        }
    }

    fn install(&mut self, safe: bool) -> bool {
        self.busy = false;
        let Some(ready) = self.ready.take() else {
            return false;
        };
        if !safe {
            let paused = "Update paused. Finish your edits and retry from this page.";
            self.message = Some(paused.into());
            return false;
        }
        self.message = ready.install().err();
        self.message.is_none()
    }
}

impl Settings {
    pub fn updates(&self) -> &Updates {
        &self.updates
    }

    /// Starts the installer, which waits for this app to close. Returns whether to close it.
    pub fn install_update(&mut self, idle: bool) -> bool {
        let safe = idle && self.can_restart();
        self.updates.install(safe)
    }

    fn can_restart(&self) -> bool {
        self.section == Some(Section::Startup) && !self.changing()
    }

    pub fn changing(&self) -> bool {
        self.has_pending() || !self.saving.is_empty() || self.saving_autostart.is_some()
    }
}

pub fn check() -> Event {
    Event::Update(UpdateEvent::Checked(update::check(&PRODUCT)))
}

pub fn prepare(release: Release) -> Event {
    Event::Update(UpdateEvent::Prepared(update::prepare(&PRODUCT, release)))
}

pub fn open_release(page: &str) -> Event {
    let result = platform::open_with_default_app(Path::new(page));
    let result = result.map_err(|e| format!("Couldn't open the release page: {e}"));
    Event::Update(UpdateEvent::PageOpened(result))
}

#[cfg(test)]
mod tests {
    use protocol::Config;

    use super::super::Edit;
    use super::*;

    #[test]
    fn checks_run_one_at_a_time_and_again_later() {
        let mut updates = Updates::default();
        let check = |updates: &mut Updates| updates.handle(UpdateEvent::Check);
        assert_eq!(check(&mut updates), Some(Work::CheckForUpdate));
        assert_eq!(check(&mut updates), None);
        for result in [Err("offline".to_string()), Ok(None)] {
            let work = updates.handle(UpdateEvent::Checked(result));
            assert_eq!(work, Some(Work::WaitToCheckForUpdate));
            assert!(updates.message.is_some());
            assert_eq!(check(&mut updates), Some(Work::CheckForUpdate));
        }
        assert_eq!(updates.handle(UpdateEvent::Install), None);
    }

    #[test]
    fn updating_waits_for_changes() {
        let mut settings = Settings::default();
        settings.handle(Event::Show(Section::Startup));
        let config = Box::new(Config::default());
        settings.handle(Event::ConfigLoaded(settings.config_reads, Ok(config)));
        assert!(settings.can_restart());

        settings.handle(Event::Edit(Edit::ScreenshotsOnly(true)));
        assert!(!settings.can_restart());
        settings.handle(Event::Apply);
        assert!(!settings.can_restart());
        let config = Config {
            screenshots_only: true,
            ..Config::default()
        };
        settings.handle(Event::Saved(Ok(Box::new(config))));
        assert!(settings.can_restart());

        settings.handle(Event::Show(Section::Saving));
        assert!(!settings.can_restart());
    }
}
