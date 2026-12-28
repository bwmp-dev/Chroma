use anyhow::{Result, ensure};
use windows::Win32::Media::Audio::{PlaySoundW, SND_MEMORY, SND_NODEFAULT};
use windows::core::PCWSTR;

static SAVED: &[u8] = include_bytes!("../../../assets/saved.wav");

/// Plays the sound for a saved clip until its end.
pub fn play() -> Result<()> {
    let played = unsafe {
        PlaySoundW(
            PCWSTR(SAVED.as_ptr().cast()),
            None,
            SND_MEMORY | SND_NODEFAULT,
        )
    };
    ensure!(played.as_bool(), "no sound could be played");
    Ok(())
}
