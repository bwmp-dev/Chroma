use library::config::{Choice, Field, codec_hint, monitor_choices};
use protocol::VideoCodec;
use windows_reactor::*;

use super::super::shell::Shell;
use super::rows::{choice, number, row};
use super::{Edit, Form, Settings};

const MONITOR_GLYPH: &str = "\u{E7F4}";
const RESOLUTION_GLYPH: &str = "\u{E9A6}";
const FRAME_RATE_GLYPH: &str = "\u{EC4A}";
const BITRATE_GLYPH: &str = "\u{E9F5}";
const CODEC_GLYPH: &str = "\u{E714}";

pub fn resolution_choices(current: Option<u32>) -> Vec<Choice<Option<u32>>> {
    let mut heights = vec![None, Some(1080), Some(720)];
    // The config file can hold another height, which must not look like one of these.
    if !heights.contains(&current) {
        heights.push(current);
    }
    let choices = heights.into_iter().map(|value| Choice {
        value,
        title: value.map_or("Native".into(), |height| format!("{height}p")),
    });
    choices.collect()
}

pub fn rows(settings: &Settings, form: &Form, context: &ViewContext<Shell>) -> Vec<View> {
    let codecs = VideoCodec::ALL.map(|value| Choice {
        value,
        title: value.label().into(),
    });
    vec![
        row(
            MONITOR_GLYPH,
            "Monitor",
            "Recorded while none of your games are running.",
            None,
            choice(
                "Monitor",
                monitor_choices(&settings.monitors, form.monitor),
                form.monitor,
                Edit::Monitor,
                context,
            ),
        ),
        row(
            RESOLUTION_GLYPH,
            Field::Resolution.label(),
            "Lower resolutions make smaller files.",
            settings.problem(Field::Resolution),
            choice(
                Field::Resolution.label(),
                resolution_choices(form.resolution),
                form.resolution,
                Edit::Resolution,
                context,
            ),
        ),
        row(
            FRAME_RATE_GLYPH,
            Field::FrameRate.label(),
            "",
            settings.problem(Field::FrameRate),
            number(
                Field::FrameRate.label(),
                &form.frame_rate,
                "fps",
                Edit::FrameRate,
                context,
            ),
        ),
        row(
            BITRATE_GLYPH,
            Field::Bitrate.label(),
            "Higher looks better and makes bigger files. 20 000 kbps suits 1440p at 60 fps.",
            settings.problem(Field::Bitrate),
            number(
                Field::Bitrate.label(),
                &form.bitrate,
                "kbps",
                Edit::Bitrate,
                context,
            ),
        ),
        row(
            CODEC_GLYPH,
            "Codec",
            codec_hint(form.codec),
            None,
            choice("Codec", codecs.into(), form.codec, Edit::Codec, context),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_saved_resolution_stays_selectable() {
        assert_eq!(resolution_choices(Some(1080)).len(), 3);
        let choices = resolution_choices(Some(1440));
        assert_eq!(choices.last().unwrap().title, "1440p");
    }
}
