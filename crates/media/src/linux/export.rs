use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;

use anyhow::{Context, Result, bail};

use super::{AUDIO_BITRATE, plan};

pub(super) fn encode(
    source: &Path,
    destination: &Path,
    start: f64,
    end: f64,
    video_bitrate: f64,
    audio_track: Option<u32>,
    progress: &mut impl FnMut(f32) -> Result<()>,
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
        .arg(&temporary)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .context("starting FFmpeg; install ffmpeg for Discord exports")?;
    let mut stderr = child.stderr.take().context("FFmpeg has no error stream")?;
    let errors = thread::spawn(move || {
        let mut text = String::new();
        stderr.read_to_string(&mut text).map(|_| text)
    });
    let output = child
        .stdout
        .take()
        .context("FFmpeg has no progress stream")?;
    let read = (|| -> Result<()> {
        for line in BufReader::new(output).lines() {
            let line = line?;
            if let Some(time) = line
                .strip_prefix("out_time_us=")
                .and_then(|time| time.parse::<f64>().ok())
            {
                progress((time / 1e6 / (end - start)).clamp(0.0, 1.0) as f32)?;
            }
        }
        Ok(())
    })();
    if read.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    let error = errors
        .join()
        .map_err(|_| anyhow::anyhow!("FFmpeg error reader stopped"))??;
    if !status.success() || read.is_err() {
        let _ = std::fs::remove_file(&temporary);
        read?;
        bail!("FFmpeg export failed: {}", error.trim());
    }
    std::fs::rename(&temporary, destination).context("finishing exported clip")?;
    Ok(())
}
