mod card;
mod dialogs;
mod games;
mod keys;
mod library;
mod notices;
mod recorder;
mod settings;
mod shelf;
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
const STYLE: &str = ".card.view:selected { border-radius: 12px; }";
const REPOSITORY: &str = "https://github.com/bwmp-dev/Chroma";

pub fn run() -> ExitCode {
    glib::set_application_name(APP_NAME);
    let app = adw::Application::builder().application_id(APP_ID).build();
    for (action, accelerator) in [
        ("win.search", "<Control>f"),
        ("win.settings", "<Control>comma"),
        ("win.main-menu", "F10"),
        ("win.show-help-overlay", "<Control>question"),
        ("app.quit", "<Control>q"),
    ] {
        app.set_accels_for_action(action, &[accelerator]);
    }
    let quit = gtk::gio::SimpleAction::new("quit", None);
    let running = app.downgrade();
    quit.connect_activate(move |_, _| {
        if let Some(app) = running.upgrade() {
            app.quit();
        }
    });
    app.add_action(&quit);

    app.connect_startup(|_| {
        let style = gtk::CssProvider::new();
        style.load_from_string(STYLE);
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
