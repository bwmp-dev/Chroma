use std::io;
use std::path::PathBuf;

use std::time::Duration;

use gpui::{
    AnyElement, App, AppContext, Context, ElementId, Entity, EventEmitter, FocusHandle,
    InteractiveElement, IntoElement, KeyDownEvent, Keystroke, ParentElement, Render, SharedString,
    Styled, Subscription, Task, Window, div, prelude::FluentBuilder as _, px, relative,
};
use gpui_component::{
    ActiveTheme, Disableable, Icon, Selectable, Sizable, StyledExt,
    button::{Button, ButtonGroup, ButtonVariants},
    h_flex,
    input::{Input, InputState},
    scroll::ScrollableElement,
    select::{SearchableVec, Select, SelectEvent, SelectItem, SelectState},
    switch::Switch,
    v_flex,
};
use gpui_kit_assets::IconName;
use protocol::{
    AudioDevice, Check, Config, HeardPhrase, Quality, RECORD_SHORTCUT_LABEL, Request, Response,
    SAVE_SHORTCUT_LABEL, SaveShortcut, VideoCodec, VoicePhrase, WindowTarget,
};

use crate::clips;
use crate::meter;

/// How often the microphone level meters refresh while visible.
const METER_INTERVAL: Duration = Duration::from_millis(100);
/// The name of this app's startup entry.
const STARTUP_APP: &str = "Chroma";

use protocol::SHORTCUT_LABELS;

const OUTPUT_HEIGHTS: [(Option<u32>, &str); 3] =
    [(None, "Native"), (Some(1080), "1080p"), (Some(720), "720p")];

mod audio;
mod setup;
mod sharing;
#[cfg(windows)]
mod updates;
use audio::AudioChoice;
#[cfg(windows)]
use audio::AudioTest;
use gpui_component::slider::{SliderEvent, SliderState};
use protocol::{AudioLevels, AudioTarget};
use setup::Step;
mod game_icon;
mod library;
use library::{GameRow, Library};
#[derive(Clone)]
struct CaptureChoice {
    value: usize,
    title: SharedString,
}

impl SelectItem for CaptureChoice {
    type Value = usize;

    fn title(&self) -> SharedString {
        self.title.clone()
    }

    fn value(&self) -> &usize {
        &self.value
    }
}

/// A recording device choice; `value` is the endpoint ID, or `None` for the fallback option.
#[derive(Clone)]
struct DeviceChoice {
    value: Option<String>,
    title: SharedString,
}

impl SelectItem for DeviceChoice {
    type Value = Option<String>;

    fn title(&self) -> SharedString {
        self.title.clone()
    }

    fn value(&self) -> &Option<String> {
        &self.value
    }
}

/// The fallback option first, then connected devices; a saved device that is unplugged stays
/// selectable so the setting isn't silently lost.
fn device_choices(
    fallback: &str,
    devices: &[AudioDevice],
    current: Option<&str>,
) -> Vec<DeviceChoice> {
    let mut choices = vec![DeviceChoice {
        value: None,
        title: fallback.to_string().into(),
    }];
    choices.extend(devices.iter().map(|d| DeviceChoice {
        value: Some(d.id.clone()),
        title: d.name.clone().into(),
    }));
    if let Some(current) = current
        && !devices.iter().any(|d| d.id.eq_ignore_ascii_case(current))
    {
        choices.push(DeviceChoice {
            value: Some(current.to_string()),
            title: "Saved microphone – not connected".into(),
        });
    }
    choices
}

#[derive(Clone)]
struct MonitorChoice {
    index: u32,
    title: SharedString,
}

impl SelectItem for MonitorChoice {
    type Value = u32;

    fn title(&self) -> SharedString {
        self.title.clone()
    }

    fn value(&self) -> &u32 {
        &self.index
    }
}

/// Open windows that aren't in the games list yet.
fn capture_choices(windows: &[protocol::OpenWindow], listed: &[GameRow]) -> Vec<CaptureChoice> {
    windows
        .iter()
        .map(|w| &w.target)
        .enumerate()
        .filter(|(_, w)| {
            !listed
                .iter()
                .any(|g| games::manual_match(&g.target, &w.executable, &w.title))
        })
        .map(|(ix, w)| CaptureChoice {
            value: ix,
            title: format!("{} ({})", w.title, w.executable).into(),
        })
        .collect()
}

/// The saved monitor stays selectable even when it's unplugged or the recorder isn't running.
fn monitor_choices(names: &[String], current: u32) -> Vec<MonitorChoice> {
    let mut choices: Vec<MonitorChoice> = (0u32..)
        .zip(names)
        .map(|(index, name)| MonitorChoice {
            index,
            title: name.clone().into(),
        })
        .collect();
    if current as usize >= names.len() {
        choices.push(MonitorChoice {
            index: current,
            title: format!("Monitor {}", current + 1).into(),
        });
    }
    choices
}

/// A level bar for a microphone; square-root scaling makes speech visible, not just shouts.
fn level_meter(level: f32, label: &'static str, cx: &App) -> impl IntoElement {
    h_flex()
        .gap_2()
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(label),
        )
        .child(
            div()
                .flex_1()
                .h(px(6.))
                .rounded_full()
                .bg(cx.theme().muted)
                .overflow_hidden()
                .child(
                    div()
                        .h_full()
                        .w(relative(level.clamp(0.0, 1.0).sqrt()))
                        .bg(cx.theme().success),
                ),
        )
}

/// The hotkey text for a key press, in the form the recorder parses (e.g. `Ctrl+Shift+F9`).
fn hotkey_text(stroke: &Keystroke) -> Option<String> {
    let key = match stroke.key.as_str() {
        f if f.len() > 1
            && f.starts_with('f')
            && f[1..].parse::<u8>().is_ok_and(|n| (1..=24).contains(&n)) =>
        {
            f.to_uppercase()
        }
        k if k.len() == 1 && k.chars().all(|c| c.is_ascii_alphanumeric()) => k.to_uppercase(),
        "space" => "Space".into(),
        "home" => "Home".into(),
        "end" => "End".into(),
        "insert" => "Insert".into(),
        "delete" => "Delete".into(),
        "pageup" => "PageUp".into(),
        "pagedown" => "PageDown".into(),
        "pause" => "Pause".into(),
        "printscreen" | "print-screen" => "PrintScreen".into(),
        "scrolllock" => "ScrollLock".into(),
        _ => return None,
    };
    let modifiers = &stroke.modifiers;
    let mut parts = Vec::new();
    if modifiers.control {
        parts.push("Ctrl".to_string());
    }
    if modifiers.alt {
        parts.push("Alt".to_string());
    }
    if modifiers.shift {
        parts.push("Shift".to_string());
    }
    if modifiers.platform {
        parts.push("Win".to_string());
    }
    parts.push(key);
    Some(parts.join("+"))
}

const RECORDING_KEYS_HINT: &str = "Press a shortcut or Esc to cancel.";

fn codec_hint(codec: VideoCodec) -> &'static str {
    match codec {
        VideoCodec::H264 => "Plays everywhere, including Discord embeds and older phones.",
        VideoCodec::Hevc => {
            "About 40% smaller. Needs HEVC support to play; Discord may not embed it."
        }
        VideoCodec::Av1 => "About 50% smaller. Plays in browsers and Discord; older devices can't.",
    }
}

/// Text fields of one voice phrase row.
struct PhraseRow {
    phrase: Entity<InputState>,
    seconds: Entity<InputState>,
}

/// Fields of one extra save shortcut.
struct SaveShortcutRow {
    hotkey: Entity<InputState>,
    seconds: Entity<InputState>,
    focus: FocusHandle,
}

/// A shortcut field, for recording the keys pressed into it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum HotkeyField {
    /// One of [`SHORTCUT_LABELS`].
    Main(usize),
    Record,
    Extra(usize),
}

const EXTRA_SHORTCUTS_ROW: &str = "More save shortcuts";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsSection {
    Capture,
    Audio,
    Saving,
    Sharing,
    Voice,
    Startup,
    System,
}

impl SettingsSection {
    const ALL: [SettingsSection; 7] = [
        SettingsSection::Capture,
        SettingsSection::Audio,
        SettingsSection::Saving,
        SettingsSection::Sharing,
        SettingsSection::Voice,
        SettingsSection::Startup,
        SettingsSection::System,
    ];

    fn label(self) -> &'static str {
        match self {
            SettingsSection::Capture => "Capture",
            SettingsSection::Audio => "Audio",
            SettingsSection::Saving => "Saving",
            SettingsSection::Sharing => "Sharing",
            SettingsSection::Voice => "Voice",
            SettingsSection::Startup => {
                if cfg!(windows) {
                    "Startup & updates"
                } else {
                    "Startup"
                }
            }
            SettingsSection::System => "System check",
        }
    }

    fn description(self) -> &'static str {
        match self {
            SettingsSection::Capture => "What gets recorded, and at what quality.",
            SettingsSection::Audio => "Which sounds end up in your clips.",
            SettingsSection::Saving => "How much is kept, and how you save it.",
            SettingsSection::Sharing => "Share screenshots and clips on twink.forsale.",
            SettingsSection::Voice => "Save clips hands-free by saying a phrase.",
            SettingsSection::Startup => crate::platform::STARTUP_DESCRIPTION,
            SettingsSection::System => "Make sure recording works on this PC.",
        }
    }

    fn icon(self) -> IconName {
        match self {
            SettingsSection::Capture => IconName::Monitor,
            SettingsSection::Audio => IconName::Volume2,
            SettingsSection::Saving => IconName::HardDrive,
            SettingsSection::Sharing => IconName::CloudUpload,
            SettingsSection::Voice => IconName::Mic,
            SettingsSection::Startup => IconName::Power,
            SettingsSection::System => IconName::ShieldCheck,
        }
    }
}

pub enum SettingsEvent {
    #[cfg(windows)]
    UpdateAvailable,
    #[cfg(windows)]
    UpdateReady,
    ConfigChanged(Box<Config>),
    ChecksChanged {
        failed: usize,
    },
    /// No config file existed yet, so this is the first time Chroma runs.
    FirstRun,
    /// The user asked to go back to the clip library.
    Close,
}

enum Message {
    Success(SharedString),
    Error(SharedString),
}

pub struct SettingsPanel {
    base: Option<Config>,
    setup: Option<Step>,
    choosing_folder: bool,
    replay_seconds: Entity<InputState>,
    fps: Entity<InputState>,
    bitrate_kbps: Entity<InputState>,
    mic_volume: Entity<SliderState>,
    system_volume: Entity<SliderState>,
    discord_volume: Entity<SliderState>,
    audio_target: AudioTarget,
    audio_select: Entity<SelectState<SearchableVec<AudioChoice>>>,
    capture_discord: bool,
    audio_levels: AudioLevels,
    #[cfg(windows)]
    audio_test: AudioTest,
    mic_unavailable: bool,
    hotkeys: [Entity<InputState>; 4],
    clips_dir: Entity<InputState>,
    output_height: Option<u32>,
    codec: VideoCodec,
    monitor: u32,
    monitors: Vec<String>,
    games: Vec<GameRow>,
    library: Library,
    windows: Vec<protocol::OpenWindow>,
    windows_note: Option<SharedString>,
    capture: Entity<SelectState<SearchableVec<CaptureChoice>>>,
    monitor_select: Entity<SelectState<SearchableVec<MonitorChoice>>>,
    microphones: Vec<AudioDevice>,
    mic_device: Option<String>,
    voice_device: Option<String>,
    mic_select: Entity<SelectState<SearchableVec<DeviceChoice>>>,
    voice_select: Entity<SelectState<SearchableVec<DeviceChoice>>>,
    capture_system_audio: bool,
    capture_mic: bool,
    separate_audio_tracks: bool,
    notify_on_save: bool,
    sound_on_save: bool,
    keep_screenshots: bool,
    voice_clip: bool,
    cleanup_size: bool,
    cleanup_age: bool,
    cleanup_gb: Entity<InputState>,
    cleanup_days: Entity<InputState>,
    recording_hotkey: Option<HotkeyField>,
    hotkey_focus: [FocusHandle; 4],
    record_hotkey: Entity<InputState>,
    record_focus: FocusHandle,
    save_shortcuts: Vec<SaveShortcutRow>,
    mic_level: f32,
    voice_level: f32,
    visible: bool,
    last_heard: Option<HeardPhrase>,
    /// The field the last validation error was about, shown under that row.
    invalid: Option<(&'static str, SharedString)>,
    _meter: Task<()>,
    phrases: Vec<PhraseRow>,
    #[cfg(windows)]
    updates: updates::Updates,
    autostart: bool,
    setup_autostart: bool,
    screenshots_only: bool,
    checks: Option<Vec<Check>>,
    checks_note: Option<SharedString>,
    checking: bool,
    applying: bool,
    message: Option<Message>,
    sharing: sharing::Sharing,
    section: SettingsSection,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SettingsEvent> for SettingsPanel {}

impl SettingsPanel {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        #[cfg(windows)]
        Self::schedule_updates(cx);
        cx.spawn_in(window, async move |this, cx| {
            let first_run = !protocol::config_path().exists();
            let (config, warning) = cx.background_spawn(async { load_current_config() }).await;
            this.update_in(cx, |panel, window, cx| {
                panel.load(config, warning, window, cx);
                if first_run {
                    panel.open_setup();
                    panel.keep_screenshots = true;
                    cx.emit(SettingsEvent::FirstRun);
                }
            })
        })
        .detach();

        let input =
            |window: &mut Window, cx: &mut Context<Self>| cx.new(|cx| InputState::new(window, cx));
        let capture = cx.new(|cx| {
            SelectState::new(SearchableVec::new(Vec::new()), None, window, cx).searchable(true)
        });
        let monitor_select =
            cx.new(|cx| SelectState::new(SearchableVec::new(Vec::new()), None, window, cx));
        let device_select = |window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| {
                SelectState::new(SearchableVec::new(Vec::new()), None, window, cx).searchable(true)
            })
        };
        let mic_select = device_select(window, cx);
        let voice_select = device_select(window, cx);
        let audio_select = cx.new(|cx| {
            SelectState::new(SearchableVec::new(Vec::new()), None, window, cx).searchable(true)
        });
        let mut subscriptions = vec![
            cx.subscribe(
                &audio_select,
                |panel, _, event: &SelectEvent<SearchableVec<AudioChoice>>, cx| {
                    if let SelectEvent::Confirm(Some(target)) = event {
                        panel.audio_target = target.clone();
                        if !panel.can_split_discord() {
                            panel.capture_discord = false;
                        }
                        cx.notify();
                    }
                },
            ),
            cx.subscribe(
                &mic_select,
                |this, _, event: &SelectEvent<SearchableVec<DeviceChoice>>, cx| {
                    if let SelectEvent::Confirm(Some(value)) = event {
                        this.mic_device = value.clone();
                        cx.notify();
                    }
                },
            ),
            cx.subscribe(
                &voice_select,
                |this, _, event: &SelectEvent<SearchableVec<DeviceChoice>>, cx| {
                    if let SelectEvent::Confirm(Some(value)) = event {
                        this.voice_device = value.clone();
                        cx.notify();
                    }
                },
            ),
            cx.subscribe_in(
                &capture,
                window,
                |this, _, event: &SelectEvent<SearchableVec<CaptureChoice>>, window, cx| {
                    let SelectEvent::Confirm(Some(key)) = event else {
                        return;
                    };
                    if let Some(entry) = this.windows.get(*key).cloned() {
                        let mut row = GameRow::new(entry.target, None, false, window, cx);
                        row.use_window_icon(entry.binary);
                        this.games.push(row);
                        this.added(window, cx);
                    }
                    this.rebuild_capture_choices(window, cx);
                    cx.notify();
                },
            ),
            cx.subscribe(
                &monitor_select,
                |this, _, event: &SelectEvent<SearchableVec<MonitorChoice>>, cx| {
                    if let SelectEvent::Confirm(Some(index)) = event {
                        this.monitor = *index;
                        cx.notify();
                    }
                },
            ),
        ];
        let mut gain = || {
            let slider = cx.new(|_| {
                SliderState::new()
                    .min(0.)
                    .max(200.)
                    .step(1.)
                    .default_value(100.)
            });
            subscriptions.push(cx.subscribe(&slider, |_, _, _: &SliderEvent, cx| cx.notify()));
            slider
        };
        let [mic_volume, system_volume, discord_volume] = [gain(), gain(), gain()];
        Self {
            base: None,
            setup: None,
            choosing_folder: false,
            replay_seconds: input(window, cx),
            fps: input(window, cx),
            bitrate_kbps: input(window, cx),
            mic_volume,
            system_volume,
            discord_volume,
            audio_target: AudioTarget::Desktop,
            audio_select,
            capture_discord: false,
            audio_levels: AudioLevels::default(),
            #[cfg(windows)]
            audio_test: AudioTest::Idle,
            mic_unavailable: false,
            hotkeys: std::array::from_fn(|_| input(window, cx)),
            clips_dir: input(window, cx),
            output_height: None,
            codec: VideoCodec::H264,
            monitor: 0,
            monitors: Vec::new(),
            games: Vec::new(),
            library: Library::new(window, cx, &mut subscriptions),
            windows: Vec::new(),
            windows_note: None,
            capture,
            monitor_select,
            microphones: Vec::new(),
            mic_device: None,
            voice_device: None,
            mic_select,
            voice_select,
            capture_system_audio: false,
            capture_mic: false,
            separate_audio_tracks: false,
            notify_on_save: true,
            sound_on_save: true,
            keep_screenshots: false,
            voice_clip: false,
            cleanup_size: false,
            cleanup_age: false,
            cleanup_gb: input(window, cx),
            cleanup_days: input(window, cx),
            recording_hotkey: None,
            hotkey_focus: std::array::from_fn(|_| cx.focus_handle()),
            record_hotkey: cx.new(|cx| InputState::new(window, cx).placeholder("Not set")),
            record_focus: cx.focus_handle(),
            save_shortcuts: Vec::new(),
            mic_level: 0.0,
            voice_level: 0.0,
            visible: false,
            last_heard: None,
            invalid: None,
            _meter: cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(METER_INTERVAL).await;
                    let devices = this
                        .update(cx, |panel, _| {
                            panel
                                .metered_devices()
                                .map(|devices| (devices, panel.capture_mic))
                        })
                        .ok();
                    let Some(devices) = devices else {
                        #[cfg(target_os = "linux")]
                        meter::close();
                        break;
                    };
                    let Some(((mic, voice), mic_enabled)) = devices else {
                        #[cfg(target_os = "linux")]
                        meter::close();
                        continue;
                    };
                    #[cfg(target_os = "linux")]
                    if !mic_enabled && voice.is_none() {
                        meter::close();
                        continue;
                    }
                    let levels = cx
                        .background_spawn(async move {
                            let mic_level = if mic_enabled && voice.is_none() {
                                meter::peak(mic.as_deref())
                            } else {
                                Ok(0.)
                            };
                            let audio = if cfg!(windows) && voice.is_none() {
                                match protocol::send(&Request::Status) {
                                    Ok(Response::Status(status)) => status.audio,
                                    _ => AudioLevels::default(),
                                }
                            } else {
                                AudioLevels::default()
                            };
                            let voice_level = match voice {
                                Some(voice) => meter::peak(voice.as_deref()).unwrap_or(0.0),
                                None => 0.,
                            };
                            (mic_level, voice_level, audio)
                        })
                        .await;
                    let shown = this.update(cx, |panel, cx| {
                        panel.mic_unavailable = levels.0.is_err();
                        panel.mic_level = levels.0.unwrap_or_default();
                        panel.voice_level = levels.1;
                        panel.audio_levels = levels.2;
                        cx.notify();
                    });
                    if shown.is_err() {
                        #[cfg(target_os = "linux")]
                        meter::close();
                        break;
                    }
                }
            }),
            phrases: Vec::new(),
            #[cfg(windows)]
            updates: Default::default(),
            autostart: clips::autostart_enabled(STARTUP_APP),
            setup_autostart: false,
            screenshots_only: false,
            checks: None,
            checks_note: None,
            checking: false,
            applying: false,
            message: None,
            sharing: Default::default(),
            section: SettingsSection::Capture,
            _subscriptions: subscriptions,
        }
    }

    /// Called when the settings page is shown or hidden, so level meters only poll while visible.
    pub fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
        if !visible {
            self.sharing.leave();
            self.recording_hotkey = None;
        }
        #[cfg(windows)]
        if !visible {
            self.audio_test = AudioTest::Idle;
        }
        #[cfg(target_os = "linux")]
        if !visible {
            meter::close();
        }
    }

    pub fn set_last_heard(&mut self, heard: Option<HeardPhrase>, cx: &mut Context<Self>) {
        if self.last_heard != heard {
            self.last_heard = heard;
            cx.notify();
        }
    }

    /// The devices to meter right now: the recording mic, and the voice mic when it differs.
    /// `None` when no meter is on screen.
    fn metered_devices(&self) -> Option<(Option<String>, Option<Option<String>>)> {
        if !self.visible
            || self.screenshots_only
            || self.setup.is_some()
            || self.base.as_ref().is_none_or(|c| c.screenshots_only)
        {
            return None;
        }
        match self.section {
            SettingsSection::Audio => Some((self.mic_device.clone(), None)),
            SettingsSection::Voice if self.voice_clip => {
                let voice = self
                    .voice_device
                    .clone()
                    .or_else(|| self.mic_device.clone());
                Some((self.mic_device.clone(), Some(voice)))
            }
            _ => None,
        }
    }

    fn capture_hotkey(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(field) = self.recording_hotkey else {
            return;
        };
        cx.stop_propagation();
        let stroke = &event.keystroke;
        if stroke.key == "escape" {
            self.recording_hotkey = None;
            cx.notify();
            return;
        }
        // Modifier keys alone arrive first; wait for the key they go with.
        if matches!(
            stroke.key.as_str(),
            "shift" | "control" | "alt" | "platform" | "function"
        ) {
            return;
        }
        match hotkey_text(stroke) {
            Some(text) => {
                if let Some((input, _)) = self.hotkey_field(field) {
                    input
                        .clone()
                        .update(cx, |input, cx| input.set_value(text, window, cx));
                }
                self.invalid = None;
            }
            None => {
                self.invalid = Some((
                    match field {
                        HotkeyField::Main(index) => SHORTCUT_LABELS[index],
                        HotkeyField::Record => RECORD_SHORTCUT_LABEL,
                        HotkeyField::Extra(_) => EXTRA_SHORTCUTS_ROW,
                    },
                    format!("{} can't be used in a hotkey.", stroke.key).into(),
                ))
            }
        }
        self.recording_hotkey = None;
        cx.notify();
    }

    /// `None` for an extra shortcut that was removed.
    fn hotkey_field(&self, field: HotkeyField) -> Option<(&Entity<InputState>, &FocusHandle)> {
        Some(match field {
            HotkeyField::Main(index) => (&self.hotkeys[index], &self.hotkey_focus[index]),
            HotkeyField::Record => (&self.record_hotkey, &self.record_focus),
            HotkeyField::Extra(index) => {
                let row = self.save_shortcuts.get(index)?;
                (&row.hotkey, &row.focus)
            }
        })
    }

    pub fn show_section(&mut self, section: SettingsSection, cx: &mut Context<Self>) {
        #[cfg(windows)]
        if section != SettingsSection::Audio {
            self.audio_test = AudioTest::Idle;
        }
        if section != SettingsSection::Sharing {
            self.sharing.leave();
        }
        self.recording_hotkey = None;
        self.section = section;
        self.library.open = false;
        cx.notify();
    }

    /// Whether the form differs from the applied config; an unparsable field counts as a change.
    pub fn is_dirty(&self, cx: &App) -> bool {
        match (&self.base, self.read_form(cx)) {
            (Some(base), Ok(form)) => *base != form,
            (Some(_), Err(_)) => true,
            (None, _) => false,
        }
    }

    fn revert(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(base) = self.base.clone() {
            self.load(base, None, window, cx);
        }
    }

    fn rebuild_capture_choices(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.rebuild_audio_choices(window, cx);
        let choices = capture_choices(&self.windows, &self.games);
        self.capture.update(cx, |state, cx| {
            state.set_items(SearchableVec::new(choices), window, cx);
            state.set_selected_index(None, window, cx);
        });
        let monitors = monitor_choices(&self.monitors, self.monitor);
        let monitor = self.monitor;
        self.monitor_select.update(cx, |state, cx| {
            state.set_items(SearchableVec::new(monitors), window, cx);
            state.set_selected_value(&monitor, window, cx);
        });
        for (select, fallback, current) in [
            (
                &self.mic_select,
                crate::platform::DEFAULT_DEVICE,
                self.mic_device.clone(),
            ),
            (
                &self.voice_select,
                "Same as recording microphone",
                self.voice_device.clone(),
            ),
        ] {
            let choices = device_choices(fallback, &self.microphones, current.as_deref());
            select.update(cx, |state, cx| {
                state.set_items(SearchableVec::new(choices), window, cx);
                state.set_selected_value(&current, window, cx);
            });
        }
    }

    /// Asks the recorder for open windows, monitors and microphones.
    fn refresh_sources(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_games(window, cx);
        cx.spawn_in(window, async move |this, cx| {
            let (windows, monitors, microphones) = cx
                .background_spawn(async {
                    (
                        protocol::send(&Request::ListWindows),
                        protocol::send(&Request::ListMonitors),
                        protocol::send(&Request::ListMicrophones),
                    )
                })
                .await;
            this.update_in(cx, |panel, window, cx| {
                (panel.windows, panel.windows_note) = match windows {
                    Ok(Response::Windows(windows)) => (windows, None),
                    Ok(Response::Error(e)) => (Vec::new(), Some(e.into())),
                    Ok(other) => (
                        Vec::new(),
                        Some(format!("Unexpected response {other:?}").into()),
                    ),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => (
                        Vec::new(),
                        Some("Start the recorder to list open windows and monitors.".into()),
                    ),
                    Err(e) => (
                        Vec::new(),
                        Some(format!("Couldn't list windows: {e}").into()),
                    ),
                };
                for row in &mut panel.games {
                    if row.id.is_none()
                        && let Some(w) = panel.windows.iter().find(|w| {
                            games::manual_match(&row.target, &w.target.executable, &w.target.title)
                        })
                    {
                        row.use_window_icon(w.binary.clone());
                    }
                }
                if let Ok(Response::Monitors(monitors)) = monitors {
                    panel.monitors = monitors;
                }
                if let Ok(Response::Microphones(microphones)) = microphones {
                    panel.microphones = microphones;
                }
                panel.rebuild_capture_choices(window, cx);
                cx.notify();
            })
        })
        .detach();
    }

    fn run_checks(&mut self, cx: &mut Context<Self>) {
        if self.checking {
            return;
        }
        self.checking = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async { protocol::send(&Request::Diagnostics) })
                .await;
            this.update(cx, |panel, cx| {
                panel.checking = false;
                (panel.checks, panel.checks_note) = match result {
                    Ok(Response::Diagnostics(checks)) => (Some(checks), None),
                    Ok(Response::Error(e)) => (None, Some(e.into())),
                    Ok(other) => (None, Some(format!("Unexpected response {other:?}").into())),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => (
                        None,
                        Some("Start Chroma in the tray to check your setup.".into()),
                    ),
                    Err(e) => (
                        None,
                        Some(format!("Couldn't reach the recorder: {e}").into()),
                    ),
                };
                let failed = panel
                    .checks
                    .as_ref()
                    .map_or(0, |checks| checks.iter().filter(|c| !c.ok).count());
                cx.emit(SettingsEvent::ChecksChanged { failed });
                cx.notify();
            })
        })
        .detach();
    }

    /// The main frame rate, bitrate and resolution as typed, which a game's custom quality starts from.
    fn base_quality(&self, cx: &App) -> Quality {
        let number = |state: &Entity<InputState>, fallback: u32| {
            state.read(cx).value().trim().parse().unwrap_or(fallback)
        };
        let defaults = Config::default();
        Quality {
            fps: number(&self.fps, defaults.fps),
            bitrate_kbps: number(&self.bitrate_kbps, defaults.bitrate_kbps),
            output_height: self.output_height,
        }
    }

    fn add_phrase(&mut self, phrase: &VoicePhrase, window: &mut Window, cx: &mut Context<Self>) {
        let text = phrase.phrase.clone();
        let seconds = phrase.seconds.map(|s| s.to_string()).unwrap_or_default();
        self.phrases.push(PhraseRow {
            phrase: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("clip that")
                    .default_value(text)
            }),
            seconds: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Full")
                    .default_value(seconds)
            }),
        });
    }

    fn add_save_shortcut(
        &mut self,
        shortcut: &SaveShortcut,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let hotkey = shortcut.hotkey.clone();
        let seconds = shortcut.seconds.map(|s| s.to_string()).unwrap_or_default();
        self.save_shortcuts.push(SaveShortcutRow {
            hotkey: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Alt+F9")
                    .default_value(hotkey)
            }),
            seconds: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Full")
                    .default_value(seconds)
            }),
            focus: cx.focus_handle(),
        });
    }

    fn load(
        &mut self,
        config: Config,
        warning: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let set = |state: &Entity<InputState>,
                   value: String,
                   window: &mut Window,
                   cx: &mut Context<Self>| {
            state.update(cx, |state, cx| state.set_value(value, window, cx));
        };
        self.screenshots_only = config.screenshots_only;
        set(
            &self.replay_seconds,
            config.replay_seconds.to_string(),
            window,
            cx,
        );
        set(&self.fps, config.fps.to_string(), window, cx);
        set(
            &self.bitrate_kbps,
            config.bitrate_kbps.to_string(),
            window,
            cx,
        );
        self.audio_target = config.audio_target.clone();
        self.capture_discord = config.capture_discord;
        #[cfg(windows)]
        {
            self.audio_test = AudioTest::Idle;
        }
        for (slider, gain) in [
            (&self.mic_volume, config.mic_volume),
            (&self.system_volume, config.system_volume),
            (&self.discord_volume, config.discord_volume),
        ] {
            slider.update(cx, |s, cx| s.set_value(gain * 100., window, cx));
        }
        self.recording_hotkey = None;
        for (input, key) in self
            .hotkeys
            .iter()
            .zip(std::iter::once(&config.hotkey).chain(&config.screenshot_hotkeys))
        {
            set(input, key.clone(), window, cx);
        }
        set(
            &self.record_hotkey,
            config.record_hotkey.clone().unwrap_or_default(),
            window,
            cx,
        );
        self.save_shortcuts.clear();
        for shortcut in &config.save_shortcuts {
            self.add_save_shortcut(shortcut, window, cx);
        }
        set(
            &self.clips_dir,
            config.clips_dir.display().to_string(),
            window,
            cx,
        );
        self.library.detection = config.auto_detect_games;
        self.library.reset(window, cx);
        self.games.clear();
        for game in &config.games {
            self.games
                .push(GameRow::new(game.clone(), None, false, window, cx));
        }
        for rule in &config.game_rules {
            let target = WindowTarget {
                title: rule.title.clone(),
                executable: String::new(),
                quality: rule.quality,
            };
            self.games.push(GameRow::new(
                target,
                Some(rule.id.clone()),
                rule.ignored,
                window,
                cx,
            ));
        }
        self.output_height = config.output_height;
        self.codec = config.codec;
        self.monitor = config.monitor;
        self.mic_device = config.mic_device.clone();
        self.voice_device = config.voice_device.clone();
        self.rebuild_capture_choices(window, cx);
        self.refresh_sources(window, cx);
        self.capture_system_audio = config.capture_system_audio;
        self.capture_mic = config.capture_mic;
        self.separate_audio_tracks = config.separate_audio_tracks;
        self.notify_on_save = config.notify_on_save;
        self.sound_on_save = config.sound_on_save;
        self.keep_screenshots = config.keep_screenshots;
        self.voice_clip = config.voice_clip;
        self.cleanup_size = config.cleanup_max_gb.is_some();
        self.cleanup_age = config.cleanup_max_days.is_some();
        set(
            &self.cleanup_gb,
            config.cleanup_max_gb.unwrap_or(100).to_string(),
            window,
            cx,
        );
        set(
            &self.cleanup_days,
            config.cleanup_max_days.unwrap_or(30).to_string(),
            window,
            cx,
        );
        self.invalid = None;
        self.phrases.clear();
        for phrase in &config.voice_phrases {
            self.add_phrase(phrase, window, cx);
        }
        self.message = warning.map(|warning| Message::Error(warning.into()));
        self.base = Some(config.clone());
        self.run_checks(cx);
        cx.emit(SettingsEvent::ConfigChanged(Box::new(config)));
        cx.notify();
    }

    fn read_record_hotkey(&self, cx: &App) -> Option<String> {
        let text = self.record_hotkey.read(cx).value().trim().to_string();
        (!text.is_empty()).then_some(text)
    }

    fn read_save_shortcuts(&self, cx: &App) -> Result<Vec<SaveShortcut>, String> {
        let text = |state: &Entity<InputState>| state.read(cx).value().trim().to_string();
        let mut shortcuts = Vec::new();
        for row in &self.save_shortcuts {
            let (hotkey, seconds) = (text(&row.hotkey), text(&row.seconds));
            if hotkey.is_empty() && seconds.is_empty() {
                continue;
            }
            let seconds = if seconds.is_empty() {
                None
            } else {
                Some(seconds.parse().map_err(|_| {
                    format!("{SAVE_SHORTCUT_LABEL} length must be a whole number of seconds.")
                })?)
            };
            shortcuts.push(SaveShortcut { hotkey, seconds });
        }
        Ok(shortcuts)
    }

    fn read_form(&self, cx: &App) -> Result<Config, String> {
        if self.base.is_none() {
            return Err("Settings are still loading.".into());
        }
        let text = |state: &Entity<InputState>| state.read(cx).value().trim().to_string();
        let number = |state: &Entity<InputState>, name: &str| {
            text(state)
                .parse::<u32>()
                .map_err(|_| format!("{name} must be a whole number."))
        };

        let mut games = Vec::new();
        let mut game_rules = Vec::new();
        for row in &self.games {
            let title = &row.target.title;
            let quality = if let Some(row) = &row.quality {
                Some(Quality {
                    fps: number(&row.fps, &format!("Game frame rate for {title}"))?,
                    bitrate_kbps: number(&row.bitrate_kbps, &format!("Game bitrate for {title}"))?,
                    output_height: row.output_height,
                })
            } else {
                None
            };
            if let Some(id) = &row.id {
                if row.ignored || quality.is_some() {
                    game_rules.push(protocol::GameRule {
                        id: id.clone(),
                        title: title.clone(),
                        ignored: row.ignored,
                        quality,
                    });
                }
            } else {
                games.push(WindowTarget {
                    quality,
                    ..row.target.clone()
                });
            }
        }
        let mut voice_phrases = Vec::new();
        for row in &self.phrases {
            let phrase = text(&row.phrase);
            if phrase.is_empty() {
                continue;
            }
            let seconds = text(&row.seconds);
            let seconds = if seconds.is_empty() {
                None
            } else {
                Some(seconds.parse::<u32>().map_err(|_| {
                    format!("The length for \"{phrase}\" must be a whole number of seconds.")
                })?)
            };
            voice_phrases.push(VoicePhrase { phrase, seconds });
        }

        let config = Config {
            screenshots_only: self.screenshots_only,
            replay_seconds: number(&self.replay_seconds, "Replay length")?,
            fps: number(&self.fps, "Frame rate")?,
            bitrate_kbps: number(&self.bitrate_kbps, "Bitrate")?,
            output_height: self.output_height,
            monitor: self.monitor,
            codec: self.codec,
            games,
            auto_detect_games: self.library.detection,
            game_rules,
            capture_system_audio: self.capture_system_audio,
            capture_mic: self.capture_mic,
            mic_device: self.mic_device.clone(),
            mic_volume: self.mic_volume.read(cx).value().start() / 100.,
            system_volume: self.system_volume.read(cx).value().start() / 100.,
            discord_volume: self.discord_volume.read(cx).value().start() / 100.,
            audio_target: self.audio_target.clone(),
            capture_discord: self.capture_discord,
            separate_audio_tracks: self.separate_audio_tracks,
            hotkey: text(&self.hotkeys[0]),
            save_shortcuts: self.read_save_shortcuts(cx)?,
            record_hotkey: self.read_record_hotkey(cx),
            screenshot_hotkeys: std::array::from_fn(|i| text(&self.hotkeys[i + 1])),
            voice_clip: self.voice_clip,
            voice_phrases,
            voice_device: self.voice_device.clone(),
            notify_on_save: self.notify_on_save,
            sound_on_save: self.sound_on_save,
            keep_screenshots: self.keep_screenshots,
            cleanup_max_gb: if self.cleanup_size {
                Some(number(&self.cleanup_gb, "Folder size limit")?)
            } else {
                None
            },
            cleanup_max_days: if self.cleanup_age {
                Some(number(&self.cleanup_days, "Age limit")?)
            } else {
                None
            },
            clips_dir: PathBuf::from(text(&self.clips_dir)),
        };
        config.validate()?;
        Ok(config)
    }

    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let config = match self.read_form(cx) {
            Ok(config) => config,
            Err(e) => {
                if self.setup == Some(Step::Storage)
                    && matches!(
                        field_for_error(&e),
                        Some("Clips folder" | "Limit folder size" | "Delete old clips")
                    )
                {
                    self.message = Some(Message::Error(e.into()));
                    cx.notify();
                    return;
                }
                self.setup = None;
                // Show the section holding the bad field, so the error isn't about something off screen.
                if let Some(section) = section_for_error(&e) {
                    self.section = section;
                    self.library.open = false;
                }
                self.show_game_error(&e, window, cx);
                let target = match field_for_error(&e) {
                    Some("Frame rate") => Some(&self.fps),
                    Some("Bitrate") => Some(&self.bitrate_kbps),
                    Some("Replay length") => Some(&self.replay_seconds),
                    Some(field) if SHORTCUT_LABELS.contains(&field) => SHORTCUT_LABELS
                        .iter()
                        .position(|label| *label == field)
                        .map(|i| &self.hotkeys[i]),
                    Some(RECORD_SHORTCUT_LABEL) => Some(&self.record_hotkey),
                    Some("Clips folder") => Some(&self.clips_dir),
                    Some("Limit folder size") => Some(&self.cleanup_gb),
                    Some("Delete old clips") => Some(&self.cleanup_days),
                    _ => None,
                };
                if let Some(field) = target {
                    field.update(cx, |s, cx| {
                        s.focus(window, cx);
                        s.select_all(window, cx)
                    })
                }
                self.invalid = field_for_error(&e).map(|field| (field, e.clone().into()));
                self.message = Some(Message::Error(e.into()));
                cx.notify();
                return;
            }
        };
        self.applying = true;
        self.message = None;
        self.invalid = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_spawn(async move { apply_config(config) })
                .await;
            this.update(cx, |panel, cx| {
                panel.applying = false;
                match outcome {
                    Ok((config, note)) => {
                        panel.message = Some(Message::Success(note.into()));
                        #[cfg(windows)]
                        {
                            panel.audio_test = AudioTest::Idle;
                        }
                        panel.base = Some(config.clone());
                        cx.emit(SettingsEvent::ConfigChanged(Box::new(config)));
                        panel.run_checks(cx);
                        if panel.setup.is_some() && panel.setup_autostart != panel.autostart {
                            panel.set_autostart(panel.setup_autostart, cx);
                            if panel.setup_autostart != panel.autostart {
                                return;
                            }
                        }
                        if panel.setup.take().is_some() {
                            cx.emit(SettingsEvent::Close);
                        }
                    }
                    Err(e) => {
                        if let Some(section) = section_for_error(&e) {
                            panel.section = section;
                        }
                        panel.invalid = field_for_error(&e).map(|field| (field, e.clone().into()));
                        panel.message = Some(Message::Error(e.into()));
                    }
                }
                cx.notify();
            })
        })
        .detach();
    }

    fn set_autostart(&mut self, enabled: bool, cx: &mut Context<Self>) {
        match clips::set_autostart(STARTUP_APP, enabled) {
            Ok(()) => self.autostart = enabled,
            Err(e) => {
                self.message = Some(Message::Error(
                    format!("Couldn't change startup: {e}").into(),
                ))
            }
        }
        cx.notify();
    }
}

/// Prefers the running recorder's live config; otherwise the saved file. The second value
/// is a warning for anything that went wrong along the way.
fn load_current_config() -> (Config, Option<String>) {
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

fn apply_config(config: Config) -> Result<(Config, &'static str), String> {
    let needs_app_audio = config.capture_discord
        || (config.capture_system_audio && config.audio_target != AudioTarget::Desktop);
    if config.screenshots_only || needs_app_audio {
        match protocol::send(&Request::Capabilities) {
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
    match protocol::send(&Request::SetConfig(Box::new(config.clone()))) {
        Ok(Response::Ok) => Ok((config, "Applied to Chroma.")),
        Ok(Response::Config(applied)) => Ok((applied, "Applied to Chroma.")),
        Ok(Response::Error(e)) => Err(e),
        Ok(other) => Err(format!("Unexpected response from the recorder: {other:?}")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => protocol::save_config(&config)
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

/// The settings row a validation message is about; messages start with the field's name.
fn field_for_error(message: &str) -> Option<&'static str> {
    let message = message.to_lowercase();
    let starts = |prefix: &str| message.starts_with(prefix);
    Some(if starts("game") {
        "Games"
    } else if starts("replay length") {
        "Replay length"
    } else if starts("frame rate") {
        "Frame rate"
    } else if starts("bitrate") {
        "Bitrate"
    } else if starts("output height") {
        "Resolution"
    } else if starts("mic volume") {
        "Mic volume"
    } else if let Some(label) = SHORTCUT_LABELS
        .into_iter()
        .find(|label| starts(&label.to_lowercase()))
    {
        label
    } else if starts(&RECORD_SHORTCUT_LABEL.to_lowercase()) {
        RECORD_SHORTCUT_LABEL
    } else if starts(&SAVE_SHORTCUT_LABEL.to_lowercase()) {
        EXTRA_SHORTCUTS_ROW
    } else if message.contains("hotkey") {
        "Save hotkey"
    } else if starts("clips folder") {
        "Clips folder"
    } else if starts("folder size limit") {
        "Limit folder size"
    } else if starts("age limit") {
        "Delete old clips"
    } else if message.contains("voice phrase")
        || starts("the length for")
        || message.starts_with('"')
    {
        "Phrases"
    } else {
        return None;
    })
}

/// The section holding the field a validation message names (messages start with the field label).
fn section_for_error(message: &str) -> Option<SettingsSection> {
    let message = message.to_lowercase();
    let starts = |prefixes: &[&str]| prefixes.iter().any(|p| message.starts_with(p));
    if starts(&[
        "replay length",
        "hotkey",
        "clips folder",
        "folder size limit",
        "age limit",
    ]) || SHORTCUT_LABELS
        .iter()
        .chain([&RECORD_SHORTCUT_LABEL, &SAVE_SHORTCUT_LABEL])
        .any(|label| message.starts_with(&label.to_lowercase()))
    {
        Some(SettingsSection::Saving)
    } else if starts(&["mic volume", "audio app", "discord", "system volume"]) {
        Some(SettingsSection::Audio)
    } else if message.contains("voice phrase")
        || message.starts_with("the length for")
        || message.starts_with('"')
    {
        Some(SettingsSection::Voice)
    } else if starts(&["frame rate", "bitrate", "output height", "game"]) {
        Some(SettingsSection::Capture)
    } else {
        None
    }
}

fn label_block(
    label: impl Into<SharedString>,
    description: Option<SharedString>,
    cx: &App,
) -> impl IntoElement {
    v_flex()
        .flex_1()
        .min_w_0()
        .gap_0p5()
        .child(div().text_sm().font_medium().child(label.into()))
        .when_some(description, |this, description| {
            this.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(description),
            )
        })
}

impl SettingsPanel {
    /// A setting with its label and explanation on the left and the control on the right.
    fn row(
        &self,
        label: impl Into<SharedString>,
        description: Option<SharedString>,
        control: impl IntoElement,
        cx: &App,
    ) -> impl IntoElement {
        let label = label.into();
        v_flex()
            .py_3()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .gap_6()
                    .justify_between()
                    .child(label_block(label.clone(), description, cx))
                    .child(div().flex_none().child(control)),
            )
            .children(self.field_error(&label, cx))
    }

    /// The last validation error, shown under the row it's about.
    fn field_error(&self, label: &str, cx: &App) -> Option<impl IntoElement> {
        let (field, message) = self.invalid.as_ref()?;
        (*field == label).then(|| {
            div()
                .text_xs()
                .text_color(cx.theme().danger)
                .child(message.clone())
        })
    }

    fn resolution_group<F: Fn(&mut Self, Option<u32>) + 'static>(
        &self,
        id: ElementId,
        selected: Option<u32>,
        update: F,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<F> {
        let loading = self.base.is_none();
        let selected = OUTPUT_HEIGHTS
            .iter()
            .position(|(height, _)| *height == selected);
        ButtonGroup::new(id)
            .outline()
            .children(OUTPUT_HEIGHTS.iter().enumerate().map(|(ix, (_, label))| {
                Button::new(ix)
                    .label(*label)
                    .selected(selected == Some(ix))
                    .disabled(loading)
            }))
            .on_click(cx.listener(move |this, selected: &Vec<usize>, _, cx| {
                if let Some((height, _)) = selected.first().and_then(|ix| OUTPUT_HEIGHTS.get(*ix)) {
                    update(this, *height);
                    cx.notify();
                }
            }))
    }

    fn number_input(
        &self,
        state: &Entity<InputState>,
        suffix: &'static str,
        cx: &App,
    ) -> impl IntoElement + use<> {
        div()
            .w(px(if suffix == "fps" { 100. } else { 128. }))
            .child(
                Input::new(state).disabled(self.base.is_none()).suffix(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(suffix),
                ),
            )
    }

    fn switch(
        &self,
        id: &'static str,
        label: &'static str,
        checked: bool,
        update: fn(&mut Self, bool),
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        Switch::new(id)
            .color(cx.theme().foreground)
            .checked(checked)
            .disabled(self.base.is_none())
            .accessibility_label(label)
            .on_change(cx.listener(move |this, checked: &bool, _, cx| {
                update(this, *checked);
                cx.notify();
            }))
    }

    fn render_capture(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let loading = self.base.is_none();
        let codec_index = VideoCodec::ALL.iter().position(|c| *c == self.codec);
        let codec = ButtonGroup::new("codec")
            .outline()
            .children(VideoCodec::ALL.iter().enumerate().map(|(ix, codec)| {
                Button::new(ix)
                    .label(codec.label())
                    .selected(codec_index == Some(ix))
                    .disabled(loading)
            }))
            .on_click(cx.listener(|this, selected: &Vec<usize>, _, cx| {
                if let Some(codec) = selected.first().and_then(|ix| VideoCodec::ALL.get(*ix)) {
                    this.codec = *codec;
                    cx.notify();
                }
            }));
        let mut rows = self.game_summary(cx);
        rows.push(
            self.row(
                "Monitor",
                Some("Recorded while none of your games are running.".into()),
                div().w(px(280.)).child(
                    Select::new(&self.monitor_select)
                        .disabled(loading)
                        .accessibility_label("Monitor"),
                ),
                cx,
            )
            .into_any_element(),
        );
        rows.push(
            self.row(
                "Resolution",
                Some("Lower resolutions make smaller files.".into()),
                self.resolution_group(
                    "output-height".into(),
                    self.output_height,
                    |this, height| this.output_height = height,
                    cx,
                ),
                cx,
            )
            .into_any_element(),
        );
        rows.push(
            self.row(
                "Frame rate",
                None,
                self.number_input(&self.fps, "fps", cx),
                cx,
            )
            .into_any_element(),
        );
        rows.push(
            self.row(
                "Bitrate",
                Some("Higher looks better and makes bigger files. 20 000 kbps suits 1440p at 60 fps.".into()),
                self.number_input(&self.bitrate_kbps, "kbps", cx),
                cx,
            )
            .into_any_element(),
        );
        rows.push(
            self.row("Codec", Some(codec_hint(self.codec).into()), codec, cx)
                .into_any_element(),
        );
        rows
    }

    fn shortcut_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let count = if crate::platform::capture_picker() {
            2
        } else {
            4
        };
        SHORTCUT_LABELS[..count]
            .iter()
            .enumerate()
            .skip(usize::from(self.screenshots_only))
            .map(|(index, &label)| {
                let field = HotkeyField::Main(index);
                let hint = if self.recording_hotkey == Some(field) {
                    Some(RECORDING_KEYS_HINT.into())
                } else if index == 0 {
                    Some("Type a shortcut or select Record.".into())
                } else if index == 1 && crate::platform::capture_picker() {
                    Some("Opens the system capture picker.".into())
                } else {
                    None
                };
                self.row(label, hint, self.hotkey_input(field, label, cx), cx)
                    .into_any_element()
            })
            .collect()
    }

    /// A shortcut's text field with a button that records the keys pressed next.
    fn hotkey_input(
        &self,
        field: HotkeyField,
        label: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let recording = self.recording_hotkey == Some(field);
        let loading = self.base.is_none();
        let id = match field {
            HotkeyField::Main(index) => index,
            HotkeyField::Record => SHORTCUT_LABELS.len(),
            HotkeyField::Extra(index) => SHORTCUT_LABELS.len() + 1 + index,
        };
        h_flex()
            .id(("hotkey-capture", id))
            .on_key_down(cx.listener(Self::capture_hotkey))
            .gap_2()
            .when_some(self.hotkey_field(field), |el, (input, focus)| {
                el.track_focus(focus).child(
                    div()
                        .w(px(165.))
                        .child(Input::new(input).small().disabled(loading)),
                )
            })
            .child(
                Button::new(("record-hotkey", id))
                    .outline()
                    .small()
                    .icon(IconName::Keyboard)
                    .label(if recording { "Press keys…" } else { "Record" })
                    .accessibility_label(format!("Record shortcut for {label}"))
                    .selected(recording)
                    .disabled(loading)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.recording_hotkey = (!recording).then_some(field);
                        if !recording && let Some((_, focus)) = this.hotkey_field(field) {
                            window.focus(&focus.clone(), cx);
                        }
                        cx.notify();
                    })),
            )
    }

    fn save_shortcut_rows(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let loading = self.base.is_none();
        let recording = matches!(self.recording_hotkey, Some(HotkeyField::Extra(_)));
        let rows: Vec<_> = self
            .save_shortcuts
            .iter()
            .enumerate()
            .map(|(ix, row)| {
                let label = format!("{SAVE_SHORTCUT_LABEL} {}", ix + 1);
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(label.clone()),
                    )
                    .child(self.hotkey_input(HotkeyField::Extra(ix), &label, cx))
                    .child(
                        div().w(px(88.)).child(
                            Input::new(&row.seconds).small().disabled(loading).suffix(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("s"),
                            ),
                        ),
                    )
                    .child(
                        Button::new(("remove-shortcut", ix))
                            .ghost()
                            .small()
                            .icon(IconName::X)
                            .tooltip("Remove shortcut")
                            .accessibility_label(format!("Remove {label}"))
                            .disabled(loading)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if ix < this.save_shortcuts.len() {
                                    this.save_shortcuts.remove(ix);
                                }
                                this.recording_hotkey = None;
                                cx.notify();
                            })),
                    )
            })
            .collect();
        v_flex()
            .gap_2()
            .py_3()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .gap_2()
                    .child(label_block(
                        EXTRA_SHORTCUTS_ROW,
                        Some(if recording {
                            RECORDING_KEYS_HINT.into()
                        } else {
                            "Set a length in seconds, or leave it empty for the full replay.".into()
                        }),
                        cx,
                    ))
                    .child(
                        Button::new("add-shortcut")
                            .outline()
                            .small()
                            .icon(IconName::Plus)
                            .label("Add shortcut")
                            .disabled(loading)
                            .on_click(cx.listener(|this, _, window, cx| {
                                let empty = SaveShortcut {
                                    hotkey: String::new(),
                                    seconds: None,
                                };
                                this.add_save_shortcut(&empty, window, cx);
                                cx.notify();
                            })),
                    ),
            )
            .children(rows)
            .children(self.field_error(EXTRA_SHORTCUTS_ROW, cx))
    }

    fn render_saving(&self, compact: bool, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let loading = self.base.is_none();
        let mut rows = vec![
            self.row(
                "Replay length",
                Some("How many seconds a clip keeps.".into()),
                self.number_input(&self.replay_seconds, "s", cx),
                cx,
            )
            .into_any_element(),
        ];
        rows.extend(self.shortcut_rows(cx));
        if !self.screenshots_only {
            let hint = if self.recording_hotkey == Some(HotkeyField::Record) {
                RECORDING_KEYS_HINT
            } else {
                "Starts and stops recording to a file. Instant replay keeps working."
            };
            rows.insert(2, self.save_shortcut_rows(cx).into_any_element());
            rows.insert(
                3,
                self.row(
                    RECORD_SHORTCUT_LABEL,
                    Some(hint.into()),
                    self.hotkey_input(HotkeyField::Record, RECORD_SHORTCUT_LABEL, cx),
                    cx,
                )
                .into_any_element(),
            );
        }
        rows.extend(self.storage_rows(compact, cx));
        rows.push(
            self.row(
                "Setup",
                Some("Review recording preferences, shortcuts and storage.".into()),
                Button::new("run-setup")
                    .outline()
                    .small()
                    .label("Open setup")
                    .disabled(loading || self.applying || self.is_dirty(cx))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.message = None;
                        this.open_setup();
                        cx.notify();
                    })),
                cx,
            )
            .into_any_element(),
        );
        rows
    }

    fn storage_rows(&self, compact: bool, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let loading = self.base.is_none();
        vec![
            self.row(
                "Notify when saved",
                Some(crate::platform::NOTIFICATION_DESCRIPTION.into()),
                self.switch(
                    "notify",
                    "Notify when saved",
                    self.notify_on_save,
                    |s, v| s.notify_on_save = v,
                    cx,
                ),
                cx,
            )
            .into_any_element(),
            self.row(
                "Play a sound when saved",
                Some("Recorded desktop audio includes it, so it can be heard in a later clip.".into()),
                self.switch(
                    "save-sound",
                    "Play a sound when saved",
                    self.sound_on_save,
                    |s, v| s.sound_on_save = v,
                    cx,
                ),
                cx,
            )
            .into_any_element(),
            self.row(
                "Keep screenshots",
                Some("Also saves copied and uploaded screenshots to your clips folder.".into()),
                self.switch(
                    "keep-screenshots",
                    "Keep screenshots",
                    self.keep_screenshots,
                    |s, v| s.keep_screenshots = v,
                    cx,
                ),
                cx,
            )
            .into_any_element(),
            self.row(
                "Clips folder",
                None,
                h_flex().gap_2().child(div().w(px(if compact{238.}else{315.})).child(Input::new(&self.clips_dir).disabled(loading)))
                    .child(Button::new("browse-clips").outline().small().label("Browse").disabled(loading || self.choosing_folder)
                        .on_click(cx.listener(|this, _, window, cx| this.browse_folder(window, cx)))),
                cx,
            )
            .into_any_element(),
            self.row(
                "Limit folder size",
                Some("Deletes the oldest clips and screenshots once the folder is bigger than this.".into()),
                h_flex()
                    .gap_3()
                    .when_some(self.base.as_ref().filter(|base|base.cleanup_max_gb.is_some()!=self.cleanup_size),|el,base|el.child(div().text_xs().text_color(cx.theme().muted_foreground).child(if base.cleanup_max_gb.is_some(){"Was on"}else{"Was off"})))
                    .when(self.cleanup_size, |this| {
                        this.child(self.number_input(&self.cleanup_gb, "GB", cx))
                    })
                    .child(self.switch(
                        "cleanup-size",
                        "Limit folder size",
                        self.cleanup_size,
                        |s, v| s.cleanup_size = v,
                        cx,
                    )),
                cx,
            )
            .into_any_element(),
            self.row(
                "Delete old clips",
                Some("Deletes clips and screenshots older than this many days.".into()),
                h_flex()
                    .gap_3()
                    .when_some(self.base.as_ref().filter(|base|base.cleanup_max_days.is_some()!=self.cleanup_age),|el,base|el.child(div().text_xs().text_color(cx.theme().muted_foreground).child(if base.cleanup_max_days.is_some(){"Was on"}else{"Was off"})))
                    .when(self.cleanup_age, |this| {
                        this.child(self.number_input(&self.cleanup_days, "days", cx))
                    })
                    .child(self.switch(
                        "cleanup-age",
                        "Delete old clips",
                        self.cleanup_age,
                        |s, v| s.cleanup_age = v,
                        cx,
                    )),
                cx,
            )
            .into_any_element(),
            div()
                .pt_3()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child("Cleanup permanently removes only unchanged clips and screenshots saved by Chroma. Favorites and recordings to a file are always kept.")
                .into_any_element(),
        ]
    }

    fn render_voice(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut rows = vec![
            self.row(
                "Save by voice",
                Some("Say a phrase to save a clip. Speech is recognised on this PC and never sent anywhere.".into()),
                self.switch("voice-clip", "Save by voice", self.voice_clip, |s, v| s.voice_clip = v, cx),
                cx,
            )
            .into_any_element(),
        ];
        if self.voice_clip {
            rows.push(
                self.row(
                    "Listen on",
                    Some("The input voice phrases are heard on. A dedicated mic that doesn't pick up game sound works best.".into()),
                    v_flex().w(px(300.)).gap_2().child(Select::new(&self.voice_select)
                                .disabled(self.base.is_none())
                                .accessibility_label("Listen on"),
                        )
                        .child(level_meter(self.voice_level, "Input level",cx)),
                    cx,
                )
                .into_any_element(),
            );
            rows.push(self.render_phrases(cx).into_any_element());
            let heard = match &self.last_heard {
                Some(heard) if heard.accepted => format!(
                    "Last heard \u{201c}{}\u{201d} at {}, and saved a clip.",
                    heard.text, heard.at
                ),
                Some(heard) => format!(
                    "Last heard \u{201c}{}\u{201d} at {}, but not clearly enough to save a clip.",
                    heard.text, heard.at
                ),
                None => "Say one of your phrases to test it; what's heard shows up here. Applied changes only.".into(),
            };
            rows.push(
                div()
                    .pt_3()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(heard)
                    .into_any_element(),
            );
        }
        rows
    }

    fn screenshots_only_row(&self, cx: &mut Context<Self>) -> AnyElement {
        self.row(
            "Screenshots only",
            Some(
                "Keep screenshot shortcuts active without buffering video or listening to audio."
                    .into(),
            ),
            self.switch(
                "screenshots-only",
                "Screenshots only",
                self.screenshots_only,
                |s, v| s.screenshots_only = v,
                cx,
            ),
            cx,
        )
        .into_any_element()
    }

    fn render_startup(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        vec![
            self.row(
                crate::platform::STARTUP_LABEL,
                Some(crate::platform::STARTUP_HINT.into()),
                Switch::new("autostart")
                    .color(cx.theme().foreground)
                    .checked(self.autostart)
                    .accessibility_label(crate::platform::STARTUP_LABEL)
                    .on_change(
                        cx.listener(|this, checked: &bool, _, cx| this.set_autostart(*checked, cx)),
                    ),
                cx,
            )
            .into_any_element(),
            self.screenshots_only_row(cx),
            #[cfg(windows)]
            self.update_row(cx),
        ]
    }

    fn render_phrases(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let loading = self.base.is_none();
        let rows = self.phrases.iter().enumerate().map(|(ix, row)| {
            h_flex()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .child(Input::new(&row.phrase).disabled(loading)),
                )
                .child(
                    div().w(px(96.)).child(
                        Input::new(&row.seconds).disabled(loading).suffix(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("s"),
                        ),
                    ),
                )
                .child(
                    Button::new(("remove-phrase", ix))
                        .ghost()
                        .small()
                        .icon(IconName::X)
                        .tooltip("Remove phrase")
                        .accessibility_label("Remove phrase")
                        .disabled(loading)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if ix < this.phrases.len() {
                                this.phrases.remove(ix);
                            }
                            cx.notify();
                        })),
                )
        });
        v_flex()
            .gap_2()
            .py_3()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .gap_2()
                    .child(label_block(
                        "Phrases",
                        Some(
                            "Set a length in seconds, or leave it empty for the full replay."
                                .into(),
                        ),
                        cx,
                    ))
                    .child(
                        Button::new("add-phrase")
                            .outline()
                            .small()
                            .icon(IconName::Plus)
                            .label("Add phrase")
                            .disabled(loading)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.add_phrase(&VoicePhrase::new(""), window, cx);
                                cx.notify();
                            })),
                    ),
            )
            .children(rows)
            .children(self.field_error("Phrases", cx))
    }

    fn render_checks(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = cx.theme();
        let mut checks: Vec<_> = self.checks.iter().flatten().collect();
        checks.sort_by_key(|c| c.ok);
        let mut rows: Vec<AnyElement> = checks
            .into_iter()
            .map(|check| {
                let (icon, color) = if check.ok {
                    (IconName::CircleCheck, theme.success)
                } else {
                    (IconName::TriangleAlert, theme.warning)
                };
                h_flex()
                    .items_start()
                    .gap_3()
                    .py_3()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(div().pt(px(1.)).child(Icon::new(icon).text_color(color)))
                    .child(
                        v_flex()
                            .min_w_0()
                            .gap_0p5()
                            .child(div().text_sm().font_medium().child(check.name.clone()))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(check.detail.clone()),
                            ),
                    )
                    .into_any_element()
            })
            .collect();
        if let Some(note) = self.checks_note.clone() {
            rows.push(
                div()
                    .py_3()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(note)
                    .into_any_element(),
            );
        }
        rows.insert(
            0,
            h_flex()
                .py_3()
                .border_b_1()
                .border_color(theme.border)
                .child(label_block(
                    "System check",
                    Some(SettingsSection::System.description().into()),
                    cx,
                ))
                .child(
                    Button::new("run-checks")
                        .outline()
                        .small()
                        .icon(IconName::RefreshCw)
                        .label("Check again")
                        .loading(self.checking)
                        .disabled(self.checking)
                        .on_click(cx.listener(|this, _, _, cx| this.run_checks(cx))),
                )
                .into_any_element(),
        );
        rows
    }

    fn render_nav(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let failed = self
            .checks
            .as_ref()
            .map_or(0, |checks| checks.iter().filter(|c| !c.ok).count());
        v_flex()
            .w(px(176.))
            .flex_none()
            .h_full()
            .pt_2()
            .gap_1()
            .children(SettingsSection::ALL.into_iter().map(|section| {
                let selected = self.section == section;
                // A full-width row inside the button keeps the icon and label left-aligned.
                Button::new(section.label())
                    .ghost()
                    .w_full()
                    .selected(selected)
                    .accessibility_label(section.label())
                    .child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .child(Icon::new(section.icon()).small())
                            .child(div().flex_1().text_left().child(section.label()))
                            .when(section == SettingsSection::System && failed > 0, |this| {
                                this.child(
                                    div()
                                        .px_1p5()
                                        .rounded_md()
                                        .bg(theme.warning.opacity(0.2))
                                        .text_xs()
                                        .text_color(theme.warning)
                                        .child(failed.to_string()),
                                )
                            }),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.show_section(section, cx)))
            }))
    }

    fn render_footer(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let dirty = self.is_dirty(cx);
        let theme = cx.theme();
        let message = match (&self.message, dirty) {
            (Some(Message::Error(text)), _) => Some((theme.danger, text.clone())),
            (Some(Message::Success(text)), false) => Some((theme.success, text.clone())),
            _ => None,
        };
        if !dirty && message.is_none() {
            return None;
        }
        Some(
            h_flex()
                .flex_1()
                .min_w_0()
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_sm()
                        .text_right()
                        .text_color(theme.muted_foreground)
                        .when_some(message.clone(), |this, (color, text)| {
                            this.text_color(color).child(text)
                        })
                        .when(message.is_none(), |this| {
                            this.child("You have unsaved changes.")
                        }),
                )
                .when(dirty, |this| {
                    this.child(
                        Button::new("revert-settings")
                            .ghost()
                            .small()
                            .label("Revert")
                            .disabled(self.applying)
                            .on_click(cx.listener(|this, _, window, cx| this.revert(window, cx))),
                    )
                    .child(
                        Button::new("apply-settings")
                            .primary()
                            .small()
                            .label("Apply")
                            .loading(self.applying)
                            .disabled(self.applying)
                            .on_click(cx.listener(|this, _, window, cx| this.apply(window, cx))),
                    )
                })
                .into_any_element(),
        )
    }
}

impl Render for SettingsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let section = self.section;
        let compact = window.viewport_size().width < px(990.);
        if let Some(step) = self.setup {
            return self.render_setup(step, compact, cx);
        }
        let margin = px(if compact { 16. } else { 44. });
        let header = h_flex()
            .h(px(60.))
            .flex_none()
            .gap_3()
            .child(
                Button::new("back-to-clips")
                    .ghost()
                    .icon(IconName::ArrowLeft)
                    .accessibility_label("Back to library")
                    .tooltip("Back to library (Esc)")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(SettingsEvent::Close))),
            )
            .child(div().font_semibold().child("Settings"))
            .children(self.render_footer(cx));
        let nav = self.render_nav(cx).into_any_element();
        let content = if self.library.open {
            self.render_manager(compact, cx)
        } else {
            let rows = match section {
                SettingsSection::Capture => self.render_capture(cx),
                SettingsSection::Audio => self.render_audio(cx),
                SettingsSection::Sharing => self.render_sharing(window, cx),
                SettingsSection::Saving => self.render_saving(compact, cx),
                SettingsSection::Voice => self.render_voice(cx),
                SettingsSection::Startup => self.render_startup(cx),
                SettingsSection::System => self.render_checks(cx),
            };
            v_flex()
                .id("settings-scroll")
                .size_full()
                .overflow_y_scrollbar()
                .pb_4()
                .when(section == SettingsSection::Startup, |el| {
                    el.child(
                        div()
                            .pt_2()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(section.description()),
                    )
                })
                .children(rows)
                .into_any_element()
        };
        v_flex()
            .size_full()
            .px(margin)
            .child(header)
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_start()
                    .gap(px(20.))
                    .child(nav)
                    .child(
                        div()
                            .h_full()
                            .flex_1()
                            .min_w_0()
                            .max_w(px(720.))
                            .child(content),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validation_errors_point_at_their_row() {
        assert_eq!(
            field_for_error("Game bitrate for Fortnite must be between 1000 and 150000"),
            Some("Games")
        );
        assert_eq!(
            field_for_error("Bitrate must be a whole number."),
            Some("Bitrate")
        );
        assert_eq!(
            field_for_error("unknown key \"Q2\" in hotkey"),
            Some("Save hotkey")
        );
        assert_eq!(
            field_for_error("Age limit must be between 1 and 3650"),
            Some("Delete old clips")
        );
        assert_eq!(
            field_for_error("Record to file: Alt+F10 is assigned more than once."),
            Some(RECORD_SHORTCUT_LABEL)
        );
        for message in [
            "Extra shortcut 2: Hotkey needs a key, such as F10.",
            "Extra shortcut 1 can save between 1 and 30 seconds, the replay length",
            "Extra shortcut length must be a whole number of seconds.",
        ] {
            assert_eq!(field_for_error(message), Some(EXTRA_SHORTCUTS_ROW));
            assert_eq!(section_for_error(message), Some(SettingsSection::Saving));
        }
        assert_eq!(field_for_error("Settings are still loading."), None);
    }

    #[test]
    fn key_presses_become_hotkey_text() {
        let stroke = |text: &'static str| Keystroke::parse(text).unwrap();
        assert_eq!(hotkey_text(&stroke("alt-f10")).as_deref(), Some("Alt+F10"));
        assert_eq!(
            hotkey_text(&stroke("ctrl-shift-s")).as_deref(),
            Some("Ctrl+Shift+S")
        );
        assert_eq!(hotkey_text(&stroke("tab")), None);
    }

    #[test]
    fn validation_errors_map_to_their_section() {
        let section = |message: &str| section_for_error(message);
        assert_eq!(
            section("Replay length must be between 5 and 600"),
            Some(SettingsSection::Saving)
        );
        assert_eq!(
            section("Mic volume must be a whole number."),
            Some(SettingsSection::Audio)
        );
        assert_eq!(
            section("Game bitrate for Fortnite must be between 1000 and 150000"),
            Some(SettingsSection::Capture)
        );
        assert_eq!(
            section("Games need an executable name"),
            Some(SettingsSection::Capture)
        );
        assert_eq!(
            section("The length for \"clip it\" must be a whole number of seconds."),
            Some(SettingsSection::Voice)
        );
        assert_eq!(section("Settings are still loading."), None);
    }

    #[test]
    fn device_choices_keep_an_unplugged_saved_device() {
        let devices = vec![AudioDevice {
            id: "{0.0.1}.{a}".into(),
            name: "Voicemeeter Out B1".into(),
        }];
        let choices = device_choices(
            crate::platform::DEFAULT_DEVICE,
            &devices,
            Some("{0.0.1}.{gone}"),
        );
        assert_eq!(choices.len(), 3);
        assert_eq!(choices[0].value, None);
        assert_eq!(choices[1].title.as_ref(), "Voicemeeter Out B1");
        assert!(choices[2].title.ends_with("not connected"));
        assert_eq!(
            device_choices(
                crate::platform::DEFAULT_DEVICE,
                &devices,
                Some("{0.0.1}.{A}")
            )
            .len(),
            2
        );
    }

    #[test]
    fn unplugged_monitor_stays_selectable() {
        let names = vec!["Monitor 1 · 2560×1440 (primary)".to_string()];
        assert_eq!(monitor_choices(&names, 0).len(), 1);
        let choices = monitor_choices(&names, 2);
        assert_eq!(choices.len(), 2);
        assert_eq!(choices[1].title.as_ref(), "Monitor 3");
    }
}
