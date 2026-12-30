#![cfg_attr(windows, windows_subsystem = "windows")]

mod app;
#[cfg(any(windows, target_os = "linux"))]
mod capture;
#[cfg(any(windows, target_os = "linux"))]
mod detect;
mod keep;
#[cfg(any(windows, target_os = "linux"))]
mod last_region;
#[cfg(any(windows, target_os = "linux"))]
mod overlay;
#[cfg(windows)]
mod text;
#[cfg(any(windows, target_os = "linux"))]
use chroma_overlay::selection;
use chroma_overlay::upload;

fn main() {
    if let Err(error) = app::run() {
        app::show_error(&error);
        std::process::exit(1);
    }
}
