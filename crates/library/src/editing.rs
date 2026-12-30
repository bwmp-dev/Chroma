use std::path::{Path, PathBuf};
#[cfg(not(windows))]
use std::process::Command;

use tempfile::TempDir;

use crate::clips::track_label;

pub const FILMSTRIP_FRAMES: usize = 12;
/// Seeking lands on the keyframe before the requested time, and players' timestamps can sit a
/// little after the container's (B-frame delay), so asking for exactly a keyframe's time can
/// decode a whole extra second. Asking slightly later decodes only a few frames.
const KEYFRAME_MARGIN: f64 = 0.1;

/// The file name [`mix`] writes inside its folder.
pub const MIX_NAME: &str = "mix.mp4";

/// Whether the game and the mic are in the clip file; `None` for one without a track of its own.
#[derive(Debug, PartialEq)]
pub struct Sources {
    pub game: Option<bool>,
    pub mic: Option<bool>,
}

impl Sources {
    /// `saved` names the original audio tracks while some are left out of the file.
    pub fn of(current: &[String], saved: Option<&[String]>) -> Self {
        let available = saved.unwrap_or(current);
        let state = |name: &str| {
            available
                .iter()
                .any(|track| track == name)
                .then(|| current.iter().any(|track| track == name))
        };
        Self {
            game: state(protocol::DESKTOP_AUDIO_TRACK),
            mic: state(protocol::MIC_TRACK),
        }
    }

    /// The tracks to keep after toggling the game (or else the mic), or `None` to put every
    /// original track back.
    pub fn keep_after_toggle(&self, game: bool) -> Option<Vec<&'static str>> {
        let (mut game_in, mut mic_in) = (self.game, self.mic);
        let flipped = if game { &mut game_in } else { &mut mic_in };
        if let Some(present) = flipped {
            *present = !*present;
        }
        if game_in != Some(false) && mic_in != Some(false) {
            return None;
        }
        Some(
            [
                (game_in == Some(true)).then_some(protocol::DESKTOP_AUDIO_TRACK),
                (mic_in == Some(true)).then_some(protocol::MIC_TRACK),
            ]
            .into_iter()
            .flatten()
            .collect(),
        )
    }
}

/// Names of the clip's original audio tracks while some are muted, read from where they're saved.
/// Saved audio that can't be read shows as nothing muted.
pub fn saved_audio_names(clip: &Path) -> Option<Vec<String>> {
    let originals = protocol::muted_audio_path(clip);
    if !originals.exists() {
        return None;
    }
    media::trim::audio_track_names(&originals).ok()
}

/// The shortest range a trimmed copy can have, in seconds.
pub const MIN_TRIM: f64 = 0.1;

/// Moves the start or end of a trim range, keeping it inside the clip and no shorter than allowed.
pub fn set_edge(range: (f64, f64), start: bool, seconds: f64, duration: f64) -> (f64, f64) {
    let (from, to) = range;
    if start {
        (seconds.clamp(0.0, (to - MIN_TRIM).max(0.0)), to)
    } else {
        (
            from,
            seconds.clamp((from + MIN_TRIM).min(duration), duration),
        )
    }
}

/// Times for the trim strip: evenly spaced, each snapped back to a keyframe so it decodes fast.
pub fn filmstrip_times(duration: f64, keyframes: &[f64]) -> Vec<f64> {
    (0..FILMSTRIP_FRAMES)
        .map(|i| {
            let target = duration * (i as f64 + 0.5) / FILMSTRIP_FRAMES as f64;
            let keyframe = keyframes
                .iter()
                .copied()
                .filter(|&k| k <= target)
                .fold(0.0, f64::max);
            (keyframe + KEYFRAME_MARGIN).min(duration)
        })
        .collect()
}

/// The audio tracks with levels of their own, leaving out the mix when its parts are there.
pub fn channels(names: &[String]) -> Vec<(usize, String)> {
    let sources: Vec<_> = names
        .iter()
        .enumerate()
        .filter_map(|(i, name)| match name.as_str() {
            protocol::DESKTOP_AUDIO_TRACK => Some((i, "Game".into())),
            protocol::DISCORD_TRACK => Some((i, "Discord".into())),
            protocol::GAME_TRACK => Some((i, "Game".into())),
            protocol::APP_TRACK => Some((i, "App".into())),
            protocol::MIC_TRACK => Some((i, "Mic".into())),
            _ => None,
        })
        .collect();
    if !sources.is_empty() {
        return sources;
    }
    names
        .first()
        .map(|name| {
            vec![(
                0,
                if name.is_empty() || name == "Desktop + mic" {
                    "Volume".into()
                } else {
                    track_label(name, 0)
                },
            )]
        })
        .unwrap_or_default()
}

/// Copies a clip with its audio tracks mixed into one, each at its level in percent. The folder
/// holds [`MIX_NAME`] and is deleted when dropped.
pub fn mix(source: &Path, levels: &[(usize, u32)]) -> anyhow::Result<TempDir> {
    let dir = tempfile::Builder::new().prefix("chroma-mix-").tempdir()?;
    let output = dir.path().join(MIX_NAME);
    #[cfg(windows)]
    media::export::mix_audio(source, &output, levels)?;
    #[cfg(not(windows))]
    mix_ffmpeg(source, &output, levels)?;
    Ok(dir)
}

pub fn join(clips: &[PathBuf], destination: &Path) -> anyhow::Result<()> {
    let mut mixes = Vec::new();
    let mut sources = Vec::with_capacity(clips.len());
    for clip in clips {
        if media::join::has_standard_audio(clip)? {
            sources.push(clip.clone());
        } else {
            let mixed = mix(clip, &[(0, 100)])?;
            sources.push(mixed.path().join(MIX_NAME));
            mixes.push(mixed);
        }
    }
    media::join::join(&sources, destination, |_| Ok(()))
}

/// Saves a part of a clip as `destination`. Returns how to describe the new file.
pub fn trim(
    source: &Path,
    destination: &Path,
    (start, end): (f64, f64),
    mut progress: impl FnMut(u32),
) -> anyhow::Result<String> {
    let mut last = None;
    let cut = media::trim::trim(source, destination, start, end, |value| {
        let percent = (value * 100.0) as u32;
        if last.replace(percent) != Some(percent) {
            progress(percent);
        }
        Ok(())
    })?;
    let name = destination.file_name().unwrap_or_default().display();
    let saved = format!("Saved {name} ({:.1} s)", cut.end - cut.start);
    Ok(match cut.inexact {
        Some(reason) => format!(
            "{saved}. It starts {:.1} s early, because the video couldn't be encoded: {reason}",
            start - cut.start
        ),
        None => saved,
    })
}

#[cfg(not(windows))]
fn mix_ffmpeg(source: &Path, output: &Path, levels: &[(usize, u32)]) -> anyhow::Result<()> {
    let mut filter = String::new();
    for (i, (track, gain)) in levels.iter().enumerate() {
        filter.push_str(&format!("[0:a:{track}]volume={gain}/100[a{i}];"));
    }
    for i in 0..levels.len() {
        filter.push_str(&format!("[a{i}]"))
    }
    filter.push_str(&format!(
        "amix=inputs={}:normalize=0:duration=longest[out]",
        levels.len()
    ));
    let mut cmd = Command::new("ffmpeg");
    let result = cmd
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-protocol_whitelist",
            "file",
            "-i",
        ])
        .arg(source)
        .arg("-filter_complex")
        .arg(filter)
        .args([
            "-map",
            "0:v:0",
            "-map",
            "[out]",
            "-c:v",
            "copy",
            "-c:a",
            "aac",
            "-b:a",
            "192k",
            // The recorder's own format, which joining needs.
            "-ar",
            "48000",
            "-ac",
            "2",
            "-metadata:s:a:0",
            "handler_name=Mix",
        ])
        .arg(output)
        .output()
        .map_err(|_| anyhow::anyhow!("Install FFmpeg on PATH to adjust audio levels."))?;
    anyhow::ensure!(
        result.status.success(),
        "Could not mix this clip. Reset levels to use its original audio."
    );
    Ok(())
}

pub fn encode_for_sharing(
    source: &Path,
    path: &Path,
    start: f64,
    end: f64,
    audio: Option<u32>,
    available: u64,
    progress: impl FnMut(f32) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    // Always flatten the selected range, even if the original fits. It can contain isolated mics.
    let budget = available.min(((end - start) * 2_500_000.0).ceil() as u64);
    media::export::export(source, path, start, end, budget, audio, progress)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    use std::process::Command;

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    #[test]
    fn muting_removes_tracks_and_unmuting_restores_all() {
        let all = names(&["Desktop + mic", "Desktop audio", "Microphone"]);
        let full = Sources::of(&all, None);
        assert_eq!(full.game, Some(true));
        assert_eq!(full.keep_after_toggle(false), Some(vec!["Desktop audio"]));
        assert_eq!(full.keep_after_toggle(true), Some(vec!["Microphone"]));

        let mic_muted = Sources::of(&names(&["Desktop audio"]), Some(&all));
        assert_eq!(
            mic_muted,
            Sources {
                game: Some(true),
                mic: Some(false)
            }
        );
        assert_eq!(mic_muted.keep_after_toggle(false), None);
        assert_eq!(mic_muted.keep_after_toggle(true), Some(vec![]));
    }

    #[test]
    fn mixed_or_single_tracks_offer_only_what_exists() {
        let mixed = Sources::of(&names(&["Desktop + mic"]), None);
        assert_eq!(
            mixed,
            Sources {
                game: None,
                mic: None
            }
        );
        let desktop_only = Sources::of(&names(&["Desktop audio"]), None);
        assert_eq!(desktop_only.mic, None);
        assert_eq!(desktop_only.keep_after_toggle(true), Some(vec![]));
        let silenced = Sources::of(&[], Some(&names(&["Desktop audio"])));
        assert_eq!(silenced.keep_after_toggle(true), None);
    }

    #[test]
    fn filmstrip_frames_snap_back_to_keyframes() {
        let keyframes = [0.0, 1.0, 2.0, 3.0];
        let times = filmstrip_times(4.0, &keyframes);
        assert_eq!(times.len(), FILMSTRIP_FRAMES);
        let expected: Vec<f64> = keyframes
            .iter()
            .flat_map(|k| {
                std::iter::repeat_n(k + KEYFRAME_MARGIN, FILMSTRIP_FRAMES / keyframes.len())
            })
            .collect();
        assert_eq!(times, expected);
    }

    #[test]
    fn typed_edges_keep_the_shortest_range() {
        assert_eq!(set_edge((2., 5.), true, 9., 10.), (4.9, 5.));
        assert_eq!(set_edge((2., 5.), false, 0., 10.), (2., 2.1));
        assert_eq!(set_edge((2., 5.), false, 99., 10.), (2., 10.));
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "uses FFmpeg to create and independently measure the audio fixture"]
    fn native_mix_applies_gains_without_reencoding_video() {
        fn amplitude(path: &Path, track: usize, hz: f64) -> f64 {
            let result = Command::new("ffmpeg")
                .args(["-v", "error", "-nostdin", "-i"])
                .arg(path)
                .args([
                    "-map",
                    &format!("0:a:{track}"),
                    "-ss",
                    "1",
                    "-t",
                    "1",
                    "-ac",
                    "1",
                    "-ar",
                    "48000",
                    "-f",
                    "f32le",
                    "pipe:1",
                ])
                .output()
                .unwrap();
            assert!(result.status.success());
            assert_eq!(result.stdout.len(), 48000 * 4);
            let mut sum = (0., 0.);
            for (i, &bytes) in result.stdout.as_chunks::<4>().0.iter().enumerate() {
                let sample = f32::from_le_bytes(bytes) as f64;
                let (s, c) = (std::f64::consts::TAU * hz * i as f64 / 48000.).sin_cos();
                sum.0 += s * sample;
                sum.1 += c * sample;
            }
            sum.0.hypot(sum.1)
        }
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("levels.mp4");
        let status = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-nostdin",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x180:rate=30",
                "-f",
                "lavfi",
                "-i",
                "anullsrc=r=48000:cl=stereo",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=880:sample_rate=48000",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=1330:sample_rate=48000",
                "-map",
                "0:v",
                "-map",
                "1:a",
                "-map",
                "2:a",
                "-map",
                "3:a",
                "-map",
                "4:a",
                "-t",
                "3",
                "-ac",
                "2",
                "-c:v",
                "libx264",
                "-bf",
                "0",
                "-c:a",
                "aac",
            ])
            .arg(&source)
            .status()
            .unwrap();
        assert!(status.success());
        let mixed = mix(&source, &[(1, 70), (2, 110), (3, 45)]).unwrap();
        let path = mixed.path().join(MIX_NAME);
        let shared = dir.path().join("shared.mp4");
        for input in [&source, &path] {
            let audio = media::trim::probe(input).unwrap().audio_indices[0];
            encode_for_sharing(input, &shared, 0.3, 2.6, Some(audio), 500_000, |_| Ok(())).unwrap();
            let info = media::trim::probe(&shared).unwrap();
            assert_eq!(info.audio_tracks.len(), 1);
            assert!((info.duration - 2.3).abs() < 0.1);
            assert!(shared.metadata().unwrap().len() <= 500_000);
            if input == &path {
                let gain = amplitude(&shared, 0, 1330.) / amplitude(&source, 3, 1330.);
                assert!((gain - 0.45).abs() < 0.05, "shared gain {gain}");
            }
            std::fs::remove_file(&shared).unwrap();
        }
        let video = |file: &Path| {
            let out = Command::new("ffmpeg")
                .args(["-v", "error", "-nostdin", "-i"])
                .arg(file)
                .args(["-map", "0:v", "-c:v", "copy", "-f", "hash", "pipe:1"])
                .output()
                .unwrap();
            assert!(out.status.success());
            out.stdout
        };
        assert_eq!(video(&path), video(&source));
        for (track, hz, want) in [(1, 440., 0.70), (2, 880., 1.10), (3, 1330., 0.45)] {
            let got = amplitude(&path, 0, hz) / amplitude(&source, track, hz);
            println!("Track {track}, measured gain {got:.4}");
            assert!((got - want).abs() < 0.03, "gain {got}, expected {want}");
        }
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires FFmpeg, Windows Media Foundation and an interactive D3D11 session"]
    fn playback_seeks_in_original_and_remixed_clips() {
        use std::{
            sync::mpsc,
            time::{Duration, Instant},
        };

        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("three audio tracks.mp4");
        let status = Command::new("ffmpeg")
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
                "anullsrc=r=48000:cl=stereo",
                "-t",
                "4",
                "-map",
                "0:v",
                "-map",
                "1:a",
                "-map",
                "1:a",
                "-map",
                "1:a",
                "-c:v",
                "libx264",
                "-bf",
                "0",
                "-g",
                "30",
                "-c:a",
                "aac",
            ])
            .arg(&source)
            .status()
            .unwrap();
        assert!(status.success());
        let original = std::fs::read(&source).unwrap();
        let mixed = mix(&source, &[(1, 70), (2, 110)]).unwrap();
        for (path, count) in [(source.clone(), 3), (mixed.path().join(MIX_NAME), 1)] {
            let info = media::trim::probe(&path).unwrap();
            assert_eq!(info.audio_indices.len(), count);
            let (events, receiver) = mpsc::sync_channel(4);
            let player =
                media::player::Player::open(path, 160, info.audio_indices, events).unwrap();
            player.seek(1.);
            player.play();
            let mut frames = 0;
            let mut paused = false;
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                assert!(Instant::now() < deadline, "timed out waiting for playback");
                match receiver.recv_timeout(Duration::from_secs(4)).unwrap() {
                    media::player::PlayerEvent::Frame(frame) => {
                        assert_eq!(frame.width, 160);
                        frames += 1;
                    }
                    media::player::PlayerEvent::Status { time, playing, .. } => {
                        if !paused && playing && time > 1.5 && frames > 2 {
                            player.pause();
                            player.seek(0.5);
                            paused = true;
                        } else if paused && !playing && (time - 0.5).abs() < 0.1 {
                            break;
                        }
                    }
                    media::player::PlayerEvent::Error(e) => panic!("{e}"),
                }
            }
        }
        assert_eq!(std::fs::read(source).unwrap(), original);
    }

    #[test]
    fn choose_sources_without_double_counting_the_mix() {
        let tracks = vec![
            "Desktop + mic".into(),
            protocol::DESKTOP_AUDIO_TRACK.into(),
            protocol::MIC_TRACK.into(),
        ];
        assert_eq!(
            channels(&tracks),
            vec![(1, "Game".into()), (2, "Mic".into())]
        );
        assert_eq!(channels(&tracks[..1]), vec![(0, "Volume".into())]);
        assert!(channels(&[]).is_empty());
        let tracks = [
            "Mix",
            protocol::GAME_TRACK,
            protocol::DISCORD_TRACK,
            protocol::MIC_TRACK,
        ]
        .map(str::to_string);
        assert_eq!(
            channels(&tracks),
            vec![(1, "Game".into()), (2, "Discord".into()), (3, "Mic".into())]
        );
    }
}
