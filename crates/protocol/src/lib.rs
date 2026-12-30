//! Chroma v1 uses one UTF-8 JSON request and reply per line, at most 1 MiB each.
//! A client can reconnect for every call. Ask for "Capabilities" before choosing controls.
//! "SaveClip" returns a local file path. "StartRecording" writes everything to a file until
//! "StopRecording", which returns its path. {"Screenshot":{"mode":"region"}} starts a picker.
//! "DesktopFrame" returns a Frame header followed immediately by width × height × 4
//! bytes of top-down BGRX8. Coordinates are physical pixels relative to the desktop origin.
//! Non-Rust clients can also pipe a request to chroma-ctl request instead of opening IPC.

use std::collections::HashSet;
#[cfg(windows)]
use std::fs::OpenOptions;
use std::fs::{self, File};
#[cfg(any(unix, windows))]
use std::io::BufReader;
use std::io::{self, BufRead, Read, Write};
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::thread;
#[cfg(any(windows, unix))]
use std::time::Duration;

pub mod ownership;
mod screenshot;
pub use screenshot::*;

pub const VERSION: u32 = 1;

pub const AUDIO_TEST_RATE: usize = 24_000;
pub const AUDIO_TEST_SAMPLES: usize = 5 * AUDIO_TEST_RATE;

use serde::{Deserialize, Serialize};

#[cfg(windows)]
pub const PIPE_NAME: &str = r"\\.\pipe\chroma-v1";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Config {
    pub screenshots_only: bool,
    pub replay_seconds: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    /// Encoded height; `None` keeps the monitor's native resolution.
    pub output_height: Option<u32>,
    pub monitor: u32,
    pub codec: VideoCodec,
    /// Games and apps recorded automatically while they run; the monitor is recorded otherwise.
    /// The focused one wins when several run, then the first in this order.
    #[serde(alias = "window", deserialize_with = "games_or_legacy_window")]
    pub games: Vec<WindowTarget>,
    // Older configs keep their explicit window list until detection is enabled.
    #[serde(default)]
    pub auto_detect_games: bool,
    pub game_rules: Vec<GameRule>,
    pub capture_system_audio: bool,
    pub audio_target: AudioTarget,
    pub system_volume: f32,
    pub capture_discord: bool,
    pub discord_volume: f32,
    pub capture_mic: bool,
    /// Endpoint ID of the microphone to record; `None` follows the Windows default.
    pub mic_device: Option<String>,
    pub mic_volume: f32,
    /// Adds each source as an editable track after the mix.
    pub separate_audio_tracks: bool,
    pub hotkey: String,
    /// More shortcuts that save a clip, each with its own length.
    pub save_shortcuts: Vec<SaveShortcut>,
    /// Starts and stops recording to a file.
    pub record_hotkey: Option<String>,
    /// Captures the area of the last screenshot again.
    pub last_region_hotkey: Option<String>,
    /// Captures the monitor under the pointer.
    pub full_screen_hotkey: Option<String>,
    /// Region, window/control and active window, in SCREENSHOT_MODES order.
    pub screenshot_hotkeys: [String; 3],
    /// Save a clip when one of `voice_phrases` is heard.
    pub voice_clip: bool,
    pub voice_phrases: Vec<VoicePhrase>,
    /// Endpoint ID of the microphone voice phrases are heard on; `None` uses `mic_device`.
    pub voice_device: Option<String>,
    pub notify_on_save: bool,
    pub sound_on_save: bool,
    /// Also write copied and uploaded screenshots to `clips_dir`. Off until setup or Settings
    /// turns it on, because screenshots otherwise never reach the disk.
    pub keep_screenshots: bool,
    /// Delete the oldest clips that aren't favorites once the folder passes this size, in GB.
    pub cleanup_max_gb: Option<u32>,
    /// Delete clips that aren't favorites once they are older than this many days.
    pub cleanup_max_days: Option<u32>,
    pub clips_dir: PathBuf,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum VideoCodec {
    #[default]
    H264,
    Hevc,
    Av1,
}

impl VideoCodec {
    pub const ALL: [VideoCodec; 3] = [VideoCodec::H264, VideoCodec::Hevc, VideoCodec::Av1];

    pub fn label(self) -> &'static str {
        match self {
            VideoCodec::H264 => "H.264",
            VideoCodec::Hevc => "HEVC",
            VideoCodec::Av1 => "AV1",
        }
    }
}

/// A spoken phrase that saves a clip; `seconds` overrides the replay length for that phrase.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct VoicePhrase {
    pub phrase: String,
    pub seconds: Option<u32>,
}

impl VoicePhrase {
    pub fn new(phrase: &str) -> Self {
        Self {
            phrase: phrase.into(),
            seconds: None,
        }
    }
}

// Configs written before phrases had lengths store them as plain strings; both forms are accepted
// so those files keep loading.
impl<'de> Deserialize<'de> for VoicePhrase {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Stored {
            Text(String),
            Full {
                phrase: String,
                #[serde(default)]
                seconds: Option<u32>,
            },
        }
        Ok(match Stored::deserialize(deserializer)? {
            Stored::Text(phrase) => Self {
                phrase,
                seconds: None,
            },
            Stored::Full { phrase, seconds } => Self { phrase, seconds },
        })
    }
}

/// A shortcut that saves a clip; `seconds` overrides the replay length for that shortcut.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct SaveShortcut {
    pub hotkey: String,
    #[serde(default)]
    pub seconds: Option<u32>,
}

pub const SCREENSHOT_MODES: [Mode; 3] = [Mode::Region, Mode::Controls, Mode::Active];

pub const SHORTCUT_LABELS: [&str; 4] = [
    "Save hotkey",
    "Capture region",
    "Window or control",
    "Active window",
];

/// The shortcuts that aren't set until the user picks their keys.
pub const OPTIONAL_SHORTCUT_LABELS: [&str; 3] = ["Record to file", "Last region", "Full screen"];
/// Extra save shortcuts are named after this and their position, counted from one.
pub const SAVE_SHORTCUT_LABEL: &str = "Extra shortcut";

/// Checks every shortcut together. `keys` are named by [`SHORTCUT_LABELS`] and `optional` by
/// [`OPTIONAL_SHORTCUT_LABELS`].
pub fn validate_shortcuts(
    keys: [&str; 4],
    optional: [Option<&str>; 3],
    extra: &[SaveShortcut],
) -> Result<(), String> {
    let mut assigned = std::collections::HashMap::new();
    let keys = SHORTCUT_LABELS
        .into_iter()
        .map(String::from)
        .zip(keys)
        .chain(
            OPTIONAL_SHORTCUT_LABELS
                .into_iter()
                .zip(optional)
                .filter_map(|(label, key)| Some((label.into(), key?))),
        )
        .chain(
            (1..)
                .map(|number| format!("{SAVE_SHORTCUT_LABEL} {number}"))
                .zip(extra.iter().map(|shortcut| shortcut.hotkey.as_str())),
        );
    for (label, text) in keys {
        let key = canonical_hotkey(text).map_err(|error| format!("{label}: {error}"))?;
        if let Some(other) = assigned.insert(key.clone(), label.clone()) {
            return Err(format!(
                "{label}: {key} is assigned more than once. It is also used for {other}."
            ));
        }
    }
    Ok(())
}

pub fn canonical_hotkey(text: &str) -> Result<String, String> {
    let mut modifiers = [false; 4];
    let mut key = None;
    for part in text.split('+').map(str::trim) {
        let lower = part.to_ascii_lowercase();
        let modifier = match lower.as_str() {
            "ctrl" | "control" => Some(0),
            "alt" => Some(1),
            "shift" => Some(2),
            "win" | "super" | "meta" => Some(3),
            _ => None,
        };
        if let Some(index) = modifier {
            if modifiers[index] {
                return Err("Hotkey repeats a modifier.".into());
            }
            modifiers[index] = true;
            continue;
        }
        if key.is_some() {
            return Err("Hotkey must have only one main key.".into());
        }
        let name = match lower.as_str() {
            "prtsc" | "printscreen" => "PrintScreen".into(),
            "ins" | "insert" => "Insert".into(),
            "del" | "delete" => "Delete".into(),
            "pgup" | "pageup" => "PageUp".into(),
            "pgdn" | "pagedown" => "PageDown".into(),
            "scrolllock" => "ScrollLock".into(),
            "space" | "home" | "end" | "pause" => lower,
            k if k.len() == 1 && k.as_bytes()[0].is_ascii_alphanumeric() => k.to_uppercase(),
            k if let Some(n) = k.strip_prefix('f').and_then(|v| v.parse::<u8>().ok())
                && (1..=24).contains(&n) =>
            {
                format!("F{n}")
            }
            _ => return Err(format!("Hotkey has an unsupported key: {part}.")),
        };
        key = Some(name);
    }
    let key = key.ok_or("Hotkey needs a key, such as F10.")?;
    let mut parts: Vec<_> = ["Ctrl", "Alt", "Shift", "Win"]
        .into_iter()
        .zip(modifiers)
        .filter_map(|(label, set)| set.then_some(label))
        .collect();
    parts.push(&key);
    Ok(parts.join("+"))
}

#[test]
fn screenshots_only_is_opt_in_and_preserves_recording_preferences() {
    let mut config: Config = serde_json::from_str(r#"{"capture_mic":true}"#).unwrap();
    assert!(!config.screenshots_only);
    config.screenshots_only = true;
    let saved = serde_json::to_string(&config).unwrap();
    let restored: Config = serde_json::from_str(&saved).unwrap();
    assert!(restored.screenshots_only && restored.capture_mic);
    assert_eq!(restored, config);
}

#[test]
fn keeping_screenshots_is_off_until_chosen() {
    assert!(!Config::default().keep_screenshots);
    let mut config: Config = serde_json::from_str(r#"{"fps":30}"#).unwrap();
    assert!(!config.keep_screenshots);
    config.keep_screenshots = true;
    let saved = serde_json::to_string(&config).unwrap();
    assert_eq!(serde_json::from_str::<Config>(&saved).unwrap(), config);
}

#[test]
fn screenshot_keys_default_and_can_be_reassigned_without_alias_collisions() {
    let mut c: Config = serde_json::from_str(r#"{"hotkey":"Alt+F10"}"#).unwrap();
    assert_eq!(c.screenshot_hotkeys[1], "Ctrl+PrintScreen");
    c.hotkey = "control + prtsc".into();
    assert!(c.validate().is_err());
    c.screenshot_hotkeys[1] = "Shift+Alt+F9".into();
    assert!(c.validate().is_ok());
    c.hotkey = "alt+shift+f09".into();
    assert!(c.validate().is_err());
    for bad in ["", "Ctrl", "A+B", "F25", "Ctrl+Ctrl+S"] {
        assert!(canonical_hotkey(bad).is_err());
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            screenshots_only: false,
            replay_seconds: 30,
            fps: 60,
            bitrate_kbps: 20_000,
            output_height: None,
            monitor: 0,
            codec: VideoCodec::H264,
            games: Vec::new(),
            auto_detect_games: true,
            game_rules: Vec::new(),
            capture_system_audio: true,
            audio_target: AudioTarget::Desktop,
            system_volume: 1.0,
            capture_discord: false,
            discord_volume: 1.0,
            capture_mic: false,
            mic_device: None,
            mic_volume: 1.0,
            separate_audio_tracks: false,
            hotkey: "Alt+F10".into(),
            save_shortcuts: Vec::new(),
            record_hotkey: None,
            last_region_hotkey: None,
            full_screen_hotkey: None,
            screenshot_hotkeys: ["PrintScreen", "Ctrl+PrintScreen", "Alt+PrintScreen"]
                .map(String::from),
            voice_clip: false,
            voice_phrases: vec![VoicePhrase::new("clip that"), VoicePhrase::new("clip it")],
            voice_device: None,
            notify_on_save: true,
            sound_on_save: true,
            keep_screenshots: false,
            cleanup_max_gb: None,
            cleanup_max_days: None,
            clips_dir: default_clips_dir(),
        }
    }
}

pub const REPLAY_SECONDS: RangeInclusive<u32> = 5..=600;
pub const FPS: RangeInclusive<u32> = 10..=240;
pub const BITRATE_KBPS: RangeInclusive<u32> = 1_000..=150_000;
pub const OUTPUT_HEIGHT: RangeInclusive<u32> = 240..=4320;
pub const AUDIO_VOLUME: RangeInclusive<f32> = 0.0..=2.0;
pub const MAX_VOICE_PHRASE_CHARS: usize = 60;
pub const CLEANUP_MAX_GB: RangeInclusive<u32> = 1..=100_000;
/// Names of the tracks holding one audio source alone; the clip manager mutes sources by them.
pub const DESKTOP_AUDIO_TRACK: &str = "Desktop audio";
pub const DISCORD_TRACK: &str = "Discord";
pub const GAME_TRACK: &str = "Game audio";
pub const APP_TRACK: &str = "App audio";
pub const MIC_TRACK: &str = "Microphone";
pub const CLEANUP_MAX_DAYS: RangeInclusive<u32> = 1..=3650;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioTarget {
    #[default]
    Desktop,
    Game,
    Include(String),
    Exclude(String),
}
impl AudioTarget {
    pub fn allows_discord(&self) -> bool {
        match self {
            Self::Game => true,
            Self::Include(app) => !app.eq_ignore_ascii_case("Discord.exe"),
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AudioLevel {
    pub peak: f32,
    pub state: AudioState,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioState {
    #[default]
    Waiting,
    Active,
    Silent,
    Unavailable,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AudioLevels {
    pub system: Option<AudioLevel>,
    pub discord: Option<AudioLevel>,
    pub mic: Option<AudioLevel>,
}

impl Config {
    /// Checks ranges shared by the UI and recorder. The recorder additionally validates the hotkey's keys.
    pub fn validate(&self) -> Result<(), String> {
        fn check<T: PartialOrd + std::fmt::Display>(
            name: &str,
            value: T,
            range: RangeInclusive<T>,
        ) -> Result<(), String> {
            if range.contains(&value) {
                Ok(())
            } else {
                Err(format!(
                    "{name} must be between {} and {}",
                    range.start(),
                    range.end()
                ))
            }
        }
        check("Replay length", self.replay_seconds, REPLAY_SECONDS)?;
        check("Frame rate", self.fps, FPS)?;
        check("Bitrate", self.bitrate_kbps, BITRATE_KBPS)?;
        if let Some(height) = self.output_height {
            check("Output height", height, OUTPUT_HEIGHT)?;
        }
        check("Mic volume", self.mic_volume, AUDIO_VOLUME)?;
        check("System volume", self.system_volume, AUDIO_VOLUME)?;
        check("Discord volume", self.discord_volume, AUDIO_VOLUME)?;
        if let AudioTarget::Include(app) | AudioTarget::Exclude(app) = &self.audio_target
            && (app.len() <= 4
                || app.len() > 255
                || app != app.trim()
                || app.contains(['/', '\\', ':'])
                || app.chars().any(char::is_control)
                || !app.to_ascii_lowercase().ends_with(".exe"))
        {
            return Err("Audio app must be an executable name such as Spotify.exe".into());
        }
        if self.capture_discord && self.capture_system_audio && !self.audio_target.allows_discord()
        {
            return Err("Discord is already included in desktop audio".into());
        }
        for game in &self.games {
            if game.executable.trim().is_empty() {
                return Err("Games need an executable name".into());
            }
        }
        let mut ids = HashSet::new();
        for rule in &self.game_rules {
            if rule.id.trim().is_empty() || !ids.insert(&rule.id) {
                return Err("Game rules require unique identifiers".into());
            }
        }
        for (title, quality) in self
            .games
            .iter()
            .map(|g| (&g.title, g.quality))
            .chain(self.game_rules.iter().map(|g| (&g.title, g.quality)))
        {
            if let Some(quality) = quality {
                check(&format!("Game frame rate for {title}"), quality.fps, FPS)?;
                check(
                    &format!("Game bitrate for {title}"),
                    quality.bitrate_kbps,
                    BITRATE_KBPS,
                )?;
                if let Some(height) = quality.output_height {
                    check(
                        &format!("Game output height for {title}"),
                        height,
                        OUTPUT_HEIGHT,
                    )?;
                }
            }
        }
        let [region, controls, active] = &self.screenshot_hotkeys;
        validate_shortcuts(
            [&self.hotkey, region, controls, active],
            self.optional_hotkeys(),
            &self.save_shortcuts,
        )?;
        for (number, shortcut) in (1..).zip(&self.save_shortcuts) {
            if let Some(seconds) = shortcut.seconds
                && !(1..=self.replay_seconds).contains(&seconds)
            {
                return Err(format!(
                    "{SAVE_SHORTCUT_LABEL} {number} can save between 1 and {} seconds, the replay length",
                    self.replay_seconds
                ));
            }
        }
        if self.voice_clip
            && self
                .voice_phrases
                .iter()
                .all(|p| p.phrase.trim().is_empty())
        {
            return Err("Add at least one voice phrase".into());
        }
        for phrase in &self.voice_phrases {
            let text = phrase.phrase.trim();
            if text.chars().count() > MAX_VOICE_PHRASE_CHARS {
                return Err(format!(
                    "Voice phrase \"{text}\" is longer than {MAX_VOICE_PHRASE_CHARS} characters"
                ));
            }
            if let Some(seconds) = phrase.seconds
                && !(1..=self.replay_seconds).contains(&seconds)
            {
                return Err(format!(
                    "\"{text}\" can save between 1 and {} seconds, the replay length",
                    self.replay_seconds
                ));
            }
        }
        if let Some(gb) = self.cleanup_max_gb {
            check("Folder size limit", gb, CLEANUP_MAX_GB)?;
        }
        if let Some(days) = self.cleanup_max_days {
            check("Age limit", days, CLEANUP_MAX_DAYS)?;
        }
        if self.clips_dir.as_os_str().is_empty() {
            return Err("Clips folder can't be empty".into());
        }
        Ok(())
    }

    /// Every shortcut's keys.
    pub fn hotkeys(&self) -> impl Iterator<Item = &str> {
        std::iter::once(&self.hotkey)
            .chain(&self.screenshot_hotkeys)
            .chain(self.save_shortcuts.iter().map(|shortcut| &shortcut.hotkey))
            .map(String::as_str)
            .chain(self.optional_hotkeys().into_iter().flatten())
    }

    /// In the order of [`OPTIONAL_SHORTCUT_LABELS`].
    pub fn optional_hotkeys(&self) -> [Option<&str>; 3] {
        [
            &self.record_hotkey,
            &self.last_region_hotkey,
            &self.full_screen_hotkey,
        ]
        .map(|key| key.as_deref())
    }

    /// Sets the one named by `OPTIONAL_SHORTCUT_LABELS[index]`, or removes it if `keys` is empty.
    pub fn set_optional_hotkey(&mut self, index: usize, keys: &str) {
        let hotkey = match index {
            0 => &mut self.record_hotkey,
            1 => &mut self.last_region_hotkey,
            _ => &mut self.full_screen_hotkey,
        };
        *hotkey = Some(keys.trim().to_string()).filter(|keys| !keys.is_empty());
    }

    pub fn screenshot_shortcuts(&self) -> impl Iterator<Item = (Mode, &str)> {
        SCREENSHOT_MODES
            .into_iter()
            .zip(self.screenshot_hotkeys.iter().map(String::as_str))
            .chain(
                [Mode::LastRegion, Mode::FullScreen]
                    .into_iter()
                    .zip([&self.last_region_hotkey, &self.full_screen_hotkey])
                    .filter_map(|(mode, key)| Some((mode, key.as_deref()?))),
            )
    }

    /// The listed game with this executable, matched case-insensitively.
    pub fn game(&self, executable: &str) -> Option<&WindowTarget> {
        self.games
            .iter()
            .find(|g| g.executable.eq_ignore_ascii_case(executable))
    }
}

/// Only exceptions to detection defaults belong in the saved configuration.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct GameRule {
    pub id: String,
    pub title: String,
    pub ignored: bool,
    pub quality: Option<Quality>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct GameInfo {
    pub id: String,
    pub title: String,
    pub binary: Option<PathBuf>,
    pub artwork: Option<PathBuf>,
}

impl GameInfo {
    pub fn executable(&self) -> &str {
        self.binary
            .as_ref()
            .and_then(|p| p.file_name()?.to_str())
            .unwrap_or_default()
    }
}

// Configs written before the games list stored one optional `window`; it becomes a one-game list.
fn games_or_legacy_window<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<WindowTarget>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Stored {
        List(Vec<WindowTarget>),
        Single(Option<WindowTarget>),
    }
    Ok(match Stored::deserialize(deserializer)? {
        Stored::List(games) => games,
        Stored::Single(game) => game.into_iter().collect(),
    })
}

/// What the recorder captures. `Auto` follows [`Config::games`]; the others override it until
/// changed or the recorder restarts.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub enum SourceChoice {
    #[default]
    Auto,
    Monitor,
    /// The largest window of this executable, or the monitor while it isn't running.
    Window(WindowTarget),
}

/// Live picker metadata stays separate from saved targets and source overrides.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct OpenWindow {
    #[serde(flatten)]
    pub target: WindowTarget,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary: Option<PathBuf>,
}

/// Identifies a game or app by its executable, so the target survives it restarting.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct WindowTarget {
    /// File name such as `cs2.exe`, matched case-insensitively.
    pub executable: String,
    /// The selected title also distinguishes windows hosted by shared runtimes.
    pub title: String,
    /// Used instead of the main frame rate, bitrate and resolution while this game is recorded.
    #[serde(default)]
    pub quality: Option<Quality>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quality {
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub output_height: Option<u32>,
}

/// Name prefix of clips recorded while no game was being captured.
pub const DEFAULT_CLIP_PREFIX: &str = "Chroma";

/// File stem for a new clip: `<game or Chroma>_YYYY-MM-DD_HH-MM-SS`.
pub fn clip_stem(game: Option<&str>, date: [u16; 3], time: [u16; 3]) -> String {
    let prefix = game
        .map(file_safe)
        .filter(|g| !g.is_empty())
        .unwrap_or_else(|| DEFAULT_CLIP_PREFIX.to_string());
    format!(
        "{prefix}_{:04}-{:02}-{:02}_{:02}-{:02}-{:02}",
        date[0], date[1], date[2], time[0], time[1], time[2]
    )
}

/// Keeps a game title usable in a file name: drops characters Windows forbids and trims.
fn file_safe(title: &str) -> String {
    let kept: String = title
        .chars()
        .filter(|c| !"\\/:*?\"<>|".contains(*c) && !c.is_control())
        .collect();
    kept.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A clip name that Chroma generated, as opposed to one the user typed.
#[derive(Debug, PartialEq, Eq)]
pub struct AutoName {
    /// The recorded game, or `None` for monitor recordings.
    pub game: Option<String>,
    pub hour: u16,
    pub minute: u16,
}

/// Recognises stems made by [`clip_stem`], including the `_2`, `_3` suffixes added for duplicates.
pub fn parse_clip_stem(stem: &str) -> Option<AutoName> {
    let stem = match stem.rsplit_once('_') {
        Some((head, n))
            if !n.is_empty() && n.len() <= 3 && n.bytes().all(|b| b.is_ascii_digit()) =>
        {
            head
        }
        _ => stem,
    };
    let (rest, time) = stem.rsplit_once('_')?;
    let (prefix, date) = rest.rsplit_once('_')?;
    let digits = |part: &str, lengths: &[usize]| -> Option<Vec<u16>> {
        let pieces: Vec<&str> = part.split('-').collect();
        (pieces.len() == lengths.len()
            && pieces
                .iter()
                .zip(lengths)
                .all(|(p, &n)| p.len() == n && p.bytes().all(|b| b.is_ascii_digit())))
        .then(|| pieces.iter().map(|p| p.parse().unwrap_or(0)).collect())
    };
    digits(date, &[4, 2, 2])?;
    let time = digits(time, &[2, 2, 2])?;
    if prefix.is_empty() {
        return None;
    }
    Some(AutoName {
        game: (prefix != DEFAULT_CLIP_PREFIX).then(|| prefix.to_string()),
        hour: time[0],
        minute: time[1],
    })
}

const FAVORITES_FILE: &str = ".chroma-favorites.json";
const FAVORITES_LOCK: &str = ".chroma-favorites.lock";
const NEW_FAVORITES_FILE: &str = ".chroma-favorites.json.new";

#[derive(Serialize, Deserialize, Default)]
struct FavoritesFile {
    favorites: Vec<String>,
}

/// File names of favorite clips in `dir`. Favorites are never removed by automatic cleanup.
pub fn load_favorites(dir: &Path) -> io::Result<HashSet<String>> {
    match fs::read_to_string(dir.join(FAVORITES_FILE)) {
        Ok(text) => serde_json::from_str::<FavoritesFile>(&text)
            .map(|file| file.favorites.into_iter().collect())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(HashSet::new()),
        Err(e) => Err(e),
    }
}

/// Changes the favorites in `dir`, one change at a time across all processes.
pub fn update_favorites(dir: &Path, change: impl FnOnce(&mut HashSet<String>)) -> io::Result<()> {
    // The favorites file itself is replaced by each change, so it can't carry the lock.
    let lock = File::create(dir.join(FAVORITES_LOCK))?;
    // Some network drives can't lock files. Favorites still have to work there.
    let _ = lock.lock();
    let mut favorites = load_favorites(dir)?;
    let before = favorites.clone();
    change(&mut favorites);
    if favorites != before {
        save_favorites(dir, &favorites)?;
    }
    Ok(())
}

fn save_favorites(dir: &Path, favorites: &HashSet<String>) -> io::Result<()> {
    let mut names: Vec<String> = favorites.iter().cloned().collect();
    names.sort();
    let text = serde_json::to_string_pretty(&FavoritesFile { favorites: names })
        .map_err(io::Error::other)?;
    // Readers take no lock, so they must find either the old file or the complete new one.
    let path = dir.join(NEW_FAVORITES_FILE);
    let mut file = File::create(&path)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    drop(file);
    fs::rename(path, dir.join(FAVORITES_FILE))
}

const MUTED_AUDIO_DIR: &str = ".chroma-muted";

/// Where a clip's original audio tracks are kept while some are muted (removed from the clip
/// file), so they can be put back. It travels with the clip on renames and deletes.
pub fn muted_audio_path(clip: &Path) -> PathBuf {
    clip.with_file_name(MUTED_AUDIO_DIR)
        .join(clip.file_name().unwrap_or_default())
}

fn default_clips_dir() -> PathBuf {
    #[cfg(not(windows))]
    return dirs::video_dir()
        .unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join("Videos"))
        .join("Chroma");
    #[cfg(windows)]
    {
        let home = std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .unwrap_or_default();
        home.join("Videos").join("Chroma")
    }
}

pub fn config_path() -> PathBuf {
    #[cfg(not(windows))]
    return dirs::config_dir()
        .unwrap_or_default()
        .join("chroma/config.json");
    #[cfg(windows)]
    {
        let appdata = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_default();
        appdata.join("Chroma").join("config.json")
    }
}

#[cfg(unix)]
pub fn socket_path() -> PathBuf {
    dirs::runtime_dir()
        .unwrap_or_else(|| dirs::cache_dir().unwrap_or_default())
        .join("chroma/service-v1.sock")
}

#[cfg(target_os = "linux")]
pub fn appimage_path() -> Option<PathBuf> {
    if std::env::var_os("CHROMA_APPIMAGE").as_deref() == Some(std::ffi::OsStr::new("1")) {
        std::env::var_os("APPIMAGE").map(PathBuf::from)
    } else {
        None
    }
}

/// Missing config yields defaults; a malformed one is reported so the user's file is never silently replaced.
pub fn load_config() -> io::Result<Config> {
    load_config_from(&config_path())
}

pub fn load_config_from(path: &Path) -> io::Result<Config> {
    match fs::read_to_string(path) {
        Ok(text) => {
            serde_json::from_str(&text).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Config::default()),
        Err(e) => Err(e),
    }
}

pub fn save_config(config: &Config) -> io::Result<()> {
    save_config_to(&config_path(), config)
}

pub fn save_config_to(path: &Path, config: &Config) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let text = serde_json::to_string_pretty(config).map_err(io::Error::other)?;
    fs::write(path, text)
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub enum Request {
    Capabilities,
    Screenshot(Screenshot),
    DesktopFrame,
    Status,
    SaveClip,
    /// Writes what is captured to a file until [`Request::StopRecording`], alongside replay.
    StartRecording,
    /// Finishes the file and replies with [`Response::ClipSaved`].
    StopRecording,
    /// Collect five seconds of the active mix as mono PCM, without creating a clip.
    TestAudio,
    GetConfig,
    SetConfig(Box<Config>),
    /// Visible top-level windows that can be chosen as a capture target.
    ListWindows,
    /// Installed games and recognized running games, with local artwork when available.
    ListGames,
    /// Overrides what is recorded until changed or the recorder restarts.
    SetSource(SourceChoice),
    /// Names of the connected monitors, in the order `Config::monitor` indexes them.
    ListMonitors,
    /// Active recording devices, for choosing `mic_device` and `voice_device`.
    ListMicrophones,
    /// Checks that recording, the encoder, the microphone and voice clipping can work.
    Diagnostics,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub enum Response {
    Capabilities(Capabilities),
    ScreenshotStarted,
    Frame(Frame),
    Status(Status),
    ClipSaved(PathBuf),
    AudioSample(Vec<i16>),
    Config(Config),
    Windows(Vec<OpenWindow>),
    Games(Vec<GameInfo>),
    Monitors(Vec<String>),
    Microphones(Vec<AudioDevice>),
    Diagnostics(Vec<Check>),
    Ok,
    Error(String),
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct EncoderInfo {
    pub name: String,
    pub hardware: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Status {
    pub capabilities: Capabilities,
    pub encoder: Option<EncoderInfo>,
    pub recording: bool,
    /// What is being recorded right now, e.g. `cs2.exe` or `Monitor 1`.
    pub source: String,
    /// Name of the game or app being recorded; `None` while recording the monitor.
    pub game: Option<String>,
    pub choice: SourceChoice,
    pub audio: AudioLevels,
    pub buffered_seconds: f32,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub last_clip: Option<PathBuf>,
    pub error: Option<String>,
    /// The most recent phrase the voice recognizer heard, for checking the microphone setup.
    pub last_heard: Option<HeardPhrase>,
    /// The recording being written to a file. `recording` is only about the replay buffer.
    pub file_recording: Option<FileRecording>,
    /// Why the last recording to a file ended by itself; cleared when another one starts.
    pub file_recording_error: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct FileRecording {
    /// Time since it was started.
    pub seconds: f32,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct HeardPhrase {
    pub text: String,
    /// Whether it was confident enough to save a clip.
    pub accepted: bool,
    /// Local time it was heard, `HH:MM:SS`.
    pub at: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct AudioDevice {
    /// Windows endpoint ID, stable across restarts and reconnects.
    pub id: String,
    pub name: String,
}

impl Config {
    /// Whether changing to `new` restarts recording, which empties the replay.
    pub fn clears_replay(&self, new: &Config) -> bool {
        Config {
            hotkey: self.hotkey.clone(),
            save_shortcuts: self.save_shortcuts.clone(),
            record_hotkey: self.record_hotkey.clone(),
            last_region_hotkey: self.last_region_hotkey.clone(),
            full_screen_hotkey: self.full_screen_hotkey.clone(),
            screenshot_hotkeys: self.screenshot_hotkeys.clone(),
            clips_dir: self.clips_dir.clone(),
            voice_clip: self.voice_clip,
            voice_phrases: self.voice_phrases.clone(),
            voice_device: self.voice_device.clone(),
            notify_on_save: self.notify_on_save,
            sound_on_save: self.sound_on_save,
            keep_screenshots: self.keep_screenshots,
            cleanup_max_gb: self.cleanup_max_gb,
            cleanup_max_days: self.cleanup_max_days,
            ..new.clone()
        } != *self
    }

    /// The microphone voice phrases are heard on: its own choice, else the recording microphone.
    pub fn voice_device(&self) -> Option<&str> {
        self.voice_device.as_deref().or(self.mic_device.as_deref())
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Check {
    pub name: String,
    pub ok: bool,
    /// What was found, or what to do about a failure.
    pub detail: String,
}

const MAX_LINE: usize = 1024 * 1024;

pub fn write_message<T: Serialize>(writer: &mut impl Write, message: &T) -> io::Result<()> {
    let mut line = serde_json::to_vec(message).map_err(io::Error::other)?;
    line.push(b'\n');
    if line.len() > MAX_LINE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Chroma message too large",
        ));
    }
    writer.write_all(&line)?;
    writer.flush()
}

/// Returns `Ok(None)` when the peer closed the connection.
pub fn read_message<T: for<'de> Deserialize<'de>>(
    reader: &mut impl BufRead,
) -> io::Result<Option<T>> {
    let mut line = String::new();
    if reader.take(MAX_LINE as u64 + 1).read_line(&mut line)? == 0 {
        return Ok(None);
    }
    if line.len() > MAX_LINE || !line.ends_with('\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "oversized or incomplete Chroma message",
        ));
    }
    serde_json::from_str(&line)
        .map(Some)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

#[cfg(windows)]
const ERROR_PIPE_BUSY: i32 = 231;

#[cfg(windows)]
fn connect() -> io::Result<File> {
    let mut attempts = 0;
    loop {
        use std::os::windows::fs::OpenOptionsExt;
        // A pipe server must never be able to impersonate a UI client.
        match OpenOptions::new()
            .read(true)
            .write(true)
            .security_qos_flags(0)
            .open(PIPE_NAME)
        {
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) && attempts < 20 => {
                attempts += 1;
                thread::sleep(Duration::from_millis(25));
            }
            result => return result,
        }
    }
}

#[cfg(unix)]
fn connect() -> io::Result<std::os::unix::net::UnixStream> {
    let stream = std::os::unix::net::UnixStream::connect(socket_path())?;
    stream.set_read_timeout(Some(Duration::from_secs(120)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    Ok(stream)
}

#[cfg(any(unix, windows))]
/// Sends one request to the running recorder. Fails with `NotFound` when the recorder is not running.
pub fn send(request: &Request) -> io::Result<Response> {
    let pipe = connect()?;
    let mut writer = pipe.try_clone()?;
    write_message(&mut writer, request)?;
    read_response(
        &mut BufReader::new(pipe),
        matches!(request, Request::DesktopFrame),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_names_round_trip_with_game_titles() {
        let stem = clip_stem(Some("Counter-Strike: 2"), [2026, 11, 30], [21, 14, 2]);
        assert_eq!(stem, "Counter-Strike 2_2026-11-30_21-14-02");
        let parsed = parse_clip_stem(&stem).unwrap();
        assert_eq!(parsed.game.as_deref(), Some("Counter-Strike 2"));
        assert_eq!((parsed.hour, parsed.minute), (21, 14));
        let monitor = parse_clip_stem("Chroma_2026-11-30_21-14-02_2").unwrap();
        assert_eq!(monitor.game, None);
        assert!(parse_clip_stem("Clutch 1v3").is_none());
        assert!(parse_clip_stem("my_clip_2026").is_none());
        assert_eq!(
            clip_stem(Some(" :: "), [2026, 1, 2], [3, 4, 5]),
            "Chroma_2026-01-02_03-04-05"
        );
    }

    fn add_favorite(dir: &Path, name: &str) -> io::Result<()> {
        update_favorites(dir, |favorites| _ = favorites.insert(name.into()))
    }

    #[test]
    fn a_favorite_change_waits_for_another_process() {
        let folder = tempfile::tempdir().unwrap();
        let dir = folder.path();
        let lock = File::create(dir.join(FAVORITES_LOCK)).unwrap();
        lock.lock().unwrap();
        std::thread::scope(|scope| {
            let change = scope.spawn(|| add_favorite(dir, "b.mp4"));
            std::thread::sleep(std::time::Duration::from_millis(200));
            assert!(!change.is_finished());
            save_favorites(dir, &["a.mp4".to_string()].into()).unwrap();
            lock.unlock().unwrap();
            change.join().unwrap().unwrap();
        });
        assert_eq!(
            load_favorites(dir).unwrap(),
            ["a.mp4".to_string(), "b.mp4".to_string()].into()
        );
    }

    #[test]
    fn favorites_changed_at_the_same_time_are_kept_and_never_read_in_part() {
        let folder = tempfile::tempdir().unwrap();
        let dir = folder.path();
        add_favorite(dir, "kept.mp4").unwrap();
        std::thread::scope(|scope| {
            let writers = [0, 1, 2, 3].map(|writer| {
                scope.spawn(move || {
                    for i in 0..25 {
                        add_favorite(dir, &format!("{writer}-{i}.mp4")).unwrap();
                    }
                })
            });
            while !writers.iter().all(|writer| writer.is_finished()) {
                assert!(load_favorites(dir).unwrap().contains("kept.mp4"));
            }
        });
        assert_eq!(load_favorites(dir).unwrap().len(), 101);
    }

    #[test]
    fn a_failed_write_keeps_the_old_favorites() {
        let folder = tempfile::tempdir().unwrap();
        let dir = folder.path();
        add_favorite(dir, "a.mp4").unwrap();
        // Nothing can be written over a folder.
        fs::create_dir(dir.join(NEW_FAVORITES_FILE)).unwrap();
        assert!(add_favorite(dir, "b.mp4").is_err());
        assert_eq!(load_favorites(dir).unwrap(), ["a.mp4".to_string()].into());
    }

    #[test]
    fn favorites_round_trip() {
        let dir = std::env::temp_dir().join(format!("chroma-fav-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        assert!(load_favorites(&dir).unwrap().is_empty());
        let favorites: HashSet<String> = ["b.mp4".to_string(), "a.mp4".to_string()].into();
        save_favorites(&dir, &favorites).unwrap();
        assert_eq!(load_favorites(&dir).unwrap(), favorites);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn routes_and_gains_are_checked_before_recording() {
        let mut c: Config = serde_json::from_str(r#"{"capture_system_audio":true}"#).unwrap();
        assert_eq!(c.audio_target, AudioTarget::Desktop);
        assert_eq!(
            (c.system_volume, c.discord_volume, c.capture_discord),
            (1., 1., false)
        );
        c.capture_discord = true;
        assert!(c.validate().is_err());
        for target in [
            AudioTarget::Exclude("browser.exe".into()),
            AudioTarget::Include("DISCORD.exe".into()),
            AudioTarget::Include("a/b.exe".into()),
        ] {
            c.audio_target = target;
            assert!(c.validate().is_err());
        }
        c.audio_target = AudioTarget::Include("game.exe".into());
        c.system_volume = 0.;
        c.discord_volume = 2.;
        assert!(c.validate().is_ok());
        let config: Config = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert_eq!(config, c);
        c.system_volume = f32::NAN;
        assert!(c.validate().is_err());
        c.system_volume = 1.;
        c.discord_volume = 2.01;
        assert!(c.validate().is_err());
    }

    #[test]
    fn default_config_is_valid() {
        assert_eq!(Config::default().validate(), Ok(()));
    }

    #[test]
    fn out_of_range_values_are_rejected() {
        let bitrate = Config {
            bitrate_kbps: 200_000,
            ..Config::default()
        };
        assert!(bitrate.validate().unwrap_err().contains("Bitrate"));
        let height = Config {
            output_height: Some(100),
            ..Config::default()
        };
        assert!(height.validate().is_err());
        let window = Config {
            games: vec![WindowTarget {
                executable: " ".into(),
                title: String::new(),
                quality: None,
            }],
            ..Config::default()
        };
        assert!(window.validate().is_err());
        let hotkey = Config {
            hotkey: "  ".into(),
            ..Config::default()
        };
        assert!(hotkey.validate().is_err());
        let no_phrases = Config {
            voice_clip: true,
            voice_phrases: vec![VoicePhrase::new(" ")],
            ..Config::default()
        };
        assert!(no_phrases.validate().is_err());
        let long_phrase = Config {
            voice_phrases: vec![VoicePhrase::new(&"a".repeat(MAX_VOICE_PHRASE_CHARS + 1))],
            ..Config::default()
        };
        assert!(long_phrase.validate().is_err());
        let too_long_clip = Config {
            voice_phrases: vec![VoicePhrase {
                phrase: "clip the last minute".into(),
                seconds: Some(60),
            }],
            ..Config::default()
        };
        assert!(too_long_clip.validate().is_err());
        let game_fps = Config {
            games: vec![WindowTarget {
                executable: "game.exe".into(),
                title: "Game".into(),
                quality: Some(Quality {
                    fps: 500,
                    bitrate_kbps: 20_000,
                    output_height: None,
                }),
            }],
            ..Config::default()
        };
        assert_eq!(
            game_fps.validate(),
            Err("Game frame rate for Game must be between 10 and 240".into())
        );
    }

    #[test]
    fn voice_phrases_saved_as_plain_strings_still_load() {
        let config: Config = serde_json::from_str(
            r#"{"voice_phrases": ["clip that", {"phrase": "big clip", "seconds": 20}]}"#,
        )
        .unwrap();
        assert_eq!(config.voice_phrases[0], VoicePhrase::new("clip that"));
        assert_eq!(config.voice_phrases[1].seconds, Some(20));
    }

    #[test]
    fn extra_save_shortcuts_are_optional_and_fit_the_replay_length() {
        let mut config: Config = serde_json::from_str(r#"{"hotkey":"Alt+F10"}"#).unwrap();
        assert!(config.save_shortcuts.is_empty() && config.record_hotkey.is_none());
        assert!(config.sound_on_save);
        config.save_shortcuts =
            serde_json::from_str(r#"[{"hotkey":"Alt+F8","seconds":30},{"hotkey":"Alt+F9"}]"#)
                .unwrap();
        assert_eq!(config.save_shortcuts[1].seconds, None);
        config.validate().unwrap();
        let saved = serde_json::to_string(&config).unwrap();
        assert_eq!(serde_json::from_str::<Config>(&saved).unwrap(), config);
        for seconds in [0, 31] {
            config.save_shortcuts[0].seconds = Some(seconds);
            assert_eq!(
                config.validate().unwrap_err(),
                "Extra shortcut 1 can save between 1 and 30 seconds, the replay length"
            );
        }
    }

    #[test]
    fn every_shortcut_is_checked_for_conflicts() {
        let shortcut = |hotkey: &str| SaveShortcut {
            hotkey: hotkey.into(),
            seconds: None,
        };
        let with = |record: Option<&str>, extra: &[&str]| {
            Config {
                record_hotkey: record.map(String::from),
                save_shortcuts: extra.iter().map(|key| shortcut(key)).collect(),
                ..Config::default()
            }
            .validate()
        };
        assert_eq!(with(Some("Alt+F9"), &["Alt+F7", "Alt+F8"]), Ok(()));
        let conflicts: [(Option<&str>, &[&str], &str); 5] = [
            (Some("alt + f10"), &[], "Record to file: Alt+F10"),
            (Some("Alt+PrtSc"), &[], "Record to file: Alt+PrintScreen"),
            (None, &["ALT+F10"], "Extra shortcut 1: Alt+F10"),
            (None, &["F7", "f7"], "Extra shortcut 2: F7"),
            (Some("F7"), &["F6", "F7"], "Extra shortcut 2: F7"),
        ];
        for (record, extra, message) in conflicts {
            assert!(with(record, extra).unwrap_err().starts_with(message));
        }
        assert!(
            with(None, &[""])
                .unwrap_err()
                .starts_with("Extra shortcut 1: ")
        );
    }

    #[test]
    fn optional_shortcuts_are_set_and_checked_by_their_label() {
        let mut config = Config::default();
        for (index, label) in OPTIONAL_SHORTCUT_LABELS.into_iter().enumerate() {
            config.set_optional_hotkey(index, " F7 ");
            assert_eq!(config.optional_hotkeys()[index], Some("F7"));
            config.validate().unwrap();
            config.set_optional_hotkey(index, "Alt+F10");
            assert!(config.validate().unwrap_err().starts_with(label));
            config.set_optional_hotkey(index, " ");
            assert_eq!(config.optional_hotkeys(), [None; 3]);
        }
    }

    #[test]
    fn only_chosen_screenshot_shortcuts_are_registered() {
        let mut config = Config::default();
        assert_eq!(config.screenshot_shortcuts().count(), 3);
        config.set_optional_hotkey(2, "F7");
        assert_eq!(
            config.screenshot_shortcuts().last(),
            Some((Mode::FullScreen, "F7"))
        );
        assert_eq!(config.screenshot_shortcuts().count(), 4);
        assert!(config.hotkeys().any(|key| key == "F7"));
    }

    #[test]
    fn replies_from_an_older_recorder_still_load() {
        let status: Status = serde_json::from_str(r#"{"recording":true}"#).unwrap();
        assert!(status.recording && status.file_recording.is_none());
        let old = r#"{"version":1,"replay":true,"screenshot_modes":[],"desktop_frame":false}"#;
        let capabilities: Capabilities = serde_json::from_str(old).unwrap();
        assert!(!capabilities.file_recording);
    }

    #[test]
    fn single_window_target_becomes_a_games_list() {
        let config: Config =
            serde_json::from_str(r#"{"window": {"executable": "cs2.exe", "title": "CS2"}}"#)
                .unwrap();
        assert!(!config.auto_detect_games);
        assert!(config.game_rules.is_empty());
        assert_eq!(config.games.len(), 1);
        assert_eq!(config.game("CS2.EXE").unwrap().title, "CS2");
        let none: Config = serde_json::from_str(r#"{"window": null}"#).unwrap();
        assert!(none.games.is_empty());
        let round_trip: Config =
            serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
        assert_eq!(round_trip, config);
    }

    #[test]
    fn window_metadata_is_separate_from_saved_targets() {
        let windows: Response =
            serde_json::from_str(r#"{"Windows":[{"title":"Old","executable":"app.exe"}]}"#)
                .unwrap();
        let Response::Windows(mut rows) = windows else {
            panic!("Expected a window list")
        };
        assert!(rows[0].binary.is_none());
        rows[0].binary = Some("games/app.exe".into());
        let json = serde_json::to_value(&rows[0]).unwrap();
        assert_eq!(json["title"], "Old");
        assert_eq!(json["binary"], "games/app.exe");
        assert!(
            serde_json::to_value(&rows[0].target)
                .unwrap()
                .get("binary")
                .is_none()
        );
    }

    #[test]
    fn only_recording_options_clear_the_replay() {
        let clears = |change: fn(&mut Config)| {
            let config = Config::default();
            let mut new = config.clone();
            change(&mut new);
            assert_ne!(config, new);
            config.clears_replay(&new)
        };
        for change in [
            (|c| c.hotkey = "F9".into()) as fn(&mut Config),
            |c| c.clips_dir = "elsewhere".into(),
            |c| c.voice_clip = true,
            |c| c.notify_on_save = false,
            |c| c.sound_on_save = false,
            |c| c.keep_screenshots = true,
            |c| c.record_hotkey = Some("F8".into()),
            |c| c.last_region_hotkey = Some("F8".into()),
            |c| c.full_screen_hotkey = Some("F8".into()),
            |c| {
                c.save_shortcuts = vec![SaveShortcut {
                    hotkey: "F7".into(),
                    seconds: Some(5),
                }];
            },
            |c| c.cleanup_max_gb = Some(50),
        ] {
            assert!(!clears(change));
        }
        for change in [
            (|c| c.system_volume = 0.5) as fn(&mut Config),
            |c| c.fps = 30,
            |c| c.replay_seconds = 90,
            |c| c.monitor = 1,
        ] {
            assert!(clears(change));
        }
    }

    #[test]
    fn validates_game_rules_and_keeps_new_config_defaults() {
        let mut config = Config::default();
        assert!(config.auto_detect_games);
        let mut rule = GameRule {
            id: "steam:1".into(),
            title: "Sample".into(),
            ignored: false,
            quality: Some(Quality {
                fps: 60,
                bitrate_kbps: 20000,
                output_height: Some(1080),
            }),
        };
        config.game_rules.push(rule.clone());
        config.validate().unwrap();
        let saved = serde_json::to_string(&config).unwrap();
        assert_eq!(serde_json::from_str::<Config>(&saved).unwrap(), config);
        config.game_rules.push(rule.clone());
        assert!(config.validate().unwrap_err().contains("unique"));
        rule.quality.as_mut().unwrap().fps = 0;
        config.game_rules = vec![rule];
        assert!(
            config
                .validate()
                .unwrap_err()
                .starts_with("Game frame rate for Sample")
        );
    }

    #[test]
    fn partial_config_file_falls_back_to_defaults() {
        let config: Config = serde_json::from_str(r#"{"fps": 30}"#).unwrap();
        assert_eq!(config.fps, 30);
        assert_eq!(config.replay_seconds, Config::default().replay_seconds);
    }
}
