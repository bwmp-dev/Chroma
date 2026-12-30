//! Cuts, joins and GIFs of real videos, checked with FFmpeg.
#![cfg(any(windows, target_os = "linux"))]

use std::path::{Path, PathBuf};
use std::process::Command;

use chroma_media::{gif, join, trim};

fn ffmpeg(arguments: &[&str], path: &Path) {
    let made = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-y"])
        .args(arguments)
        .arg(path)
        .output()
        .unwrap();
    assert!(
        made.status.success(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );
}

/// A clip whose brightness tells the time: each frame is 2 brighter than the one before.
fn clip(folder: &Path, name: &str, size: &str, codec: &[&str], audio: bool) -> PathBuf {
    let path = folder.join(name);
    let picture =
        format!("color=black:size={size}:rate=30,format=yuv420p,geq=lum='16+2*N':cb=128:cr=128");
    let mut arguments = vec!["-f", "lavfi", "-i", &picture];
    if audio {
        arguments.extend(["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000"]);
        arguments.extend(["-ac", "2", "-c:a", "aac"]);
    }
    arguments.extend(["-t", "3", "-g", "30", "-bf", "0"]);
    arguments.extend(codec);
    ffmpeg(&arguments, &path);
    path
}

const H264: [&str; 4] = ["-c:v", "libx264", "-crf", "10"];

/// The number of each frame in the clip it came from, by its brightness in the center.
fn frames(path: &Path) -> Vec<i32> {
    let output = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-i"])
        .arg(path)
        .args(["-vf", "crop=16:16,scale=2:2", "-fps_mode", "passthrough"])
        .args(["-pix_fmt", "yuv420p", "-f", "rawvideo", "-"])
        .output()
        .unwrap();
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
        .stdout
        .as_chunks::<6>()
        .0
        .iter()
        .map(|frame| (i32::from(frame[0]) - 16).div_euclid(2))
        .collect()
}

#[track_caller]
fn assert_frames(path: &Path, expected: impl Iterator<Item = i32>) {
    let (found, expected) = (frames(path), expected.collect::<Vec<_>>());
    assert_eq!(found.len(), expected.len(), "{found:?}");
    for (found, expected) in found.iter().zip(&expected) {
        assert!((found - expected).abs() <= 1, "{found} is not {expected}");
    }
}

fn decodes(path: &Path) {
    ffmpeg(
        &["-i", path.to_str().unwrap(), "-f", "null"],
        Path::new("-"),
    );
}

#[test]
#[ignore = "requires FFmpeg and a video encoder"]
fn a_trimmed_copy_starts_at_the_chosen_frame() {
    let folder = tempfile::tempdir().unwrap();
    let source = clip(folder.path(), "source.mp4", "640x360", &H264, true);
    let copy = folder.path().join("copy.mp4");
    let original = std::fs::read(&source).unwrap();
    let mut last = 0.0;
    let cut = trim::trim(&source, &copy, 1.5, 2.5, |value| {
        assert!(value >= last);
        last = value;
        Ok(())
    })
    .unwrap();
    assert_eq!((cut.start, cut.end, cut.inexact), (1.5, 2.5, None));
    assert!(last > 0.5);
    assert_frames(&copy, 45..75);
    decodes(&copy);
    let info = trim::probe(&copy).unwrap();
    assert!((info.duration - 1.0).abs() < 1e-3, "{}", info.duration);
    assert_eq!((info.width, info.height), (640, 360));
    assert_eq!(info.audio_tracks.len(), 1);

    // A keyframe needs no encoding.
    let cut = trim::trim(&source, &copy, 1.0, 2.0, |_| panic!("encoded")).unwrap();
    assert_eq!(cut.start, 1.0);
    assert_frames(&copy, 30..60);

    let stopped = trim::trim(&source, &copy, 0.5, 2.0, |_| anyhow::bail!("stopped"));
    assert_eq!(stopped.unwrap_err().to_string(), "stopped");
    assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 2);
    assert_eq!(std::fs::read(&source).unwrap(), original);
}

#[test]
#[ignore = "requires FFmpeg and a video encoder"]
fn frames_stored_out_of_order_are_encoded_again() {
    let folder = tempfile::tempdir().unwrap();
    let codec = ["-c:v", "libx264", "-crf", "10", "-bf", "2"];
    let source = clip(folder.path(), "source.mp4", "640x360", &codec, true);
    let copy = folder.path().join("copy.mp4");
    let cut = trim::trim(&source, &copy, 1.0, 2.0, |_| Ok(())).unwrap();
    assert_eq!(cut.inexact, None);
    // Media Foundation shows such clips a few frames late, in the player too.
    let first = frames(&copy)[0];
    assert!((28..=30).contains(&first), "{first}");
    assert_frames(&copy, first..first + 30);
}

#[test]
#[ignore = "requires FFmpeg and a video encoder"]
fn matching_clips_are_joined_without_encoding() {
    let folder = tempfile::tempdir().unwrap();
    let one = clip(folder.path(), "one.mp4", "640x360", &H264, true);
    let two = clip(folder.path(), "two.mp4", "640x360", &H264, true);
    let joined = folder.path().join("joined.mp4");
    let progress = |value| {
        assert_eq!(value, 1.0, "encoded");
        Ok(())
    };
    join::join(&[one, two], &joined, progress).unwrap();
    assert_frames(&joined, (0..90).chain(0..90));
    decodes(&joined);
    assert!((trim::probe(&joined).unwrap().duration - 6.0).abs() < 1e-3);
}

#[test]
#[ignore = "requires FFmpeg and a video encoder"]
fn different_clips_are_joined_at_the_largest_size() {
    let folder = tempfile::tempdir().unwrap();
    let wide = clip(folder.path(), "wide.mp4", "640x360", &H264, true);
    let tall = clip(folder.path(), "tall.mp4", "180x320", &H264, false);
    let joined = folder.path().join("joined.mp4");
    assert!(join::has_standard_audio(&wide).unwrap());
    join::join(&[tall, wide], &joined, |_| Ok(())).unwrap();
    let info = trim::probe(&joined).unwrap();
    assert_eq!((info.width, info.height), (640, 360));
    assert!((info.duration - 6.0).abs() < 1e-3, "{}", info.duration);
    assert_eq!(info.audio_tracks.len(), 1);
    assert_frames(&joined, (0..90).chain(0..90));
    decodes(&joined);

    // The narrow clip has black bars and silence, and the sound starts with the second one.
    let measure = |arguments: &[&str]| {
        let output = Command::new("ffmpeg")
            .args(["-nostdin", "-v", "error", "-i"])
            .arg(&joined)
            .args(arguments)
            .arg("-")
            .output()
            .unwrap();
        assert!(output.stderr.is_empty());
        output.stdout
    };
    let bar = measure(&[
        "-ss",
        "2",
        "-frames:v",
        "1",
        "-vf",
        "crop=40:40:0:0",
        "-pix_fmt",
        "gray",
        "-f",
        "rawvideo",
    ]);
    assert!(bar.iter().all(|&y| y < 20), "{bar:?}");
    let sound = measure(&["-map", "0:a", "-ac", "1", "-ar", "48000", "-f", "s16le"]);
    let loudest = |from: f64, to: f64| {
        let at = |seconds: f64| (seconds * 48_000.0) as usize * 2;
        let range = sound[at(from)..at(to)].as_chunks::<2>().0.iter();
        range.map(|&s| i16::from_le_bytes(s).unsigned_abs()).max()
    };
    assert_eq!(loudest(0.1, 2.9), Some(0));
    assert!(loudest(3.1, 3.3) > Some(1000));
}

#[test]
#[ignore = "requires FFmpeg and a video encoder"]
fn a_gif_has_the_chosen_part_at_its_speed() {
    let folder = tempfile::tempdir().unwrap();
    let source = clip(folder.path(), "source.mp4", "1280x720", &H264, true);
    let made = folder.path().join("clip.gif");
    let bytes = gif::export(&source, &made, 1.5, 2.5, |_| Ok(())).unwrap();
    assert_eq!(bytes, std::fs::metadata(&made).unwrap().len());
    let found = frames(&made);
    assert_eq!(found.len(), 15, "{found:?}");
    let mut options = ::gif::DecodeOptions::new();
    options.set_color_output(::gif::ColorOutput::Indexed);
    let mut decoder = options
        .read_info(std::fs::File::open(&made).unwrap())
        .unwrap();
    assert_eq!((decoder.width(), decoder.height()), (480, 270));
    let mut length = 0;
    while let Some(frame) = decoder.read_next_frame().unwrap() {
        length += u32::from(frame.delay);
    }
    assert_eq!(length, 100);

    for (index, found) in (0..).zip(&found) {
        let expected = 45 + 2 * index;
        assert!((found - expected).abs() <= 4, "{found} is not {expected}");
    }

    let stopped = gif::export(&source, &made, 0.0, 1.0, |_| anyhow::bail!("stopped"));
    assert!(stopped.is_err());
    assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 2);
    assert!(gif::export(&source, &made, 0.0, 90.0, |_| Ok(())).is_err());
}
