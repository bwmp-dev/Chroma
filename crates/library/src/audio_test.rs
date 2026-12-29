//! A short recording of the current mix, for checking the audio settings.

use protocol::{Request, Response};

pub fn record() -> Result<Vec<i16>, String> {
    match protocol::send(&Request::TestAudio) {
        Ok(Response::AudioSample(samples)) if samples.len() == protocol::AUDIO_TEST_SAMPLES => {
            Ok(samples)
        }
        Ok(Response::Error(e)) => Err(e),
        _ => Err("Start or update the recorder to test audio.".into()),
    }
}

pub fn is_silent(samples: &[i16]) -> bool {
    samples.iter().all(|sample| sample.unsigned_abs() <= 8)
}

/// Plays recorded samples and waits until they end. Returns whether it worked.
#[cfg(windows)]
pub fn play(samples: &[i16]) -> bool {
    use windows::{
        Win32::Media::Audio::{PlaySoundW, SND_MEMORY, SND_NODEFAULT, SND_SYNC},
        core::PCWSTR,
    };
    let size = samples.len() as u32 * 2;
    let rate = protocol::AUDIO_TEST_RATE as u32;
    // SND_MEMORY needs an aligned RIFF buffer that lives until synchronous playback returns.
    let mut wav = Vec::with_capacity(samples.len() + 22);
    for word in [
        u32::from_le_bytes(*b"RIFF"),
        36 + size,
        u32::from_le_bytes(*b"WAVE"),
        u32::from_le_bytes(*b"fmt "),
        16,
        0x00010001, // PCM, one channel
        rate,
        rate * 2,
        0x00100002, // Two-byte frames, 16 bits per sample
        u32::from_le_bytes(*b"data"),
        size,
    ] {
        wav.extend([word as u16, (word >> 16) as u16]);
    }
    wav.extend(samples.iter().map(|s| *s as u16));
    unsafe {
        PlaySoundW(
            PCWSTR(wav.as_ptr()),
            None,
            SND_MEMORY | SND_NODEFAULT | SND_SYNC,
        )
        .as_bool()
    }
}

/// Plays recorded samples and waits until they end. Returns whether it worked.
#[cfg(target_os = "linux")]
pub fn play(samples: &[i16]) -> bool {
    play_samples(samples).is_ok()
}

#[cfg(target_os = "linux")]
fn play_samples(samples: &[i16]) -> anyhow::Result<()> {
    use anyhow::Context;
    use gst::prelude::*;
    use gstreamer as gst;

    media::linux::initialize()?;
    let caps = gst::Caps::builder("audio/x-raw")
        .field("format", "S16LE")
        .field("layout", "interleaved")
        .field("rate", protocol::AUDIO_TEST_RATE as i32)
        .field("channels", 1)
        .build();
    let source = gstreamer_app::AppSrc::builder()
        .caps(&caps)
        .format(gst::Format::Time)
        .build();
    let pipeline = gst::Pipeline::new();
    let sink = gst::parse::bin_from_description("audioconvert ! audioresample ! pulsesink", true)?;
    pipeline.add_many([source.upcast_ref::<gst::Element>(), sink.upcast_ref()])?;
    source.link(&sink)?;
    let pipeline = media::linux::PipelineGuard(pipeline.upcast());
    let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
    source.push_buffer(gst::Buffer::from_slice(bytes))?;
    source.end_of_stream()?;
    pipeline.0.set_state(gst::State::Playing)?;
    let length = samples.len() as u64 / protocol::AUDIO_TEST_RATE as u64;
    let message = pipeline
        .0
        .bus()
        .context("the sound pipeline has no bus")?
        .timed_pop_filtered(
            gst::ClockTime::from_seconds(length + 5),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        )
        .context("the sound didn't finish")?;
    if let gst::MessageView::Error(error) = message.view() {
        anyhow::bail!("{}", error.error());
    }
    Ok(())
}
