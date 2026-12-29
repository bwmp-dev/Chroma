use std::rc::Rc;

use adw::prelude::*;
use gtk::gdk;
use gtk::glib::{self, Propagation, clone};

use super::super::notices::Key;
use super::super::settings;
use super::super::{APP_NAME, dialogs, files, set_accelerators};
use super::{Page, Window};
use crate::shared::settings::{
    self as shared, Action, CHECK_INTERVAL, Event, LEVELS_INTERVAL, Section, SharingEvent,
    UpdateEvent, Work,
};

const VIEW_UPDATE: &str = "view-update";

impl Window {
    pub(super) fn connect_settings(self: &Rc<Self>) {
        self.settings.connect(clone!(
            #[weak(rename_to = this)]
            self,
            move |event| this.settings_event(event)
        ));
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            Propagation::Proceed,
            move |_, key, _, _| {
                if key != gdk::Key::Escape || !this.is_inside_settings() {
                    return Propagation::Proceed;
                }
                this.go_back();
                Propagation::Stop
            }
        ));
        self.settings.widget().add_controller(keys);
        self.add_action(VIEW_UPDATE, None, |this, _| {
            this.leave(true, |this| {
                this.open(Page::Settings);
                this.settings_event(Event::Show(Section::Startup));
                this.split.set_show_content(true);
            });
        });
        self.in_background(
            || shared::is_first_run(&protocol::config_path()),
            |this, first| {
                if first {
                    this.open(Page::Settings);
                    this.settings_event(Event::FirstRun);
                }
            },
        );
        self.settings_event(Event::Update(UpdateEvent::Check));
    }

    /// Whether a section or the setup covers the list of sections.
    pub(super) fn is_inside_settings(&self) -> bool {
        let state = self.state.borrow();
        let settings = &state.settings;
        state.navigation.page == Page::Settings
            && (settings.section().is_some() || settings.setup_step().is_some())
    }

    /// Goes to the page before the open one.
    pub(super) fn leave_section(self: &Rc<Self>) {
        let in_setup = self.state.borrow().settings.setup_step().is_some();
        if in_setup {
            self.settings_event(Event::SetupBack);
        } else {
            self.leave(true, |this| this.settings_event(Event::Close));
        }
    }

    pub(super) fn settings_event(self: &Rc<Self>, event: Event) {
        let offers = |this: &Self| this.state.borrow().settings.updates().is_available();
        let offered = offers(self);
        let work = self.state.borrow_mut().settings.handle(event);
        self.show_settings();
        for work in work {
            self.run_settings_work(work);
        }
        self.show_settings_errors();
        if !offered && offers(self) {
            self.announce_update();
        }
        self.follow_leaving();
    }

    fn run_settings_work(self: &Rc<Self>, work: Work) {
        let later = |delay, event: fn() -> Event| {
            glib::timeout_add_local_once(
                delay,
                clone!(
                    #[weak(rename_to = this)]
                    self,
                    move || this.settings_event(event())
                ),
            );
        };
        match work {
            Work::AskToRemove(removal) => {
                let remove = clone!(
                    #[weak(rename_to = this)]
                    self,
                    #[strong]
                    removal,
                    move || {
                        let event = SharingEvent::Remove(removal.clone());
                        this.settings_event(Event::Sharing(event));
                    }
                );
                self.show_dialog(&dialogs::remove_upload(&removal.name, remove));
            }
            Work::ShowLibrary => self.open(Page::Library),
            Work::WaitForLevels => later(LEVELS_INTERVAL, || Event::LevelsDue),
            Work::WaitToCheckForUpdate => {
                later(CHECK_INTERVAL, || Event::Update(UpdateEvent::Check));
            }
            Work::InstallUpdate => {
                self.state.borrow_mut().settings.install_update(false);
            }
            // Nobody sees the levels then.
            Work::ReadLevels(probe) if self.is_out_of_sight() => {
                self.settings_event(Event::Levels(probe, None));
            }
            work => self.in_background(
                || shared::run(work, APP_NAME, files::choose),
                |this, event| this.settings_event(event),
            ),
        }
    }

    fn is_out_of_sight(&self) -> bool {
        let toplevel = self.window.surface().and_downcast::<gdk::Toplevel>();
        toplevel.is_none_or(|toplevel| {
            let hidden = gdk::ToplevelState::SUSPENDED | gdk::ToplevelState::MINIMIZED;
            toplevel.state().intersects(hidden)
        })
    }

    fn announce_update(&self) {
        let state = self.state.borrow();
        let Some(note) = state.settings.updates().note() else {
            return;
        };
        drop(state);
        let toast = adw::Toast::builder()
            .title(note)
            .use_markup(false)
            .button_label("View")
            .action_name(format!("win.{VIEW_UPDATE}"))
            .build();
        self.toasts.add_toast(toast);
    }

    fn show_settings_errors(self: &Rc<Self>) {
        for action in Action::ALL {
            let key = Key::Settings(action);
            let state = self.state.borrow();
            let mut errors = state.settings.errors();
            let error = errors.find(|(other, _)| *other == action);
            let error = error.map(|(_, error)| error.to_owned());
            drop(errors);
            let known = error.as_deref() == state.errors.text(key);
            drop(state);
            if !known {
                self.finish(key, None, error.map_or(Ok(None), Err));
            }
        }
    }

    /// Shows the open page of the settings, if it isn't covered by another page.
    pub(super) fn show_settings(&self) {
        let state = self.state.borrow();
        if let Some(app) = self.window.application() {
            set_accelerators(&app, state.settings.recording.is_none());
        }
        if state.navigation.page != Page::Settings {
            return;
        }
        let recorder = settings::Recorder {
            running: state.recorder.is_running(),
            stopped: state.recorder.commands().start,
            heard: state.recorder.heard().cloned(),
        };
        let moved = self.settings.show(&state.settings, &recorder);
        drop(state);
        if moved {
            self.show_back();
            self.show_title();
            if self.split.shows_content() {
                let last = self.state.borrow().settings.last;
                self.settings.focus(last);
            }
        }
    }

    pub(super) fn settings_title(&self) -> &'static str {
        settings::title(&self.state.borrow().settings)
    }
}
