use super::{ALL_STREAMS, VIDEO_STREAM, add_audio, pcm_type, stream_count};
use crate::frame::{ComScope, media_foundation, mp4_stream};
use anyhow::{Context, Result, ensure};
use std::path::Path;
use windows::Win32::Media::MediaFoundation::*;
use windows::core::HSTRING;

const RATE: i64 = 48_000;
const CLOCK: i64 = 10_000_000;
const BLOCK: usize = 1024;

// Each reader has just one selected stream. This keeps buffering bounded even
// if a source ends early or the file stores the tracks in different chunks.
struct Input {
    reader: IMFSourceReader,
    stream: u32,
}

impl Input {
    fn new(path: &HSTRING, audio: Option<(u32, &IMFMediaType)>) -> Result<Self> {
        unsafe {
            let reader = MFCreateSourceReaderFromURL(path, None)?;
            reader.SetStreamSelection(ALL_STREAMS, false)?;
            let stream = if let Some((index, pcm)) = audio {
                let stream =
                    mp4_stream(stream_count(&reader), index).context("missing audio stream")?;
                ensure!(
                    reader
                        .GetNativeMediaType(stream, 0)?
                        .GetGUID(&MF_MT_MAJOR_TYPE)?
                        == MFMediaType_Audio,
                    "invalid audio stream"
                );
                reader.SetStreamSelection(stream, true)?;
                reader
                    .SetCurrentMediaType(stream, None, pcm)
                    .context("decoding clip audio")?;
                stream
            } else {
                reader.SetStreamSelection(VIDEO_STREAM, true)?;
                VIDEO_STREAM
            };
            Ok(Self { reader, stream })
        }
    }

    fn next(&self) -> Result<Option<IMFSample>> {
        loop {
            let mut flags = 0;
            let mut sample = None;
            unsafe {
                self.reader.ReadSample(
                    self.stream,
                    0,
                    None,
                    Some(&mut flags),
                    None,
                    Some(&mut sample),
                )?
            };
            ensure!(
                flags & MF_SOURCE_READERF_ERROR.0 as u32 == 0,
                "couldn't read media sample"
            );
            if sample.is_some() || flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                return Ok(sample);
            }
        }
    }
}

struct Audio {
    input: Input,
    gain: f32,
    samples: Vec<i16>,
    start: i64,
    ended: bool,
}

impl Audio {
    fn add(&mut self, start: i64, block: &mut [f32]) -> Result<usize> {
        let mut count = 0;
        while count < block.len() && !self.ended {
            let pos = start + count as i64;
            if pos >= self.start + self.samples.len() as i64 {
                let Some(sample) = self.input.next()? else {
                    self.ended = true;
                    break;
                };
                unsafe {
                    // Timestamps are in 100 ns units. Round to the nearest stereo frame.
                    self.start = (sample.GetSampleTime()? as f64 * RATE as f64 / CLOCK as f64)
                        .round() as i64
                        * 2;
                    let buffer = sample.ConvertToContiguousBuffer()?;
                    let mut data = std::ptr::null_mut();
                    let mut len = 0;
                    buffer.Lock(&mut data, None, Some(&mut len))?;
                    self.samples.clear();
                    if len != 0 {
                        let bytes = std::slice::from_raw_parts(data, len as usize);
                        self.samples.extend(
                            bytes
                                .as_chunks::<2>()
                                .0
                                .iter()
                                .copied()
                                .map(i16::from_le_bytes),
                        );
                    }
                    buffer.Unlock()?;
                    ensure!(len.is_multiple_of(4), "incomplete stereo PCM frame");
                }
                continue;
            }
            if pos < self.start {
                count += (self.start - pos).min((block.len() - count) as i64) as usize;
                continue;
            }
            let src = &self.samples[(pos - self.start) as usize..];
            let n = (block.len() - count).min(src.len());
            for (sum, &pcm) in block[count..count + n].iter_mut().zip(src) {
                *sum += pcm as f32 * self.gain;
            }
            count += n;
        }
        Ok(count)
    }
}

fn audio_time(offset: i64) -> i64 {
    ((offset as i128 / 2 * CLOCK as i128) / RATE as i128) as i64
}

fn write_block(writer: &IMFSinkWriter, index: u32, start: i64, data: &[f32]) -> Result<()> {
    let bytes = (data.len() * 2) as u32;
    unsafe {
        let buffer = MFCreateMemoryBuffer(bytes)?;
        let mut ptr = std::ptr::null_mut();
        buffer.Lock(&mut ptr, None, None)?;
        let out = std::slice::from_raw_parts_mut(ptr, bytes as usize);
        for (dst, value) in out.as_chunks_mut::<2>().0.iter_mut().zip(data) {
            dst.copy_from_slice(&(value.round() as i16).to_le_bytes());
        }
        buffer.Unlock()?;
        buffer.SetCurrentLength(bytes)?;
        let sample = MFCreateSample()?;
        sample.AddBuffer(&buffer)?;
        sample.SetSampleTime(audio_time(start))?;
        sample.SetSampleDuration(audio_time(start + data.len() as i64) - audio_time(start))?;
        writer.WriteSample(index, &sample)?;
    }
    Ok(())
}

pub fn mix_audio(source: &Path, destination: &Path, levels: &[(usize, u32)]) -> Result<()> {
    ensure!(
        !levels.is_empty() && !destination.exists(),
        "expected audio and a new output file"
    );
    let _com = ComScope::enter()?;
    media_foundation()?;
    let info = crate::trim::probe(source)?;
    // A bad audio timestamp must not extend the mix with unbounded silence.
    ensure!(
        info.duration > 0. && info.duration < i64::MAX as f64 / CLOCK as f64,
        "invalid video duration"
    );
    let end = (info.duration * RATE as f64).round() as i64 * 2;
    let path = HSTRING::from(source.as_os_str());
    let pcm = pcm_type()?;
    let mut inputs = Vec::new();
    for &(track, gain) in levels {
        let index = *info
            .audio_indices
            .get(track)
            .context("missing audio track")?;
        inputs.push(Audio {
            input: Input::new(&path, Some((index, &pcm)))?,
            gain: gain as f32 / 100.,
            samples: Vec::new(),
            start: 0,
            ended: false,
        });
    }
    let video = Input::new(&path, None)?;
    let (writer, picture, sound) = unsafe {
        let writer =
            MFCreateSinkWriterFromURL(&HSTRING::from(destination.as_os_str()), None, None)?;
        let compressed = video.reader.GetNativeMediaType(VIDEO_STREAM, 0)?;
        // The decoder's advertised surface may include HEVC padding or AV1's
        // maximum sequence size. Keep the source clip's display dimensions.
        compressed.SetUINT64(
            &MF_MT_FRAME_SIZE,
            ((info.width as u64) << 32) | info.height as u64,
        )?;
        let picture = writer.AddStream(&compressed)?;
        writer.SetInputMediaType(picture, &compressed, None)?;
        let sound = add_audio(&writer, &pcm, 192_000)?;
        writer.BeginWriting()?;
        (writer, picture, sound)
    };
    let mut start = 0;
    let mut frame = video.next()?;
    loop {
        let audio_done = start >= end || inputs.iter().all(|i| i.ended);
        if frame.is_none() && audio_done {
            break;
        }
        if let Some(sample) = &frame
            && (audio_done || unsafe { sample.GetSampleTime()? } <= audio_time(start))
        {
            unsafe { writer.WriteSample(picture, sample)? };
            frame = video.next()?;
            continue;
        }
        let mut block = [0.; BLOCK * 2];
        let size = block.len().min((end - start) as usize);
        let mut count = 0;
        for input in &mut inputs {
            count = count.max(input.add(start, &mut block[..size])?);
        }
        if count > 0 {
            write_block(&writer, sound, start, &block[..count])?;
            start += count as i64;
        }
    }
    ensure!(start > 0, "no audio decoded");
    unsafe { writer.Finalize().context("finishing the audio mix") }
}
