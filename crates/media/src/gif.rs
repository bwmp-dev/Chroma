//! Animated GIFs of short parts of clips.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

use anyhow::{Context, Result, ensure};
use gif::{DisposalMethod, Encoder, Frame, Repeat};

use crate::frame::FrameReader;
use crate::reencode::Partial;

/// The longest part of a clip to make a GIF of, in seconds. Longer ones get far too large.
pub const MAX_SECONDS: f64 = 60.0;
const WIDTH: u32 = 480;
const FPS: f64 = 15.0;
/// How much a color must change before its pixel is stored again.
const NOTICEABLE: u8 = 6;

/// Pixels that look the same as before become transparent, which makes the file smaller.
fn changes(shown: &mut [u8], pixels: &[u8]) -> Vec<u8> {
    let mut changed = pixels.to_vec();
    let rows = shown.as_chunks_mut::<4>().0.iter_mut();
    for (old, new) in rows.zip(changed.as_chunks_mut::<4>().0) {
        if old[3] != 0 && (0..3).all(|i| old[i].abs_diff(new[i]) <= NOTICEABLE) {
            *new = [0; 4];
        } else {
            *old = *new;
        }
    }
    changed
}

/// Writes `[start, end)` seconds of `source` as a GIF that repeats forever, and returns its size
/// in bytes. Reports progress from 0 to 1, and stops if that fails. An error leaves no file.
pub fn export(
    source: &Path,
    destination: &Path,
    start: f64,
    end: f64,
    mut progress: impl FnMut(f32) -> Result<()>,
) -> Result<u64> {
    ensure!(end > start, "the end must be after the start");
    // Clips are often a few frames longer than the replay length.
    ensure!(
        end - start < MAX_SECONDS + 1.0,
        "a GIF can be up to {MAX_SECONDS} seconds long; trim the clip first"
    );
    let partial = Partial::beside(destination)?;
    let mut reader = FrameReader::open(source, WIDTH)?;
    reader.seek(start)?;
    let mut next = start;
    let mut read = |reader: &mut FrameReader| -> Result<Option<(f64, crate::frame::Frame)>> {
        let due = next;
        let frame = reader.next(|time| time >= due - 0.002 || time >= end)?;
        let frame = frame.filter(|(time, _)| *time < end);
        if let Some((time, _)) = &frame {
            while next <= *time + 0.002 {
                next += 1.0 / FPS;
            }
        }
        Ok(frame)
    };
    let mut current = read(&mut reader)?.context("there are no frames in this part of the clip")?;
    let (width, height) = (
        u16::try_from(current.1.width)?,
        u16::try_from(current.1.height)?,
    );
    let file = File::create_new(partial.path())
        .with_context(|| format!("creating {}", destination.display()))?;
    let mut encoder = Encoder::new(BufWriter::new(file), width, height, &[])?;
    encoder.set_repeat(Repeat::Infinite)?;
    let mut shown = vec![0; current.1.bgra.len()];
    let mut elapsed = 0;
    loop {
        let following = read(&mut reader)?;
        let until = following.as_ref().map_or(end, |(time, _)| *time);
        let (time, frame) = current;
        let mut pixels = frame.bgra;
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        let mut pixels = changes(&mut shown, &pixels);
        let mut picture = Frame::from_rgba_speed(width, height, &mut pixels, 10);
        // Times are rounded from the start, so that the delays add up.
        let shown_until = ((until - start) * 100.0).round() as u32;
        picture.delay = shown_until
            .saturating_sub(elapsed)
            .clamp(2, u32::from(u16::MAX)) as u16;
        elapsed += u32::from(picture.delay);
        picture.dispose = DisposalMethod::Keep;
        encoder.write_frame(&picture)?;
        progress(((time - start) / (end - start)) as f32)?;
        match following {
            Some(frame) => current = frame,
            None => break,
        }
    }
    let mut file = encoder.into_inner()?;
    file.flush()?;
    drop(file);
    let size = std::fs::metadata(partial.path())?.len();
    std::fs::rename(partial.path(), destination).context("finishing the GIF")?;
    progress(1.0)?;
    Ok(size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_noticeable_changes_are_stored() {
        let mut shown = vec![0; 8];
        let first = [10, 20, 30, 255, 0, 0, 0, 255];
        assert_eq!(changes(&mut shown, &first), first);
        let slightly = [16, 20, 30, 255, 0, 7, 0, 255];
        assert_eq!(changes(&mut shown, &slightly), [0, 0, 0, 0, 0, 7, 0, 255]);
        // Slow fades add up to a change.
        let more = [17, 20, 30, 255, 0, 7, 0, 255];
        assert_eq!(changes(&mut shown, &more), [17, 20, 30, 255, 0, 0, 0, 0]);
    }
}
