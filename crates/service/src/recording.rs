//! Writes the packets captured for replay to a file until told to stop.

use std::ffi::OsStr;
use std::fs::{self, File, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, anyhow, bail};
use bytes::Bytes;
use media::mp4::{self, Sample};

use crate::buffer::{Packet, VideoFormat};
use crate::mux::{self, AAC_FRAME_SAMPLES, AUDIO_TIMESCALE, VIDEO_TIMESCALE};
use crate::util::{HNS_PER_SEC, clip_time, log};

/// Follows `.mp4` while a file is being written, so the library and cleanup don't see it.
const PARTIAL_EXTENSION: &str = "recording";
/// How many packets may wait for a slow disk: at least ten seconds at any allowed frame rate.
const MAX_QUEUED: usize = 4096;
const AUDIO_FRAME: i64 = AAC_FRAME_SAMPLES as i64 * HNS_PER_SEC / AUDIO_TIMESCALE as i64;
/// Media is written about once a second, or after this long when keyframes are further apart.
const MAX_FRAGMENT: i64 = 2 * HNS_PER_SEC;
/// Audio that stays away longer than this continues in a new file instead of after silence.
const MAX_AUDIO_GAP: i64 = 5 * HNS_PER_SEC;
/// MP4 stores a track's length in 32 bits, which video fills after 13 hours.
const MAX_FILE: i64 = 12 * 3600 * HNS_PER_SEC;
const FRAGMENTS_PER_SYNC: u32 = 10;
/// Seconds without packets before the file is finished, and before recording gives up. Capture
/// that restarts after a display change or sleep is back well within that time.
const IDLE_FINISH: u32 = 5;
const IDLE_STOP: u32 = 60;
/// One 48 kHz stereo AAC-LC frame of silence.
const SILENCE: &[u8] = &[0x21, 0x00, 0x49, 0x90, 0x02, 0x19, 0x00, 0x23, 0x80];

pub enum Event {
    /// Capture started or restarted. Files go in `dir`, named after what `game` returns.
    Source {
        dir: PathBuf,
        game: Box<dyn Fn() -> Option<String> + Send>,
    },
    /// The next video can't share a file with the earlier video.
    RestartVideo,
    Format(VideoFormat),
    AudioTracks(Vec<String>),
    Video(Packet),
    Audio(usize, Packet),
}

/// Copies packets to the writer without ever holding up capture.
#[derive(Clone)]
pub struct Tap {
    events: SyncSender<Event>,
    overflowed: Arc<AtomicBool>,
}

impl Tap {
    pub fn send(&self, event: Event) {
        if !self.overflowed.load(Ordering::Relaxed)
            && let Err(mpsc::TrySendError::Full(_)) = self.events.try_send(event)
        {
            self.overflowed.store(true, Ordering::Relaxed);
        }
    }
}

#[derive(Clone)]
pub struct SavedFile {
    pub path: PathBuf,
    pub seconds: f32,
}

#[derive(Default)]
struct Outcome {
    last_file: Option<SavedFile>,
    error: Option<String>,
}

pub struct Recording {
    pub tap: Tap,
    started: Instant,
    outcome: Arc<Mutex<Outcome>>,
    worker: JoinHandle<()>,
}

impl Recording {
    pub fn start() -> Result<Self> {
        let (events, receiver) = mpsc::sync_channel(MAX_QUEUED);
        let overflowed = Arc::new(AtomicBool::new(false));
        let outcome = Arc::new(Mutex::new(Outcome::default()));
        let worker = {
            let (overflowed, outcome) = (overflowed.clone(), outcome.clone());
            thread::Builder::new()
                .name("file-recording".into())
                .spawn(move || {
                    let result = write(receiver, &overflowed);
                    if let Some(error) = &result.error {
                        log(&format!("recording to a file stopped: {error}"));
                    }
                    let error = result.error.clone();
                    *outcome.lock().unwrap() = result;
                    if let Some(error) = error
                        && let Err(e) = crate::notify::recording_failed(&error)
                    {
                        log(&format!("notification failed: {e:#}"));
                    }
                })?
        };
        Ok(Self {
            tap: Tap { events, overflowed },
            started: Instant::now(),
            outcome,
            worker,
        })
    }

    /// Time since the start, or `None` once it ended by itself.
    pub fn elapsed(&self) -> Option<Duration> {
        (!self.worker.is_finished() && self.error().is_none()).then(|| self.started.elapsed())
    }

    pub fn error(&self) -> Option<String> {
        self.outcome.lock().unwrap().error.clone()
    }

    /// Writes what is still queued and returns the last file. No other `tap` may be left.
    pub fn finish(self) -> Result<SavedFile, String> {
        drop(self.tap);
        if self.worker.join().is_err() {
            return Err("the recording worker panicked".into());
        }
        let mut outcome = self.outcome.lock().unwrap();
        match (outcome.error.take(), outcome.last_file.take()) {
            (Some(error), _) => Err(error),
            (None, Some(file)) => Ok(file),
            (None, None) => Err("nothing was recorded".into()),
        }
    }
}

fn write(events: Receiver<Event>, overflowed: &AtomicBool) -> Outcome {
    let mut writer = Writer::default();
    let mut idle = 0;
    let mut result = loop {
        // Idle time is counted in waits, so the computer sleeping doesn't add to it.
        let step = match events.recv_timeout(Duration::from_secs(1)) {
            Ok(event) => {
                idle = 0;
                writer.handle(event)
            }
            Err(RecvTimeoutError::Disconnected) => break Ok(()),
            Err(RecvTimeoutError::Timeout) => {
                idle += 1;
                if overflowed.load(Ordering::Relaxed) {
                    Err(anyhow!("the disk is too slow for this bitrate"))
                } else if idle >= IDLE_STOP {
                    Err(anyhow!("nothing was captured for a minute"))
                } else if idle >= IDLE_FINISH {
                    writer.finish_file()
                } else {
                    Ok(())
                }
            }
        };
        if step.is_err() {
            break step;
        }
    };
    result = result.and(writer.finish_file());
    let error = result.err().map(|error| match &writer.unfinished {
        Some(path) => format!(
            "{error:#}. Chroma will repair {} the next time the recorder starts.",
            path.file_name().unwrap_or_default().display()
        ),
        None if writer.last_file.is_some() => {
            format!("{error:#}. Everything before that was saved.")
        }
        None => format!("{error:#}."),
    });
    Outcome {
        last_file: writer.last_file,
        error,
    }
}

#[derive(Default)]
struct Writer {
    dir: PathBuf,
    game: Option<Box<dyn Fn() -> Option<String> + Send>>,
    format: Option<VideoFormat>,
    audio_names: Vec<String>,
    segment: Option<Segment>,
    last_file: Option<SavedFile>,
    /// A file that couldn't be finished.
    unfinished: Option<PathBuf>,
}

impl Writer {
    fn handle(&mut self, event: Event) -> Result<()> {
        match event {
            Event::Source { dir, game } => {
                self.finish_file()?;
                (self.dir, self.game) = (dir, Some(game));
                self.format = None;
                self.audio_names.clear();
            }
            Event::RestartVideo => {
                self.finish_file()?;
                self.format = None;
            }
            Event::Format(format) => {
                if self.format.as_ref().is_some_and(|old| *old != format) {
                    self.finish_file()?;
                }
                self.format = Some(format);
            }
            Event::AudioTracks(names) => {
                if self.audio_names == names {
                    return Ok(());
                }
                if let Some(segment) = &mut self.segment {
                    if segment.file.is_some() {
                        self.finish_file()?;
                    } else {
                        segment.audio = names.iter().map(|_| AudioQueue::default()).collect();
                    }
                }
                self.audio_names = names;
            }
            Event::Video(packet) => self.video(packet)?,
            Event::Audio(track, packet) => {
                if let Some(segment) = &mut self.segment
                    && !segment.push_audio(track, packet, &self.audio_names)?
                {
                    self.finish_file()?;
                }
            }
        }
        Ok(())
    }

    fn video(&mut self, packet: Packet) -> Result<()> {
        if packet.keyframe
            && self
                .segment
                .as_ref()
                .is_some_and(|segment| packet.pts - segment.start >= MAX_FILE)
        {
            self.finish_file()?;
        }
        if let Some(segment) = &mut self.segment {
            if segment
                .video
                .first()
                .is_some_and(|first| packet.keyframe || packet.pts - first.pts >= MAX_FRAGMENT)
            {
                segment.write(packet.pts, &self.audio_names)?;
            }
        } else if let Some(format) = &self.format
            && packet.keyframe
        {
            let (date, time) = clip_time();
            let game = self.game.as_ref().and_then(|game| game());
            self.segment = Some(Segment {
                dir: self.dir.clone(),
                stem: protocol::clip_stem(game.as_deref(), date, time),
                format: format.clone(),
                start: packet.pts,
                end: packet.pts,
                video: Vec::new(),
                audio: self
                    .audio_names
                    .iter()
                    .map(|_| AudioQueue::default())
                    .collect(),
                file: None,
                unsynced: 0,
            });
        }
        if let Some(segment) = &mut self.segment {
            segment.video.push(packet);
        }
        Ok(())
    }

    fn finish_file(&mut self) -> Result<()> {
        let Some(mut segment) = self.segment.take() else {
            return Ok(());
        };
        let frame = HNS_PER_SEC / segment.format.fps.max(1) as i64;
        let end = segment
            .video
            .last()
            .map_or(segment.end, |last| last.pts + frame);
        let written = segment.write(end, &self.audio_names);
        let Some((partial, recording)) = segment.file.take() else {
            return written;
        };
        let saved = recording.finish().and_then(|()| {
            let path = mux::free_path(&segment.dir, &segment.stem);
            fs::rename(&partial, &path)?;
            Ok(path)
        });
        match saved {
            Ok(path) => {
                log(&format!("recorded {}", path.display()));
                self.last_file = Some(SavedFile {
                    path,
                    seconds: (segment.end - segment.start) as f32 / HNS_PER_SEC as f32,
                });
                written
            }
            Err(error) => {
                self.unfinished = Some(partial);
                written.and(Err(error))
            }
        }
    }
}

/// One file, and the media waiting to be written to it.
struct Segment {
    dir: PathBuf,
    stem: String,
    format: VideoFormat,
    start: i64,
    /// Where the video written so far ends.
    end: i64,
    video: Vec<Packet>,
    audio: Vec<AudioQueue>,
    /// Created with the first write, when the audio tracks are known.
    file: Option<(PathBuf, mp4::Recording)>,
    unsynced: u32,
}

#[derive(Default)]
struct AudioQueue {
    pending: Vec<Bytes>,
    /// AAC frames queued so far, including written ones.
    frames: i64,
}

impl Segment {
    /// Queues audio at its position in the file. Returns whether it can still go in this file.
    fn push_audio(&mut self, track: usize, packet: Packet, names: &[String]) -> Result<bool> {
        let Some(queue) = self.audio.get_mut(track) else {
            return Ok(true);
        };
        let gap = packet.pts - (self.start + queue.frames * AUDIO_FRAME);
        if gap < -AUDIO_FRAME {
            return Ok(true);
        }
        if gap > MAX_AUDIO_GAP {
            return Ok(false);
        }
        if gap >= 2 * AUDIO_FRAME {
            let missing = gap / AUDIO_FRAME;
            queue
                .pending
                .extend((0..missing).map(|_| Bytes::from_static(SILENCE)));
            queue.frames += missing;
        }
        queue.pending.push(packet.data);
        queue.frames += 1;
        // A still desktop can go without new video for minutes on Wayland.
        if queue.pending.len() as i64 * AUDIO_FRAME > 2 * MAX_AUDIO_GAP {
            self.write_samples(Vec::new(), names)?;
        }
        Ok(true)
    }

    /// Writes everything queued; the last video frame lasts until `end`.
    fn write(&mut self, end: i64, names: &[String]) -> Result<()> {
        let packets = std::mem::take(&mut self.video);
        let ticks = |pts: i64| {
            ((pts - self.start) as i128 * VIDEO_TIMESCALE as i128 / HNS_PER_SEC as i128) as i64
        };
        let ends = packets.iter().skip(1).map(|p| p.pts).chain([end]);
        let samples = packets
            .iter()
            .zip(ends)
            .map(|(packet, end)| Sample {
                duration: (ticks(end) - ticks(packet.pts)).max(1) as u32,
                sync: packet.keyframe,
                data: packet.data.clone(),
            })
            .collect();
        self.write_samples(samples, names)?;
        self.end = end;
        Ok(())
    }

    fn write_samples(&mut self, video: Vec<Sample>, names: &[String]) -> Result<()> {
        let mut samples = vec![video];
        samples.extend(self.audio.iter_mut().map(|queue| {
            std::mem::take(&mut queue.pending)
                .into_iter()
                .map(|data| Sample {
                    duration: AAC_FRAME_SAMPLES,
                    sync: true,
                    data,
                })
                .collect()
        }));
        if samples.iter().all(Vec::is_empty) {
            return Ok(());
        }
        let (_, recording) = match &mut self.file {
            Some(file) => file,
            None => {
                let (path, file) = create(&self.dir, &self.stem)?;
                let mut tracks = vec![mux::video_track(&self.format, Vec::new())];
                tracks.extend(
                    names
                        .iter()
                        .enumerate()
                        .map(|(index, name)| mux::audio_track(index, name, Vec::new())),
                );
                let recording = mp4::Recording::create(file, tracks)
                    .with_context(|| format!("writing {}", path.display()))?;
                self.file.insert((path, recording))
            }
        };
        recording.append(&samples).context("writing to the disk")?;
        self.unsynced += 1;
        if self.unsynced >= FRAGMENTS_PER_SYNC {
            recording.sync().context("writing to the disk")?;
            self.unsynced = 0;
        }
        Ok(())
    }
}

fn create(dir: &Path, stem: &str) -> Result<(PathBuf, File)> {
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let mut n = 1;
    loop {
        let suffix = if n == 1 {
            String::new()
        } else {
            format!("_{n}")
        };
        let path = dir.join(format!("{stem}{suffix}.mp4.{PARTIAL_EXTENSION}"));
        match File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => {
                // Tells other recorders using this folder that the file isn't left over. Some
                // network drives can't lock files, which must not prevent recording.
                let _ = file.try_lock();
                return Ok((path, file));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
            Err(e) => return Err(e).with_context(|| format!("creating {}", path.display())),
        }
    }
}

/// Finishes recordings in `dir` that a crash or power loss interrupted before `started`.
pub fn repair_interrupted(dir: &Path, started: SystemTime) {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(e) => {
            log(&format!("looking for interrupted recordings: {e}"));
            return;
        }
    };
    for path in entries.flatten().map(|entry| entry.path()) {
        if path.extension() != Some(OsStr::new(PARTIAL_EXTENSION)) {
            continue;
        }
        match repair(&path, started) {
            Ok(Some(saved)) => log(&format!("repaired {}", saved.display())),
            Ok(None) => {}
            Err(e) => log(&format!("couldn't repair {}: {e:#}", path.display())),
        }
    }
}

fn repair(path: &Path, started: SystemTime) -> Result<Option<PathBuf>> {
    let modified = fs::metadata(path)?.modified()?;
    if modified >= started {
        return Ok(None);
    }
    let stem = path.file_stem().map(Path::new).and_then(Path::file_stem);
    let (Some(dir), Some(stem)) = (path.parent(), stem.and_then(OsStr::to_str)) else {
        bail!("unexpected file name");
    };
    let file = File::options().read(true).write(true).open(path)?;
    if let Err(TryLockError::WouldBlock) = file.try_lock() {
        return Ok(None);
    }
    if !mp4::Recording::recover(file)? {
        fs::remove_file(path)?;
        return Ok(None);
    }
    // The library sorts by this; it was recorded then, not now.
    File::options()
        .write(true)
        .open(path)?
        .set_modified(modified)?;
    let saved = mux::free_path(dir, stem);
    fs::rename(path, &saved)?;
    Ok(Some(saved))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer::ReplayBuffer;
    use media::mp4::{Media, SourceTrack, VideoCodec};

    const FPS: i64 = 10;

    fn format(width: u32) -> VideoFormat {
        VideoFormat {
            width,
            height: 64,
            fps: FPS as u32,
            codec: VideoCodec::H264 {
                sps: vec![0x67, 0x64, 0, 0x1f],
                pps: vec![0x68, 0xee],
            },
        }
    }

    fn packet(pts: i64, keyframe: bool) -> Packet {
        Packet {
            pts,
            data: Bytes::from_static(&[0, 0, 0, 2, 0x65, 0x88]),
            keyframe,
        }
    }

    fn source(dir: &Path) -> Event {
        Event::Source {
            dir: dir.into(),
            game: Box::new(|| Some("Match".into())),
        }
    }

    /// Feeds `buffer` video with a keyframe every second, and audio when it has tracks.
    fn capture(buffer: &mut ReplayBuffer, seconds: std::ops::Range<i64>) {
        for frame in seconds.start * FPS..seconds.end * FPS {
            let pts = frame * HNS_PER_SEC / FPS;
            buffer.push_video(packet(pts, frame % FPS == 0));
            let first = (pts + AUDIO_FRAME - 1) / AUDIO_FRAME;
            for index in first..(pts + HNS_PER_SEC / FPS + AUDIO_FRAME - 1) / AUDIO_FRAME {
                buffer.push_audio(0, packet(index * AUDIO_FRAME, true));
            }
        }
    }

    fn buffer() -> ReplayBuffer {
        let mut buffer = ReplayBuffer::new(5);
        buffer.set_format(format(64));
        buffer.set_audio_tracks(vec!["Desktop audio".into()]);
        buffer
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn tracks(path: &Path) -> Vec<SourceTrack> {
        mp4::read_tracks(&mut File::open(path).unwrap()).unwrap()
    }

    fn length(track: &SourceTrack) -> f64 {
        (track.duration_seconds() * 10.).round() / 10.
    }

    #[test]
    fn a_recording_starts_with_the_latest_keyframe_and_leaves_replay_alone() {
        let dir = tempfile::tempdir().unwrap();
        let mut buffer = buffer();
        capture(&mut buffer, 0..3);
        let recording = Recording::start().unwrap();
        recording.tap.send(source(dir.path()));
        buffer.attach(recording.tap.clone());
        capture(&mut buffer, 3..11);
        assert!(recording.elapsed().is_some());
        // Replay keeps its own length while the file has everything.
        let clip = buffer.snapshot(5 * HNS_PER_SEC).unwrap();
        assert_eq!(clip.video[0].pts, 5 * HNS_PER_SEC);
        buffer.detach();
        let saved = recording.finish().unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(saved.seconds, 9.);
        let tracks = tracks(&saved.path);
        assert_eq!((length(&tracks[0]), length(&tracks[1])), (9., 9.));
        assert_eq!(tracks[1].name, "Desktop audio");
        let names = names(dir.path());
        assert_eq!(names.len(), 1);
        assert!(names[0].starts_with("Match_") && names[0].ends_with(".mp4"));
    }

    #[test]
    fn a_new_format_continues_in_a_new_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut buffer = buffer();
        let recording = Recording::start().unwrap();
        recording.tap.send(source(dir.path()));
        buffer.attach(recording.tap.clone());
        capture(&mut buffer, 0..2);
        buffer.restart_video();
        buffer.set_format(format(128));
        capture(&mut buffer, 2..5);
        // Restarting capture, for example after a codec change, comes with a new buffer.
        drop(buffer);
        let mut buffer = self::buffer();
        recording.tap.send(source(dir.path()));
        buffer.attach(recording.tap.clone());
        capture(&mut buffer, 6..10);
        drop(buffer);
        recording.finish().unwrap_or_else(|e| panic!("{e}"));

        let mut files: Vec<_> = names(dir.path())
            .iter()
            .map(|name| {
                assert!(name.ends_with(".mp4"));
                let tracks = tracks(&dir.path().join(name));
                let Media::Video { width, .. } = tracks[0].media else {
                    panic!("missing video");
                };
                (length(&tracks[0]) as u32, width, tracks.len())
            })
            .collect();
        files.sort();
        assert_eq!(files, [(2, 64, 2), (3, 128, 2), (4, 64, 2)]);
    }

    #[test]
    fn late_and_missing_audio_stays_in_sync() {
        let dir = tempfile::tempdir().unwrap();
        let mut writer = Writer::default();
        writer.handle(source(dir.path())).unwrap();
        writer.handle(Event::Format(format(64))).unwrap();
        for frame in 0..4 * FPS {
            let pts = frame * HNS_PER_SEC / FPS;
            writer
                .handle(Event::Video(packet(pts, frame % FPS == 0)))
                .unwrap();
            if frame == 3 {
                writer
                    .handle(Event::AudioTracks(vec!["Mic".into(), "Discord".into()]))
                    .unwrap();
            }
            // Sound exists only in the third second.
            if frame / FPS == 2 {
                for index in 0..5 {
                    let packet = packet(pts + index * AUDIO_FRAME, true);
                    writer.handle(Event::Audio(0, packet)).unwrap();
                }
            }
        }
        writer.finish_file().unwrap();
        let path = writer.last_file.unwrap().path;
        let tracks = tracks(&path);
        // The source that never started has no track.
        assert_eq!(tracks.len(), 2);
        let bytes = fs::read(&path).unwrap();
        let sound = tracks[1]
            .samples
            .iter()
            .position(|sample| bytes[sample.offset as usize..][..sample.size as usize] != *SILENCE);
        let seconds = sound.unwrap() as f64 * 1024. / 48_000.;
        assert!((seconds - 2.).abs() < 0.03, "{seconds}");
    }

    #[test]
    fn a_long_pause_in_audio_starts_a_new_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut buffer = buffer();
        let recording = Recording::start().unwrap();
        recording.tap.send(source(dir.path()));
        buffer.attach(recording.tap.clone());
        capture(&mut buffer, 0..2);
        capture(&mut buffer, 3600..3602);
        drop(buffer);
        recording.finish().unwrap_or_else(|e| panic!("{e}"));
        for name in names(dir.path()) {
            let tracks = tracks(&dir.path().join(name));
            assert!(tracks[1].samples.len() < 200);
        }
    }

    #[test]
    fn a_write_error_is_reported_and_ends_the_recording() {
        let dir = tempfile::tempdir().unwrap();
        let blocked = dir.path().join("file");
        fs::write(&blocked, b"not a folder").unwrap();
        let (events, receiver) = mpsc::sync_channel(100);
        let tap = Tap {
            events,
            overflowed: Arc::default(),
        };
        tap.send(source(&blocked));
        let mut buffer = buffer();
        buffer.attach(tap);
        capture(&mut buffer, 0..2);
        let outcome = write(receiver, &AtomicBool::new(false));
        assert!(outcome.last_file.is_none());
        assert!(outcome.error.unwrap().starts_with("creating "));
        // Capture goes on without the recording.
        capture(&mut buffer, 2..5);
        assert!(buffer.buffered_seconds() > 4.);
    }

    #[test]
    fn a_disk_that_cannot_keep_up_keeps_what_was_queued() {
        let dir = tempfile::tempdir().unwrap();
        let (events, receiver) = mpsc::sync_channel(100);
        let overflowed = Arc::new(AtomicBool::new(false));
        let tap = Tap {
            events,
            overflowed: overflowed.clone(),
        };
        tap.send(source(dir.path()));
        let mut buffer = buffer();
        buffer.attach(tap);
        capture(&mut buffer, 0..5);
        assert!(overflowed.load(Ordering::Relaxed));
        let outcome = write(receiver, &overflowed);
        let error = outcome.error.unwrap();
        assert!(error.contains("too slow") && error.contains("Everything before that was saved"));
        assert!(!tracks(&outcome.last_file.unwrap().path).is_empty());
    }

    #[test]
    fn interrupted_recordings_are_repaired_and_active_ones_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let mut writer = Writer::default();
        writer.handle(source(dir.path())).unwrap();
        writer.handle(Event::Format(format(64))).unwrap();
        for frame in 0..35 {
            let pts = frame * HNS_PER_SEC / FPS;
            writer
                .handle(Event::Video(packet(pts, frame % FPS == 0)))
                .unwrap();
        }
        let partial = names(dir.path()).remove(0);
        assert!(partial.ends_with(".mp4.recording"), "{partial}");
        let later = SystemTime::now() + Duration::from_secs(60);
        // The lock of the writer above protects it from another recorder that starts now.
        repair_interrupted(dir.path(), later);
        assert_eq!(names(dir.path()), [partial.as_str()]);

        drop(writer);
        fs::write(dir.path().join("Empty.mp4.recording"), b"").unwrap();
        repair_interrupted(dir.path(), SystemTime::UNIX_EPOCH);
        assert_eq!(names(dir.path()).len(), 2);
        repair_interrupted(dir.path(), later);
        let repaired = names(dir.path());
        assert_eq!(repaired, [partial.trim_end_matches(".recording")]);
        assert_eq!(length(&tracks(&dir.path().join(&repaired[0]))[0]), 3.);
    }

    #[test]
    fn a_finished_file_never_replaces_a_clip_with_its_name() {
        let dir = tempfile::tempdir().unwrap();
        let mut writer = Writer::default();
        writer.handle(source(dir.path())).unwrap();
        writer.handle(Event::Format(format(64))).unwrap();
        writer.handle(Event::Video(packet(0, true))).unwrap();
        let stem = writer.segment.as_ref().unwrap().stem.clone();
        let clip = dir.path().join(format!("{stem}.mp4"));
        fs::write(&clip, b"clip").unwrap();
        writer.finish_file().unwrap();
        assert_eq!(fs::read(&clip).unwrap(), b"clip");
        assert_eq!(
            writer.last_file.unwrap().path,
            dir.path().join(format!("{stem}_2.mp4"))
        );
    }
}
