use std::io;
use std::path::Path;

use protocol::{
    AudioDevice, AudioLevel, AudioState, AudioTarget, Config, OPTIONAL_SHORTCUT_LABELS, OpenWindow,
    Request, Response, SAVE_SHORTCUT_LABEL, SHORTCUT_LABELS, VideoCodec,
};

type Send<'a> = &'a dyn Fn(&Request) -> io::Result<Response>;

/// Prefers the running recorder's live config; otherwise the saved file. The second value
/// explains what is shown when neither could be read normally.
pub fn load() -> (Config, Option<String>) {
    let recorder_error = match protocol::send(&Request::GetConfig) {
        Ok(Response::Config(config)) => return (config, None),
        Ok(Response::Error(e)) => Some(e),
        Ok(other) => Some(format!("unexpected response {other:?}")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => Some(e.to_string()),
    };
    match (protocol::load_config(), recorder_error) {
        (Ok(config), None) => (config, None),
        (Ok(config), Some(e)) => (
            config,
            Some(format!(
                "Couldn't read settings from the recorder ({e}). Showing the saved config file."
            )),
        ),
        (Err(e), _) => (
            Config::default(),
            Some(format!(
                "Couldn't read the config file ({e}). Showing defaults."
            )),
        ),
    }
}

/// Hands the config to the running recorder, or saves the file when none runs. Returns the
/// config in effect and a note for the user.
pub fn apply(config: Config) -> Result<(Config, &'static str), String> {
    apply_to(&protocol::config_path(), &protocol::send, config)
}

/// Changes the newest settings and applies them, so changes made elsewhere are kept. Saves
/// nothing if the settings can't be read or the change fails.
pub fn edit(
    change: impl FnOnce(&mut Config) -> Result<(), String>,
) -> Result<(Config, &'static str), String> {
    edit_at(&protocol::config_path(), &protocol::send, change)
}

fn edit_at(
    file: &Path,
    send: Send,
    change: impl FnOnce(&mut Config) -> Result<(), String>,
) -> Result<(Config, &'static str), String> {
    let mut config = match send(&Request::GetConfig) {
        Ok(Response::Config(config)) => config,
        Ok(Response::Error(e)) => return Err(e),
        Ok(other) => return Err(format!("Unexpected response from the recorder: {other:?}")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => protocol::load_config_from(file)
            .map_err(|e| format!("Couldn't read the config file: {e}"))?,
        Err(e) => return Err(format!("Couldn't reach the recorder: {e}")),
    };
    change(&mut config)?;
    config.validate()?;
    apply_to(file, send, config)
}

fn apply_to(file: &Path, send: Send, config: Config) -> Result<(Config, &'static str), String> {
    let needs_app_audio = config.capture_discord
        || (config.capture_system_audio && config.audio_target != AudioTarget::Desktop);
    if config.screenshots_only || needs_app_audio {
        match send(&Request::Capabilities) {
            Ok(Response::Capabilities(c)) if config.screenshots_only && !c.configurable_replay => {
                return Err(
                    "Restart Chroma with the updated service to use screenshots only.".into(),
                );
            }
            Ok(Response::Capabilities(c)) if config.screenshots_only || c.per_app_audio => {}
            Err(e)
                if e.kind() == io::ErrorKind::NotFound
                    && (cfg!(windows) || config.screenshots_only) => {}
            Err(e) => return Err(format!("Couldn't reach the recorder: {e}")),
            _ => return Err("Update the recorder to use per-app audio.".into()),
        }
    }
    match send(&Request::SetConfig(Box::new(config.clone()))) {
        Ok(Response::Ok) => Ok((config, "Applied to Chroma.")),
        Ok(Response::Config(applied)) => Ok((applied, "Applied to Chroma.")),
        Ok(Response::Error(e)) => Err(e),
        Ok(other) => Err(format!("Unexpected response from the recorder: {other:?}")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => protocol::save_config_to(file, &config)
            .map(|()| {
                (
                    config,
                    "Saved. Changes take effect when Chroma starts in the tray.",
                )
            })
            .map_err(|e| format!("Couldn't save the config file: {e}")),
        Err(e) => Err(format!("Couldn't reach the recorder: {e}")),
    }
}

/// What each of `OPTIONAL_SHORTCUT_LABELS` does.
pub const OPTIONAL_SHORTCUT_HINTS: [&str; OPTIONAL_SHORTCUT_LABELS.len()] = [
    "Starts and stops recording to a file. Instant replay keeps working.",
    "Selects the area you last captured.",
    "Selects the whole screen the pointer is on.",
];

/// A settings row that a validation message can be about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Games,
    ReplayLength,
    FrameRate,
    Bitrate,
    Resolution,
    MicVolume,
    /// Index into `SHORTCUT_LABELS`.
    Shortcut(usize),
    /// Index into `OPTIONAL_SHORTCUT_LABELS`.
    OptionalShortcut(usize),
    ExtraShortcuts,
    ClipsFolder,
    FolderSizeLimit,
    AgeLimit,
    Phrases,
}

impl Field {
    pub fn label(self) -> &'static str {
        match self {
            Field::Games => "Games",
            Field::ReplayLength => "Replay length",
            Field::FrameRate => "Frame rate",
            Field::Bitrate => "Bitrate",
            Field::Resolution => "Resolution",
            Field::MicVolume => "Mic volume",
            Field::Shortcut(index) => SHORTCUT_LABELS[index],
            Field::OptionalShortcut(index) => OPTIONAL_SHORTCUT_LABELS[index],
            Field::ExtraShortcuts => "More save shortcuts",
            Field::ClipsFolder => "Clips folder",
            Field::FolderSizeLimit => "Limit folder size",
            Field::AgeLimit => "Delete old clips",
            Field::Phrases => "Phrases",
        }
    }
}

/// The settings row a validation message is about; messages start with the field's name.
pub fn field_for_error(message: &str) -> Option<Field> {
    let message = message.to_lowercase();
    let starts = |prefix: &str| message.starts_with(prefix);
    Some(if starts("game") {
        Field::Games
    } else if starts("replay length") {
        Field::ReplayLength
    } else if starts("frame rate") {
        Field::FrameRate
    } else if starts("bitrate") {
        Field::Bitrate
    } else if starts("output height") {
        Field::Resolution
    } else if starts("mic volume") {
        Field::MicVolume
    } else if let Some(index) = SHORTCUT_LABELS
        .iter()
        .position(|label| starts(&label.to_lowercase()))
    {
        Field::Shortcut(index)
    } else if let Some(index) = OPTIONAL_SHORTCUT_LABELS
        .iter()
        .position(|label| starts(&label.to_lowercase()))
    {
        Field::OptionalShortcut(index)
    } else if starts(&SAVE_SHORTCUT_LABEL.to_lowercase()) {
        Field::ExtraShortcuts
    } else if message.contains("hotkey") {
        Field::Shortcut(0)
    } else if starts("clips folder") {
        Field::ClipsFolder
    } else if starts("folder size limit") {
        Field::FolderSizeLimit
    } else if starts("age limit") {
        Field::AgeLimit
    } else if message.contains("voice phrase")
        || starts("the length for")
        || message.starts_with('"')
    {
        Field::Phrases
    } else {
        return None;
    })
}

/// An entry of a list the user picks one value from.
#[derive(Clone, Debug, PartialEq)]
pub struct Choice<T> {
    pub value: T,
    pub title: String,
}

/// The fallback option first, then connected devices; a saved device that is unplugged stays
/// selectable so the setting isn't silently lost.
pub fn device_choices(
    fallback: &str,
    devices: &[AudioDevice],
    current: Option<&str>,
) -> Vec<Choice<Option<String>>> {
    let mut choices = vec![Choice {
        value: None,
        title: fallback.to_string(),
    }];
    choices.extend(devices.iter().map(|d| Choice {
        value: Some(d.id.clone()),
        title: d.name.clone(),
    }));
    if let Some(current) = current
        && !devices.iter().any(|d| d.id.eq_ignore_ascii_case(current))
    {
        choices.push(Choice {
            value: Some(current.to_string()),
            title: "Saved microphone – not connected".into(),
        });
    }
    choices
}

/// The saved monitor stays selectable even when it's unplugged or the recorder isn't running.
pub fn monitor_choices(names: &[String], current: u32) -> Vec<Choice<u32>> {
    let mut choices: Vec<_> = (0u32..)
        .zip(names)
        .map(|(value, name)| Choice {
            value,
            title: name.clone(),
        })
        .collect();
    if current as usize >= names.len() {
        choices.push(Choice {
            value: current,
            title: format!("Monitor {}", current + 1),
        });
    }
    choices
}

/// All audio and the captured window first, then each open app alone and everything but it.
pub fn audio_choices(windows: &[OpenWindow], saved: &AudioTarget) -> Vec<Choice<AudioTarget>> {
    let mut apps: Vec<_> = windows
        .iter()
        .map(|w| w.target.executable.clone())
        .collect();
    if let AudioTarget::Include(app) | AudioTarget::Exclude(app) = saved {
        apps.insert(0, app.clone());
    }
    apps.sort_by_key(|s| s.to_ascii_lowercase());
    apps.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    let only = apps.iter().map(|app| Choice {
        title: format!("Only {app}"),
        value: AudioTarget::Include(app.clone()),
    });
    let except = apps.iter().map(|app| Choice {
        title: format!("All except {app}"),
        value: AudioTarget::Exclude(app.clone()),
    });
    [
        Choice {
            value: AudioTarget::Desktop,
            title: "All desktop audio".into(),
        },
        Choice {
            value: AudioTarget::Game,
            title: "Captured game or window".into(),
        },
    ]
    .into_iter()
    .chain(only)
    .chain(except)
    .collect()
}

pub fn audio_source_hint(source: &AudioTarget) -> &'static str {
    match source {
        AudioTarget::Desktop => "Records everything on the default output.",
        AudioTarget::Game => "Follows the captured window. Silent during monitor capture.",
        AudioTarget::Include(_) => "Only this app and its child processes are recorded.",
        AudioTarget::Exclude(_) => {
            "Excludes one process tree. Waits for a single matching app to be running."
        }
    }
}

pub fn audio_volume_label(source: &AudioTarget) -> &'static str {
    match source {
        AudioTarget::Game => "Game volume",
        AudioTarget::Include(_) => "App volume",
        _ => "System volume",
    }
}

/// What the recorder reports about one of its audio sources.
pub fn level_text(level: Option<AudioLevel>, muted: bool) -> &'static str {
    match level.map(|level| level.state) {
        Some(AudioState::Unavailable) => "Unavailable",
        Some(AudioState::Waiting) => "Waiting for app",
        _ if muted => "Muted",
        Some(AudioState::Silent) => "No signal",
        Some(AudioState::Active) => "Recording",
        None => "Recorder idle",
    }
}

pub fn codec_hint(codec: VideoCodec) -> &'static str {
    match codec {
        VideoCodec::H264 => "Plays everywhere, including Discord embeds and older phones.",
        VideoCodec::Hevc => {
            "About 40% smaller. Needs HEVC support to play; Discord may not embed it."
        }
        VideoCodec::Av1 => "About 50% smaller. Plays in browsers and Discord; older devices can't.",
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs;

    use super::*;
    use protocol::WindowTarget;

    fn set_fps(fps: u32) -> impl FnOnce(&mut Config) -> Result<(), String> {
        move |config| {
            config.fps = fps;
            Ok(())
        }
    }

    fn no_recorder(_: &Request) -> io::Result<Response> {
        Err(io::ErrorKind::NotFound.into())
    }

    #[test]
    fn an_edit_keeps_changes_made_elsewhere() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("config.json");
        let save = |config: &Config| protocol::save_config_to(&file, config).unwrap();
        let mut config = Config {
            fps: 30,
            ..Config::default()
        };
        save(&config);
        config.replay_seconds = 90;
        save(&config);

        let (applied, _) = edit_at(&file, &no_recorder, set_fps(60)).unwrap();

        config.fps = 60;
        assert_eq!(applied, config);
        assert_eq!(protocol::load_config_from(&file).unwrap(), config);
    }

    #[test]
    fn an_edit_starts_from_the_running_recorder() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("config.json");
        let live = RefCell::new(Config {
            replay_seconds: 90,
            ..Config::default()
        });
        let recorder = |request: &Request| {
            Ok(match request {
                Request::GetConfig => Response::Config(live.borrow().clone()),
                Request::SetConfig(config) => {
                    *live.borrow_mut() = (**config).clone();
                    Response::Ok
                }
                _ => unreachable!(),
            })
        };

        edit_at(&file, &recorder, set_fps(30)).unwrap();

        assert_eq!((live.borrow().fps, live.borrow().replay_seconds), (30, 90));
        assert!(!file.exists());
    }

    #[test]
    fn an_unreadable_file_is_not_replaced() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("config.json");
        fs::write(&file, "{\"fps\": 30,").unwrap();
        assert!(edit_at(&file, &no_recorder, set_fps(60)).is_err());
        assert_eq!(fs::read(&file).unwrap(), b"{\"fps\": 30,");
    }

    #[test]
    fn an_edit_is_refused_when_the_recorder_fails_or_the_value_is_invalid() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("config.json");
        let stuck = |_: &Request| Err(io::ErrorKind::TimedOut.into());
        assert!(edit_at(&file, &stuck, set_fps(60)).is_err());
        let error = edit_at(&file, &no_recorder, set_fps(0)).unwrap_err();
        assert_eq!(field_for_error(&error), Some(Field::FrameRate));
        assert!(!file.exists());
    }

    #[test]
    fn validation_errors_point_at_their_row() {
        let label = |message: &str| field_for_error(message).map(Field::label);
        assert_eq!(
            label("Game bitrate for Fortnite must be between 1000 and 150000"),
            Some("Games")
        );
        assert_eq!(label("Bitrate must be a whole number."), Some("Bitrate"));
        assert_eq!(label("unknown key \"Q2\" in hotkey"), Some("Save hotkey"));
        assert_eq!(
            label("Age limit must be between 1 and 3650"),
            Some("Delete old clips")
        );
        assert_eq!(
            field_for_error("Record to file: Alt+F10 is assigned more than once."),
            Some(Field::OptionalShortcut(0))
        );
        for message in [
            "Extra shortcut 2: Hotkey needs a key, such as F10.",
            "Extra shortcut 1 can save between 1 and 30 seconds, the replay length",
            "Extra shortcut length must be a whole number of seconds.",
        ] {
            assert_eq!(field_for_error(message), Some(Field::ExtraShortcuts));
        }
        assert_eq!(label("Settings are still loading."), None);
    }

    #[test]
    fn device_choices_keep_an_unplugged_saved_device() {
        let devices = vec![AudioDevice {
            id: "{0.0.1}.{a}".into(),
            name: "Voicemeeter Out B1".into(),
        }];
        let choices = device_choices("Default", &devices, Some("{0.0.1}.{gone}"));
        assert_eq!(choices.len(), 3);
        assert_eq!(choices[0].value, None);
        assert_eq!(choices[1].title, "Voicemeeter Out B1");
        assert!(choices[2].title.ends_with("not connected"));
        assert_eq!(
            device_choices("Default", &devices, Some("{0.0.1}.{A}")).len(),
            2
        );
    }

    #[test]
    fn unplugged_monitor_stays_selectable() {
        let names = vec!["Monitor 1 · 2560×1440 (primary)".to_string()];
        assert_eq!(monitor_choices(&names, 0).len(), 1);
        let choices = monitor_choices(&names, 2);
        assert_eq!(choices.len(), 2);
        assert_eq!(choices[1].title, "Monitor 3");
    }

    #[test]
    fn audio_choices_list_each_app_once_and_keep_a_closed_saved_one() {
        let window = |executable: &str| OpenWindow {
            target: WindowTarget {
                executable: executable.into(),
                title: String::new(),
                quality: None,
            },
            binary: None,
        };
        let windows = [window("Zed.exe"), window("game.exe"), window("GAME.exe")];
        let titles: Vec<_> = audio_choices(&windows, &AudioTarget::Exclude("Closed.exe".into()))
            .into_iter()
            .map(|choice| choice.title)
            .collect();
        assert_eq!(
            titles,
            [
                "All desktop audio",
                "Captured game or window",
                "Only Closed.exe",
                "Only game.exe",
                "Only Zed.exe",
                "All except Closed.exe",
                "All except game.exe",
                "All except Zed.exe",
            ]
        );
    }
}
