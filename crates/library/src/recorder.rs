use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use protocol::{Config, Mode, Request, Response, Screenshot, Status};

use crate::platform;

/// How long a menu needs to disappear before the desktop is frozen for a screenshot.
pub const MENU_CLOSE_DELAY: Duration = Duration::from_millis(150);

/// A way to take a screenshot, as offered in menus.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Capture {
    pub label: &'static str,
    pub mode: Mode,
    /// Whether to ask where to save it.
    pub save: bool,
    pub delay_seconds: u32,
}

const CAPTURES: [Capture; 7] = [
    Capture {
        label: "Capture region",
        mode: Mode::Region,
        save: false,
        delay_seconds: 0,
    },
    Capture {
        label: "Capture region in 5 seconds",
        mode: Mode::Region,
        save: false,
        delay_seconds: 5,
    },
    Capture {
        label: "Capture last region",
        mode: Mode::LastRegion,
        save: false,
        delay_seconds: 0,
    },
    Capture {
        label: "Capture full screen",
        mode: Mode::FullScreen,
        save: false,
        delay_seconds: 0,
    },
    Capture {
        label: "Select window or control",
        mode: Mode::Controls,
        save: false,
        delay_seconds: 0,
    },
    Capture {
        label: "Capture active window",
        mode: Mode::Active,
        save: false,
        delay_seconds: 0,
    },
    Capture {
        label: "Save screenshot as PNG…",
        mode: Mode::Region,
        save: true,
        delay_seconds: 0,
    },
];

pub enum RecorderState {
    Connecting,
    Running(Box<Status>),
    NotRunning,
    Unreachable(String),
}

pub fn query_status() -> RecorderState {
    state_from(protocol::send(&Request::Status))
}

fn state_from(reply: io::Result<Response>) -> RecorderState {
    match reply {
        Ok(Response::Status(status)) => RecorderState::Running(Box::new(status)),
        Ok(Response::Error(e)) => RecorderState::Unreachable(e),
        Ok(other) => RecorderState::Unreachable(format!("unexpected response {other:?}")),
        // A recorder that crashed on Linux leaves its socket, which then refuses connections.
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            RecorderState::NotRunning
        }
        Err(e) => RecorderState::Unreachable(e.to_string()),
    }
}

/// The running recorder's config, otherwise the saved one.
pub fn config() -> Result<Config, String> {
    config_from(protocol::send(&Request::GetConfig), protocol::load_config)
}

fn config_from(
    reply: io::Result<Response>,
    saved: impl FnOnce() -> io::Result<Config>,
) -> Result<Config, String> {
    match reply {
        Ok(Response::Config(config)) => Ok(config),
        _ => saved().map_err(|e| e.to_string()),
    }
}

/// The screenshots a recorder supporting `modes` can take.
pub fn captures(modes: &[Mode]) -> impl Iterator<Item = Capture> {
    CAPTURES
        .into_iter()
        .filter(|capture| modes.contains(&capture.mode))
}

pub fn start() -> Result<(), String> {
    platform::start_recorder().map_err(|e| format!("Couldn't start the recorder: {e}"))
}

pub fn save_clip() -> Result<PathBuf, String> {
    saved_clip(protocol::send(&Request::SaveClip))
}

pub fn start_recording() -> Result<(), String> {
    recording_started(protocol::send(&Request::StartRecording))
}

/// Finishes the recording and returns its file.
pub fn stop_recording() -> Result<PathBuf, String> {
    saved_clip(protocol::send(&Request::StopRecording))
}

pub fn saved_label(path: &Path) -> String {
    let name = path.file_name().unwrap_or(path.as_os_str());
    format!("Saved {}", name.display())
}

pub fn take_screenshot(capture: Capture) -> Result<(), String> {
    screenshot_started(protocol::send(&Request::Screenshot(Screenshot {
        mode: capture.mode,
        save: capture.save,
        delay_seconds: capture.delay_seconds,
    })))
}

fn saved_clip(reply: io::Result<Response>) -> Result<PathBuf, String> {
    match reply {
        Ok(Response::ClipSaved(path)) => Ok(path),
        Ok(Response::Error(e)) => Err(format!("Couldn't save clip: {e}")),
        Ok(other) => Err(format!("Unexpected response from the recorder: {other:?}")),
        Err(e) => Err(format!("Couldn't reach the recorder: {e}")),
    }
}

fn recording_started(reply: io::Result<Response>) -> Result<(), String> {
    match reply {
        Ok(Response::Ok) => Ok(()),
        Ok(Response::Error(e)) => Err(format!("Couldn't start recording: {e}")),
        Ok(other) => Err(format!("Unexpected response from the recorder: {other:?}")),
        Err(e) => Err(format!("Couldn't reach the recorder: {e}")),
    }
}

fn screenshot_started(reply: io::Result<Response>) -> Result<(), String> {
    match reply {
        Ok(Response::ScreenshotStarted) => Ok(()),
        Ok(Response::Error(reason)) => Err(reason),
        Ok(_) => Err("Unexpected screenshot response".into()),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn refused() -> io::Error {
        io::Error::other("refused")
    }

    #[test]
    fn a_recorder_that_is_gone_can_be_started() {
        let state = |kind| state_from(Err(io::Error::from(kind)));
        for kind in [io::ErrorKind::NotFound, io::ErrorKind::ConnectionRefused] {
            assert!(matches!(state(kind), RecorderState::NotRunning), "{kind}");
        }
        let denied = state(io::ErrorKind::PermissionDenied);
        assert!(matches!(denied, RecorderState::Unreachable(_)));
    }

    #[test]
    fn captures_follow_the_supported_modes() {
        let labels = |modes: &[Mode]| captures(modes).map(|c| c.label).collect::<Vec<_>>();
        assert_eq!(
            labels(&[
                Mode::Active,
                Mode::Region,
                Mode::Controls,
                Mode::FullScreen,
                Mode::LastRegion,
            ]),
            [
                "Capture region",
                "Capture region in 5 seconds",
                "Capture last region",
                "Capture full screen",
                "Select window or control",
                "Capture active window",
                "Save screenshot as PNG…",
            ]
        );
        assert_eq!(
            labels(&[Mode::Region]),
            [
                "Capture region",
                "Capture region in 5 seconds",
                "Save screenshot as PNG…",
            ]
        );
        assert_eq!(labels(&[Mode::Active]), ["Capture active window"]);
        assert!(labels(&[]).is_empty());
    }

    #[test]
    fn save_replies_become_a_path_or_a_reason() {
        let path = PathBuf::from("clips").join("Match.mp4");
        let saved = saved_clip(Ok(Response::ClipSaved(path.clone())));
        assert_eq!(saved, Ok(path.clone()));
        assert_eq!(saved_label(&path), "Saved Match.mp4");
        assert_eq!(saved_label(Path::new("..")), "Saved ..");
        assert_eq!(
            saved_clip(Ok(Response::Error("disk full".into()))),
            Err("Couldn't save clip: disk full".into())
        );
        assert_eq!(
            saved_clip(Ok(Response::Ok)),
            Err("Unexpected response from the recorder: Ok".into())
        );
        assert_eq!(
            saved_clip(Err(refused())),
            Err("Couldn't reach the recorder: refused".into())
        );
    }

    #[test]
    fn a_recording_starts_or_gives_a_reason() {
        assert_eq!(recording_started(Ok(Response::Ok)), Ok(()));
        assert_eq!(
            recording_started(Ok(Response::Error("recorder is not running".into()))),
            Err("Couldn't start recording: recorder is not running".into())
        );
        assert_eq!(
            recording_started(Err(refused())),
            Err("Couldn't reach the recorder: refused".into())
        );
    }

    #[test]
    fn the_config_comes_from_the_recorder_or_the_saved_file() {
        let config = |dir: &str| Config {
            clips_dir: dir.into(),
            ..Config::default()
        };
        let saved = || Ok(config("saved"));
        assert_eq!(
            config_from(Ok(Response::Config(config("running"))), saved),
            Ok(config("running"))
        );
        assert_eq!(config_from(Err(refused()), saved), Ok(config("saved")));
        assert_eq!(
            config_from(Err(refused()), || Err(refused())),
            Err("refused".into())
        );
    }

    #[test]
    fn screenshot_replies_become_success_or_a_reason() {
        assert_eq!(screenshot_started(Ok(Response::ScreenshotStarted)), Ok(()));
        assert_eq!(
            screenshot_started(Ok(Response::Error("busy".into()))),
            Err("busy".into())
        );
        assert_eq!(
            screenshot_started(Ok(Response::Ok)),
            Err("Unexpected screenshot response".into())
        );
        assert_eq!(screenshot_started(Err(refused())), Err("refused".into()));
    }
}
