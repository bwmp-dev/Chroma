use std::collections::HashMap;
use std::io;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use gst::prelude::*;
use gstreamer as gst;
use gstreamer_app::AppSink;

struct Meter {
    pipeline: media::linux::PipelineGuard,
    sink: AppSink,
    used: Instant,
}
static METERS: OnceLock<Mutex<HashMap<Option<String>, Meter>>> = OnceLock::new();

pub fn close() {
    if let Some(meters) = METERS.get() {
        meters.lock().unwrap().clear();
    }
}

pub fn peak(device: Option<&str>) -> io::Result<f32> {
    read_peak(device).map_err(|error| io::Error::other(format!("{error:#}")))
}

fn read_peak(device: Option<&str>) -> anyhow::Result<f32> {
    media::linux::initialize()?;
    let mut meters = METERS.get_or_init(Mutex::default).lock().unwrap();
    meters.retain(|_, meter| meter.used.elapsed().as_secs() < 2);
    let key = device.map(str::to_owned);
    if !meters.contains_key(&key) {
        let pipeline = gst::Pipeline::new();
        let guard = media::linux::PipelineGuard(pipeline.clone().upcast());
        let source = gst::ElementFactory::make("pulsesrc").build()?;
        if let Some(device) = device {
            source.set_property("device", device);
        }
        let convert = gst::ElementFactory::make("audioconvert").build()?;
        let sink = AppSink::builder()
            .sync(false)
            .max_buffers(1)
            .drop(true)
            .caps(
                &gst::Caps::builder("audio/x-raw")
                    .field("format", "F32LE")
                    .field("layout", "interleaved")
                    .build(),
            )
            .build();
        pipeline.add_many([&source, &convert, sink.upcast_ref()])?;
        gst::Element::link_many([&source, &convert, sink.upcast_ref()])?;
        pipeline.set_state(gst::State::Playing)?;
        meters.insert(
            key.clone(),
            Meter {
                pipeline: guard,
                sink,
                used: Instant::now(),
            },
        );
    }
    let meter = meters.get_mut(&key).expect("inserted meter");
    meter.used = Instant::now();
    media::linux::check_bus(&meter.pipeline.0)?;
    let Some(sample) = meter
        .sink
        .try_pull_sample(gst::ClockTime::from_mseconds(20))
    else {
        return Ok(0.0);
    };
    let data = sample
        .buffer()
        .ok_or_else(|| anyhow::anyhow!("microphone returned no audio"))?
        .map_readable()?;
    Ok(data
        .as_chunks::<4>()
        .0
        .iter()
        .map(|bytes| f32::from_le_bytes(*bytes).abs())
        .fold(0.0f32, f32::max)
        .clamp(0.0, 1.0))
}
