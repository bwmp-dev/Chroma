use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, anyhow};
use media::bitstream::Codec;
use protocol::{Check, Config, SourceChoice, Status, VideoCodec};

use crate::cleanup;
use crate::diagnostics;
#[cfg(windows)]
use crate::hotkey::Hotkey;
use crate::mux;
use crate::pipeline::Pipeline;
use crate::util::{HNS_PER_SEC, log};
use crate::voice::VoiceTrigger;

pub fn codec(choice: VideoCodec) -> Codec {
    match choice {
        VideoCodec::H264 => Codec::H264,
        VideoCodec::Hevc => Codec::Hevc,
        VideoCodec::Av1 => Codec::Av1,
    }
}

struct State {
    config: Config,
    /// Outlives pipeline restarts, so an override survives changing settings.
    choice: Arc<Mutex<SourceChoice>>,
    pipeline: Option<Pipeline>,
    start_error: Option<String>,
    voice: Option<VoiceTrigger>,
    voice_error: Option<String>,
    #[cfg(windows)]
    main_thread: u32,
    #[cfg(windows)]
    hotkey_check: Option<Check>,
    #[cfg(target_os = "linux")]
    voice_events: std::sync::mpsc::Sender<crate::linux::Event>,
    last_clip: Option<PathBuf>,
}

pub struct Engine {
    state: Mutex<State>,
    save_lock: Mutex<()>,
}

impl Engine {
    /// Recognised voice phrases are posted to `main_thread` as `WM_VOICE_CLIP`.
    pub fn new(
        config: Config,
        #[cfg(windows)] main_thread: u32,
        #[cfg(target_os = "linux")] voice_events: std::sync::mpsc::Sender<crate::linux::Event>,
    ) -> Self {
        let mut state = State {
            config,
            choice: Arc::default(),
            pipeline: None,
            start_error: None,
            voice: None,
            voice_error: None,
            #[cfg(windows)]
            main_thread,
            #[cfg(windows)]
            hotkey_check: None,
            #[cfg(target_os = "linux")]
            voice_events,
            last_clip: None,
        };
        if !state.config.screenshots_only {
            std::thread::spawn(crate::discovery::refresh);
        }
        Self::restart(&mut state);
        Self::restart_voice(&mut state);
        Self {
            state: Mutex::new(state),
            save_lock: Mutex::new(()),
        }
    }

    fn restart(state: &mut State) {
        if let Some(pipeline) = state.pipeline.take() {
            pipeline.stop();
        }
        if state.config.screenshots_only {
            state.start_error = None;
            return;
        }
        match Pipeline::start(&state.config, state.choice.clone()) {
            Ok(pipeline) => {
                state.pipeline = Some(pipeline);
                state.start_error = None;
            }
            Err(e) => {
                let message = format!("recording failed to start: {e:#}");
                log(&message);
                state.start_error = Some(message);
            }
        }
    }

    #[cfg(windows)]
    pub fn recover(&self, resumed: bool, display_changed: bool) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.config.screenshots_only {
            return false;
        }
        let reason = if resumed {
            "system resumed"
        } else if display_changed {
            "display changed"
        } else if state
            .pipeline
            .as_ref()
            .is_none_or(|pipeline| pipeline.threads[0].is_finished())
        {
            "video worker unavailable"
        } else {
            return false;
        };
        log(&format!("restarting capture: {reason}"));
        Self::restart(&mut state);
        if resumed {
            Self::restart_voice(&mut state);
        }
        true
    }

    fn restart_voice(state: &mut State) {
        state.voice = None;
        state.voice_error = None;
        if state.config.screenshots_only || !state.config.voice_clip {
            return;
        }
        let device = state.config.voice_device().map(str::to_string);
        #[cfg(windows)]
        let voice = VoiceTrigger::start(&state.config.voice_phrases, device, state.main_thread);
        #[cfg(target_os = "linux")]
        let voice = VoiceTrigger::start(
            &state.config.voice_phrases,
            device,
            state.voice_events.clone(),
        );
        match voice {
            Ok(voice) => state.voice = Some(voice),
            Err(e) => {
                let message = format!("voice clipping failed to start: {e:#}");
                log(&message);
                state.voice_error = Some(message);
            }
        }
    }

    pub fn replay_enabled(&self) -> bool {
        !self.state.lock().unwrap().config.screenshots_only
    }

    pub fn config(&self) -> Config {
        self.state.lock().unwrap().config.clone()
    }

    #[cfg(windows)]
    pub fn test_audio(&self) -> Result<Vec<i16>> {
        let (tx, rx) = std::sync::mpsc::channel();
        {
            let state = self.state.lock().unwrap();
            let pipeline = state
                .pipeline
                .as_ref()
                .context("Start the recorder first.")?;
            pipeline.audio_test.try_send(tx).map_err(|_| {
                anyhow!("Enable an audio source and wait for any running test to finish.")
            })?;
        }
        rx.recv_timeout(std::time::Duration::from_secs(9))
            .context("Audio test interrupted. Check recording and audio settings.")
    }

    pub fn status(&self) -> Status {
        let state = self.state.lock().unwrap();
        let mut status = Status {
            choice: state.choice.lock().unwrap().clone(),
            last_clip: state.last_clip.clone(),
            error: state.start_error.clone(),
            ..Default::default()
        };
        if let Some(pipeline) = &state.pipeline {
            status.recording = !pipeline.threads[0].is_finished();
            status.buffered_seconds = pipeline.buffer.lock().unwrap().buffered_seconds();
            let live = pipeline.live.lock().unwrap().clone();
            #[cfg(windows)]
            {
                status.audio = live.audio;
            }
            status.width = live.width;
            status.height = live.height;
            status.fps = live.fps;
            status.encoder = live.encoder;
            status.source = live.source;
            status.game = live.game;
            if status.error.is_none() {
                status.error = pipeline.error.lock().unwrap().clone();
            }
        }
        status.last_heard = state.voice.as_ref().and_then(|v| v.last_heard());
        if status.error.is_none() {
            status.error = state.voice_error.clone().or_else(|| {
                let error = state.voice.as_ref()?.error()?;
                Some(format!("voice clipping: {error}"))
            });
        }
        status
    }

    /// Saves the last `seconds` (the replay length when `None`).
    pub fn save_clip(&self, seconds: Option<u32>) -> Result<PathBuf> {
        let _save = self.save_lock.lock().unwrap();
        let (clip, dir, game, notify) = {
            let state = self.state.lock().unwrap();
            let pipeline = state
                .pipeline
                .as_ref()
                .ok_or_else(|| anyhow!("recorder is not running"))?;
            let seconds = seconds.map_or(state.config.replay_seconds, |s| {
                s.min(state.config.replay_seconds)
            });
            let duration = seconds as i64 * HNS_PER_SEC;
            let clip = pipeline.buffer.lock().unwrap().snapshot(duration);
            let game = pipeline.live.lock().unwrap().game.clone();
            (
                clip.ok_or_else(|| anyhow!("nothing recorded yet"))?,
                state.config.clips_dir.clone(),
                game,
                state.config.notify_on_save,
            )
        };
        let path = mux::clip_path(&dir, game.as_deref());
        mux::write_clip(&path, &clip).with_context(|| format!("saving {}", path.display()))?;
        if let Err(e) = cleanup::register(&path) {
            log(&format!(
                "cleanup ownership unavailable, preserving clip: {e:#}"
            ));
        }
        log(&format!("saved {}", path.display()));
        self.state.lock().unwrap().last_clip = Some(path.clone());
        self.clean_up_async();
        if notify {
            let span = clip.video.last().map_or(0, |p| p.pts) - clip.video[0].pts;
            let seconds = span as f32 / HNS_PER_SEC as f32 + 1.0 / clip.format.fps.max(1) as f32;
            let saved = path.clone();
            if let Err(e) = std::thread::Builder::new()
                .name("clip-notification".into())
                .spawn(move || {
                    if let Err(error) = crate::notify::clip_saved(&saved, seconds) {
                        log(&format!("notification failed: {error:#}"));
                    }
                })
            {
                log(&format!("starting clip notification: {e}"));
            }
        }
        Ok(path)
    }

    /// Applies the folder size and age limits off the calling thread.
    pub fn clean_up_async(&self) {
        let config = self.config();
        if (config.screenshots_only && !config.keep_screenshots)
            || (config.cleanup_max_gb.is_none() && config.cleanup_max_days.is_none())
        {
            return;
        }
        std::thread::spawn(move || {
            if let Err(e) = cleanup::run(
                &config.clips_dir,
                config.cleanup_max_gb,
                config.cleanup_max_days,
            ) {
                log(&format!("cleanup failed: {e:#}"));
            }
        });
    }

    #[cfg(windows)]
    pub fn set_hotkey_check(&self, check: Check) {
        self.state.lock().unwrap().hotkey_check = Some(check);
    }

    pub fn diagnostics(&self) -> Vec<Check> {
        let config = self.config();
        if config.screenshots_only {
            let checks = vec![Check {
                name: "Capture mode".into(),
                ok: true,
                detail: "Screenshots only. Replay and audio capture are off.".into(),
            }];
            #[cfg(windows)]
            let checks = checks
                .into_iter()
                .chain(self.state.lock().unwrap().hotkey_check.clone())
                .collect();
            return checks;
        }
        let status = self.status();
        let voice_error = {
            let state = self.state.lock().unwrap();
            state
                .voice_error
                .clone()
                .or_else(|| state.voice.as_ref().and_then(|v| v.error()))
        };
        #[cfg(windows)]
        let hotkey_check = self.state.lock().unwrap().hotkey_check.clone();
        diagnostics::run(
            &config,
            &status,
            voice_error,
            #[cfg(windows)]
            hotkey_check,
        )
    }

    pub fn set_config(&self, config: Config) -> Result<()> {
        validate(&config)?;
        let mut state = self.state.lock().unwrap();
        #[cfg(windows)]
        if !config.screenshots_only && state.config.codec != config.codec {
            // Keep the current buffer and saved settings if the GPU lacks this encoder.
            crate::video::check_encoder(config.codec)?;
        }
        protocol::save_config(&config).context("writing config file")?;
        let needs_restart = Config {
            hotkey: state.config.hotkey.clone(),
            screenshot_hotkeys: state.config.screenshot_hotkeys.clone(),
            clips_dir: state.config.clips_dir.clone(),
            voice_clip: state.config.voice_clip,
            voice_phrases: state.config.voice_phrases.clone(),
            voice_device: state.config.voice_device.clone(),
            notify_on_save: state.config.notify_on_save,
            keep_screenshots: state.config.keep_screenshots,
            cleanup_max_gb: state.config.cleanup_max_gb,
            cleanup_max_days: state.config.cleanup_max_days,
            ..config.clone()
        } != state.config
            || state.pipeline.is_none();
        let mode_changed = config.screenshots_only != state.config.screenshots_only;
        if mode_changed && !config.screenshots_only {
            std::thread::spawn(crate::discovery::refresh);
        }
        let voice_changed = mode_changed
            || config.voice_clip != state.config.voice_clip
            || config.voice_phrases != state.config.voice_phrases
            || config.voice_device() != state.config.voice_device();
        state.config = config;
        if needs_restart {
            Self::restart(&mut state);
        }
        if voice_changed {
            Self::restart_voice(&mut state);
        }
        Ok(())
    }

    pub fn set_source(&self, choice: SourceChoice) -> Result<()> {
        if let SourceChoice::Window(target) = &choice
            && target.executable.trim().is_empty()
        {
            return Err(anyhow!("the window to record needs an executable name"));
        }
        #[cfg(target_os = "linux")]
        crate::linux::validate_source(&choice)?;
        log(&format!("source set to {choice:?}"));
        let state = self.state.lock().unwrap();
        *state.choice.lock().unwrap() = choice;
        #[cfg(target_os = "linux")]
        if crate::target::wayland() {
            let mut state = state;
            match std::fs::remove_file(protocol::config_path().with_file_name("capture-token")) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
            Self::restart(&mut state);
        }
        Ok(())
    }

    pub fn shutdown(&self) {
        let mut state = self.state.lock().unwrap();
        state.voice = None;
        if let Some(pipeline) = state.pipeline.take() {
            pipeline.stop();
        }
    }
}

fn validate(config: &Config) -> Result<()> {
    #[cfg(windows)]
    for text in std::iter::once(&config.hotkey).chain(&config.screenshot_hotkeys) {
        Hotkey::parse(text)?;
    }
    #[cfg(target_os = "linux")]
    crate::linux::validate(config)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replay::Recorder;
    use chroma_core::{Screenshots, Service};
    use protocol::{Frame, Mode, Request, Response, Screenshot};

    struct TestScreenshots;

    impl Screenshots for TestScreenshots {
        fn modes(&self) -> &[Mode] {
            &protocol::SCREENSHOT_MODES
        }
        fn has_desktop_frame(&self) -> bool {
            false
        }
        fn desktop_frame(&self) -> Result<Frame> {
            unreachable!()
        }
        fn start(&self, shot: Screenshot) -> Result<()> {
            assert_eq!(shot.mode, Mode::Region);
            Ok(())
        }
    }

    #[test]
    fn screenshots_only_keeps_shortcuts_available_without_capture_workers() {
        let config = Config {
            screenshots_only: true,
            capture_mic: true,
            capture_system_audio: true,
            voice_clip: true,
            ..Config::default()
        };
        #[cfg(windows)]
        let engine = Arc::new(Engine::new(config.clone(), 0));
        #[cfg(target_os = "linux")]
        let engine = Arc::new(Engine::new(config.clone(), std::sync::mpsc::channel().0));
        let service = Service {
            replay: Some(Box::new(Recorder {
                engine: engine.clone(),
                config_changed: Box::new(|| unreachable!()),
            })),
            screenshots: Box::new(TestScreenshots),
        };
        #[cfg(windows)]
        for (resume, display) in [(false, false), (true, false), (false, true)] {
            assert!(!engine.recover(resume, display));
        }
        let Response::Status(status) = service.handle(Request::Status) else {
            panic!("missing status");
        };
        assert!(!status.recording && !status.capabilities.replay);
        assert!(status.capabilities.configurable_replay);
        assert_eq!(status.buffered_seconds, 0.);
        assert!(status.error.is_none());
        assert!(engine.diagnostics().iter().all(|check| check.ok));
        assert!(matches!(service.handle(Request::GetConfig), Response::Config(c) if c == config));
        assert!(matches!(
            service.handle(Request::SaveClip),
            Response::Error(_)
        ));
        assert!(matches!(
            service.handle(Request::TestAudio),
            Response::Error(_)
        ));
        assert!(matches!(
            service.handle(Request::Screenshot(Screenshot {
                mode: Mode::Region,
                save: false,
            })),
            Response::ScreenshotStarted
        ));
        let state = engine.state.lock().unwrap();
        assert!(state.pipeline.is_none() && state.voice.is_none());
    }
}
