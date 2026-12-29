mod annotate;
mod card;
mod details;
mod dialogs;
mod files;
mod games;
mod icons;
mod keys;
mod library;
mod mixer;
mod notices;
mod recorder;
mod settings;
mod shelf;
mod source;
mod timeline;
mod uploads;
mod widgets;
mod window;

use std::cell::RefCell;
use std::process::ExitCode;

use adw::prelude::*;
use gtk::glib;

use window::Window;

const APP_NAME: &str = "Chroma Native";
const APP_ID: &str = "dev.bwmp.ChromaNative";
/// A selected card is styled like other selected items, which have smaller corners.
const STYLE: &str = "
.card.view:selected { border-radius: 12px; }
.clip-picture:focus-visible { outline: 2px solid @accent_color; outline-offset: 2px; }
.clip-progress trough, .clip-progress progress { min-height: 3px; border-radius: 0; }
.clip-progress trough { background-color: rgba(0, 0, 0, 0.4); }
";
const REPOSITORY: &str = "https://github.com/bwmp-dev/Chroma";

const ACCELERATORS: [(&str, &str); 5] = [
    ("win.search", "<Control>f"),
    ("win.settings", "<Control>comma"),
    ("win.main-menu", "F10"),
    ("win.show-help-overlay", "<Control>question"),
    ("app.quit", "<Control>q"),
];

/// They are turned off while a shortcut is recorded, because they get the keys first.
fn set_accelerators(app: &gtk::Application, enabled: bool) {
    for (action, accelerator) in ACCELERATORS {
        let accelerators: &[&str] = if enabled { &[accelerator] } else { &[] };
        if app.accels_for_action(action).is_empty() == enabled {
            app.set_accels_for_action(action, accelerators);
        }
    }
}

pub fn run() -> ExitCode {
    glib::set_application_name(APP_NAME);
    let app = adw::Application::builder().application_id(APP_ID).build();
    set_accelerators(app.upcast_ref(), true);
    let quit = gtk::gio::SimpleAction::new("quit", None);
    let running = app.downgrade();
    quit.connect_activate(move |_, _| {
        if let Some(app) = running.upgrade() {
            // A window may have something to ask first. The app quits with the last one.
            for window in app.windows() {
                window.close();
            }
        }
    });
    app.add_action(&quit);

    app.connect_startup(|_| {
        let style = gtk::CssProvider::new();
        let rules = [STYLE, timeline::STYLE, &annotate::style()].concat();
        style.load_from_string(&rules);
        if let Some(display) = gtk::gdk::Display::default() {
            gtk::style_context_add_provider_for_display(
                &display,
                &style,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }
    });

    // A second launch activates this one again.
    let window = RefCell::new(None);
    app.connect_activate(move |app| {
        let mut window = window.borrow_mut();
        window.get_or_insert_with(|| Window::new(app)).present();
    });
    app.run().into()
}
