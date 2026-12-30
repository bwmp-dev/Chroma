use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use gst::prelude::*;
use gstreamer as gst;
use gstreamer_app::AppSink;
use gstreamer_video::{VideoFrameExt, VideoFrameRef, VideoInfo};

use crate::linux::{PipelineGuard, check_bus, initialize};

pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

pub(crate) fn sample_frame(sample: &gst::Sample) -> Result<Frame> {
    let caps = sample.caps().context("decoded frame has no format")?;
    let info = VideoInfo::from_caps(caps)?;
    let buffer = sample.buffer().context("decoded frame has no buffer")?;
    let mapped = VideoFrameRef::from_buffer_ref_readable(buffer, &info)?;
    let data = mapped.plane_data(0)?;
    let stride = usize::try_from(mapped.plane_stride()[0])?;
    let row = info.width() as usize * 4;
    let mut bgra = Vec::with_capacity(row * info.height() as usize);
    for y in 0..info.height() as usize {
        bgra.extend_from_slice(
            data.get(y * stride..y * stride + row)
                .context("decoded frame is truncated")?,
        );
    }
    Ok(Frame {
        width: info.width(),
        height: info.height(),
        bgra,
    })
}

pub(crate) struct Decoder {
    pub pipeline: PipelineGuard,
    pub sink: AppSink,
}

impl Decoder {
    pub fn open(
        path: &Path,
        max_width: u32,
        playback: bool,
        audio_track: Option<u32>,
    ) -> Result<Self> {
        initialize()?;
        let info = crate::trim::probe(path)?;
        let width = if max_width == 0 {
            info.width
        } else {
            info.width.min(max_width)
        }
        .max(1);
        let height = (u64::from(info.height) * u64::from(width) / u64::from(info.width.max(1)))
            .max(1) as i32;
        let sink = AppSink::builder()
            .caps(
                &gst::Caps::builder("video/x-raw")
                    .field("format", "BGRA")
                    .field("width", width as i32)
                    .field("height", height)
                    .build(),
            )
            .sync(playback)
            .max_buffers(2)
            .build();
        let convert = gst::ElementFactory::make("videoconvert").build()?;
        let scale = gst::ElementFactory::make("videoscale").build()?;
        let video = gst::Bin::new();
        video.add_many([&convert, &scale, sink.upcast_ref()])?;
        gst::Element::link_many([&convert, &scale, sink.upcast_ref()])?;
        video.add_pad(&gst::GhostPad::with_target(
            &convert
                .static_pad("sink")
                .context("converter has no sink")?,
        )?)?;
        let uri = gst::glib::filename_to_uri(std::fs::canonicalize(path)?, None)?;
        let pipeline = gst::ElementFactory::make("playbin")
            .property("uri", uri.as_str())
            .property("video-sink", &video)
            .build()?;
        let pipeline = PipelineGuard(pipeline);
        if !playback || audio_track.is_none() {
            pipeline
                .0
                .set_property("audio-sink", gst::ElementFactory::make("fakesink").build()?);
        }
        pipeline.0.set_property("mute", audio_track.is_none());
        if let Some(track) = audio_track {
            let audio = info
                .audio_indices
                .iter()
                .position(|&index| index == track)
                .context("selected audio track is missing")?;
            pipeline.0.set_property("current-audio", audio as i32);
        }
        pipeline.0.set_state(gst::State::Paused)?;
        let (result, _, _) = pipeline.0.state(gst::ClockTime::from_seconds(10));
        check_bus(&pipeline.0)?;
        result.context("opening media decoder")?;
        Ok(Self { pipeline, sink })
    }

    pub fn seek(&self, seconds: f64) -> Result<()> {
        if !seconds.is_finite() {
            bail!("invalid playback position");
        }
        self.pipeline.0.seek_simple(
            gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE,
            gst::ClockTime::from_nseconds((seconds.max(0.0) * 1e9) as u64),
        )?;
        Ok(())
    }
}

pub fn frame_at(path: &Path, seconds: f64, max_width: u32) -> Result<Frame> {
    let decoder = Decoder::open(path, max_width, false, None)?;
    decoder.seek(seconds)?;
    let sample = decoder
        .sink
        .try_pull_preroll(gst::ClockTime::from_seconds(10));
    check_bus(&decoder.pipeline.0)?;
    sample_frame(&sample.context("the video has no frame at that position")?)
}

pub struct FrameReader {
    decoder: Decoder,
}

impl FrameReader {
    pub fn open(path: &Path, max_width: u32) -> Result<Self> {
        let decoder = Decoder::open(path, max_width, false, None)?;
        decoder.pipeline.0.set_state(gst::State::Playing)?;
        Ok(Self { decoder })
    }

    pub fn next(&mut self, mut keep: impl FnMut(f64) -> bool) -> Result<Option<(f64, Frame)>> {
        loop {
            let sample = self
                .decoder
                .sink
                .try_pull_sample(gst::ClockTime::from_seconds(10));
            check_bus(&self.decoder.pipeline.0)?;
            let Some(sample) = sample else {
                if self.decoder.sink.is_eos() {
                    return Ok(None);
                }
                return Err(anyhow!("timed out decoding a video frame"));
            };
            let time = sample
                .buffer()
                .and_then(|buffer| buffer.pts())
                .context("video frame has no timestamp")?
                .nseconds() as f64
                / 1e9;
            if keep(time) {
                return Ok(Some((time, sample_frame(&sample)?)));
            }
        }
    }

    pub fn rewind(&mut self) -> Result<()> {
        self.decoder.seek(0.0)
    }

    pub fn seek(&mut self, seconds: f64) -> Result<()> {
        self.decoder.seek(seconds)
    }
}
