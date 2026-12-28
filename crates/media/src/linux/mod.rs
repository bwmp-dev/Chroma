use std::sync::OnceLock;

use anyhow::{Result, anyhow};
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
