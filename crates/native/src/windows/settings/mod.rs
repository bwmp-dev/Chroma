use std::collections::BTreeMap;
use std::io;
use std::mem::discriminant;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use library::config::{self, Field, field_for_error};
use library::recorder::{self, RecorderState};
use library::update::Release;
use library::{audio_test, clips, game_list, platform};
use protocol::{
    AudioDevice, AudioTarget, Check, Config, GameInfo, OpenWindow, Request, Response, VideoCodec,
    WindowTarget,
};
use windows_reactor::*;

use super::annotate::Owner;
use super::shell::{CAPTION_SIZE, Message, SECONDARY_OPACITY, Shell, title};

mod audio;
mod capture;
mod games;
mod rows;
mod saving;
mod setup;
mod sharing;
mod system;
mod update;
mod voice;

use audio::{Levels, Probe, Test, drop_double_discord};
use games::{GameAction, GameEdit, GameForm, GameKey, Games, IconSource, QualityText};
use saving::{ExtraEdit, ShortcutKey, ShortcutText};
use setup::Setup;
use sharing::{Request as SharingRequest, Sharing};
use update::Updates;
use voice::{PhraseEdit, PhraseText};

pub use setup::{Step, is_first_run};
pub use sharing::{Removal, SharingEvent};
pub use update::{CHECK_INTERVAL, UpdateEvent};

const CHEVRON_GLYPH: &str = "\u{E76C}";
/// How long `Work::WaitForLevels` lasts.
pub const LEVELS_INTERVAL: Duration = Duration::from_millis(100);

const WARNING_GLYPH: &str = "\u{E7BA}";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Section {
    #[default]
    Capture,
    Games,
    Audio,
    Saving,
    Voice,
    Sharing,
    Startup,
    SystemCheck,
}

impl Section {
    const ALL: [Self; 8] = [
        Self::Capture,
        Self::Games,
        Self::Audio,
        Self::Saving,
        Self::Voice,
        Self::Sharing,
        Self::Startup,
        Self::SystemCheck,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::Capture => "Capture",
            Self::Games => "Games",
            Self::Audio => "Audio",
            Self::Saving => "Saving",
            Self::Voice => "Voice",
            Self::Sharing => "Sharing",
            Self::Startup => "Startup & updates",
            Self::SystemCheck => "System check",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::Capture => "What gets recorded, and at what quality.",
            Self::Games => "Which games are followed, and at what quality.",
            Self::Audio => "Which sounds end up in your clips.",
            Self::Voice => "Save clips hands-free by saying a phrase.",
            Self::Saving => "How much is kept, and how you save it.",
            Self::Sharing => "Where clips and screenshots are uploaded.",
            Self::Startup => platform::STARTUP_DESCRIPTION,
            Self::SystemCheck => "Make sure recording works on this PC.",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::Capture => "\u{E7F4}",
            Self::Games => "\u{E7FC}",
            Self::Audio => "\u{E767}",
            Self::Saving => "\u{EDA2}",
            Self::Voice => "\u{E720}",
            Self::Sharing => "\u{E72D}",
            Self::Startup => "\u{E7E8}",
            Self::SystemCheck => "\u{E9D9}",
        }
    }
}

/// A changed setting. Numbers are kept as typed, and volumes are in percent.
#[derive(Clone, Debug, PartialEq)]
pub enum Edit {
    Monitor(u32),
    Resolution(Option<u32>),
    FrameRate(String),
    Bitrate(String),
    Codec(VideoCodec),
    AutoDetect(bool),
    Game(GameEdit),
    ReplayLength(String),
    Shortcut(usize, String),
    /// Empty if there is none.
    RecordShortcut(String),
    ExtraShortcuts(Vec<ShortcutText>),
    Notify(bool),
    Sound(bool),
    KeepScreenshots(bool),
    ClipsFolder(PathBuf),
    SizeLimit(Option<String>),
    AgeLimit(Option<String>),
    ScreenshotsOnly(bool),
    SystemAudio(bool),
    AudioSource(AudioTarget),
    SystemVolume(u32),
    Discord(bool),
    DiscordVolume(u32),
    Mic(bool),
    MicDevice(Option<String>),
    MicVolume(u32),
    SeparateTracks(bool),
    Voice(bool),
    VoiceDevice(Option<String>),
    Phrases(Vec<PhraseText>),
}

fn percent(volume: f32) -> u32 {
    (volume * 100.0).round() as u32
}

fn volume(percent: u32) -> f32 {
    percent as f32 / 100.0
}

fn number(text: &str, name: &str) -> Result<u32, String> {
    let number = text.trim().parse();
    number.map_err(|_| format!("{name} must be a whole number."))
}

impl Edit {
    fn apply(&self, config: &mut Config) -> Result<(), String> {
        let limit =
            |text: &Option<String>, name| text.as_ref().map(|text| number(text, name)).transpose();
        match self {
            Self::Monitor(monitor) => config.monitor = *monitor,
            Self::Resolution(height) => config.output_height = *height,
            Self::FrameRate(text) => config.fps = number(text, "Frame rate")?,
            Self::Bitrate(text) => config.bitrate_kbps = number(text, "Bitrate")?,
            Self::Codec(codec) => config.codec = *codec,
            Self::AutoDetect(on) => config.auto_detect_games = *on,
            Self::Game(edit) => edit.apply(config)?,
            Self::ReplayLength(text) => config.replay_seconds = number(text, "Replay length")?,
            Self::Shortcut(0, text) => config.hotkey = text.trim().into(),
            Self::Shortcut(index, text) => {
                config.screenshot_hotkeys[index - 1] = text.trim().into();
            }
            Self::RecordShortcut(text) => {
                config.record_hotkey =
                    Some(text.trim().to_string()).filter(|text| !text.is_empty());
            }
            Self::ExtraShortcuts(texts) => config.save_shortcuts = saving::parse(texts)?,
            Self::Notify(on) => config.notify_on_save = *on,
            Self::Sound(on) => config.sound_on_save = *on,
            Self::KeepScreenshots(on) => config.keep_screenshots = *on,
            Self::ClipsFolder(folder) => config.clips_dir.clone_from(folder),
            Self::SizeLimit(text) => config.cleanup_max_gb = limit(text, "Folder size limit")?,
            Self::AgeLimit(text) => config.cleanup_max_days = limit(text, "Age limit")?,
            Self::ScreenshotsOnly(on) => config.screenshots_only = *on,
            Self::SystemAudio(on) => {
                config.capture_system_audio = *on;
                drop_double_discord(*on, &config.audio_target, &mut config.capture_discord);
            }
            Self::AudioSource(source) => {
                config.audio_target = source.clone();
                let system_audio = config.capture_system_audio;
                drop_double_discord(system_audio, source, &mut config.capture_discord);
            }
            Self::SystemVolume(percent) => config.system_volume = volume(*percent),
            Self::Discord(on) => config.capture_discord = *on,
            Self::DiscordVolume(percent) => config.discord_volume = volume(*percent),
            Self::Mic(on) => config.capture_mic = *on,
            Self::MicDevice(device) => config.mic_device.clone_from(device),
            Self::MicVolume(percent) => config.mic_volume = volume(*percent),
            Self::SeparateTracks(on) => config.separate_audio_tracks = *on,
            Self::Voice(on) => config.voice_clip = *on,
            Self::VoiceDevice(device) => config.voice_device.clone_from(device),
            Self::Phrases(texts) => config.voice_phrases = voice::parse(texts)?,
        }
        Ok(())
    }

    fn put(self, form: &mut Form) {
        match self {
            Self::Monitor(monitor) => form.monitor = monitor,
            Self::Resolution(height) => form.resolution = height,
            Self::FrameRate(text) => form.frame_rate = text,
            Self::Bitrate(text) => form.bitrate = text,
            Self::Codec(codec) => form.codec = codec,
            Self::AutoDetect(on) => form.auto_detect = on,
            Self::Game(edit) => edit.put(&mut form.games),
            Self::ReplayLength(text) => form.replay_length = text,
            Self::Shortcut(index, text) => form.shortcuts[index] = text,
            Self::RecordShortcut(text) => form.record_shortcut = text,
            Self::ExtraShortcuts(texts) => form.extra_shortcuts = texts,
            Self::Notify(on) => form.notify = on,
            Self::Sound(on) => form.sound = on,
            Self::KeepScreenshots(on) => form.keep_screenshots = on,
            Self::ClipsFolder(folder) => form.clips_folder = folder,
            Self::SizeLimit(text) => form.size_limit = text,
            Self::AgeLimit(text) => form.age_limit = text,
            Self::ScreenshotsOnly(on) => form.screenshots_only = on,
            Self::SystemAudio(on) => {
                form.system_audio = on;
                drop_double_discord(on, &form.audio_source, &mut form.discord);
            }
            Self::AudioSource(source) => {
                drop_double_discord(form.system_audio, &source, &mut form.discord);
                form.audio_source = source;
            }
            Self::SystemVolume(percent) => form.system_volume = percent,
            Self::Discord(on) => form.discord = on,
            Self::DiscordVolume(percent) => form.discord_volume = percent,
            Self::Mic(on) => form.mic = on,
            Self::MicDevice(device) => form.mic_device = device,
            Self::MicVolume(percent) => form.mic_volume = percent,
            Self::SeparateTracks(on) => form.separate_tracks = on,
            Self::Voice(on) => form.voice = on,
            Self::VoiceDevice(device) => form.voice_device = device,
            Self::Phrases(phrases) => form.phrases = phrases,
        }
    }

    fn same_setting(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Shortcut(a, _), Self::Shortcut(b, _)) => a == b,
            (Self::Game(a), Self::Game(b)) => a.same_setting(b),
            _ => discriminant(self) == discriminant(other),
        }
    }

    fn section(&self) -> Section {
        match self {
            Self::Monitor(_)
            | Self::Resolution(_)
            | Self::FrameRate(_)
            | Self::Bitrate(_)
            | Self::Codec(_) => Section::Capture,
            Self::AutoDetect(_) | Self::Game(_) => Section::Games,
            Self::ReplayLength(_)
            | Self::Shortcut(..)
            | Self::RecordShortcut(_)
            | Self::ExtraShortcuts(_)
            | Self::Notify(_)
            | Self::Sound(_)
            | Self::KeepScreenshots(_)
            | Self::ClipsFolder(_)
            | Self::SizeLimit(_)
            | Self::AgeLimit(_) => Section::Saving,
            Self::ScreenshotsOnly(_) => Section::Startup,
            Self::SystemAudio(_)
            | Self::AudioSource(_)
            | Self::SystemVolume(_)
            | Self::Discord(_)
            | Self::DiscordVolume(_)
            | Self::Mic(_)
            | Self::MicDevice(_)
            | Self::MicVolume(_)
            | Self::SeparateTracks(_) => Section::Audio,
            Self::Voice(_) | Self::VoiceDevice(_) | Self::Phrases(_) => Section::Voice,
        }
    }

    fn field(&self) -> Option<Field> {
        Some(match self {
            Self::Resolution(_) => Field::Resolution,
            Self::FrameRate(_) => Field::FrameRate,
            Self::Bitrate(_) => Field::Bitrate,
            Self::Game(_) => Field::Games,
            Self::ReplayLength(_) => Field::ReplayLength,
            Self::Shortcut(index, _) => Field::Shortcut(*index),
            Self::RecordShortcut(_) => Field::RecordShortcut,
            Self::ExtraShortcuts(_) => Field::ExtraShortcuts,
            Self::ClipsFolder(_) => Field::ClipsFolder,
            Self::SizeLimit(_) => Field::FolderSizeLimit,
            Self::AgeLimit(_) => Field::AgeLimit,
            Self::MicVolume(_) => Field::MicVolume,
            Self::Voice(_) | Self::Phrases(_) => Field::Phrases,
            _ => return None,
        })
    }
}

/// What the controls show: the saved settings with the user's changes.
#[derive(Clone, Debug, PartialEq)]
pub struct Form {
    monitor: u32,
    resolution: Option<u32>,
    frame_rate: String,
    bitrate: String,
    codec: VideoCodec,
    auto_detect: bool,
    games: GameForm,
    replay_length: String,
    shortcuts: [String; 4],
    record_shortcut: String,
    extra_shortcuts: Vec<ShortcutText>,
    notify: bool,
    sound: bool,
    keep_screenshots: bool,
    clips_folder: PathBuf,
    size_limit: Option<String>,
    age_limit: Option<String>,
    screenshots_only: bool,
    system_audio: bool,
    audio_source: AudioTarget,
    system_volume: u32,
    discord: bool,
    discord_volume: u32,
    mic: bool,
    mic_device: Option<String>,
    mic_volume: u32,
    separate_tracks: bool,
    voice: bool,
    voice_device: Option<String>,
    phrases: Vec<PhraseText>,
}

impl From<&Config> for Form {
    fn from(config: &Config) -> Self {
        let [region, controls, active] = config.screenshot_hotkeys.clone();
        Self {
            monitor: config.monitor,
            resolution: config.output_height,
            frame_rate: config.fps.to_string(),
            bitrate: config.bitrate_kbps.to_string(),
            codec: config.codec,
            auto_detect: config.auto_detect_games,
            games: config.into(),
            replay_length: config.replay_seconds.to_string(),
            shortcuts: [config.hotkey.clone(), region, controls, active],
            record_shortcut: config.record_hotkey.clone().unwrap_or_default(),
            extra_shortcuts: config.save_shortcuts.iter().map(Into::into).collect(),
            notify: config.notify_on_save,
            sound: config.sound_on_save,
            keep_screenshots: config.keep_screenshots,
            clips_folder: config.clips_dir.clone(),
            size_limit: config.cleanup_max_gb.map(|gb| gb.to_string()),
            age_limit: config.cleanup_max_days.map(|days| days.to_string()),
            screenshots_only: config.screenshots_only,
            system_audio: config.capture_system_audio,
            audio_source: config.audio_target.clone(),
            system_volume: percent(config.system_volume),
            discord: config.capture_discord,
            discord_volume: percent(config.discord_volume),
            mic: config.capture_mic,
            mic_device: config.mic_device.clone(),
            mic_volume: percent(config.mic_volume),
            separate_tracks: config.separate_audio_tracks,
            voice: config.voice_clip,
            voice_device: config.voice_device.clone(),
            phrases: config.voice_phrases.iter().map(Into::into).collect(),
        }
    }
}

struct Draft {
    edit: Edit,
    /// Whether to save it, instead of waiting for the user to apply it.
    send: bool,
}

struct Problem {
    /// The setting it is about, if known.
    field: Option<Field>,
    text: String,
}

/// What an error is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Action {
    Startup,
    OpenFolder,
    /// Saving a change whose page is no longer open.
    Save,
    Sharing,
}

/// The buttons that open and close a section.
#[derive(Default)]
struct Buttons {
    sections: [ElementRef<Button>; Section::ALL.len()],
    back: ElementRef<Button>,
    forward: ElementRef<Button>,
}

/// What the settings page shows. `Shell` owns it, so leaving the page loses no result.
#[derive(Default)]
pub struct Settings {
    section: Option<Section>,
    /// The settings in effect, or `None` until read.
    saved: Option<Config>,
    /// The section that was open last, whose button takes the focus after it closes.
    last: Section,
    buttons: Buttons,
    /// Why the settings can't be read.
    unreadable: Option<String>,
    /// Raised by each read and save of the settings, so replies to earlier reads are ignored.
    config_reads: u32,
    drafts: Vec<Draft>,
    /// The changes being saved. Later ones wait, so that they arrive in order.
    saving: Vec<Edit>,
    /// Whether the user asked for the save, which may restart the recording.
    applying: bool,
    problem: Option<Problem>,
    /// The shortcut that takes the next key press.
    recording: Option<ShortcutKey>,
    /// Whether the dialog to choose the clips folder is open.
    browsing: bool,
    monitors: Vec<String>,
    microphones: Vec<AudioDevice>,
    windows: Vec<OpenWindow>,
    /// Why the open windows aren't known.
    windows_note: Option<String>,
    games: Games,
    /// The latest levels, or `None` while there are none to show.
    levels: Option<Levels>,
    /// Whether the levels are being read or soon will be.
    measuring: bool,
    test: Test,
    sharing: Sharing,
    /// Shown in place of the open section.
    setup: Option<Setup>,
    /// Raised by each test and when its result is no longer wanted, so older replies are ignored.
    tests: u32,
    checks: Option<Result<Vec<Check>, String>>,
    checking: bool,
    updates: Updates,
    /// `None` until read.
    autostart: Option<bool>,
    /// The position being saved, shown until the result is known.
    saving_autostart: Option<bool>,
    /// Raised each time the page opens, so replies to earlier reads are ignored.
    autostart_reads: u32,
    /// Whether startup was changed after the latest read began.
    autostart_changed: bool,
    /// The latest error of each action.
    errors: BTreeMap<Action, String>,
}

pub enum Event {
    /// The settings page opened.
    Open,
    Show(Section),
    /// Return to the list of sections.
    Close,
    OpenSetup,
    /// Chroma has no settings yet.
    FirstRun,
    SetupAutostart(bool),
    /// Return to the previous step, or cancel setup on its first one.
    SetupBack,
    SetupContinue,
    /// `autostart_reads` when it was asked for, and whether it is on.
    AutostartLoaded(u32, bool),
    Toggle(bool),
    AutostartSaved(Result<(), String>),
    /// `config_reads` when it was asked for.
    ConfigLoaded(u32, Result<Box<Config>, String>),
    Reload,
    MonitorsLoaded(Vec<String>),
    MicrophonesLoaded(Vec<AudioDevice>),
    WindowsLoaded(Result<Vec<OpenWindow>, String>),
    Game(GameAction),
    /// The number of the scan, the games, and a note about them.
    GamesFound(u32, Vec<GameInfo>, Option<&'static str>),
    IconsLoaded(Vec<(GameKey, Option<EncodedImage>)>),
    RefreshAudio,
    Levels(Probe, Option<Levels>),
    LevelsDue,
    TestAudio,
    /// `tests` when it was started, and the samples.
    Tested(u32, Result<Vec<i16>, String>),
    PlayTest,
    Played(u32, bool),
    Edit(Edit),
    Phrase(PhraseEdit),
    ExtraShortcut(ExtraEdit),
    Apply,
    Discard,
    /// The settings in effect after a save.
    Saved(Result<Box<Config>, String>),
    /// Take the next key press as this shortcut, or stop if it already does.
    Record(ShortcutKey),
    /// The pressed shortcut, or `None` if it can't be one.
    Recorded(Option<String>),
    StopRecording,
    Browse,
    Browsed(Option<PathBuf>),
    OpenFolder,
    FolderOpened(Result<(), String>),
    Sharing(SharingEvent),
    Check,
    Checked(Result<Vec<Check>, String>),
    Update(UpdateEvent),
    DismissError(Action),
}

/// What `Shell` must do in the background after an event.
#[derive(Debug, PartialEq)]
pub enum Work {
    ReadAutostart(u32),
    SaveAutostart(bool),
    ReadConfig(u32),
    ListMonitors,
    ListMicrophones,
    ListWindows,
    FindGames(u32),
    LoadIcons(Vec<IconSource>),
    ReadLevels(Probe),
    /// Send `Event::LevelsDue` after `LEVELS_INTERVAL`. `Shell` does this itself.
    WaitForLevels,
    TestAudio(u32),
    PlayTest(u32, Arc<[i16]>),
    Save(Vec<Edit>),
    Browse(PathBuf),
    OpenFolder(PathBuf),
    Sharing(SharingRequest),
    /// The upload and its link.
    CopyLink(String, String),
    /// Ask before moving it to Trash. `Shell` does this itself.
    AskToRemove(Removal),
    /// `Shell` does this itself.
    ShowLibrary,
    Check,
    CheckForUpdate,
    /// Send `UpdateEvent::Check` after `CHECK_INTERVAL`. `Shell` does this itself.
    WaitToCheckForUpdate,
    PrepareUpdate(Release),
    /// Call `Settings::install_update`. `Shell` does this itself.
    InstallUpdate,
    OpenRelease(String),
}

impl Settings {
    pub fn handle(&mut self, event: Event) -> Vec<Work> {
        let mut work = self.update(event);
        work.extend(self.measure());
        if self.section == Some(Section::Games)
            && let (Some(saved), Some(form)) = (&self.saved, self.form())
        {
            self.games.refresh(saved, &form.games, &self.windows);
            work.extend(self.games.next_icons().map(Work::LoadIcons));
        }
        work
    }

    fn update(&mut self, event: Event) -> Vec<Work> {
        match event {
            Event::Open => {
                self.autostart_changed = false;
                self.autostart_reads += 1;
                let mut work = vec![Work::ReadAutostart(self.autostart_reads)];
                work.extend(self.read_config());
                work.extend(self.check());
                return work;
            }
            Event::Show(section) => {
                self.leave();
                self.section = Some(section);
                self.last = section;
                let mut work = self.read_config();
                match section {
                    Section::Capture => work.push(Work::ListMonitors),
                    Section::Games => work.extend(self.find_games()),
                    Section::Audio => work.extend([Work::ListMicrophones, Work::ListWindows]),
                    Section::Voice => work.push(Work::ListMicrophones),
                    Section::Sharing => work.extend(self.sharing.open()),
                    Section::Saving | Section::Startup | Section::SystemCheck => {}
                }
                return work;
            }
            Event::Close => {
                self.leave();
                self.section = None;
            }
            Event::OpenSetup => self.open_setup(),
            Event::FirstRun => self.open_first_setup(),
            Event::SetupAutostart(on) => {
                let current = self.autostart_on();
                if let Some(setup) = &mut self.setup {
                    setup.autostart = Some(on).filter(|on| *on != current);
                }
            }
            Event::SetupBack => return self.back_in_setup(),
            Event::SetupContinue => return self.continue_setup(),
            Event::AutostartLoaded(read, enabled) => {
                if read == self.autostart_reads && !self.autostart_changed {
                    self.autostart = Some(enabled);
                }
            }
            Event::Toggle(enabled) if !self.autostart_locked() => {
                if enabled != self.autostart_on() {
                    self.saving_autostart = Some(enabled);
                    return vec![Work::SaveAutostart(enabled)];
                }
            }
            Event::Toggle(_) => {}
            Event::AutostartSaved(result) => {
                self.autostart_changed = true;
                let saved = self.saving_autostart.take();
                if result.is_ok() {
                    self.autostart = saved;
                }
                self.finish(Action::Startup, result);
            }
            Event::ConfigLoaded(read, _) if read != self.config_reads => {}
            Event::ConfigLoaded(_, Ok(config)) => {
                self.saved = Some(*config);
                self.unreadable = None;
            }
            Event::ConfigLoaded(_, Err(e)) => {
                self.saved = None;
                self.drafts.clear();
                self.unreadable = Some(e);
            }
            Event::Reload => return self.read_config(),
            Event::MonitorsLoaded(monitors) => self.monitors = monitors,
            Event::MicrophonesLoaded(microphones) => self.microphones = microphones,
            Event::WindowsLoaded(Ok(windows)) => {
                self.windows = windows;
                self.windows_note = None;
            }
            Event::WindowsLoaded(Err(e)) => {
                self.windows.clear();
                self.windows_note = Some(e);
            }
            Event::Game(action) => return self.act(action),
            Event::GamesFound(scan, games, note) => self.games.found(scan, games, note),
            Event::IconsLoaded(icons) => self.games.icons_loaded(icons),
            Event::RefreshAudio => return vec![Work::ListMicrophones, Work::ListWindows],
            Event::Levels(probe, levels) => {
                self.levels = levels.filter(|_| self.probe() == Some(probe));
                return vec![Work::WaitForLevels];
            }
            Event::LevelsDue => self.measuring = false,
            Event::TestAudio if self.can_test() => {
                self.tests += 1;
                self.test = Test::Recording;
                return vec![Work::TestAudio(self.tests)];
            }
            Event::TestAudio => {}
            Event::Tested(test, result) if test == self.tests => {
                self.test = match result {
                    Ok(samples) => Test::Ready(samples.into()),
                    Err(e) => Test::Failed(e),
                };
            }
            Event::PlayTest => {
                if let Test::Ready(samples) = &self.test {
                    let samples = Arc::clone(samples);
                    self.test = Test::Playing(Arc::clone(&samples));
                    return vec![Work::PlayTest(self.tests, samples)];
                }
            }
            Event::Played(test, played) if test == self.tests => {
                self.test = match std::mem::take(&mut self.test) {
                    Test::Playing(samples) if played => Test::Ready(samples),
                    _ => Test::Failed("Couldn't play the sample.".into()),
                };
            }
            Event::Tested(..) | Event::Played(..) => {}
            Event::Edit(edit) => {
                let send = match edit {
                    Edit::Notify(_) | Edit::Sound(_) | Edit::Voice(_) | Edit::VoiceDevice(_) => {
                        true
                    }
                    Edit::KeepScreenshots(_) => !self.starts_cleanup(&edit),
                    _ => false,
                };
                return self.change(edit, send);
            }
            Event::Phrase(edit) => {
                if let Some(form) = self.form() {
                    let mut phrases = form.phrases;
                    edit.apply(&mut phrases);
                    return self.change(Edit::Phrases(phrases), false);
                }
            }
            Event::ExtraShortcut(edit) => {
                if matches!(edit, ExtraEdit::Remove(_)) {
                    self.recording = None;
                }
                return self.change_extra(edit);
            }
            Event::Apply => {
                self.problem = None;
                self.applying = true;
                self.drafts.iter_mut().for_each(|draft| draft.send = true);
                return self.save();
            }
            Event::Discard => {
                self.drafts.retain(|draft| draft.send);
                self.problem = None;
                if let Some(setup) = &mut self.setup {
                    setup.autostart = None;
                }
            }
            Event::Saved(result) => return self.saved(result),
            Event::Record(key) => {
                self.problem = None;
                self.recording = (self.recording != Some(key)).then_some(key);
            }
            Event::Recorded(text) => {
                let Some(key) = self.recording.take() else {
                    return Vec::new();
                };
                if let Some(text) = text {
                    return match key {
                        ShortcutKey::Main(index) => self.change(Edit::Shortcut(index, text), true),
                        ShortcutKey::Record => self.change(Edit::RecordShortcut(text), true),
                        ShortcutKey::Extra(index) => {
                            self.change_extra(ExtraEdit::Hotkey(index, text))
                        }
                    };
                }
                self.problem = Some(Problem {
                    field: Some(key.field()),
                    text: "That key can't be used in a shortcut.".into(),
                });
            }
            Event::StopRecording => self.recording = None,
            Event::Browse => {
                if let Some(config) = self.saved.as_ref().filter(|_| !self.browsing) {
                    self.browsing = true;
                    return vec![Work::Browse(config.clips_dir.clone())];
                }
            }
            Event::Browsed(folder) => {
                self.browsing = false;
                if let Some(folder) = folder {
                    return self.change(Edit::ClipsFolder(folder), true);
                }
            }
            Event::OpenFolder => {
                let folder = self.saved.iter().map(|config| config.clips_dir.clone());
                return folder.map(Work::OpenFolder).collect();
            }
            Event::FolderOpened(result) => self.finish(Action::OpenFolder, result),
            Event::Sharing(event) => {
                let shown = self.section == Some(Section::Sharing);
                return self.share(event, shown).into_iter().collect();
            }
            Event::Check => return self.check(),
            Event::Checked(checks) => {
                self.checking = false;
                self.checks = Some(checks);
            }
            Event::Update(event) => return self.updates.handle(event).into_iter().collect(),
            Event::DismissError(action) => _ = self.errors.remove(&action),
        }
        Vec::new()
    }

    fn change_extra(&mut self, edit: ExtraEdit) -> Vec<Work> {
        let Some(form) = self.form() else {
            return Vec::new();
        };
        let mut shortcuts = form.extra_shortcuts;
        edit.apply(&mut shortcuts);
        self.change(Edit::ExtraShortcuts(shortcuts), false)
    }

    fn leave(&mut self) {
        self.drafts.retain(|draft| draft.send);
        self.problem = None;
        self.recording = None;
        self.levels = None;
        self.forget_test();
        self.games.reset_view();
        self.sharing.leave();
        self.setup = None;
    }

    fn find_games(&mut self) -> [Work; 2] {
        [Work::FindGames(self.games.scan()), Work::ListWindows]
    }

    fn act(&mut self, action: GameAction) -> Vec<Work> {
        let Some(form) = self.form() else {
            return Vec::new();
        };
        match action {
            GameAction::Search(text) => self.games.search(text),
            GameAction::Filter(filter) => self.games.filter(filter),
            GameAction::Expand(key, expanded) => self.games.expand(key, expanded),
            GameAction::ShowMore => self.games.show_more(),
            GameAction::Refresh => return self.find_games().into(),
            GameAction::Add(target) => {
                self.games.reset_view();
                self.games.expand((&target).into(), true);
                return self.change(Edit::Game(GameEdit::Listed(target, true)), false);
            }
            GameAction::Remove(key) => {
                let GameKey::Added { executable, title } = &key else {
                    return Vec::new();
                };
                let target = WindowTarget {
                    executable: executable.clone(),
                    title: title.clone(),
                    quality: None,
                };
                let quality = |edit: &Edit| matches!(edit, Edit::Game(e) if e.is_quality_of(&key));
                self.drafts.retain(|draft| !quality(&draft.edit));
                return self.change(Edit::Game(GameEdit::Listed(target, false)), false);
            }
            GameAction::Ignore(key, ignored) => return self.ignore(key, ignored),
            GameAction::Customize(key, on) => {
                let quality = on.then_some(QualityText {
                    frame_rate: form.frame_rate,
                    bitrate: form.bitrate,
                    resolution: form.resolution,
                });
                if on != form.games.has_quality(&key) {
                    return self.change_quality(key, quality);
                }
            }
            GameAction::FrameRate(key, text) => {
                return self.edit_quality(key, |quality| quality.frame_rate = text);
            }
            GameAction::Bitrate(key, text) => {
                return self.edit_quality(key, |quality| quality.bitrate = text);
            }
            GameAction::Resolution(key, height) => {
                return self.edit_quality(key, |quality| quality.resolution = height);
            }
        }
        Vec::new()
    }

    fn edit_quality(&mut self, key: GameKey, edit: impl FnOnce(&mut QualityText)) -> Vec<Work> {
        // A row may still report its numbers after its own quality was turned off.
        let Some(mut quality) = self.form().and_then(|form| form.games.quality(&key)) else {
            return Vec::new();
        };
        edit(&mut quality);
        self.change_quality(key, Some(quality))
    }

    fn change_quality(&mut self, key: GameKey, quality: Option<QualityText>) -> Vec<Work> {
        let Some(title) = self.games.title(&key) else {
            return Vec::new();
        };
        let edit = GameEdit::Quality {
            key,
            title,
            quality,
        };
        self.change(Edit::Game(edit), false)
    }

    fn ignore(&mut self, key: GameKey, ignored: bool) -> Vec<Work> {
        let (GameKey::Found(id), Some(title)) = (&key, self.games.title(&key)) else {
            return Vec::new();
        };
        // An ignored game hides its quality, so an error there couldn't be corrected.
        if let Some(text) = self
            .error()
            .filter(|e| ignored && self.games.has_error(&key, e))
        {
            let field = Some(Field::Games);
            self.problem = Some(Problem { field, text });
            return Vec::new();
        }
        let edit = GameEdit::Ignored {
            id: id.clone(),
            title,
            ignored,
        };
        self.games.expand(key, false);
        self.change(Edit::Game(edit), false)
    }

    /// Why the changes can't be applied, if so.
    fn error(&self) -> Option<String> {
        let mut config = self.saved.clone()?;
        let mut edits = self.drafts.iter().map(|draft| &draft.edit);
        let result = edits.try_for_each(|edit| edit.apply(&mut config));
        result.and_then(|()| config.validate()).err()
    }

    fn forget_test(&mut self) {
        self.tests += 1;
        self.test = Test::Idle;
    }

    fn probe(&self) -> Option<Probe> {
        let form = self.form()?;
        // Nothing is listened to then.
        if self.saved.as_ref()?.screenshots_only {
            return None;
        }
        match self.section? {
            Section::Audio => Some(Probe {
                input: form.mic.then_some(form.mic_device),
                recorder: true,
            }),
            Section::Voice if form.voice => Some(Probe {
                input: Some(form.voice_device.or(form.mic_device)),
                recorder: false,
            }),
            _ => None,
        }
    }

    fn measure(&mut self) -> Option<Work> {
        if self.measuring {
            return None;
        }
        let probe = self.probe()?;
        self.measuring = true;
        Some(Work::ReadLevels(probe))
    }

    fn records_audio(&self) -> bool {
        self.levels.as_ref().is_some_and(|levels| {
            let sources = &levels.recorder;
            sources.system.is_some() || sources.discord.is_some() || sources.mic.is_some()
        })
    }

    fn can_test(&self) -> bool {
        let busy = matches!(self.test, Test::Recording | Test::Playing(_));
        !busy && !self.has_pending() && self.saving.is_empty() && self.records_audio()
    }

    fn read_config(&mut self) -> Vec<Work> {
        // The reply to a save carries the settings too.
        if !self.saving.is_empty() {
            return Vec::new();
        }
        self.config_reads += 1;
        vec![Work::ReadConfig(self.config_reads)]
    }

    fn check(&mut self) -> Vec<Work> {
        if self.checking {
            return Vec::new();
        }
        self.checking = true;
        vec![Work::Check]
    }

    fn change(&mut self, edit: Edit, send: bool) -> Vec<Work> {
        let send = send && self.setup.is_none();
        let Some(form) = self.form() else {
            return Vec::new();
        };
        let mut changed = form.clone();
        edit.clone().put(&mut changed);
        let retry = send && self.drafts.iter().any(|d| d.edit == edit && !d.send);
        // Controls also report the values they are given.
        if changed == form && !retry {
            return Vec::new();
        }
        self.problem
            .take_if(|problem| problem.field == edit.field());
        self.drafts.retain(|draft| !draft.edit.same_setting(&edit));
        self.drafts.push(Draft { edit, send });
        if self.setup.is_some() {
            return Vec::new();
        }
        self.save()
    }

    fn save(&mut self) -> Vec<Work> {
        if !self.saving.is_empty() {
            return Vec::new();
        }
        let sent = self.drafts.iter().filter(|draft| draft.send);
        self.saving = sent.map(|draft| draft.edit.clone()).collect();
        if self.saving.is_empty() {
            self.applying = false;
            return Vec::new();
        }
        self.config_reads += 1;
        vec![Work::Save(self.saving.clone())]
    }

    fn saved(&mut self, result: Result<Box<Config>, String>) -> Vec<Work> {
        let saving = std::mem::take(&mut self.saving);
        let mut work = Vec::new();
        match result {
            Ok(config) => {
                self.drafts.retain(|draft| !saving.contains(&draft.edit));
                self.saved = Some(*config);
                self.errors.remove(&Action::Save);
                self.forget_test();
                work.extend(self.check());
                work.extend(self.setup_saved());
            }
            Err(text) => {
                let failed = |draft: &Draft| saving.contains(&draft.edit);
                let shown = |edit: &Edit| Some(edit.section()) == self.section;
                if self.setup.is_some() || saving.iter().any(shown) {
                    let failed = self.drafts.iter_mut().filter(|draft| failed(draft));
                    failed.for_each(|draft| draft.send = false);
                    let field = field_for_error(&text);
                    if let Some(form) = self.form().filter(|_| field == Some(Field::Games)) {
                        self.games.show_error(&text, &form.games);
                    }
                    self.problem = Some(Problem { field, text });
                } else {
                    self.drafts.retain(|draft| !failed(draft));
                    self.finish(Action::Save, Err(text));
                }
            }
        }
        work.extend(self.save());
        work
    }

    fn finish(&mut self, action: Action, result: Result<(), String>) {
        let Err(e) = result else {
            self.errors.remove(&action);
            return;
        };
        let text = match action {
            Action::Startup => format!("Couldn't change startup: {e}"),
            Action::OpenFolder => format!("Couldn't open the clips folder: {e}"),
            Action::Save => format!("Couldn't save the settings: {e}"),
            Action::Sharing => e,
        };
        self.errors.insert(action, text);
    }

    pub fn errors(&self) -> impl Iterator<Item = (Action, &str)> {
        self.errors
            .iter()
            .map(|(action, error)| (*action, error.as_str()))
    }

    /// Whether changes wait for the user to apply them.
    pub fn has_pending(&self) -> bool {
        if self.setup.as_ref().is_some_and(|s| s.autostart.is_some()) {
            return true;
        }
        let Some(saved) = &self.saved else {
            return false;
        };
        let suggested = self.setup.as_ref().and_then(Setup::suggestion);
        self.pending().any(|edit| {
            if suggested.as_ref() == Some(edit) {
                return false;
            }
            let mut config = saved.clone();
            edit.apply(&mut config).is_err() || config != *saved
        })
    }

    fn pending(&self) -> impl Iterator<Item = &Edit> {
        let waiting = self.drafts.iter().filter(|draft| !draft.send);
        waiting.map(|draft| &draft.edit)
    }

    /// The open section, or `None` while the list of them is shown.
    pub fn section(&self) -> Option<Section> {
        self.section
    }

    pub fn is_recording(&self) -> bool {
        self.recording.is_some()
    }

    /// The button to focus after a section or a step of setup opened or closed.
    pub fn focus_target(&self) -> &ElementRef<Button> {
        if self.setup.is_some() {
            return &self.buttons.forward;
        }
        let mut buttons = Section::ALL.iter().zip(&self.buttons.sections);
        let opened = buttons.find(|(section, _)| self.section.is_none() && **section == self.last);
        opened.map_or(&self.buttons.back, |(_, button)| button)
    }

    fn form(&self) -> Option<Form> {
        let mut form = Form::from(self.saved.as_ref()?);
        for draft in &self.drafts {
            draft.edit.clone().put(&mut form);
        }
        Some(form)
    }

    fn problem(&self, field: Field) -> Option<&str> {
        let problem = self.problem.as_ref();
        problem
            .filter(|problem| problem.field == Some(field))
            .map(|problem| problem.text.as_str())
    }

    /// Whether a change makes limits apply that don't yet, which deletes files.
    fn starts_cleanup(&self, edit: &Edit) -> bool {
        self.saved.as_ref().is_some_and(|saved| {
            let mut config = saved.clone();
            edit.apply(&mut config).is_ok() && cleans_up(&config) && !cleans_up(saved)
        })
    }

    /// What applying the changes does beyond saving them.
    fn consequence(&self, running: bool) -> &'static str {
        let Some(saved) = &self.saved else {
            return "";
        };
        let mut config = saved.clone();
        if self.pending().any(|edit| edit.apply(&mut config).is_err()) {
            return "";
        }
        let limit = |new: Option<u32>, old: Option<u32>| new.is_some() && new != old;
        if limit(config.cleanup_max_gb, saved.cleanup_max_gb)
            || limit(config.cleanup_max_days, saved.cleanup_max_days)
            || cleans_up(&config) && !cleans_up(saved)
        {
            "Clips and screenshots beyond the limits are permanently deleted."
        } else if running && saved.clears_replay(&config) {
            "Applying them restarts the recording and empties the current replay."
        } else {
            ""
        }
    }

    fn autostart_on(&self) -> bool {
        self.saving_autostart.or(self.autostart).unwrap_or(false)
    }

    fn autostart_locked(&self) -> bool {
        self.autostart.is_none() || self.saving_autostart.is_some()
    }
}

fn cleans_up(config: &Config) -> bool {
    (!config.screenshots_only || config.keep_screenshots)
        && (config.cleanup_max_gb.is_some() || config.cleanup_max_days.is_some())
}

/// Does work in the background and returns what came of it.
pub fn run(work: Work, app: &str, owner: Option<Owner>) -> Event {
    match work {
        Work::ReadAutostart(read) => Event::AutostartLoaded(read, platform::autostart_enabled(app)),
        Work::SaveAutostart(enabled) => {
            Event::AutostartSaved(platform::set_autostart(app, enabled).map_err(|e| e.to_string()))
        }
        Work::ReadConfig(read) => Event::ConfigLoaded(read, recorder::config().map(Box::new)),
        Work::ListMonitors => Event::MonitorsLoaded(match protocol::send(&Request::ListMonitors) {
            Ok(Response::Monitors(monitors)) => monitors,
            // The saved monitor is still listed.
            _ => Vec::new(),
        }),
        Work::ListMicrophones => {
            Event::MicrophonesLoaded(match protocol::send(&Request::ListMicrophones) {
                Ok(Response::Microphones(microphones)) => microphones,
                // The saved one is still listed.
                _ => Vec::new(),
            })
        }
        Work::ListWindows => Event::WindowsLoaded(match protocol::send(&Request::ListWindows) {
            Ok(Response::Windows(windows)) => Ok(windows),
            Ok(Response::Error(e)) => Err(e),
            Ok(other) => Err(format!("Unexpected response from the recorder: {other:?}")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                Err("Start the recorder to list open apps.".into())
            }
            Err(e) => Err(format!("Couldn't list open apps: {e}")),
        }),
        Work::FindGames(scan) => {
            let (games, note) = game_list::find();
            Event::GamesFound(scan, games, note)
        }
        Work::LoadIcons(icons) => {
            Event::IconsLoaded(icons.into_iter().map(IconSource::load).collect())
        }
        Work::ReadLevels(probe) => {
            let levels = audio::read_levels(&probe, owner);
            Event::Levels(probe, levels)
        }
        Work::WaitForLevels => Event::LevelsDue,
        Work::TestAudio(test) => Event::Tested(test, audio_test::record()),
        Work::PlayTest(test, samples) => Event::Played(test, audio_test::play(&samples)),
        Work::Save(edits) => {
            let result = config::edit(|config| edits.iter().try_for_each(|e| e.apply(config)));
            Event::Saved(result.map(|(config, _)| Box::new(config)))
        }
        Work::Browse(folder) => {
            let mut dialog = rfd::FileDialog::new()
                .set_title("Clips folder")
                .set_directory(folder);
            if let Some(owner) = &owner {
                dialog = dialog.set_parent(owner);
            }
            Event::Browsed(dialog.pick_folder())
        }
        Work::OpenFolder(folder) => Event::FolderOpened(open_folder(&folder)),
        Work::Sharing(request) => Event::Sharing(SharingEvent::Done(sharing::run(request, owner))),
        Work::CopyLink(id, link) => Event::Sharing(sharing::copy_link(id, &link)),
        Work::AskToRemove(_)
        | Work::ShowLibrary
        | Work::WaitToCheckForUpdate
        | Work::InstallUpdate => unreachable!("`Shell` does this itself"),
        Work::CheckForUpdate => update::check(),
        Work::PrepareUpdate(release) => update::prepare(release),
        Work::OpenRelease(page) => update::open_release(&page),
        Work::Check => Event::Checked(match protocol::send(&Request::Diagnostics) {
            Ok(Response::Diagnostics(checks)) => Ok(checks),
            Ok(Response::Error(e)) => Err(e),
            Ok(other) => Err(format!("Unexpected response from the recorder: {other:?}")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                Err("Start the recorder to check your setup.".into())
            }
            Err(e) => Err(format!("Couldn't reach the recorder: {e}")),
        }),
    }
}

fn open_folder(folder: &Path) -> Result<(), String> {
    // Explorer opens another folder instead of failing.
    if !folder.is_dir() {
        return Err(format!("{} doesn't exist", folder.display()));
    }
    clips::open_with_default_app(folder).map_err(|e| e.to_string())
}

/// The page's title, or the way back to it from a section.
pub fn heading(settings: &Settings, context: &ViewContext<Shell>) -> View {
    if let Some(step) = settings.setup_step() {
        return setup::heading(step);
    }
    let Some(section) = settings.section else {
        return title("Settings").into();
    };
    StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(8.0)
        .children((
            Button::new()
                .element_ref(&settings.buttons.back)
                .automation_name("Back to Settings")
                .style(ButtonStyle::Subtle)
                .padding(Thickness::new(8.0, 0.0, 8.0, 0.0))
                // Puts the text where the title is without a section.
                .margin(Thickness::new(-9.0, -3.0, 0.0, -3.0))
                .on_click(context.callback(|()| Message::Settings(Event::Close)))
                .content(title("Settings").opacity(SECONDARY_OPACITY)),
            FontIcon::new()
                .glyph(CHEVRON_GLYPH)
                .font_size(14.0)
                .opacity(SECONDARY_OPACITY)
                .vertical_alignment(VerticalAlignment::Center),
            title(section.title()).vertical_alignment(VerticalAlignment::Center),
        ))
        .into()
}

pub fn page(settings: &Settings, recorder: &RecorderState, context: &ViewContext<Shell>) -> View {
    if let Some(step) = settings.setup_step() {
        let rows = match settings.form() {
            Some(form) => setup::rows(step, settings, &form, context),
            None => vec![unread(settings, context)],
        };
        return StackPanel::new().spacing(4.0).children(rows).into();
    }
    let Some(section) = settings.section else {
        return section_list(settings, context);
    };
    let mut rows = Vec::new();
    if section == Section::Startup {
        rows.push(update::update_row(settings, context));
        rows.push(system::startup_row(settings, context));
    }
    if section == Section::SystemCheck {
        rows.extend(system::check_rows(settings, context));
    } else if section == Section::Sharing {
        rows.extend(sharing::rows(settings, context));
    } else if let Some(form) = settings.form() {
        match section {
            Section::Capture => rows.extend(capture::rows(settings, &form, context)),
            Section::Games => rows.extend(games::rows(settings, &form, context)),
            Section::Audio => {
                let saved = settings
                    .saved
                    .as_ref()
                    .map_or_else(|| form.clone(), Form::from);
                rows.extend(audio::rows(settings, &form, &saved, context));
            }
            Section::Saving => rows.extend(saving::rows(settings, &form, context)),
            Section::Voice => {
                let heard = match recorder {
                    RecorderState::Running(status) => status.last_heard.as_ref(),
                    _ => None,
                };
                rows.extend(voice::rows(settings, &form, heard, context));
            }
            Section::Startup => rows.push(system::screenshots_only_row(&form, context)),
            Section::Sharing | Section::SystemCheck => {}
        }
        if matches!(recorder, RecorderState::NotRunning) {
            let note = "The recorder isn't running. Changes to it take effect when it starts.";
            let note = rows::caption(note).margin(Thickness::new(0.0, 8.0, 0.0, 0.0));
            // Nobody would find it below a long list.
            let end = rows.len() - usize::from(section == Section::Games);
            rows.insert(end, note.into());
        }
    } else {
        rows.push(unread(settings, context));
    }
    StackPanel::new().spacing(4.0).children(rows).into()
}

fn unread(settings: &Settings, context: &ViewContext<Shell>) -> View {
    let Some(e) = &settings.unreadable else {
        return ProgressRing::new()
            .automation_name("Loading settings")
            .margin(24.0)
            .into();
    };
    rows::row(
        WARNING_GLYPH,
        "Couldn't read the settings",
        e,
        None,
        Button::new()
            .content("Try again")
            .on_click(context.callback(|()| Message::Settings(Event::Reload))),
    )
}

fn section_list(settings: &Settings, context: &ViewContext<Shell>) -> View {
    let rows = Section::ALL.iter().zip(&settings.buttons.sections);
    let rows = rows.map(|(&section, button)| {
        let failed = settings.checks.iter().flatten().flatten();
        let failed = failed.filter(|check| !check.ok).count();
        let description = match failed {
            1 if section == Section::SystemCheck => "1 problem found.".into(),
            2.. if section == Section::SystemCheck => format!("{failed} problems found."),
            _ => {
                let update = settings.updates.note();
                let update = update.filter(|_| section == Section::Startup);
                update.unwrap_or_else(|| section.description().into())
            }
        };
        let chevron = FontIcon::new().glyph(CHEVRON_GLYPH).font_size(CAPTION_SIZE);
        let content =
            rows::row_content(section.icon(), section.title(), &description, None, chevron);
        Button::new()
            .element_ref(button)
            .automation_name(section.title())
            .background(ThemeBrush::CardBackground)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .horizontal_content_alignment(HorizontalAlignment::Stretch)
            .padding(Thickness::new(16.0, 12.0, 16.0, 12.0))
            .min_height(68.0)
            .on_click(context.callback(move |()| Message::Settings(Event::Show(section))))
            .content(content)
            .into()
    });
    StackPanel::new()
        .spacing(4.0)
        .children(rows.collect::<Vec<View>>())
        .into()
}

/// Offers to apply or discard the changes that wait for it, and shows why a save failed.
pub fn bar(settings: &Settings, running: bool, context: &ViewContext<Shell>) -> Option<View> {
    if let Some(step) = settings.setup_step() {
        return Some(setup::bar(step, settings, running, context));
    }
    let pending = settings.has_pending();
    let applying = settings.applying;
    if !pending && !applying && settings.problem.is_none() {
        return None;
    }
    let mut lines: Vec<View> = Vec::new();
    if let Some(problem) = &settings.problem {
        lines.push(
            rows::error(&problem.text)
                .automation_live_setting(AutomationLiveSetting::Assertive)
                .into(),
        );
    } else {
        let state = if applying {
            "Applying…"
        } else {
            "You have changes that aren't applied yet."
        };
        lines.push(rows::text(state).into());
    }
    let consequence = settings.consequence(running);
    if !consequence.is_empty() {
        lines.push(rows::caption(consequence).into());
    }
    let mut controls: Vec<View> = Vec::new();
    if applying {
        controls.push(ProgressRing::new().width(20.0).height(20.0).into());
    } else if pending {
        let button = |name, event: fn() -> Event| {
            Button::new()
                .content(name)
                .on_click(context.callback(move |()| Message::Settings(event())))
        };
        controls.push(button("Discard", || Event::Discard).into());
        let apply = button("Apply", || Event::Apply);
        controls.push(apply.style(ButtonStyle::Accent).into());
    }
    let bar = Grid::new()
        .columns([GridLength::STAR, GridLength::Auto])
        .column_spacing(24.0)
        .children((
            StackPanel::new()
                .vertical_alignment(VerticalAlignment::Center)
                .children(lines),
            rows::beside(controls)
                .grid_column(1)
                .vertical_alignment(VerticalAlignment::Center),
        ));
    Some(rows::card().content(bar).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn startup(autostart: bool) -> Settings {
        let mut settings = Settings::default();
        settings.handle(Event::Open);
        settings.handle(Event::AutostartLoaded(settings.autostart_reads, autostart));
        settings
    }

    fn showing(section: Section) -> Settings {
        let mut settings = startup(false);
        settings.handle(Event::Checked(Ok(Vec::new())));
        settings.handle(Event::Show(section));
        let config = Box::new(Config::default());
        settings.handle(Event::ConfigLoaded(settings.config_reads, Ok(config)));
        settings
    }

    fn saves(work: Vec<Work>) -> Vec<Vec<Edit>> {
        let saves = work.into_iter().filter_map(|work| match work {
            Work::Save(edits) => Some(edits),
            _ => None,
        });
        saves.collect()
    }

    /// The reply to a save that worked.
    fn saved(settings: &Settings) -> Event {
        let mut config = settings.saved.clone().unwrap();
        for edit in &settings.saving {
            edit.apply(&mut config).unwrap();
        }
        Event::Saved(Ok(Box::new(config)))
    }

    fn fps(text: &str) -> Edit {
        Edit::FrameRate(text.into())
    }

    fn errors(settings: &Settings) -> Vec<&str> {
        settings.errors().map(|(_, error)| error).collect()
    }

    #[test]
    fn harmless_options_apply_at_once() {
        let mut settings = showing(Section::Saving);
        let off = Edit::Notify(false);
        let work = settings.handle(Event::Edit(off.clone()));
        assert_eq!(work, [Work::Save(vec![off])]);
        assert!(!settings.has_pending());
        settings.handle(saved(&settings));
        assert!(!settings.saved.as_ref().unwrap().notify_on_save);

        for on in [Edit::Sound(false), Edit::KeepScreenshots(true)] {
            let work = settings.handle(Event::Edit(on.clone()));
            assert_eq!(saves(work), [[on]]);
            settings.handle(saved(&settings));
        }

        settings.handle(Event::Record(ShortcutKey::Main(1)));
        let work = settings.handle(Event::Recorded(Some("F8".into())));
        assert_eq!(saves(work), [[Edit::Shortcut(1, "F8".into())]]);
        settings.handle(saved(&settings));
        settings.handle(Event::Record(ShortcutKey::Record));
        let work = settings.handle(Event::Recorded(Some("F7".into())));
        assert_eq!(saves(work), [[Edit::RecordShortcut("F7".into())]]);
        settings.handle(saved(&settings));

        settings.handle(Event::Browse);
        let work = settings.handle(Event::Browsed(Some("elsewhere".into())));
        assert_eq!(saves(work), [[Edit::ClipsFolder("elsewhere".into())]]);
    }

    #[test]
    fn recording_options_wait_for_apply() {
        let mut settings = showing(Section::Capture);
        for edit in [
            fps("30"),
            Edit::Monitor(1),
            Edit::Resolution(Some(720)),
            Edit::Codec(VideoCodec::Av1),
            Edit::Bitrate("9000".into()),
            Edit::ReplayLength("90".into()),
            Edit::ScreenshotsOnly(true),
        ] {
            assert!(settings.handle(Event::Edit(edit.clone())).is_empty());
            assert!(settings.has_pending(), "{edit:?}");
            assert!(settings.consequence(true).contains("empties"), "{edit:?}");
            settings.handle(Event::Discard);
            assert!(!settings.has_pending());
        }
        assert_eq!(settings.form(), settings.saved.as_ref().map(Form::from));
    }

    #[test]
    fn cleanup_waits_for_apply() {
        let mut settings = showing(Section::Saving);
        let limit = |days: &str| Edit::AgeLimit(Some(days.into()));
        for days in ["3", "30"] {
            assert!(settings.handle(Event::Edit(limit(days))).is_empty());
        }
        assert!(settings.consequence(false).contains("deleted"));
        let work = settings.handle(Event::Apply);
        assert_eq!(work, [Work::Save(vec![limit("30")])]);
        assert!(saves(settings.handle(Event::Apply)).is_empty());
        assert!(saves(settings.handle(saved(&settings))).is_empty());
        assert_eq!(settings.saved.as_ref().unwrap().cleanup_max_days, Some(30));
        assert!(!settings.has_pending() && !settings.applying);
    }

    #[test]
    fn keeping_screenshots_waits_if_it_starts_cleanup() {
        let mut settings = showing(Section::Saving);
        let saved = settings.saved.as_mut().unwrap();
        saved.screenshots_only = true;
        saved.cleanup_max_days = Some(30);
        let keep = Edit::KeepScreenshots(true);
        assert!(settings.handle(Event::Edit(keep.clone())).is_empty());
        assert!(settings.has_pending());
        assert!(settings.consequence(false).contains("deleted"));
        assert_eq!(saves(settings.handle(Event::Apply)), [[keep]]);
    }

    #[test]
    fn extra_shortcuts_wait_for_apply() {
        let mut settings = showing(Section::Saving);
        settings.handle(Event::ExtraShortcut(ExtraEdit::Add));
        settings.handle(Event::ExtraShortcut(ExtraEdit::Add));
        assert!(!settings.has_pending());
        settings.handle(Event::Record(ShortcutKey::Extra(1)));
        let work = settings.handle(Event::Recorded(Some("F6".into())));
        assert!(work.is_empty() && settings.has_pending());
        assert_eq!(settings.consequence(true), "");
        let length = ExtraEdit::Seconds(1, "15".into());
        settings.handle(Event::ExtraShortcut(length));
        settings.handle(Event::Apply);
        settings.handle(saved(&settings));
        let shortcuts = &settings.saved.as_ref().unwrap().save_shortcuts;
        assert_eq!(shortcuts.len(), 1);
        assert_eq!(
            (shortcuts[0].hotkey.as_str(), shortcuts[0].seconds),
            ("F6", Some(15))
        );

        settings.handle(Event::Record(ShortcutKey::Extra(0)));
        settings.handle(Event::Recorded(None));
        assert!(settings.problem(Field::ExtraShortcuts).is_some());
        settings.handle(Event::Record(ShortcutKey::Extra(0)));
        settings.handle(Event::ExtraShortcut(ExtraEdit::Remove(0)));
        assert!(!settings.is_recording() && settings.has_pending());
        settings.handle(Event::Apply);
        settings.handle(saved(&settings));
        assert!(settings.saved.as_ref().unwrap().save_shortcuts.is_empty());
    }

    #[test]
    fn a_failed_save_keeps_the_edit_and_names_its_row() {
        let mut settings = showing(Section::Capture);
        settings.handle(Event::Edit(Edit::Bitrate("1".into())));
        settings.handle(Event::Apply);
        let error = "Bitrate must be between 1000 and 150000";
        settings.handle(Event::Saved(Err(error.into())));
        assert_eq!(settings.problem(Field::Bitrate), Some(error));
        assert_eq!(settings.problem(Field::FrameRate), None);
        assert_eq!(settings.form().unwrap().bitrate, "1");
        assert!(settings.has_pending() && !settings.applying);

        settings.handle(Event::Edit(Edit::Bitrate("9000".into())));
        assert_eq!(settings.problem(Field::Bitrate), None);
        assert_eq!(saves(settings.handle(Event::Apply)).len(), 1);
    }

    #[test]
    fn text_that_is_no_number_is_pending_and_refused() {
        let mut settings = showing(Section::Capture);
        settings.handle(Event::Edit(fps("")));
        assert!(settings.has_pending());
        let error = fps("").apply(&mut Config::default()).unwrap_err();
        assert_eq!(field_for_error(&error), Some(Field::FrameRate));
        // The same number written differently is no change.
        let same = format!(" {} ", Config::default().fps);
        settings.handle(Event::Edit(fps(&same)));
        assert!(!settings.has_pending());
        assert_eq!(settings.form().unwrap().frame_rate, same);
    }

    #[test]
    fn an_older_reply_never_replaces_a_newer_edit() {
        let mut settings = showing(Section::Saving);
        settings.handle(Event::Edit(Edit::Notify(false)));
        // Waits, so that the saves arrive in order.
        assert!(settings.handle(Event::Edit(Edit::Notify(true))).is_empty());
        settings.handle(Event::Edit(Edit::ReplayLength("90".into())));
        let work = settings.handle(saved(&settings));
        assert_eq!(saves(work), [[Edit::Notify(true)]]);
        let form = settings.form().unwrap();
        assert!(form.notify);
        assert_eq!(form.replay_length, "90");
        settings.handle(saved(&settings));
        assert!(settings.saved.as_ref().unwrap().notify_on_save);
        assert!(settings.has_pending());
    }

    #[test]
    fn a_read_from_before_a_save_is_ignored() {
        let mut settings = showing(Section::Saving);
        settings.handle(Event::Reload);
        let read = settings.config_reads;
        settings.handle(Event::Edit(Edit::Notify(false)));
        settings.handle(saved(&settings));
        settings.handle(Event::ConfigLoaded(read, Ok(Box::default())));
        assert!(!settings.saved.as_ref().unwrap().notify_on_save);
    }

    #[test]
    fn a_control_reporting_its_own_value_saves_nothing() {
        let mut settings = showing(Section::Saving);
        let on = Edit::Notify(true);
        assert!(settings.handle(Event::Edit(on.clone())).is_empty());
        settings.handle(Event::Edit(Edit::Notify(false)));
        settings.handle(Event::Saved(Err("denied".into())));
        settings.handle(Event::Discard);
        assert!(settings.handle(Event::Edit(on)).is_empty());
        assert!(!settings.has_pending() && settings.problem.is_none());
    }

    #[test]
    fn a_save_that_fails_after_leaving_is_reported() {
        let mut settings = showing(Section::Saving);
        settings.handle(Event::Edit(Edit::Notify(false)));
        assert!(!settings.has_pending());
        settings.handle(Event::Close);
        settings.handle(Event::Saved(Err("disk full".into())));
        assert_eq!(errors(&settings), ["Couldn't save the settings: disk full"]);
        assert!(settings.drafts.is_empty());
    }

    /// Sends the replies to a level reading until nothing more is read, or a few times.
    fn readings(settings: &mut Settings, mut work: Vec<Work>) -> Vec<Probe> {
        let mut probes = Vec::new();
        for _ in 0..3 {
            let Some(probe) = work.into_iter().find_map(|work| match work {
                Work::ReadLevels(probe) => Some(probe),
                _ => None,
            }) else {
                break;
            };
            probes.push(probe.clone());
            let wait = settings.handle(Event::Levels(probe, Some(Levels::default())));
            assert_eq!(wait, [Work::WaitForLevels]);
            work = settings.handle(Event::LevelsDue);
        }
        probes
    }

    fn recording_audio() -> Settings {
        let mut settings = showing(Section::Audio);
        let mut levels = Levels::default();
        levels.recorder.system = Some(protocol::AudioLevel::default());
        let probe = settings.probe().unwrap();
        settings.handle(Event::Levels(probe, Some(levels)));
        settings
    }

    #[test]
    fn levels_are_read_only_while_the_page_is_shown() {
        let mut settings = showing(Section::Audio);
        assert!(settings.measuring);
        let work = settings.handle(Event::LevelsDue);
        assert_eq!(readings(&mut settings, work).len(), 3);

        settings.handle(Event::Close);
        assert!(settings.levels.is_none());
        assert!(settings.handle(Event::LevelsDue).is_empty());
        assert!(!settings.measuring);

        let mut settings = showing(Section::Voice);
        assert!(!settings.measuring);
        let work = settings.handle(Event::Edit(Edit::Voice(true)));
        let probes = readings(&mut settings, work);
        assert!(probes.iter().all(|probe| !probe.recorder) && probes.len() == 3);
        settings.handle(Event::Edit(Edit::Voice(false)));
        settings.handle(Event::LevelsDue);
        assert!(!settings.measuring);
    }

    #[test]
    fn a_level_of_another_device_is_not_shown() {
        let mut settings = showing(Section::Audio);
        settings.handle(Event::Edit(Edit::Mic(true)));
        let probe = settings.probe().unwrap();
        settings.handle(Event::Edit(Edit::MicDevice(Some("other".into()))));
        settings.handle(Event::Levels(probe, Some(Levels::default())));
        assert!(settings.levels.is_none());
        settings.handle(Event::LevelsDue);
        let probe = settings.probe().unwrap();
        assert_eq!(probe.input, Some(Some("other".into())));
        settings.handle(Event::Levels(probe, Some(Levels::default())));
        assert!(settings.levels.is_some());
    }

    #[test]
    fn an_unplugged_device_stays_selected() {
        let mut settings = showing(Section::Audio);
        let gone = Edit::MicDevice(Some("gone".into()));
        settings.handle(Event::Edit(gone));
        settings.handle(Event::MicrophonesLoaded(vec![AudioDevice {
            id: "present".into(),
            name: "Present".into(),
        }]));
        let device = settings.form().unwrap().mic_device;
        assert_eq!(device.as_deref(), Some("gone"));
        let choices = audio::microphone_choices("Default", &settings, device.as_deref());
        assert_eq!(choices.last().unwrap().value, device);
    }

    #[test]
    fn discord_needs_a_separate_source() {
        let mut settings = showing(Section::Audio);
        settings.handle(Event::Edit(Edit::SystemAudio(true)));
        settings.handle(Event::Edit(Edit::AudioSource(AudioTarget::Game)));
        settings.handle(Event::Edit(Edit::Discord(true)));
        assert!(settings.form().unwrap().discord);
        settings.handle(Event::Edit(Edit::AudioSource(AudioTarget::Desktop)));
        let form = settings.form().unwrap();
        assert!(!form.discord && !audio::can_split_discord(&form));
        settings.handle(Event::Apply);
        settings.handle(saved(&settings));
        let config = settings.saved.as_ref().unwrap();
        assert!(!config.capture_discord);
        config.validate().unwrap();
    }

    #[test]
    fn the_audio_test_waits_for_applied_changes() {
        let mut settings = recording_audio();
        settings.handle(Event::Edit(Edit::SystemVolume(50)));
        assert!(settings.handle(Event::TestAudio).is_empty());
        settings.handle(Event::Discard);
        let work = settings.handle(Event::TestAudio);
        let test = settings.tests;
        assert_eq!(work, [Work::TestAudio(test)]);
        assert!(settings.handle(Event::TestAudio).is_empty());

        settings.handle(Event::Tested(test, Ok(vec![500; 4])));
        assert_eq!(settings.handle(Event::PlayTest).len(), 1);
        settings.handle(Event::Played(test, true));
        assert!(matches!(settings.test, Test::Ready(_)));

        settings.handle(Event::Edit(Edit::SystemVolume(50)));
        settings.handle(Event::Apply);
        settings.handle(saved(&settings));
        assert!(matches!(settings.test, Test::Idle));
        settings.handle(Event::Tested(test, Ok(Vec::new())));
        assert!(matches!(settings.test, Test::Idle));
    }

    fn app(title: &str) -> WindowTarget {
        WindowTarget {
            executable: format!("{title}.exe"),
            title: title.into(),
            quality: None,
        }
    }

    fn games() -> (Settings, GameKey) {
        let mut settings = showing(Section::Games);
        let game = GameInfo {
            id: "steam:1".into(),
            title: "One".into(),
            binary: None,
            artwork: None,
        };
        settings.handle(Event::GamesFound(1, vec![game], None));
        (settings, GameKey::Found("steam:1".into()))
    }

    fn act(settings: &mut Settings, action: GameAction) {
        assert!(saves(settings.handle(Event::Game(action))).is_empty());
    }

    fn apply(settings: &mut Settings) -> Config {
        assert_eq!(saves(settings.handle(Event::Apply)).len(), 1);
        settings.handle(saved(settings));
        assert!(!settings.has_pending());
        settings.saved.clone().unwrap()
    }

    #[test]
    fn an_added_game_is_not_added_twice() {
        let (mut settings, _) = games();
        act(&mut settings, GameAction::Add(app("mine")));
        act(&mut settings, GameAction::Add(app("mine")));
        assert!(settings.consequence(true).contains("empties"));
        assert_eq!(apply(&mut settings).games, [app("mine")]);
        act(&mut settings, GameAction::Add(app("mine")));
        assert!(!settings.has_pending());

        // Meanwhile it was added elsewhere.
        let mut config = settings.saved.clone().unwrap();
        let add = Edit::Game(GameEdit::Listed(app("MINE"), true));
        add.apply(&mut config).unwrap();
        assert_eq!(config.games.len(), 1);
    }

    #[test]
    fn removing_a_new_game_leaves_no_change() {
        let (mut settings, _) = games();
        let key = GameKey::from(&app("mine"));
        act(&mut settings, GameAction::Add(app("mine")));
        act(&mut settings, GameAction::Customize(key.clone(), true));
        act(
            &mut settings,
            GameAction::FrameRate(key.clone(), "x".into()),
        );
        act(&mut settings, GameAction::Remove(key));
        assert!(!settings.has_pending());
    }

    #[test]
    fn ignoring_keeps_custom_quality() {
        let (mut settings, key) = games();
        act(&mut settings, GameAction::Customize(key.clone(), true));
        act(
            &mut settings,
            GameAction::FrameRate(key.clone(), "30".into()),
        );
        act(&mut settings, GameAction::Ignore(key.clone(), true));
        let config = apply(&mut settings);
        assert!(config.game_rules[0].ignored);
        assert_eq!(config.game_rules[0].quality.unwrap().fps, 30);
        act(&mut settings, GameAction::Ignore(key, false));
        let config = apply(&mut settings);
        assert_eq!(config.game_rules[0].quality.unwrap().fps, 30);
    }

    #[test]
    fn a_game_with_an_invalid_quality_is_not_ignored() {
        let (mut settings, key) = games();
        act(&mut settings, GameAction::Customize(key.clone(), true));
        act(
            &mut settings,
            GameAction::FrameRate(key.clone(), "9999".into()),
        );
        act(&mut settings, GameAction::Ignore(key.clone(), true));
        assert!(settings.problem(Field::Games).is_some());
        act(
            &mut settings,
            GameAction::FrameRate(key.clone(), "30".into()),
        );
        assert!(settings.problem(Field::Games).is_none());
        act(&mut settings, GameAction::Ignore(key, true));
        assert!(apply(&mut settings).game_rules[0].ignored);
    }

    #[test]
    fn an_invalid_quality_opens_its_game() {
        let (mut settings, key) = games();
        act(&mut settings, GameAction::Customize(key.clone(), true));
        act(
            &mut settings,
            GameAction::Bitrate(key.clone(), "lots".into()),
        );
        act(&mut settings, GameAction::Search("other".into()));
        act(&mut settings, GameAction::Expand(key.clone(), false));
        settings.handle(Event::Apply);
        let error = settings.error().unwrap();
        settings.handle(Event::Saved(Err(error.clone())));
        assert_eq!(settings.problem(Field::Games), Some(error.as_str()));
        assert!(settings.games.shows(&key));
        assert!(settings.has_pending());
    }

    #[test]
    fn a_hidden_number_box_changes_nothing() {
        let (mut settings, key) = games();
        act(
            &mut settings,
            GameAction::FrameRate(key.clone(), "30".into()),
        );
        act(&mut settings, GameAction::Customize(key, false));
        assert!(!settings.has_pending());
    }

    #[test]
    fn an_older_scan_is_ignored() {
        let (mut settings, key) = games();
        act(&mut settings, GameAction::Refresh);
        settings.handle(Event::GamesFound(1, Vec::new(), None));
        assert!(settings.games.title(&key).is_some());
        settings.handle(Event::GamesFound(2, Vec::new(), None));
        assert!(settings.games.title(&key).is_none());
    }

    #[test]
    fn typed_phrases_wait_but_voice_options_apply_at_once() {
        let mut settings = showing(Section::Voice);
        settings.handle(Event::Phrase(PhraseEdit::Add));
        assert!(!settings.has_pending());
        let last = settings.form().unwrap().phrases.len() - 1;
        let typed = PhraseEdit::Phrase(last, "save it".into());
        assert!(settings.handle(Event::Phrase(typed)).is_empty());
        assert!(settings.has_pending());
        assert_eq!(settings.consequence(true), "");

        let work = settings.handle(Event::Edit(Edit::Voice(true)));
        assert_eq!(saves(work), [[Edit::Voice(true)]]);
        settings.handle(saved(&settings));
        let config = settings.saved.clone().unwrap();
        assert!(config.voice_clip);
        assert_eq!(config.voice_phrases, Config::default().voice_phrases);

        settings.handle(Event::Apply);
        settings.handle(saved(&settings));
        let phrases = &settings.saved.as_ref().unwrap().voice_phrases;
        assert_eq!(phrases.last().unwrap().phrase, "save it");
    }

    #[test]
    fn unreadable_settings_offer_nothing_to_change() {
        let mut settings = showing(Section::Capture);
        settings.handle(Event::Reload);
        let read = settings.config_reads;
        settings.handle(Event::ConfigLoaded(read, Err("not JSON".into())));
        assert!(settings.form().is_none());
        assert!(settings.handle(Event::Edit(fps("30"))).is_empty());
        assert_eq!(settings.handle(Event::Reload).len(), 1);
        let read = settings.config_reads;
        settings.handle(Event::ConfigLoaded(read, Ok(Box::default())));
        assert!(settings.form().is_some());
    }

    #[test]
    fn recording_a_shortcut_takes_one_key() {
        let mut settings = showing(Section::Saving);
        settings.handle(Event::Record(ShortcutKey::Main(1)));
        settings.handle(Event::StopRecording);
        assert!(!settings.is_recording());
        let late = settings.handle(Event::Recorded(Some("F8".into())));
        assert!(late.is_empty());

        settings.handle(Event::Record(ShortcutKey::Main(1)));
        settings.handle(Event::Recorded(None));
        assert!(!settings.is_recording());
        assert!(settings.problem(Field::Shortcut(1)).is_some());
        settings.handle(Event::Record(ShortcutKey::Main(1)));
        assert!(settings.problem.is_none());
        settings.handle(Event::Record(ShortcutKey::Main(1)));
        assert!(!settings.is_recording());
    }

    #[test]
    fn each_edit_changes_only_its_own_setting() {
        let texts = |text: &str| Some(text.to_string());
        for edit in [
            Edit::Monitor(1),
            Edit::Resolution(Some(720)),
            fps("30"),
            Edit::Bitrate("9000".into()),
            Edit::Codec(VideoCodec::Av1),
            Edit::ReplayLength("90".into()),
            Edit::Shortcut(0, "F1".into()),
            Edit::Shortcut(3, "F2".into()),
            Edit::RecordShortcut("F3".into()),
            Edit::ExtraShortcuts(vec![ShortcutText {
                hotkey: "F4".into(),
                seconds: "20".into(),
            }]),
            Edit::Notify(false),
            Edit::Sound(false),
            Edit::KeepScreenshots(true),
            Edit::ClipsFolder("elsewhere".into()),
            Edit::SizeLimit(texts("5")),
            Edit::AgeLimit(texts("6")),
            Edit::ScreenshotsOnly(true),
            Edit::SystemAudio(!Config::default().capture_system_audio),
            Edit::AudioSource(AudioTarget::Game),
            Edit::SystemVolume(33),
            Edit::Discord(true),
            Edit::DiscordVolume(150),
            Edit::Mic(!Config::default().capture_mic),
            Edit::MicDevice(texts("mic")),
            Edit::MicVolume(7),
            Edit::SeparateTracks(!Config::default().separate_audio_tracks),
            Edit::Voice(true),
            Edit::VoiceDevice(texts("mic")),
            Edit::Phrases(vec![PhraseText {
                phrase: "big clip".into(),
                seconds: "20".into(),
            }]),
            Edit::AutoDetect(false),
            Edit::Game(GameEdit::Listed(app("mine"), true)),
            Edit::Game(GameEdit::Ignored {
                id: "steam:1".into(),
                title: "One".into(),
                ignored: true,
            }),
            Edit::Game(GameEdit::Quality {
                key: GameKey::Found("steam:1".into()),
                title: "One".into(),
                quality: Some(
                    protocol::Quality {
                        fps: 30,
                        bitrate_kbps: 9000,
                        output_height: None,
                    }
                    .into(),
                ),
            }),
        ] {
            let mut config = Config::default();
            let mut form = Form::from(&config);
            edit.apply(&mut config).unwrap();
            edit.clone().put(&mut form);
            assert_ne!(config, Config::default(), "{edit:?}");
            assert_eq!(Form::from(&config), form, "{edit:?}");
        }
    }

    #[test]
    fn one_action_keeps_the_error_of_another() {
        let mut settings = startup(false);
        settings.handle(Event::Toggle(true));
        settings.handle(Event::AutostartSaved(Err("denied".into())));
        settings.handle(Event::FolderOpened(Ok(())));
        assert_eq!(errors(&settings), ["Couldn't change startup: denied"]);
        settings.handle(Event::FolderOpened(Err("missing".into())));
        assert_eq!(errors(&settings).len(), 2);
        settings.handle(Event::DismissError(Action::Startup));
        assert_eq!(
            errors(&settings),
            ["Couldn't open the clips folder: missing"]
        );
    }

    #[test]
    fn replies_from_older_reads_are_ignored() {
        let mut settings = Settings::default();
        settings.handle(Event::Open);
        let older = settings.autostart_reads;
        settings.handle(Event::Open);
        let newer = settings.autostart_reads;
        settings.handle(Event::AutostartLoaded(newer, true));
        settings.handle(Event::AutostartLoaded(older, false));
        assert!(settings.autostart_on());
    }

    #[test]
    fn a_read_from_before_a_change_is_ignored() {
        let mut settings = startup(false);
        settings.handle(Event::Open);
        let read = settings.autostart_reads;
        settings.handle(Event::Toggle(true));
        settings.handle(Event::AutostartSaved(Ok(())));
        settings.handle(Event::AutostartLoaded(read, false));
        assert!(settings.autostart_on());
    }

    // The settings page takes no part in these, so they hold whichever page is open.
    #[test]
    fn a_saved_switch_keeps_its_new_position() {
        let mut settings = startup(false);
        assert!(!settings.autostart_on() && !settings.autostart_locked());
        assert_eq!(
            settings.handle(Event::Toggle(true)),
            [Work::SaveAutostart(true)]
        );
        assert!(settings.autostart_on() && settings.autostart_locked());
        settings.handle(Event::AutostartSaved(Ok(())));
        assert!(settings.autostart_on() && !settings.autostart_locked());
    }

    #[test]
    fn a_failed_save_restores_the_switch() {
        for before in [false, true] {
            let mut settings = startup(before);
            settings.handle(Event::Toggle(!before));
            settings.handle(Event::AutostartSaved(Err("denied".into())));
            assert_eq!(settings.autostart_on(), before);
            assert!(!settings.autostart_locked());
            assert_eq!(errors(&settings), ["Couldn't change startup: denied"]);
        }
    }

    #[test]
    fn the_switch_is_locked_until_loaded_and_while_saving() {
        let mut settings = Settings::default();
        assert!(settings.autostart_locked());
        assert!(settings.handle(Event::Toggle(true)).is_empty());

        let mut settings = startup(false);
        settings.handle(Event::Toggle(true));
        assert!(settings.handle(Event::Toggle(false)).is_empty());
        assert!(settings.autostart_on());
    }

    #[test]
    fn an_error_is_kept_until_a_success_or_dismissal() {
        let failed = || {
            let mut settings = startup(false);
            settings.handle(Event::Toggle(true));
            settings.handle(Event::AutostartSaved(Err("denied".into())));
            settings.handle(Event::Toggle(true));
            assert_eq!(errors(&settings).len(), 1);
            settings
        };
        let mut settings = failed();
        settings.handle(Event::AutostartSaved(Ok(())));
        assert!(errors(&settings).is_empty());
        let mut settings = failed();
        settings.handle(Event::DismissError(Action::Startup));
        assert!(errors(&settings).is_empty());
    }

    #[test]
    fn the_folder_opens_once_known() {
        let mut settings = Settings::default();
        assert!(settings.handle(Event::OpenFolder).is_empty());
        let mut settings = showing(Section::Saving);
        let folder = Config::default().clips_dir;
        assert_eq!(
            settings.handle(Event::OpenFolder),
            [Work::OpenFolder(folder)]
        );
        settings.handle(Event::FolderOpened(Err("missing".into())));
        assert_eq!(
            errors(&settings),
            ["Couldn't open the clips folder: missing"]
        );
    }
}
