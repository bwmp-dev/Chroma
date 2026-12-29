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
