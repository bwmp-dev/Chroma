use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TrySendError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::Result;
use gst::prelude::*;
use gstreamer as gst;

use crate::frame::{Decoder, Frame, sample_frame};
use crate::linux::check_bus;

pub enum PlayerEvent {
    Frame(Frame),
    Status {
        time: f64,
        duration: f64,
        playing: bool,
    },
    Error(String),
}

enum Command {
    Play,
    Pause,
    Seek(f64),
    Stop,
}

pub struct Player {
    commands: Sender<Command>,
    thread: Option<JoinHandle<()>>,
}

impl Player {
    pub fn open(
        path: PathBuf,
        max_width: u32,
        audio_tracks: Vec<u32>,
        events: SyncSender<PlayerEvent>,
    ) -> Result<Self> {
        let (commands, receiver) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("player".into())
            .spawn(move || {
                if let Err(error) = run(path, max_width, audio_tracks, receiver, &events) {
                    let _ = events.try_send(PlayerEvent::Error(format!("{error:#}")));
                }
            })?;
        Ok(Self {
            commands,
            thread: Some(thread),
        })
    }
    pub fn play(&self) {
        let _ = self.commands.send(Command::Play);
    }
    pub fn pause(&self) {
        let _ = self.commands.send(Command::Pause);
    }
    pub fn seek(&self, seconds: f64) {
        let _ = self.commands.send(Command::Seek(seconds));
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run(
    path: PathBuf,
    max_width: u32,
    tracks: Vec<u32>,
    commands: Receiver<Command>,
    events: &SyncSender<PlayerEvent>,
) -> Result<()> {
    let decoder = Decoder::open(&path, max_width, true, tracks.first().copied())?;
    let mut playing = false;
    let mut preroll = true;
    let mut status_at = Instant::now();
    loop {
        match commands.recv_timeout(Duration::from_millis(10)) {
            Ok(Command::Play) => {
                decoder.pipeline.0.set_state(gst::State::Playing)?;
                playing = true;
            }
            Ok(Command::Pause) => {
                decoder.pipeline.0.set_state(gst::State::Paused)?;
                playing = false;
            }
            Ok(Command::Seek(seconds)) => {
                decoder.seek(seconds)?;
                preroll = true;
            }
            Ok(Command::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        check_bus(&decoder.pipeline.0)?;
        let sample = if playing {
            decoder.sink.try_pull_sample(gst::ClockTime::ZERO)
        } else if preroll {
            decoder.sink.try_pull_preroll(gst::ClockTime::ZERO)
        } else {
            None
        };
        if let Some(sample) = sample {
            preroll = false;
            if matches!(
                events.try_send(PlayerEvent::Frame(sample_frame(&sample)?)),
                Err(TrySendError::Disconnected(_))
            ) {
                break;
            }
        }
        if decoder.sink.is_eos() {
            playing = false;
        }
        if status_at.elapsed() >= Duration::from_millis(100) {
            let seconds = |time: Option<gst::ClockTime>| {
                time.map_or(0.0, |time| time.nseconds() as f64 / 1e9)
            };
            if matches!(
                events.try_send(PlayerEvent::Status {
                    time: seconds(decoder.pipeline.0.query_position()),
                    duration: seconds(decoder.pipeline.0.query_duration()),
                    playing,
                }),
                Err(TrySendError::Disconnected(_))
            ) {
                break;
            }
            status_at = Instant::now();
        }
    }
    Ok(())
}
