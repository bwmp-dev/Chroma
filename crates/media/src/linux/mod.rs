use std::io::{BufRead, BufReader, Read};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::thread;

use anyhow::{Context, Result, anyhow, bail};
use gst::prelude::*;
use gstreamer as gst;

pub fn initialize() -> Result<()> {
    static STARTED: OnceLock<Result<(), String>> = OnceLock::new();
    STARTED
        .get_or_init(|| gst::init().map_err(|error| error.to_string()))
        .as_ref()
        .map_err(|error| anyhow!("starting GStreamer: {error}"))
        .copied()
}

pub struct PipelineGuard(pub gst::Element);

impl Drop for PipelineGuard {
    fn drop(&mut self) {
        let _ = self.0.set_state(gst::State::Null);
    }
}

pub fn check_bus(element: &gst::Element) -> Result<()> {
    if let Some(bus) = element.bus()
        && let Some(message) = bus.pop_filtered(&[gst::MessageType::Error])
        && let gst::MessageView::Error(error) = message.view()
    {
        return Err(anyhow!(
            "{}: {}",
            error.src().map_or_else(|| "media".into(), |src| src.name()),
            error.error()
        ));
    }
    Ok(())
}

/// Runs FFmpeg, which must have been told to write its progress to stdout, for this many seconds of
/// video.
pub(crate) fn ffmpeg(
    mut command: Command,
    seconds: f64,
    progress: &mut dyn FnMut(f32) -> Result<()>,
) -> Result<()> {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("starting FFmpeg; install ffmpeg to encode clips")?;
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
                progress((time / 1e6 / seconds).clamp(0.0, 1.0) as f32)?;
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
        .map_err(|_| anyhow!("FFmpeg error reader stopped"))??;
    read?;
    if !status.success() {
        bail!("FFmpeg failed: {}", error.trim());
    }
    Ok(())
}
