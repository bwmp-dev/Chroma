#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::process::ExitCode;

#[cfg(target_os = "linux")]
mod gnome;
#[cfg(windows)]
mod windows {
    mod card;
    mod dialogs;
    mod keys;
    mod library;
    mod settings;
    pub mod shell;
    #[expect(dead_code, reason = "used by the detail page, which is built next")]
    mod surface;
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
