//! Silent playback of a clip at the size of its thumbnail.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use media::frame::{Frame, FrameReader};

use crate::thumbnail;

/// How long the pointer rests before playback starts, so sweeping across the grid doesn't start
/// decoders.
pub const HOVER_DELAY: Duration = Duration::from_millis(300);
/// Previews don't need the full frame rate; fewer frames keep CPU use low.
const PREVIEW_FPS: f64 = 30.0;
/// The file stays open until playback stops, which would otherwise wait for a distant frame.
const LONGEST_WAIT: Duration = Duration::from_millis(50);

/// Decodes frames in real time, skipping ahead when decoding falls behind, and loops at the end.
/// `frame` gets the position as a fraction of `duration`, and returns whether to go on.
pub fn play(
    path: &Path,
    duration: f64,
    stop: &AtomicBool,
    mut frame: impl FnMut(f32, Frame) -> bool,
) {
    let Ok(mut reader) = FrameReader::open(path, thumbnail::WIDTH) else {
        return;
    };
    let stopped = || stop.load(Ordering::Relaxed);
    let mut loop_started = Instant::now();
    let mut next_due = 0.0f64;
    while !stopped() {
        let behind = loop_started.elapsed().as_secs_f64();
        match reader.next(|t| t >= next_due.max(behind - 0.05)) {
            Ok(Some((time, image))) => {
                next_due = time + 1.0 / PREVIEW_FPS;
                let due = loop_started + Duration::from_secs_f64(time.max(0.0));
                while let Some(wait) = due.checked_duration_since(Instant::now())
                    && !stopped()
                {
                    thread::sleep(wait.min(LONGEST_WAIT));
                }
                let progress = if duration > 0.0 {
                    (time / duration).clamp(0.0, 1.0) as f32
                } else {
                    0.0
                };
                if stopped() || !frame(progress, image) {
                    return;
                }
            }
            Ok(None) => {
                if reader.rewind().is_err() {
                    return;
                }
                loop_started = Instant::now();
                next_due = 0.0;
            }
            Err(_) => return,
        }
    }
}
