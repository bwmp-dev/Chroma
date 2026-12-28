use crate::audio;
use crate::buffer::ReplayBuffer;
use crate::util::log;
use crate::video::{self, Live, VideoSettings};
use anyhow::Result;
use protocol::{Config, Quality, SourceChoice};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
pub struct Pipeline {
    pub buffer: Arc<Mutex<ReplayBuffer>>,
    pub audio_test: std::sync::mpsc::SyncSender<std::sync::mpsc::Sender<Vec<i16>>>,
    pub live: Arc<Mutex<Live>>,
    stop: Arc<AtomicBool>,
    pub error: Arc<Mutex<Option<String>>>,
    pub threads: Vec<JoinHandle<()>>,
}

impl Pipeline {
    pub fn start(config: &Config, choice: Arc<Mutex<SourceChoice>>) -> Result<Self> {
        let buffer = Arc::new(Mutex::new(ReplayBuffer::new(config.replay_seconds)));
        let stop = Arc::new(AtomicBool::new(false));
        let error = Arc::new(Mutex::new(None));

        let video_settings = VideoSettings {
            monitor: config.monitor,
            codec: crate::engine::codec(config.codec),
            quality: Quality {
                fps: config.fps,
                bitrate_kbps: config.bitrate_kbps,
                output_height: config.output_height,
            },
            config: config.clone(),
            choice,
        };
        let live = Arc::new(Mutex::new(Live::default()));
        let video_thread = video::spawn(
            video_settings,
            buffer.clone(),
            live.clone(),
            stop.clone(),
            error.clone(),
        )?;
        let mut threads = vec![video_thread];

        let (audio_test, requests) = std::sync::mpsc::sync_channel(1);
        match audio::spawn(
            config.clone(),
            requests,
            live.clone(),
            buffer.clone(),
            stop.clone(),
            error.clone(),
        ) {
            Ok(Some(thread)) => threads.push(thread),
            Ok(None) => {}
            Err(e) => {
                log(&format!("audio: failed to start: {e:#}"));
                *error.lock().unwrap() = Some(format!("audio failed to start: {e:#}"));
            }
        }

        Ok(Self {
            audio_test,
            buffer,
            live,
            stop,
            error,
            threads,
        })
    }

    pub fn stop(self) {
        self.stop.store(true, Ordering::Relaxed);
        for thread in self.threads {
            let _ = thread.join();
        }
    }
}
