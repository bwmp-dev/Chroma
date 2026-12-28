//! Re-encodes a clip (or part of it) to fit a file size limit, e.g. Discord's upload cap.

use std::path::Path;

use anyhow::{Result, bail};
#[cfg_attr(windows, path = "windows/export.rs")]
#[cfg_attr(target_os = "linux", path = "linux/export.rs")]
mod backend;
use backend::encode;
#[cfg(windows)]
pub use backend::mix_audio;

const AUDIO_BITRATE: u32 = 96_000;
/// Share of the size limit given to audio and video payload; the rest covers MP4 overhead and
/// encoder overshoot.
const PAYLOAD_SHARE: f64 = 0.92;
const MIN_VIDEO_BITRATE: f64 = 250_000.0;

/// Size and frame rate chosen for a bitrate, never above the source.
#[derive(Debug, PartialEq, Eq)]
struct Plan {
    width: u32,
    height: u32,
    fps: u32,
}

/// Lower bitrates get fewer pixels and frames so what's left still looks clean.
fn plan(source_width: u32, source_height: u32, source_fps: u32, video_bitrate: f64) -> Plan {
    let target_height: u32 = match video_bitrate {
        b if b >= 6_000_000.0 => 1080,
        b if b >= 3_000_000.0 => 720,
        b if b >= 1_500_000.0 => 540,
        b if b >= 800_000.0 => 480,
        _ => 360,
    };
    let height = target_height.min(source_height) & !1;
    let width = ((source_width as u64 * height as u64 / source_height.max(1) as u64) as u32) & !1;
    let fps = if video_bitrate < 4_000_000.0 {
        source_fps.min(30)
    } else {
        source_fps.min(60)
    };
    Plan {
        width,
        height,
        fps: fps.max(1),
    }
}

/// Writes `[start, end)` of `source` to `destination`, aiming to stay under `max_bytes`, with the
/// the audio track at `audio_track` (see [`crate::trim::ClipInfo::audio_indices`]) or none.
/// Reports progress from 0 to 1, and stops if that fails. Returns the size written. Nothing is left
/// at `destination` after an error.
pub fn export(
    source: &Path,
    destination: &Path,
    start: f64,
    end: f64,
    max_bytes: u64,
    audio_track: Option<u32>,
    mut progress: impl FnMut(f32) -> Result<()>,
) -> Result<u64> {
    if end <= start {
        bail!("the end must be after the start");
    }
    // Hardware encoders can overshoot their target; try again with a smaller budget if so.
    let mut budget = max_bytes as f64 * PAYLOAD_SHARE;
    for attempt in 0..3 {
        let audio_bits = AUDIO_BITRATE as f64;
        let video_bitrate = (budget * 8.0 / (end - start) - audio_bits).max(MIN_VIDEO_BITRATE);
        let encoded = encode(
            source,
            destination,
            start,
            end,
            video_bitrate,
            audio_track,
            &mut |p| progress((attempt as f32 + p) / (attempt as f32 + 1.0)),
        );
        if encoded.is_err() {
            let _ = std::fs::remove_file(destination);
        }
        encoded?;
        let written = std::fs::metadata(destination)?.len();
        if written <= max_bytes {
            progress(1.0)?;
            return Ok(written);
        }
        budget *= max_bytes as f64 / written as f64 * 0.95;
    }
    let _ = std::fs::remove_file(destination);
    bail!(
        "this clip is too long to fit in {} MB; trim it shorter first",
        max_bytes / 1_000_000
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn low_bitrates_get_smaller_frames_and_fewer_fps() {
        assert_eq!(
            plan(2560, 1440, 60, 8_000_000.0),
            Plan {
                width: 1920,
                height: 1080,
                fps: 60
            }
        );
        assert_eq!(
            plan(2560, 1440, 60, 2_000_000.0),
            Plan {
                width: 960,
                height: 540,
                fps: 30
            }
        );
        assert_eq!(
            plan(1280, 720, 30, 9_000_000.0),
            Plan {
                width: 1280,
                height: 720,
                fps: 30
            }
        );
        assert_eq!(
            plan(1920, 1080, 60, 300_000.0),
            Plan {
                width: 640,
                height: 360,
                fps: 30
            }
        );
    }
}
