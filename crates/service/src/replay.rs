use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use chroma_core::Replay;
use protocol::{AudioDevice, Check, Config, OpenWindow, SourceChoice, Status};

use crate::{engine::Engine, target};

pub struct Recorder {
    pub engine: Arc<Engine>,
    pub config_changed: Box<dyn Fn() -> Result<()> + Send + Sync>,
}

impl Replay for Recorder {
    fn replay_enabled(&self) -> bool {
        self.engine.replay_enabled()
    }
    fn status(&self) -> Status {
        self.engine.status()
    }
    fn test_audio(&self) -> Result<Vec<i16>> {
        #[cfg(windows)]
        return self.engine.test_audio();
        #[cfg(not(windows))]
        anyhow::bail!("Audio tests are unavailable on this platform")
    }
    fn save(&self) -> Result<PathBuf> {
        self.engine.save_clip(None)
    }
    fn start_recording(&self) -> Result<()> {
        self.engine.start_recording()
    }
    fn stop_recording(&self) -> Result<PathBuf> {
        self.engine.stop_recording()
    }
    fn config(&self) -> Config {
        self.engine.config()
    }
    fn configure(&self, config: Config) -> Result<()> {
        self.engine.set_config(config)?;
        (self.config_changed)()
    }
    fn set_source(&self, source: SourceChoice) -> Result<()> {
        self.engine.set_source(source)
    }
    fn diagnostics(&self) -> Vec<Check> {
        self.engine.diagnostics()
    }
    fn microphones(&self) -> Result<Vec<AudioDevice>> {
        crate::devices::microphones()
    }
    fn windows(&self) -> Result<Vec<OpenWindow>> {
        #[cfg(windows)]
        return Ok(target::list());
        #[cfg(target_os = "linux")]
        target::list()
    }
    fn games(&self) -> Result<Vec<protocol::GameInfo>> {
        crate::discovery::list()
    }
    fn monitors(&self) -> Result<Vec<String>> {
        #[cfg(windows)]
        return Ok(crate::video::monitor_names());
        #[cfg(target_os = "linux")]
        if target::wayland() {
            Ok(vec!["Desktop capture picker".into()])
        } else {
            Ok(target::monitors()?.into_iter().map(|m| m.name).collect())
        }
    }
}
