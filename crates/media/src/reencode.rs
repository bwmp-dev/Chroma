//! Makes a new video track from parts of clips that can't be copied as they are.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use anyhow::{Context, Result, ensure};

use crate::mp4::{Media, SourceTrack};

#[cfg_attr(windows, path = "windows/reencode.rs")]
#[cfg_attr(target_os = "linux", path = "linux/reencode.rs")]
mod backend;

static NEXT: AtomicU32 = AtomicU32::new(0);

/// Frames of a clip, from the one at `start` up to `end`, in seconds.
pub(crate) struct Part<'a> {
    pub path: &'a Path,
    pub start: f64,
    pub end: f64,
}

pub(crate) struct Format {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate: u32,
}

/// Bits spent on each second of a track.
pub(crate) fn bitrate(track: &SourceTrack) -> f64 {
    let bytes: u64 = track.samples.iter().map(|s| u64::from(s.size)).sum();
    bytes as f64 * 8.0 / track.duration_seconds().max(0.001)
}

pub(crate) fn fps(track: &SourceTrack) -> f64 {
    track.samples.len() as f64 / track.duration_seconds().max(0.001)
}

impl Format {
    /// Enough bits that H.264 looks like the tracks it is made from, at the size of the largest.
    pub fn matching(tracks: &[&SourceTrack]) -> Result<Self> {
        let (mut width, mut height) = (0, 0);
        let (mut rate, mut bits) = (1.0f64, 0.0f64);
        for track in tracks {
            let Media::Video {
                width: w,
                height: h,
            } = track.media
            else {
                continue;
            };
            if u64::from(w) * u64::from(h) > u64::from(width) * u64::from(height) {
                (width, height) = (w, h);
            }
            rate = rate.max(fps(track));
            let efficiency = match track.codec().as_str() {
                "avc1" | "avc3" => 1.3,
                _ => 2.0,
            };
            bits = bits.max(bitrate(track) * efficiency);
        }
        ensure!(width > 1 && height > 1, "the video has no size");
        let (width, height) = (width & !1, height & !1);
        let least = f64::from(width) * f64::from(height) * rate * 0.08;
        Ok(Self {
            width,
            height,
            fps: rate.round() as u32,
            bitrate: bits.max(least).clamp(500_000.0, 150_000_000.0) as u32,
        })
    }
}

/// The size with the shape of `source` that fits in `target`.
#[cfg(any(windows, test))]
fn fitted(source: (u32, u32), target: (u32, u32)) -> (u32, u32) {
    let (sw, sh) = (u64::from(source.0.max(1)), u64::from(source.1.max(1)));
    let (tw, th) = (u64::from(target.0), u64::from(target.1));
    let even = |value: u64, most: u32| (((value + 1) & !1) as u32).clamp(2, most);
    if sw * th > sh * tw {
        (target.0, even(sh * tw / sw, target.1))
    } else {
        (even(sw * th / sh, target.0), target.1)
    }
}

/// An unfinished file, deleted when dropped.
pub(crate) struct Partial(PathBuf);

impl Partial {
    pub fn beside(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let mut name = path.as_os_str().to_owned();
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        name.push(format!(".{}.{number}.video.part", std::process::id()));
        Ok(Self(name.into()))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Partial {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Writes the parts one after another as an MP4 file with only video. Reports progress from 0 to
/// 1, and stops if that fails.
pub(crate) fn encode(
    parts: &[Part],
    format: &Format,
    destination: &Path,
    progress: &mut dyn FnMut(f32) -> Result<()>,
) -> Result<()> {
    backend::encode(parts, format, destination, progress)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_shapes_fit_inside_without_stretching() {
        assert_eq!(fitted((1280, 720), (1920, 1080)), (1920, 1080));
        assert_eq!(fitted((3440, 1440), (1920, 1080)), (1920, 804));
        assert_eq!(fitted((1080, 1920), (1920, 1080)), (608, 1080));
        assert_eq!(fitted((4000, 10), (1920, 1080)), (1920, 4));
    }
}
