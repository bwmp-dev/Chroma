use std::collections::HashMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result};
use image::{DynamicImage, ImageFormat, RgbaImage};
use media::frame::Frame;

use crate::clips::Clip;

pub const WIDTH: u32 = 400;
/// More than a maximized window shows on a 4K screen with a screenful ready on either side. At
/// about 0.4 MB each when decoded, that keeps thumbnails under 250 MB.
pub const LIMIT: usize = 600;

pub struct Thumbnail {
    pub frame: Option<Frame>,
    pub duration: Option<f64>,
}

pub struct Cached<I> {
    modified: SystemTime,
    /// `None` for a file that can't be shown.
    pub image: Option<I>,
    pub duration: Option<f64>,
}

/// Thumbnails by path, each tied to the version of the file it was read from.
pub struct Cache<I>(HashMap<PathBuf, Cached<I>>);

impl<I> Default for Cache<I> {
    fn default() -> Self {
        Self(HashMap::new())
    }
}

impl<I> Cache<I> {
    pub fn count(&self) -> usize {
        self.0.len()
    }

    pub fn get(&self, clip: &Clip) -> Option<&Cached<I>> {
        self.0
            .get(&clip.path)
            .filter(|thumbnail| thumbnail.modified == clip.modified)
    }

    pub fn insert(&mut self, clip: &Clip, image: Option<I>, duration: Option<f64>) {
        self.0.insert(
            clip.path.clone(),
            Cached {
                modified: clip.modified,
                image,
                duration,
            },
        );
    }

    /// Forgets every thumbnail not in `clips`.
    pub fn keep<'a>(&mut self, clips: impl IntoIterator<Item = &'a Clip>) {
        let clips: HashMap<_, _> = clips
            .into_iter()
            .map(|clip| (clip.path.as_path(), clip.modified))
            .collect();
        self.0
            .retain(|path, thumbnail| clips.get(path.as_path()) == Some(&thumbnail.modified));
    }

    pub fn rename(&mut self, from: &Path, to: &Path) {
        if let Some(thumbnail) = self.0.remove(from) {
            self.0.insert(to.into(), thumbnail);
        }
    }

    /// The first of `clips` without a thumbnail.
    pub fn next<'a>(&self, clips: impl IntoIterator<Item = &'a Clip>) -> Option<&'a Clip> {
        clips.into_iter().find(|clip| self.get(clip).is_none())
    }
}

/// A photo scaled to fit a `width` square, or a video's first frame at most `width` pixels wide.
pub fn load(clip: &Clip, width: u32) -> Thumbnail {
    if clip.screenshot() {
        return Thumbnail {
            frame: photo_frame(&clip.path, width).ok(),
            duration: None,
        };
    }
    Thumbnail {
        frame: media::frame::frame_at(&clip.path, 0.0, width).ok(),
        duration: media::trim::probe(&clip.path)
            .ok()
            .map(|info| info.duration),
    }
}

fn photo_frame(path: &Path, width: u32) -> Result<Frame> {
    let image = DynamicImage::ImageRgba8(decode_photo(path)?).thumbnail(width, width);
    Ok(bgra_frame(image))
}

/// Decodes a photo, scaled down if a side is longer than `longest`. With its size in the file.
pub fn photo(path: &Path, longest: u32) -> Result<(Frame, (u32, u32))> {
    let image = decode_photo(path)?;
    let size = image.dimensions();
    let mut image = DynamicImage::ImageRgba8(image);
    if size.0.max(size.1) > longest {
        image = image.thumbnail(longest, longest);
    }
    Ok((bgra_frame(image), size))
}

fn bgra_frame(image: DynamicImage) -> Frame {
    let image = image.into_rgba8();
    let (width, height) = image.dimensions();
    let mut bgra = image.into_raw();
    swap_red_blue(&mut bgra);
    Frame {
        width,
        height,
        bgra,
    }
}

pub fn decode_photo(path: &Path) -> Result<RgbaImage> {
    let mut reader = image::ImageReader::open(path)?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(256 * 1024 * 1024);
    limits.max_image_width = Some(32768);
    limits.max_image_height = Some(32768);
    reader.limits(limits);
    Ok(reader.decode()?.into_rgba8())
}

/// The first frame of a video, at most `width` pixels wide.
pub fn first_frame(path: &Path, width: u32) -> Result<RgbaImage> {
    rgba(&media::frame::frame_at(path, 0.0, width)?)
}

fn rgba(frame: &Frame) -> Result<RgbaImage> {
    let mut rgba = frame.bgra.clone();
    swap_red_blue(&mut rgba);
    RgbaImage::from_raw(frame.width, frame.height, rgba)
        .context("the frame's size doesn't match its pixels")
}

pub fn png(frame: &Frame) -> Result<Vec<u8>> {
    let image = rgba(frame)?;
    let mut data = Cursor::new(Vec::new());
    image.write_to(&mut data, ImageFormat::Png)?;
    Ok(data.into_inner())
}

fn swap_red_blue(pixels: &mut [u8]) {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::Duration;

    use media::frame::Frame;

    use super::*;
    use crate::clips::Clip;

    fn clip(path: PathBuf) -> Clip {
        Clip {
            name: path.file_name().unwrap().to_string_lossy().into_owned(),
            modified: SystemTime::UNIX_EPOCH,
            size: 0,
            path,
        }
    }

    /// A file as it was `minutes_ago`.
    fn version(name: &str, minutes_ago: u64) -> Clip {
        let modified = Duration::from_secs(60 * (1000 - minutes_ago));
        Clip {
            modified: SystemTime::UNIX_EPOCH + modified,
            ..clip(name.into())
        }
    }

    #[test]
    fn changed_file_is_loaded_again() {
        let mut cache = Cache::default();
        let old = version("a.png", 5);
        cache.insert(&old, Some(()), None);
        assert_eq!(cache.next([&old]), None);
        let new = version("a.png", 1);
        assert!(cache.get(&new).is_none());
        assert_eq!(cache.next([&new]), Some(&new));
    }

    #[test]
    fn removed_file_is_forgotten() {
        let mut cache = Cache::default();
        let (kept, removed) = (version("kept.png", 1), version("removed.png", 2));
        cache.insert(&kept, Some(()), None);
        cache.insert(&removed, Some(()), None);
        cache.keep([&kept]);
        assert!(cache.get(&kept).is_some());
        assert!(cache.get(&removed).is_none());
    }

    #[test]
    fn next_is_newest_missing() {
        let mut cache = Cache::default();
        let clips = [
            version("a.png", 1),
            version("b.png", 2),
            version("c.png", 3),
        ];
        cache.insert(&clips[0], Some(()), None);
        assert_eq!(cache.next(&clips), Some(&clips[1]));
        // An unreadable file is not tried again.
        cache.insert(&clips[1], None, None);
        assert_eq!(cache.next(&clips), Some(&clips[2]));
    }

    #[test]
    fn photo_thumbnail_keeps_aspect_and_bgra_order() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("red.png");
        image::RgbaImage::from_pixel(800, 400, image::Rgba([255, 0, 0, 255]))
            .save(&path)
            .unwrap();
        let thumbnail = load(&clip(path), 400);
        let frame = thumbnail.frame.unwrap();
        assert_eq!((frame.width, frame.height), (400, 200));
        assert_eq!(frame.bgra[..4], [0, 0, 255, 255]);
        assert_eq!(thumbnail.duration, None);
    }

    #[test]
    fn unreadable_file_has_no_frame() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("bad.png");
        fs::write(&path, "not a picture").unwrap();
        assert!(load(&clip(path), 400).frame.is_none());
    }

    #[test]
    fn png_round_trips_colors() {
        let frame = Frame {
            width: 1,
            height: 1,
            bgra: vec![1, 2, 3, 255],
        };
        let decoded = image::load_from_memory(&png(&frame).unwrap())
            .unwrap()
            .into_rgba8();
        assert_eq!(decoded.into_raw(), [3, 2, 1, 255]);
    }
}
