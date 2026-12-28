use std::path::PathBuf;

use anyhow::{Context, Result, bail, ensure};
use chroma_media::{
    frame::FrameReader,
    player::{Player, PlayerEvent},
    trim,
};

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let path = PathBuf::from(args.next().context("expected a test MP4")?);
    let codec = match args.next().as_deref().and_then(|s| s.to_str()) {
        Some("h264") => "avc1",
        Some("hevc") => "hvc1",
        Some("av1") => "av01",
        _ => bail!("expected h264, hevc or av1"),
    };
    let info = trim::probe(&path)?;
    ensure!(info.video_codec == codec, "unexpected video format");
    ensure!(
        info.audio_tracks.is_empty(),
        "unexpected audio in silent test"
    );
    ensure!(
        info.width > 0 && info.height == 720,
        "unexpected recording size"
    );

    let mut reader = FrameReader::open(&path, 0)?;
    let mut count = 0;
    let mut blue = 0;
    let mut first_x = None;
    let mut moved = false;
    while let Some((_, frame)) = reader.next(|_| true)? {
        ensure!(
            (frame.width, frame.height) == (info.width, info.height),
            "decoded {}x{} instead of {}x{}",
            frame.width,
            frame.height,
            info.width,
            info.height
        );
        // The moving gold bar crosses the middle row of the blue test window.
        let width = frame.width as usize;
        let start = frame.height as usize / 2 * width;
        let row = &frame.bgra.as_chunks::<4>().0[start..start + width];
        let mut gold = None;
        for (x, &[b, g, r, _]) in row.iter().enumerate() {
            if b > 145 && g > 100 && r < 65 {
                blue += 1;
            }
            if r > 190 && g > 155 && b < 75 {
                gold.get_or_insert(x);
            }
        }
        if let Some(x) = gold {
            moved |= first_x.get_or_insert(x).abs_diff(x) > width / 10;
        }
        count += 1;
    }
    ensure!(count >= 40, "only {count} frames decoded");
    ensure!(
        blue > count * info.width as usize / 3,
        "missing blue test background"
    );
    ensure!(moved, "no movement of the gold bar");
    println!("Chroma decoded {count} {codec} frames with the expected colors and motion");
    drop(reader);
    let (tx, rx) = std::sync::mpsc::sync_channel(4);
    let player = Player::open(path.clone(), 320, Vec::new(), tx)?;
    player.seek(0.4);
    player.play();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut played = 0;
    let mut advanced = false;
    while played < 3 || !advanced {
        match rx.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))? {
            PlayerEvent::Frame(frame) => {
                ensure!(
                    frame.width == 320 && frame.height == (info.height * 320 / info.width) & !1,
                    "player showed {}x{} instead of the recorded aspect ratio",
                    frame.width,
                    frame.height
                );
                played += 1;
            }
            PlayerEvent::Status { time, playing, .. } => advanced |= playing && time > 0.6,
            PlayerEvent::Error(error) => bail!("playback failed: {error}"),
        }
    }
    drop(player);
    println!("Native playback passed");
    if let Some(target) = args.next() {
        let output = PathBuf::from(target);
        ensure!(!output.exists(), "expected a new export path");
        chroma_media::export::export(&path, &output, 0.1, 1.6, 1_000_000, None, |_| Ok(()))?;
        let trimmed = trim::probe(&output)?;
        ensure!(
            trimmed.video_codec == "avc1"
                && trimmed.width == info.width
                && trimmed.height == info.height
                && (trimmed.duration - 1.5).abs() < 0.15,
            "unexpected export {} {}x{}, {}s",
            trimmed.video_codec,
            trimmed.width,
            trimmed.height,
            trimmed.duration
        );
        let preview = chroma_media::frame::frame_at(&output, 0.5, 160)?;
        ensure!(preview.width == 160, "export seek failed");
        println!("H.264 export and thumbnail seek passed");
    }
    Ok(())
}
