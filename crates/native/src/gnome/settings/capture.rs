use library::config::{Choice, Field, codec_hint, monitor_choices};
use library::platform::capture_picker;
use protocol::VideoCodec;

use super::rows::{Group, choice, group, note, number, row};
use crate::shared::settings::capture::resolution_choices;
use crate::shared::settings::{Edit, Event, Form, Settings};

pub fn groups(settings: &Settings, form: &Form) -> Vec<Group> {
    let codecs = VideoCodec::ALL.map(|value| Choice {
        value,
        title: value.label().into(),
    });
    let monitors = monitor_choices(&settings.monitors, form.monitor);
    let resolutions = resolution_choices(form.resolution);
    // Otherwise the desktop asks what to record.
    let monitor = (!capture_picker()).then(|| {
        row("Monitor", "Recorded while none of your games are running.").with(choice(
            monitors,
            &form.monitor,
            |monitor| Event::Edit(Edit::Monitor(monitor)),
        ))
    });
    let source = if monitor.is_none() {
        "Choose the monitor or window to record next to Save Clip in the library."
    } else {
        ""
    };
    vec![
        note(source),
        group(
        "",
        monitor.into_iter().chain([
            row("Output Resolution", "Lower resolutions make smaller files.")
                .problem(settings.problem(Field::Resolution))
                .with(choice(resolutions, &form.resolution, |height| {
                    Event::Edit(Edit::Resolution(height))
                })),
            row("Frame Rate", "")
                .problem(settings.problem(Field::FrameRate))
                .with(number(&form.frame_rate, "fps", |text| {
                    Event::Edit(Edit::FrameRate(text))
                })),
            row(
                "Bitrate",
                "Higher looks better and makes bigger files. 20 000 kbps suits 1440p at 60 fps.",
            )
            .problem(settings.problem(Field::Bitrate))
            .with(number(&form.bitrate, "kbps", |text| {
                Event::Edit(Edit::Bitrate(text))
            })),
            row("Codec", codec_hint(form.codec)).with(choice(
                codecs.into(),
                &form.codec,
                |codec| Event::Edit(Edit::Codec(codec)),
            )),
        ]).collect(),
    )]
}
