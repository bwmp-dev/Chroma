#![cfg(target_os = "linux")]

use chroma_media as media;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let directory = std::env::temp_dir().join(format!(
            "chroma-linux-media-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&directory).unwrap();
        let fixture = Self(directory);
        let output = Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x180:rate=30",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000",
                "-t",
                "3",
                "-c:v",
                "libx264",
                "-bf",
                "0",
                "-g",
                "30",
                "-c:a",
                "aac",
                "-ac",
                "2",
                "-movflags",
                "+faststart",
            ])
            .arg(fixture.source())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        fixture
    }
    fn source(&self) -> PathBuf {
        self.0.join("source with spaces.mp4")
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

fn decode(path: &Path) {
    let output = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-i"])
        .arg(path)
        .args(["-f", "null", "-"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn decodes_thumbnails_and_rewinds_sequential_frames() {
    let fixture = Fixture::new();
    let frame = media::frame::frame_at(&fixture.source(), 1.5, 160).unwrap();
    assert_eq!(
        (frame.width, frame.height, frame.bgra.len()),
        (160, 90, 160 * 90 * 4)
    );
    assert!(
        frame
            .bgra
            .as_chunks::<4>()
            .0
            .iter()
            .all(|pixel| pixel[3] == 255)
    );
    let mut reader = media::frame::FrameReader::open(&fixture.source(), 160).unwrap();
    let (first, _) = reader.next(|time| time >= 1.0).unwrap().unwrap();
    assert!((1.0..1.04).contains(&first));
    while reader.next(|_| false).unwrap().is_some() {}
    reader.rewind().unwrap();
    assert!(reader.next(|_| true).unwrap().unwrap().0 < 0.04);
}

#[test]
fn exports_selected_audio_under_the_limit_and_preserves_source() {
    let fixture = Fixture::new();
    let source = fixture.source();
    let original = std::fs::read(&source).unwrap();
    let info = media::trim::probe(&source).unwrap();
    for audio in [Some(info.audio_indices[0]), None] {
        let path = fixture.0.join(if audio.is_some() {
            "audio.mp4"
        } else {
            "silent.mp4"
        });
        let mut progress = 0.0;
        let written = media::export::export(&source, &path, 0.5, 2.5, 150_000, audio, |value| {
            progress = value;
            Ok(())
        })
        .unwrap();
        assert!(written <= 150_000);
        assert_eq!(progress, 1.0);
        let exported = media::trim::probe(&path).unwrap();
        assert!((exported.duration - 2.0).abs() < 0.1);
        assert_eq!(exported.audio_tracks.len(), usize::from(audio.is_some()));
        decode(&path);
    }
    assert_eq!(std::fs::read(source).unwrap(), original);
}

#[test]
fn player_seeks_plays_pauses_and_stops_with_a_full_event_queue() {
    let fixture = Fixture::new();
    let (events, receiver) = mpsc::sync_channel(4);
    let player = media::player::Player::open(fixture.source(), 160, Vec::new(), events).unwrap();
    player.seek(1.0);
    player.play();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut frame = false;
    let mut advancing = false;
    while Instant::now() < deadline && (!frame || !advancing) {
        let event = match receiver.recv_timeout(Duration::from_secs(1)) {
            Ok(event) => event,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(error) => panic!("player disconnected: {error}"),
        };
        match event {
            media::player::PlayerEvent::Frame(value) => {
                assert_eq!(value.width, 160);
                frame = true;
            }
            media::player::PlayerEvent::Status { time, playing, .. } => {
                advancing |= playing && time >= 1.0;
            }
            media::player::PlayerEvent::Error(error) => panic!("{error}"),
        }
    }
    assert!(frame && advancing);
    player.pause();
    std::thread::sleep(Duration::from_millis(200));
    let stopping = Instant::now();
    drop(player);
    assert!(stopping.elapsed() < Duration::from_secs(2));
}
