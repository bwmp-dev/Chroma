use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result};

use super::{AUDIO_BITRATE, plan};
use crate::linux::ffmpeg;

pub(super) fn encode(
    source: &Path,
    destination: &Path,
    start: f64,
    end: f64,
    video_bitrate: f64,
    audio_track: Option<u32>,
    progress: &mut dyn FnMut(f32) -> Result<()>,
) -> Result<()> {
    let info = crate::trim::probe(source)?;
    let plan = plan(info.width, info.height, 60, video_bitrate);
    let temporary = destination.with_extension("mp4.part");
    let mut command = Command::new("ffmpeg");
    command
        .args(["-nostdin", "-v", "error", "-y", "-ss", &start.to_string()])
        .arg("-i")
        .arg(source)
        .args(["-t", &(end - start).to_string(), "-map", "0:v:0"]);
    match audio_track {
        Some(track) => {
            command.args([
                "-map",
                &format!("0:{track}"),
                "-c:a",
                "aac",
                "-b:a",
                &AUDIO_BITRATE.to_string(),
            ]);
        }
        None => {
            command.arg("-an");
        }
    }
    command
        .args([
            "-vf",
            &format!("scale={}:{},fps={}", plan.width, plan.height, plan.fps),
            "-c:v",
            "libx264",
            "-preset",
            "fast",
            "-pix_fmt",
            "yuv420p",
            "-b:v",
            &(video_bitrate as u64).to_string(),
            "-movflags",
            "+faststart",
            "-progress",
            "pipe:1",
            "-f",
            "mp4",
        ])
        .arg(&temporary);
    let encoded = ffmpeg(command, end - start, progress);
    if encoded.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    encoded?;
    std::fs::rename(&temporary, destination).context("finishing exported clip")?;
    Ok(())
}
