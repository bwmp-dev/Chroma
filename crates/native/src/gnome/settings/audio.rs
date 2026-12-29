use library::config::{Field, audio_choices, audio_source_hint, level_text};
use library::{audio_test, platform};
use protocol::{AudioLevel, AudioTarget};

use super::rows::{Control, Group, Row, button, choice, group, meter, row, slider, switch};
use crate::shared::settings::audio::*;
use crate::shared::settings::{Edit, Event, Form, Settings};

pub fn input_level(settings: &Settings) -> Control {
    let input = settings.levels.as_ref().map(|levels| levels.input);
    let label = match input {
        Some(None) => "Input unavailable",
        _ => "Input level",
    };
    meter(input.flatten().unwrap_or_default(), label).named("Input Level")
}

struct Volume {
    title: &'static str,
    percent: u32,
    edit: fn(u32) -> Edit,
    level: Option<AudioLevel>,
    /// Whether the recorder doesn't use the shown settings of this source yet.
    pending: bool,
}

fn volume_rows(volume: Volume) -> [Row; 2] {
    let Volume {
        title,
        percent,
        edit,
        ..
    } = volume;
    let level = volume.level.filter(|_| !volume.pending);
    let state = if volume.pending {
        "Apply to monitor"
    } else {
        level_text(level, percent == 0)
    };
    let peak = level.map_or(0.0, |level| level.peak);
    [
        row(title, "").with(slider(percent, move |percent| Event::Edit(edit(percent)))),
        row("Recorded Level", "")
            .key(format!("{title} level"))
            .with(meter(peak, state)),
    ]
}

fn toggle(title: &str, subtitle: &str, on: bool, edit: fn(bool) -> Edit) -> Row {
    row(title, subtitle).with(switch(on, move |on| Event::Edit(edit(on))))
}

pub fn groups(settings: &Settings, form: &Form, saved: &Form) -> Vec<Group> {
    let levels = settings.levels.as_ref().map(|levels| levels.recorder);
    let levels = levels.unwrap_or_default();
    let mut system = vec![toggle(
        "System Audio",
        "",
        form.system_audio,
        Edit::SystemAudio,
    )];
    if form.system_audio {
        let sources = audio_choices(&settings.windows, &form.audio_source);
        system.push(
            row("Audio Source", audio_source_hint(&form.audio_source))
                .with(choice(sources, &form.audio_source, |source| {
                    Event::Edit(Edit::AudioSource(source))
                }))
                .with(button("Refresh", || Event::RefreshAudio).named("Refresh the Open Apps")),
        );
        let title = match form.audio_source {
            AudioTarget::Game => "Game Volume",
            AudioTarget::Include(_) => "App Volume",
            _ => "System Volume",
        };
        system.extend(volume_rows(Volume {
            title,
            percent: form.system_volume,
            edit: Edit::SystemVolume,
            level: levels.system,
            pending: (saved.system_audio, &saved.audio_source, saved.system_volume)
                != (true, &form.audio_source, form.system_volume),
        }));
    }

    let mut discord = Vec::new();
    if can_split_discord(form) {
        discord.push(toggle(
            "Discord",
            "Record the Discord desktop app independently.",
            form.discord,
            Edit::Discord,
        ));
        if form.discord {
            discord.extend(volume_rows(Volume {
                title: "Discord Volume",
                percent: form.discord_volume,
                edit: Edit::DiscordVolume,
                level: levels.discord,
                pending: (saved.discord, saved.discord_volume) != (true, form.discord_volume),
            }));
        }
    } else {
        discord.push(row(
            "Discord",
            "Choose a game or a single app to control Discord separately.",
        ));
    }

    let mut microphone = vec![toggle("Microphone", "", form.mic, Edit::Mic)];
    if form.mic {
        let devices = microphone_choices(
            platform::DEFAULT_DEVICE,
            settings,
            form.mic_device.as_deref(),
        );
        microphone.extend([
            row("Microphone Device", "Choose the input carrying your voice.").with(choice(
                devices,
                &form.mic_device,
                |device| Event::Edit(Edit::MicDevice(device)),
            )),
            row("Input Level", "").with(input_level(settings)),
        ]);
        let [mut volume, level] = volume_rows(Volume {
            title: "Microphone Volume",
            percent: form.mic_volume,
            edit: Edit::MicVolume,
            level: levels.mic,
            pending: (saved.mic, &saved.mic_device, saved.mic_volume)
                != (true, &form.mic_device, form.mic_volume),
        });
        volume.problem = settings.problem(Field::MicVolume).map(Into::into);
        microphone.extend([volume, level]);
    }
    let output = vec![
        toggle(
            "Separate Tracks",
            "Save each source alongside the mix for editing.",
            form.separate_tracks,
            Edit::SeparateTracks,
        ),
        test_row(settings),
    ];
    vec![
        group("", system),
        group("", discord),
        group("", microphone),
        group("", output),
    ]
}

fn test_row(settings: &Settings) -> Row {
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
    row("Test Recording", message)
        .with(
            button("Play", || Event::PlayTest)
                .named("Play the Test Recording")
                .visible(ready),
        )
        .with(
            button(if ready { "Retest" } else { "Test Audio" }, || {
                Event::TestAudio
            })
            .enabled(settings.can_test()),
        )
}
