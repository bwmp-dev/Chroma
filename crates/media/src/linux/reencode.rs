use std::path::Path;
use std::process::Command;

use anyhow::Result;

use super::{Format, Part};
use crate::linux::ffmpeg;

pub(super) fn encode(
    parts: &[Part],
    format: &Format,
    destination: &Path,
    progress: &mut dyn FnMut(f32) -> Result<()>,
) -> Result<()> {
    let mut command = Command::new("ffmpeg");
    command.args(["-nostdin", "-v", "error", "-y"]);
    let mut filter = String::new();
    for (index, part) in parts.iter().enumerate() {
        // Slightly early, so that rounding doesn't lose the first frame.
        let start = (part.start - 0.002).max(0.0);
        let length = part.end - 0.002 - start;
        command
            .args(["-ss", &start.to_string(), "-t", &length.to_string(), "-i"])
            .arg(part.path);
        let (width, height) = (format.width, format.height);
        filter.push_str(&format!(
            "[{index}:v:0]scale={width}:{height}:force_original_aspect_ratio=decrease,\
             pad={width}:{height}:(ow-iw)/2:(oh-ih)/2,setsar=1,setpts=PTS-STARTPTS[v{index}];"
        ));
    }
    for index in 0..parts.len() {
        filter.push_str(&format!("[v{index}]"));
    }
    filter.push_str(&format!("concat=n={}:v=1:a=0[out]", parts.len()));
    command
        .args(["-filter_complex", &filter, "-map", "[out]", "-an"])
        .args(["-c:v", "libx264", "-preset", "veryfast", "-crf", "16"])
        .args(["-pix_fmt", "yuv420p", "-bf", "0"])
        .args(["-g", &format.fps.to_string()])
        .args(["-maxrate", &format.bitrate.to_string()])
        .args(["-bufsize", &(u64::from(format.bitrate) * 2).to_string()])
        .args(["-video_track_timescale", "90000", "-f", "mp4"])
        .args(["-progress", "pipe:1"])
        .arg(destination);
    let total: f64 = parts.iter().map(|part| part.end - part.start).sum();
    ffmpeg(command, total, progress)
}
