#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::process::ExitCode;

#[cfg(target_os = "linux")]
mod gnome;
mod shared;
#[cfg(windows)]
mod windows {
    mod annotate;
    mod card;
    mod closing;
    mod details;
    mod dialogs;
    mod files;
    mod hover;
    mod keys;
    mod library;
    mod mixer;
    mod settings;
    pub mod shell;
    mod source;
    mod surface;
    mod timeline;
    mod uploads;
}

#[cfg(windows)]
fn main() -> ExitCode {
    match windows_reactor::App::run_component::<windows::shell::Shell>(()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            library::platform::show_error(
                "Chroma Native",
                &format!("Couldn't open Chroma Native: {e}"),
            );
            ExitCode::FAILURE
        }
    }
}

#[cfg(target_os = "linux")]
fn main() -> ExitCode {
    gnome::run()
}
