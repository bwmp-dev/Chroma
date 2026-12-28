use anyhow::{Context, Result, bail};
use gst::prelude::*;
use gstreamer as gst;
use gstreamer_app::AppSrc;
use media::linux::{PipelineGuard, initialize};

static SAVED: &[u8] = include_bytes!("../../../../assets/saved.wav");

/// Plays the sound for a saved clip until its end.
pub fn play() -> Result<()> {
    initialize()?;
    let pipeline = gst::parse::launch(
        "appsrc name=source ! wavparse ! audioconvert ! audioresample ! pulsesink",
    )?
    .downcast::<gst::Pipeline>()
    .map_err(|_| anyhow::anyhow!("unexpected sound pipeline"))?;
    let pipeline = PipelineGuard(pipeline.upcast());
    let source = pipeline
        .0
        .downcast_ref::<gst::Pipeline>()
        .and_then(|pipeline| pipeline.by_name("source"))
        .and_then(|source| source.downcast::<AppSrc>().ok())
        .context("missing sound source")?;
    source.push_buffer(gst::Buffer::from_slice(SAVED))?;
    source.end_of_stream()?;
    pipeline.0.set_state(gst::State::Playing)?;
    let message = pipeline
        .0
        .bus()
        .context("sound pipeline has no bus")?
        .timed_pop_filtered(
            gst::ClockTime::from_seconds(5),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        )
        .context("the sound didn't finish")?;
    if let gst::MessageView::Error(error) = message.view() {
        bail!("{}", error.error());
    }
    Ok(())
}
