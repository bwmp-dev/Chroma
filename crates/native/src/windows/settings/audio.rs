use std::sync::Arc;

use library::config::{
    Choice, Field, audio_choices, audio_source_hint, audio_volume_label, device_choices, level_text,
};
use library::{audio_test, meter, platform};
use protocol::{AudioLevel, AudioLevels, AudioTarget, Request, Response};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::IsIconic;
use windows_reactor::*;

use super::super::annotate::Owner;
use super::super::shell::{Message, SECONDARY_OPACITY, Shell};
use super::rows::{beside, caption, choice, row, switch};
use super::{Edit, Event, Form, Settings};

const VOLUME_GLYPH: &str = "\u{E767}";
const SOURCE_GLYPH: &str = "\u{E7F5}";
const DISCORD_GLYPH: &str = "\u{E8BD}";
pub const MIC_GLYPH: &str = "\u{E720}";
const DEVICE_GLYPH: &str = "\u{E95B}";
const TRACKS_GLYPH: &str = "\u{E81E}";
const TEST_GLYPH: &str = "\u{E7C8}";

const METER_WIDTH: f64 = 296.0;
const METER_HEIGHT: f64 = 4.0;

#[derive(Clone, Debug, PartialEq)]
pub struct Probe {
    /// The microphone to read, where `None` is the Windows default.
    pub input: Option<Option<String>>,
    /// Whether to ask the recorder for the levels it records.
    pub recorder: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Levels {
    /// The microphone's level from 0 to 1, or `None` if it can't be read.
    pub input: Option<f32>,
    pub recorder: AudioLevels,
}

/// Returns `None` without reading anything while the window is minimized.
pub fn read_levels(probe: &Probe, owner: Option<Owner>) -> Option<Levels> {
    let minimized = |owner: Owner| unsafe { IsIconic(HWND(owner.0.get() as _)) }.as_bool();
    if owner.is_some_and(minimized) {
        return None;
    }
    let input = probe.input.as_ref();
    let recorder = probe
        .recorder
        .then(|| match protocol::send(&Request::Status) {
            Ok(Response::Status(status)) => status.audio,
            _ => AudioLevels::default(),
        });
    Some(Levels {
        input: input.and_then(|device| meter::peak(device.as_deref()).ok()),
        recorder: recorder.unwrap_or_default(),
    })
}

#[derive(Default)]
pub enum Test {
    #[default]
    Idle,
    Recording,
    Ready(Arc<[i16]>),
    Playing(Arc<[i16]>),
    Failed(String),
}

pub fn can_split_discord(form: &Form) -> bool {
    !form.system_audio || form.audio_source.allows_discord()
}

/// The square root makes speech visible, not just shouts.
pub fn level_bar(level: f32, label: &str) -> StackPanel {
    let part = || Border::new().height(METER_HEIGHT).corner_radius(2.0);
    let level = f64::from(level.clamp(0.0, 1.0).sqrt());
    StackPanel::new().width(METER_WIDTH).spacing(4.0).children((
        Grid::new().children((
            part().background(ThemeBrush::CardStroke),
            part()
                // The accent would make it look like another slider.
                .background(ThemeBrush::PrimaryText)
                .opacity(SECONDARY_OPACITY)
                .horizontal_alignment(HorizontalAlignment::Left)
                .width(METER_WIDTH * level),
        )),
        caption(label),
    ))
}

pub fn input_level(settings: &Settings) -> StackPanel {
    let input = settings.levels.as_ref().map(|levels| levels.input);
    let label = match input {
        Some(None) => "Input unavailable",
        _ => "Input level",
    };
    level_bar(input.flatten().unwrap_or_default(), label)
}

pub fn device_control(list: ComboBox, settings: &Settings) -> StackPanel {
    StackPanel::new()
        .spacing(8.0)
        .children((list.width(METER_WIDTH), input_level(settings)))
}

struct Volume {
    icon: &'static str,
    label: &'static str,
    percent: u32,
    edit: fn(u32) -> Edit,
    level: Option<AudioLevel>,
    /// Whether the recorder doesn't use the shown settings of this source yet.
    pending: bool,
    problem: Option<Field>,
}

fn volume_row(volume: Volume, settings: &Settings, context: &ViewContext<Shell>) -> View {
    let Volume { percent, edit, .. } = volume;
    let level = volume.level.filter(|_| !volume.pending);
    let state = if volume.pending {
        "Apply to monitor"
    } else {
        level_text(level, percent == 0)
    };
    let slider = Slider::new()
        .automation_name(format!("{} in percent", volume.label))
        .maximum(200.0)
        .step_frequency(1.0)
        .value(f64::from(percent))
        .vertical_alignment(VerticalAlignment::Center)
        .on_value_changed(context.callback(move |percent: f64| {
            Message::Settings(Event::Edit(edit(percent.round() as u32)))
        }));
    let control = StackPanel::new().width(METER_WIDTH).spacing(4.0).children((
        Grid::new()
            .columns([GridLength::STAR, GridLength::Pixel(48.0)])
            .children((
                slider,
                TextBlock::new()
                    .grid_column(1)
                    .text(format!("{percent}%"))
                    .text_alignment(TextAlignment::Right)
                    .vertical_alignment(VerticalAlignment::Center),
            )),
        level_bar(level.map_or(0.0, |level| level.peak), state),
    ));
    row(
        volume.icon,
        volume.label,
        "",
        volume.problem.and_then(|field| settings.problem(field)),
        control,
    )
}

pub fn microphone_choices(
    fallback: &str,
    settings: &Settings,
    current: Option<&str>,
) -> Vec<Choice<Option<String>>> {
    device_choices(fallback, &settings.microphones, current)
}

fn toggle(
    icon: &str,
    title: &str,
    description: &str,
    on: bool,
    edit: fn(bool) -> Edit,
    context: &ViewContext<Shell>,
) -> View {
    let change = context.callback(move |on| Message::Settings(Event::Edit(edit(on))));
    row(
        icon,
        title,
        description,
        None,
        switch(title, on, None, true, change),
    )
}

pub fn rows(
    settings: &Settings,
    form: &Form,
    saved: &Form,
    context: &ViewContext<Shell>,
) -> Vec<View> {
    let levels = settings.levels.as_ref().map(|levels| levels.recorder);
    let levels = levels.unwrap_or_default();
    let mut rows = vec![toggle(
        VOLUME_GLYPH,
        "System audio",
        "",
        form.system_audio,
        Edit::SystemAudio,
        context,
    )];
    if form.system_audio {
        let list = choice(
            "Audio source",
            audio_choices(&settings.windows, &form.audio_source),
            form.audio_source.clone(),
            Edit::AudioSource,
            context,
        );
        let refresh = Button::new()
            .content("Refresh")
            .automation_name("Refresh the open apps")
            .on_click(context.callback(|()| Message::Settings(Event::RefreshAudio)));
        rows.push(row(
            SOURCE_GLYPH,
            "Audio source",
            audio_source_hint(&form.audio_source),
            None,
            beside(vec![list.max_width(METER_WIDTH).into(), refresh.into()]),
        ));
        rows.push(volume_row(
            Volume {
                icon: VOLUME_GLYPH,
                label: audio_volume_label(&form.audio_source),
                percent: form.system_volume,
                edit: Edit::SystemVolume,
                level: levels.system,
                pending: (saved.system_audio, &saved.audio_source, saved.system_volume)
                    != (true, &form.audio_source, form.system_volume),
                problem: None,
            },
            settings,
            context,
        ));
    }
    if can_split_discord(form) {
        rows.push(toggle(
            DISCORD_GLYPH,
            "Discord",
            "Record the Discord desktop app independently.",
            form.discord,
            Edit::Discord,
            context,
        ));
        if form.discord {
            rows.push(volume_row(
                Volume {
                    icon: VOLUME_GLYPH,
                    label: "Discord volume",
                    percent: form.discord_volume,
                    edit: Edit::DiscordVolume,
                    level: levels.discord,
                    pending: (saved.discord, saved.discord_volume) != (true, form.discord_volume),
                    problem: None,
                },
                settings,
                context,
            ));
        }
    } else {
        rows.push(row(
            DISCORD_GLYPH,
            "Discord",
            "Choose a game or a single app to control Discord separately.",
            None,
            Border::new(),
        ));
    }
    rows.push(toggle(
        MIC_GLYPH,
        "Microphone",
        "",
        form.mic,
        Edit::Mic,
        context,
    ));
    if form.mic {
        let list = choice(
            "Microphone device",
            microphone_choices(
                platform::DEFAULT_DEVICE,
                settings,
                form.mic_device.as_deref(),
            ),
            form.mic_device.clone(),
            Edit::MicDevice,
            context,
        );
        rows.push(row(
            DEVICE_GLYPH,
            "Microphone device",
            "Choose the input carrying your voice.",
            None,
            device_control(list, settings),
        ));
        rows.push(volume_row(
            Volume {
                icon: MIC_GLYPH,
                label: Field::MicVolume.label(),
                percent: form.mic_volume,
                edit: Edit::MicVolume,
                level: levels.mic,
                pending: (saved.mic, &saved.mic_device, saved.mic_volume)
                    != (true, &form.mic_device, form.mic_volume),
                problem: Some(Field::MicVolume),
            },
            settings,
            context,
        ));
    }
    rows.push(toggle(
        TRACKS_GLYPH,
        "Separate tracks",
        "Save each source alongside the mix for editing.",
        form.separate_tracks,
        Edit::SeparateTracks,
        context,
    ));
    rows.push(test_row(settings, context));
    rows
}

fn test_row(settings: &Settings, context: &ViewContext<Shell>) -> View {
    let pending = settings.has_pending() || !settings.saving.is_empty();
    let message = match &settings.test {
        Test::Recording => "Recording five seconds of the current mix…",
        Test::Playing(_) => "Playing the sample…",
        Test::Failed(e) => e,
        _ if pending => "Apply changes to test the new mix.",
        _ if !settings.records_audio() => "Start the recorder with an audio source enabled.",
        Test::Ready(samples) if audio_test::is_silent(samples) => {
            "No signal detected. Check your input and levels."
        }
        _ => "Five seconds of audio only. Nothing is saved to disk.",
    };
    let ready = matches!(settings.test, Test::Ready(_)) && !pending;
    let mut controls: Vec<View> = Vec::new();
    if ready {
        controls.push(
            Button::new()
                .content("Play")
                .automation_name("Play the test recording")
                .on_click(context.callback(|()| Message::Settings(Event::PlayTest)))
                .into(),
        );
    }
    controls.push(
        Button::new()
            .content(if ready { "Retest" } else { "Test audio" })
            .is_enabled(settings.can_test())
            .on_click(context.callback(|()| Message::Settings(Event::TestAudio)))
            .into(),
    );
    row(
        TEST_GLYPH,
        "Test recording",
        message,
        None,
        beside(controls),
    )
}

/// Discord is already part of everything that is played.
pub fn drop_double_discord(system_audio: bool, source: &AudioTarget, discord: &mut bool) {
    if system_audio && !source.allows_discord() {
        *discord = false;
    }
}
