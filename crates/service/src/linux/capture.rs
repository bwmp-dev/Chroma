use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use bytes::Bytes;
use gst::prelude::*;
use gstreamer as gst;
use gstreamer_app::{AppSink, AppSinkCallbacks};
use media::bitstream::{Codec, Parser};
use media::linux::{PipelineGuard, check_bus, initialize};
use protocol::{Config, Quality, SourceChoice};

use crate::buffer::{Packet, ReplayBuffer, VideoFormat};
use crate::linux::portal;
use crate::util::{log, now_hns};
use crate::{devices, target};

#[derive(Clone, Default)]
pub struct Live {
    pub source: String,
    pub encoder: Option<protocol::EncoderInfo>,
    pub game: Option<String>,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

pub struct Pipeline {
    pub buffer: Arc<Mutex<ReplayBuffer>>,
    pub live: Arc<Mutex<Live>>,
    pub error: Arc<Mutex<Option<String>>>,
    pub threads: Vec<JoinHandle<()>>,
    stop: Arc<AtomicBool>,
}

impl Pipeline {
    pub fn start(config: &Config, choice: Arc<Mutex<SourceChoice>>) -> Result<Self> {
        crate::linux::validate(config)?;
        initialize()?;
        let buffer = Arc::new(Mutex::new(ReplayBuffer::new(config.replay_seconds)));
        let live = Arc::new(Mutex::new(Live::default()));
        let error = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let (ready, receiver) = mpsc::channel();
        let worker = {
            let (buffer, live, error, stop, config) = (
                buffer.clone(),
                live.clone(),
                error.clone(),
                stop.clone(),
                config.clone(),
            );
            thread::Builder::new()
                .name("recording".into())
                .spawn(move || {
                    let result = run(&config, choice, buffer, live, &stop, ready);
                    if let Err(failure) = result {
                        let message = format!("recording stopped: {failure:#}");
                        log(&message);
                        *error.lock().unwrap() = Some(message);
                    }
                })?
        };
        if let Err(error) = receiver
            .recv()
            .context("recording worker stopped during startup")?
        {
            let _ = worker.join();
            bail!("{error}");
        }
        Ok(Self {
            buffer,
            live,
            error,
            stop,
            threads: vec![worker],
        })
    }

    pub fn stop(self) {
        self.stop.store(true, Ordering::Relaxed);
        for worker in self.threads {
            let _ = worker.join();
        }
    }
}

pub fn encoder_names(codec: Codec) -> &'static [&'static str] {
    match codec {
        Codec::H264 => &["nvh264enc", "vah264enc", "vah264lpenc", "x264enc"],
        Codec::Hevc => &["nvh265enc", "vah265enc", "vah265lpenc"],
        Codec::Av1 => &["nvav1enc", "vaav1enc", "vaav1lpenc"],
    }
}

pub fn available_encoders(codec: Codec) -> Vec<&'static str> {
    encoder_names(codec)
        .iter()
        .copied()
        .filter(|name| gst::ElementFactory::find(name).is_some())
        .collect()
}

fn configure_encoder(name: &str, quality: Quality) -> Result<gst::Element> {
    let encoder = gst::ElementFactory::make(name).build()?;
    encoder.set_property("bitrate", quality.bitrate_kbps);
    if name == "x264enc" {
        encoder.set_property("key-int-max", quality.fps);
        encoder.set_property("bframes", 0u32);
        encoder.set_property_from_str("tune", "zerolatency");
        encoder.set_property_from_str("speed-preset", "ultrafast");
        return Ok(encoder);
    }
    if name.starts_with("nv") {
        encoder.set_property("gop-size", quality.fps as i32);
        if encoder.find_property("bframes").is_some() {
            encoder.set_property("bframes", 0u32);
        }
        if encoder.find_property("zerolatency").is_some() {
            encoder.set_property("zerolatency", true);
        }
    } else {
        encoder.set_property("key-int-max", quality.fps);
        if encoder.find_property("b-frames").is_some() {
            encoder.set_property("b-frames", 0u32);
        }
    }
    let property = if name.starts_with("nv") {
        "rc-mode"
    } else {
        "rate-control"
    };
    let spec = encoder
        .find_property(property)
        .context("encoder has no rate-control property")?;
    let modes = gst::glib::EnumClass::with_type(spec.value_type())
        .context("encoder rate control is not an enum")?;
    let cbr = modes
        .to_value_by_nick("cbr")
        .context("driver does not support constant-bitrate recording")?;
    encoder.set_property_from_value(property, &cbr);
    Ok(encoder)
}

fn timestamp(sample: &gst::Sample, base: i64) -> Result<i64> {
    let pts = sample
        .buffer()
        .and_then(|buffer| buffer.pts())
        .context("encoded packet has no timestamp")?;
    let segment = sample
        .segment()
        .and_then(|segment| segment.downcast_ref::<gst::ClockTime>())
        .context("encoded packet has no time segment")?;
    let running = segment
        .to_running_time(pts)
        .context("encoded packet is outside its segment")?;
    Ok(base + (running.nseconds() / 100) as i64)
}

fn video_sink(
    codec: Codec,
    quality: Quality,
    buffer: Arc<Mutex<ReplayBuffer>>,
    live: Arc<Mutex<Live>>,
    base: i64,
) -> AppSink {
    let mut parser = Parser::default();
    AppSink::builder()
        .sync(false)
        .max_buffers(8)
        .callbacks(
            AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    let result = (|| -> Result<()> {
                        let data = sample
                            .buffer()
                            .context("encoded video is empty")?
                            .map_readable()?;
                        let unit = parser.parse(codec, &data);
                        let pts = timestamp(&sample, base)?;
                        let caps = sample
                            .caps()
                            .and_then(|caps| caps.structure(0))
                            .context("encoder did not report its output format")?;
                        let width = caps.get::<i32>("width")? as u32;
                        let height = caps.get::<i32>("height")? as u32;
                        let mut buffer = buffer.lock().unwrap();
                        if let Some(codec) = unit.config {
                            buffer.set_format(VideoFormat {
                                width,
                                height,
                                fps: quality.fps,
                                codec,
                            });
                        }
                        if !unit.data.is_empty() && buffer.has_format() {
                            buffer.push_video(Packet {
                                pts,
                                data: Bytes::from(unit.data),
                                keyframe: unit.keyframe,
                            });
                        }
                        let mut live = live.lock().unwrap();
                        live.width = width;
                        live.height = height;
                        live.fps = quality.fps;
                        Ok(())
                    })();
                    result.map_err(|error| {
                        gst::element_error!(sink, gst::StreamError::Encode, ("{error:#}"));
                        gst::FlowError::Error
                    })?;
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        )
        .build()
}

fn add_audio_sink(
    pipeline: &gst::Pipeline,
    source: &gst::Element,
    index: usize,
    buffer: Arc<Mutex<ReplayBuffer>>,
    base: i64,
) -> Result<()> {
    let queue = gst::ElementFactory::make("queue").build()?;
    let convert = gst::ElementFactory::make("audioconvert").build()?;
    let resample = gst::ElementFactory::make("audioresample").build()?;
    let filter = gst::ElementFactory::make("capsfilter")
        .property(
            "caps",
            gst::Caps::builder("audio/x-raw")
                .field("rate", 48000i32)
                .field("channels", 2i32)
                .build(),
        )
        .build()?;
    let encoder = gst::ElementFactory::make("avenc_aac")
        .property("bitrate", crate::mux::AAC_BITRATE as i32)
        .build()?;
    let parse = gst::ElementFactory::make("aacparse").build()?;
    let sink = AppSink::builder()
        .sync(false)
        .caps(
            &gst::Caps::builder("audio/mpeg")
                .field("mpegversion", 4i32)
                .field("stream-format", "raw")
                .build(),
        )
        .callbacks(
            AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    let result = (|| -> Result<()> {
                        let pts = timestamp(&sample, base)?;
                        let bytes = sample
                            .buffer()
                            .context("encoded audio is empty")?
                            .map_readable()?;
                        buffer.lock().unwrap().push_audio(
                            index,
                            Packet {
                                pts,
                                data: Bytes::copy_from_slice(&bytes),
                                keyframe: true,
                            },
                        );
                        Ok(())
                    })();
                    result.map_err(|error| {
                        gst::element_error!(sink, gst::StreamError::Encode, ("{error:#}"));
                        gst::FlowError::Error
                    })?;
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        )
        .build();
    pipeline.add_many([
        &queue,
        &convert,
        &resample,
        &filter,
        &encoder,
        &parse,
        sink.upcast_ref(),
    ])?;
    gst::Element::link_many([
        source,
        &queue,
        &convert,
        &resample,
        &filter,
        &encoder,
        &parse,
        sink.upcast_ref(),
    ])?;
    Ok(())
}

fn audio(
    pipeline: &gst::Pipeline,
    config: &Config,
    buffer: Arc<Mutex<ReplayBuffer>>,
    base: i64,
) -> Result<()> {
    let mut sources = Vec::new();
    if config.capture_system_audio {
        sources.push((
            "Desktop audio",
            Some(devices::desktop_source()?),
            f64::from(config.system_volume),
        ));
    }
    if config.capture_mic {
        sources.push((
            "Microphone",
            config.mic_device.clone(),
            f64::from(config.mic_volume),
        ));
    }
    if sources.is_empty() {
        return Ok(());
    }
    let mixer = gst::ElementFactory::make("audiomixer").build()?;
    pipeline.add(&mixer)?;
    let mut names = vec!["Desktop + mic".to_owned()];
    if config.separate_audio_tracks {
        names.extend(sources.iter().map(|source| source.0.to_owned()));
    }
    buffer.lock().unwrap().set_audio_tracks(names);
    add_audio_sink(pipeline, &mixer, 0, buffer.clone(), base)?;
    for (index, (_, device, volume)) in sources.into_iter().enumerate() {
        let source = gst::ElementFactory::make("pulsesrc")
            .property("do-timestamp", true)
            .build()?;
        if let Some(device) = device {
            source.set_property("device", device);
        }
        add_audio_source(
            pipeline,
            &source,
            &mixer,
            volume,
            config.separate_audio_tracks.then_some(index + 1),
            buffer.clone(),
            base,
        )?;
    }
    Ok(())
}

fn add_audio_source(
    pipeline: &gst::Pipeline,
    source: &gst::Element,
    mixer: &gst::Element,
    volume: f64,
    track: Option<usize>,
    buffer: Arc<Mutex<ReplayBuffer>>,
    base: i64,
) -> Result<()> {
    let gain = gst::ElementFactory::make("volume")
        .property("volume", volume)
        .build()?;
    let convert = gst::ElementFactory::make("audioconvert").build()?;
    let resample = gst::ElementFactory::make("audioresample").build()?;
    let tee = gst::ElementFactory::make("tee").build()?;
    let queue = gst::ElementFactory::make("queue").build()?;
    pipeline.add_many([source, &gain, &convert, &resample, &tee, &queue])?;
    gst::Element::link_many([source, &gain, &convert, &resample, &tee, &queue, mixer])?;
    if let Some(track) = track {
        add_audio_sink(pipeline, &tee, track, buffer, base)?;
    }
    Ok(())
}

struct Build<'a> {
    config: &'a Config,
    source: &'a gst::Element,
    quality: Quality,
    buffer: Arc<Mutex<ReplayBuffer>>,
    live: Arc<Mutex<Live>>,
    size: Option<(u32, u32)>,
}

impl Build<'_> {
    fn start(&self, encoder: gst::Element) -> Result<PipelineGuard> {
        let guard = self.create(encoder)?;
        guard.0.set_state(gst::State::Playing)?;
        let (state, _, _) = guard.0.state(gst::ClockTime::from_seconds(10));
        check_bus(&guard.0)?;
        state.context("starting recording pipeline")?;
        Ok(guard)
    }

    fn create(&self, encoder: gst::Element) -> Result<PipelineGuard> {
        let (config, source, quality) = (self.config, self.source, self.quality);
        let (buffer, live) = (self.buffer.clone(), self.live.clone());
        let (width, height) = self.size.map_or((None, None), |(w, h)| (Some(w), Some(h)));
        let pipeline = gst::Pipeline::new();
        let guard = PipelineGuard(pipeline.clone().upcast());
        let base = now_hns();
        let convert = gst::ElementFactory::make("videoconvert").build()?;
        let scale = gst::ElementFactory::make("videoscale").build()?;
        let rate = gst::ElementFactory::make("videorate").build()?;
        let mut caps = gst::Caps::builder("video/x-raw")
            .field("format", "NV12")
            .field("framerate", gst::Fraction::new(quality.fps as i32, 1))
            .field("pixel-aspect-ratio", gst::Fraction::new(1, 1));
        if let (Some(w), Some(h)) = (width, height) {
            let out_h = quality.output_height.map_or(h, |out| out.min(h)) & !1;
            let out_w =
                ((u64::from(w) * u64::from(out_h) / u64::from(h.max(1))) as u32 & !1).max(2);
            caps = caps
                .field("width", out_w as i32)
                .field("height", out_h.max(2) as i32);
        } else if let Some(height) = quality.output_height {
            caps = caps.field("height", height as i32);
        }
        let filter = gst::ElementFactory::make("capsfilter")
            .property("caps", caps.build())
            .build()?;
        let codec = crate::engine::codec(config.codec);
        let parser_name = match codec {
            Codec::H264 => "h264parse",
            Codec::Hevc => "h265parse",
            Codec::Av1 => "av1parse",
        };
        let parser = gst::ElementFactory::make(parser_name).build()?;
        let caps = match codec {
            Codec::H264 => gst::Caps::builder("video/x-h264")
                .field("stream-format", "byte-stream")
                .field("alignment", "au")
                .build(),
            Codec::Hevc => gst::Caps::builder("video/x-h265")
                .field("stream-format", "byte-stream")
                .field("alignment", "au")
                .build(),
            Codec::Av1 => gst::Caps::builder("video/x-av1")
                .field("stream-format", "obu-stream")
                .field("alignment", "tu")
                .build(),
        };
        let sink = video_sink(codec, quality, buffer.clone(), live, base);
        sink.set_caps(Some(&caps));
        pipeline.add_many([
            source,
            &convert,
            &scale,
            &rate,
            &filter,
            &encoder,
            &parser,
            sink.upcast_ref(),
        ])?;
        gst::Element::link_many([
            source,
            &convert,
            &scale,
            &rate,
            &filter,
            &encoder,
            &parser,
            sink.upcast_ref(),
        ])?;
        audio(&pipeline, config, buffer, base)?;
        Ok(guard)
    }
}

fn run(
    config: &Config,
    choice: Arc<Mutex<SourceChoice>>,
    buffer: Arc<Mutex<ReplayBuffer>>,
    live: Arc<Mutex<Live>>,
    stop: &AtomicBool,
    ready: mpsc::Sender<Result<(), String>>,
) -> Result<()> {
    let mut ready = Some(ready);
    let result = (|| -> Result<()> {
        if available_encoders(crate::engine::codec(config.codec)).is_empty() {
            bail!(
                "no {} encoder available. Install GStreamer va, nvcodec or x264 (H.264 only)",
                config.codec.label()
            );
        }
        let portal = if target::wayland() {
            Some(portal::Capture::open()?)
        } else {
            None
        };
        loop {
            let selected = if portal.is_some() {
                None
            } else {
                Some(target::select(config, &choice.lock().unwrap())?)
            };
            let quality = selected.as_ref().map_or(
                Quality {
                    fps: config.fps,
                    bitrate_kbps: config.bitrate_kbps,
                    output_height: config.output_height,
                },
                |source| source.quality,
            );
            let source = if let Some(portal) = &portal {
                portal.source.clone()
            } else {
                let selected = selected.as_ref().context("no recording source")?;
                let source = gst::ElementFactory::make("ximagesrc")
                    .property("use-damage", false)
                    .property("show-pointer", true)
                    .build()?;
                if selected.xid != 0 {
                    source.set_property("xid", u64::from(selected.xid));
                } else {
                    source.set_property("startx", selected.x.max(0) as u32);
                    source.set_property("starty", selected.y.max(0) as u32);
                    source.set_property(
                        "endx",
                        (selected.x + selected.width as i32 - 1).max(0) as u32,
                    );
                    source.set_property(
                        "endy",
                        (selected.y + selected.height as i32 - 1).max(0) as u32,
                    );
                }
                source
            };
            buffer.lock().unwrap().restart_video();
            buffer.lock().unwrap().set_audio_tracks(Vec::new());
            *live.lock().unwrap() = Live {
                source: selected.as_ref().map_or_else(
                    || "Desktop portal selection".into(),
                    |source| source.name.clone(),
                ),
                game: selected
                    .as_ref()
                    .filter(|s| s.executable.is_some())
                    .map(|s| s.name.clone()),
                ..Default::default()
            };
            let candidates = available_encoders(crate::engine::codec(config.codec));
            let mut failures = Vec::new();
            let mut pipeline = None;
            for encoder in candidates {
                // A failed pipeline must release the source before another encoder can claim it.
                let result = configure_encoder(encoder, quality).and_then(|encoder| {
                    Build {
                        config,
                        source: &source,
                        quality,
                        buffer: buffer.clone(),
                        live: live.clone(),
                        size: selected
                            .as_ref()
                            .map(|source| (source.width, source.height))
                            .or_else(|| portal.as_ref().and_then(|portal| portal.size)),
                    }
                    .start(encoder)
                });
                match result {
                    Ok(recording) => {
                        live.lock().unwrap().encoder = Some(protocol::EncoderInfo {
                            name: encoder.to_owned(),
                            hardware: encoder != "x264enc",
                        });
                        log(&format!("video: using {encoder}"));
                        pipeline = Some(recording);
                        break;
                    }
                    Err(error) => {
                        if let Some(parent) = source
                            .parent()
                            .and_then(|parent| parent.downcast::<gst::Bin>().ok())
                        {
                            parent.remove(&source)?;
                        }
                        failures.push(format!("{encoder}: {error:#}"));
                    }
                }
            }
            let pipeline = pipeline.ok_or_else(|| {
                anyhow!(
                    "no usable {:?} encoder. {}",
                    config.codec,
                    failures.join("; ")
                )
            })?;
            if let Some(ready) = ready.take() {
                let _ = ready.send(Ok(()));
            }
            let mut checked = Instant::now();
            while !stop.load(Ordering::Relaxed) {
                check_bus(&pipeline.0)?;
                if checked.elapsed() >= Duration::from_secs(1) {
                    if let Some(selected) = &selected
                        && target::select(config, &choice.lock().unwrap())? != *selected
                    {
                        break;
                    }
                    checked = Instant::now();
                }
                thread::sleep(Duration::from_millis(25));
            }
            drop(pipeline);
            if stop.load(Ordering::Relaxed) {
                return Ok(());
            }
        }
    })();
    if let Some(ready) = ready {
        let _ = ready.send(
            result
                .as_ref()
                .map(|_| ())
                .map_err(|error| format!("{error:#}")),
        );
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoded_samples_enter_replay_buffer_with_running_time_and_remux_cleanly() {
        initialize().unwrap();
        let config = Config {
            fps: 30,
            bitrate_kbps: 1500,
            capture_system_audio: false,
            capture_mic: false,
            ..Config::default()
        };
        let quality = Quality {
            fps: config.fps,
            bitrate_kbps: config.bitrate_kbps,
            output_height: None,
        };
        let buffer = Arc::new(Mutex::new(ReplayBuffer::new(2)));
        let live = Arc::new(Mutex::new(Live::default()));
        let source = gst::ElementFactory::make("videotestsrc")
            .property("num-buffers", 95i32)
            .build()
            .unwrap();
        assert_eq!(encoder_names(Codec::H264).last(), Some(&"x264enc"));
        let encoder = configure_encoder("x264enc", quality).unwrap();
        let build = Build {
            config: &config,
            source: &source,
            quality,
            buffer: buffer.clone(),
            live: live.clone(),
            size: Some((320, 180)),
        };
        let pipeline = build.create(encoder).unwrap();
        let graph = pipeline.0.clone().downcast::<gst::Pipeline>().unwrap();
        let mixer = gst::ElementFactory::make("audiomixer").build().unwrap();
        graph.add(&mixer).unwrap();
        buffer
            .lock()
            .unwrap()
            .set_audio_tracks(vec!["Mix".into(), "Desktop".into(), "Mic".into()]);
        let base = now_hns();
        add_audio_sink(&graph, &mixer, 0, buffer.clone(), base).unwrap();
        for (track, frequency) in [(1, 440.0f64), (2, 880.0)] {
            let source = gst::ElementFactory::make("audiotestsrc")
                .property("num-buffers", 160i32)
                .property("freq", frequency)
                .build()
                .unwrap();
            add_audio_source(
                &graph,
                &source,
                &mixer,
                0.5,
                Some(track),
                buffer.clone(),
                base,
            )
            .unwrap();
        }
        pipeline.0.set_state(gst::State::Playing).unwrap();
        let message = pipeline
            .0
            .bus()
            .unwrap()
            .timed_pop_filtered(
                gst::ClockTime::from_seconds(10),
                &[gst::MessageType::Eos, gst::MessageType::Error],
            )
            .unwrap();
        assert_eq!(message.type_(), gst::MessageType::Eos, "{message:?}");
        let clip = buffer
            .lock()
            .unwrap()
            .snapshot(2 * crate::util::HNS_PER_SEC)
            .unwrap();
        assert!(clip.video[0].keyframe);
        assert!((60..=95).contains(&clip.video.len()));
        assert!(
            clip.video[0].pts >= 0
                && clip.video.last().unwrap().pts < 60 * crate::util::HNS_PER_SEC
        );
        assert_eq!((live.lock().unwrap().width, clip.format.height), (320, 180));
        assert_eq!(clip.audio.len(), 3);
        for track in &clip.audio {
            assert!(
                track.packets.len() > 60,
                "{}: {} packets",
                track.name,
                track.packets.len()
            );
            assert!(
                (track.packets[0].pts - clip.video[0].pts).abs() < crate::util::HNS_PER_SEC / 10
            );
        }
        let path =
            std::env::temp_dir().join(format!("chroma-linux-recording-{}.mp4", std::process::id()));
        crate::mux::write_clip(&path, &clip).unwrap();
        let frame = media::frame::frame_at(&path, 0.5, 160).unwrap();
        assert_eq!((frame.width, frame.height), (160, 90));
        let png = crate::thumbnail::preview(&path, 1.5).unwrap();
        let preview = image::load_from_memory_with_format(&png, image::ImageFormat::Png).unwrap();
        assert_eq!((preview.width(), preview.height()), (135, 135));
        let output = std::process::Command::new("ffmpeg")
            .args(["-nostdin", "-v", "error", "-i"])
            .arg(&path)
            .args(["-map", "0", "-f", "null", "-"])
            .output()
            .unwrap();
        assert!(
            output.status.success() && output.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        std::fs::remove_file(path).unwrap();
    }
}
