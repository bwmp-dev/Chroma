use std::sync::Arc;

use library::config::{Choice, device_choices};
use library::meter;
use protocol::{AudioLevels, AudioTarget, Request, Response};

use super::{Form, Settings};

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

pub fn read_levels(probe: &Probe) -> Levels {
    let input = probe.input.as_ref();
    let recorder = probe
        .recorder
        .then(|| match protocol::send(&Request::Status) {
            Ok(Response::Status(status)) => status.audio,
            _ => AudioLevels::default(),
        });
    Levels {
        input: input.and_then(|device| meter::peak(device.as_deref()).ok()),
        recorder: recorder.unwrap_or_default(),
    }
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

/// Discord is already part of everything that is played.
pub fn drop_double_discord(system_audio: bool, source: &AudioTarget, discord: &mut bool) {
    if system_audio && !source.allows_discord() {
        *discord = false;
    }
}

pub fn microphone_choices(
    fallback: &str,
    settings: &Settings,
    current: Option<&str>,
) -> Vec<Choice<Option<String>>> {
    device_choices(fallback, &settings.microphones, current)
}
