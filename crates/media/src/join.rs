//! Joins clips into one, copying whatever has the same format in all of them.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use bytes::Bytes;

use crate::mp4::{self, Media, Sample, SampleEntry, SourceTrack, Stored, Track};
use crate::reencode::Part;
use crate::trim::{encode_parts, stored_range, video_track};

const AUDIO_RATE: u32 = 48_000;
const AUDIO_FRAME: u32 = 1024;
/// A frame of silence in stereo AAC-LC.
const SILENCE: [u8; 9] = [33, 0, 73, 144, 2, 25, 0, 35, 128];

struct Input {
    path: PathBuf,
    file: Arc<File>,
    tracks: Vec<SourceTrack>,
    seconds: f64,
}

impl Input {
    fn open(path: &Path) -> Result<Self> {
        let read = || -> Result<Self> {
            let mut file = File::open(path)?;
            let tracks = mp4::read_tracks(&mut file)?;
            let seconds = video_track(&tracks)?.duration_seconds();
            ensure!(seconds > 0.0, "the clip has no frames");
            Ok(Self {
                path: path.into(),
                file: Arc::new(file),
                tracks,
                seconds,
            })
        };
        read().with_context(|| format!("reading {}", path.display()))
    }

    fn video(&self) -> Result<&SourceTrack> {
        video_track(&self.tracks)
    }

    fn audio(&self) -> Vec<&SourceTrack> {
        self.tracks
            .iter()
            .filter(|t| t.media == Media::Audio)
            .collect()
    }

    /// The track that players use, which has all sources mixed.
    fn main_audio(&self) -> Option<&SourceTrack> {
        let audio = self.audio();
        audio.iter().find(|t| t.enabled).or(audio.first()).copied()
    }
}

fn is_standard(track: &SourceTrack) -> bool {
    track.timescale == AUDIO_RATE && !track.reordered && mp4::is_standard_audio(&track.entry)
}

/// Whether the sound of a clip can be joined without mixing it into a new track first.
pub fn has_standard_audio(path: &Path) -> Result<bool> {
    Ok(Input::open(path)?.main_audio().is_none_or(is_standard))
}

/// Writes the clips one after another. Clips with another size or codec than the first are
/// encoded again with all others. Every separate audio track is kept if all clips have the same
/// ones, and only the mix otherwise. Reports progress from 0 to 1, and stops if that fails.
pub fn join(
    clips: &[PathBuf],
    destination: &Path,
    mut progress: impl FnMut(f32) -> Result<()>,
) -> Result<()> {
    ensure!(clips.len() > 1, "there is nothing to join");
    let inputs = clips
        .iter()
        .map(|path| Input::open(path))
        .collect::<Result<Vec<_>>>()?;
    let videos = inputs
        .iter()
        .map(Input::video)
        .collect::<Result<Vec<_>>>()?;
    let (picture, _partial) = if videos.iter().all(|video| can_copy(video, videos[0])) {
        let mut picture = stored_range(&inputs[0].file, videos[0], 0.0, f64::INFINITY);
        for (input, video) in inputs.iter().zip(&videos).skip(1) {
            let more = stored_range(&input.file, video, 0.0, f64::INFINITY);
            picture.samples.extend(more.samples);
        }
        (picture, None)
    } else {
        let parts: Vec<_> = inputs
            .iter()
            .map(|input| Part {
                path: &input.path,
                start: 0.0,
                end: input.seconds,
            })
            .collect();
        let (picture, partial) = encode_parts(&parts, &videos, destination, &mut progress)?;
        (picture, Some(partial))
    };

    let mut tracks = vec![picture];
    let audio: Vec<_> = inputs.iter().map(Input::audio).collect();
    let same_sources = audio.iter().all(|tracks| {
        tracks.len() == audio[0].len()
            && tracks
                .iter()
                .zip(&audio[0])
                .all(|(track, first)| track.name == first.name && is_standard(track))
    });
    if same_sources {
        for index in 0..audio[0].len() {
            let sources: Vec<_> = audio.iter().map(|tracks| Some(tracks[index])).collect();
            tracks.push(join_audio(&inputs, &sources, audio[0][index].enabled)?);
        }
    } else if audio.iter().any(|tracks| !tracks.is_empty()) {
        let sources: Vec<_> = inputs.iter().map(Input::main_audio).collect();
        tracks.push(join_audio(&inputs, &sources, true)?);
    }
    mp4::write_file(destination, &tracks)?;
    progress(1.0)
}

fn can_copy(video: &SourceTrack, first: &SourceTrack) -> bool {
    !video.reordered
        && video.samples.first().is_some_and(|s| s.sync)
        && (video.media, video.timescale, &video.entry)
            == (first.media, first.timescale, &first.entry)
}

/// Joins one audio track of each clip, with silence where there is none.
fn join_audio(
    inputs: &[Input],
    sources: &[Option<&SourceTrack>],
    enabled: bool,
) -> Result<Track<Stored>> {
    let first = sources
        .iter()
        .flatten()
        .next()
        .context("no clip has sound")?;
    let mut samples: Vec<Sample<Stored>> = Vec::new();
    let (mut filled, mut seconds) = (0u64, 0.0);
    for (input, source) in inputs.iter().zip(sources) {
        seconds += input.seconds;
        // Counted from the start, so that the sound doesn't drift from the picture.
        let end = (seconds * f64::from(AUDIO_RATE)).round() as u64;
        let near = |filled: u64| filled + u64::from(AUDIO_FRAME / 2) <= end;
        if let Some(track) = source {
            ensure!(
                is_standard(track),
                "the sound of {} has another format",
                input.path.display()
            );
            for sample in stored_range(&input.file, track, 0.0, f64::INFINITY).samples {
                if !near(filled) {
                    break;
                }
                filled += u64::from(sample.duration);
                samples.push(sample);
            }
        }
        while near(filled) {
            filled += u64::from(AUDIO_FRAME);
            samples.push(Sample {
                duration: AUDIO_FRAME,
                sync: true,
                data: Stored::Memory(Bytes::from_static(&SILENCE)),
            });
        }
    }
    Ok(Track {
        media: Media::Audio,
        name: first.name.clone(),
        timescale: AUDIO_RATE,
        entry: SampleEntry::Raw(first.entry.clone()),
        enabled,
        samples,
    })
}
