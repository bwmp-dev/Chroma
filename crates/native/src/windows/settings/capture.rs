use library::config::{Choice, Field, codec_hint, monitor_choices};
use protocol::VideoCodec;
use windows_reactor::*;

use super::super::shell::Shell;
use super::rows::{choice, number, row};
use super::{Edit, Form, Settings};
use crate::shared::settings::capture::*;

const MONITOR_GLYPH: &str = "\u{E7F4}";
const RESOLUTION_GLYPH: &str = "\u{E9A6}";
const FRAME_RATE_GLYPH: &str = "\u{EC4A}";
const BITRATE_GLYPH: &str = "\u{E9F5}";
const CODEC_GLYPH: &str = "\u{E714}";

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
