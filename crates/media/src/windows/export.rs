use super::{AUDIO_BITRATE, plan};
use crate::frame::{ComScope, mp4_stream, video_reader};
use anyhow::{Context, Result, anyhow, bail};
use std::path::Path;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::core::{GUID, HSTRING};
#[path = "mix.rs"]
mod mix;
pub use mix::mix_audio;

const HNS_PER_SEC: f64 = 10_000_000.0;
const VIDEO_STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const ALL_STREAMS: u32 = MF_SOURCE_READER_ALL_STREAMS.0 as u32;
const ANY_STREAM: u32 = MF_SOURCE_READER_ANY_STREAM.0 as u32;
pub(super) fn encode(
    source: &Path,
    destination: &Path,
    start: f64,
    end: f64,
    video_bitrate: f64,
    audio_track: Option<u32>,
    progress: &mut dyn FnMut(f32) -> Result<()>,
) -> Result<()> {
    let _com = ComScope::enter()?;
    let (reader, format) = video_reader(source)?;
    unsafe {
        let stream_count = stream_count(&reader);
        let audio_stream = audio_track
            .and_then(|track| mp4_stream(stream_count, track))
            .filter(|&stream| reader.SetStreamSelection(stream, true).is_ok());
        let has_audio = audio_stream.is_some();

        let native = reader.GetNativeMediaType(VIDEO_STREAM, 0)?;
        let rate = native
            .GetUINT64(&MF_MT_FRAME_RATE)
            .unwrap_or((60 << 32) | 1);
        let source_fps = ((rate >> 32) as u32 / (rate as u32).max(1)).max(1);
        let plan = plan(format.width, format.height, source_fps, video_bitrate);
        let frame_size = ((plan.width as u64) << 32) | plan.height as u64;
        let frame_rate = ((plan.fps as u64) << 32) | 1;

        let video_in = MFCreateMediaType()?;
        video_in.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        video_in.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        video_in.SetUINT64(&MF_MT_FRAME_SIZE, frame_size)?;
        video_in.SetUINT64(&MF_MT_FRAME_RATE, frame_rate)?;
        video_in.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        video_in.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1 << 32) | 1)?;
        reader
            .SetCurrentMediaType(VIDEO_STREAM, None, &video_in)
            .context("no decoder for this video")?;

        let audio_in = pcm_type()?;
        if let Some(stream) = audio_stream {
            reader.SetCurrentMediaType(stream, None, &audio_in)?;
        }

        let mut writer_attributes = None;
        MFCreateAttributes(&mut writer_attributes, 1)?;
        let writer_attributes = writer_attributes.ok_or_else(|| anyhow!("no attribute store"))?;
        writer_attributes.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
        let writer = MFCreateSinkWriterFromURL(
            &HSTRING::from(destination.as_os_str()),
            None,
            &writer_attributes,
        )
        .with_context(|| format!("creating {}", destination.display()))?;

        let video_out = MFCreateMediaType()?;
        video_out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        video_out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
        video_out.SetUINT32(&MF_MT_AVG_BITRATE, video_bitrate as u32)?;
        video_out.SetUINT64(&MF_MT_FRAME_SIZE, frame_size)?;
        video_out.SetUINT64(&MF_MT_FRAME_RATE, frame_rate)?;
        video_out.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1 << 32) | 1)?;
        video_out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        video_out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
        let video_index = writer.AddStream(&video_out)?;
        writer
            .SetInputMediaType(video_index, &video_in, None)
            .context("the H.264 encoder rejected the video")?;

        let audio_index = if has_audio {
            Some(add_audio(&writer, &audio_in, AUDIO_BITRATE)?)
        } else {
            None
        };

        let start_hns = (start * HNS_PER_SEC) as i64;
        let end_hns = (end * HNS_PER_SEC) as i64;
        reader.SetCurrentPosition(&GUID::zeroed(), &PROPVARIANT::from(start_hns))?;
        writer.BeginWriting().context("starting the encoders")?;

        // Seeking lands on a keyframe before `start`; drop everything before it.
        let video_stream = video_stream_index(&reader)?;
        let mut video_done = false;
        let mut audio_done = audio_index.is_none();
        while !(video_done && audio_done) {
            let mut stream = 0u32;
            let mut flags = 0u32;
            let mut timestamp = 0i64;
            let mut sample = None;
            reader
                .ReadSample(
                    ANY_STREAM,
                    0,
                    Some(&mut stream),
                    Some(&mut flags),
                    Some(&mut timestamp),
                    Some(&mut sample),
                )
                .context("decoding the clip")?;
            let is_video = stream == video_stream;
            let ended = flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0;
            // Deselecting a finished stream mid-read makes the video processor fail the next
            // read, so its remaining samples are read and dropped instead.
            if ended || timestamp >= end_hns {
                if is_video {
                    video_done = true;
                } else {
                    audio_done = true;
                }
                continue;
            }
            if (is_video && video_done) || (!is_video && audio_done) {
                continue;
            }
            let Some(sample) = sample else {
                continue;
            };
            if timestamp < start_hns {
                continue;
            }
            sample.SetSampleTime(timestamp - start_hns)?;
            let target = if is_video {
                video_index
            } else {
                match audio_index {
                    Some(index) => index,
                    None => continue,
                }
            };
            writer.WriteSample(target, &sample).with_context(|| {
                format!(
                    "encoding {} at {:.2} s",
                    if is_video { "video" } else { "audio" },
                    timestamp as f64 / HNS_PER_SEC
                )
            })?;
            if is_video {
                progress(((timestamp - start_hns) as f64 / (end_hns - start_hns) as f64) as f32)?;
            }
        }
        writer.Finalize().context("finishing the file")?;
    }
    Ok(())
}

fn pcm_type() -> Result<IMFMediaType> {
    unsafe {
        let input = MFCreateMediaType()?;
        input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        input.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
        input.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, 48_000)?;
        input.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
        input.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        input.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
        input.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 48_000 * 4)?;
        Ok(input)
    }
}

fn add_audio(writer: &IMFSinkWriter, input: &IMFMediaType, bitrate: u32) -> Result<u32> {
    unsafe {
        let output = MFCreateMediaType()?;
        output.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        output.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
        output.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, 48_000)?;
        output.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
        output.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        output.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bitrate / 8)?;
        let index = writer.AddStream(&output)?;
        writer
            .SetInputMediaType(index, input, None)
            .context("the AAC encoder rejected the audio")?;
        Ok(index)
    }
}

fn stream_count(reader: &IMFSourceReader) -> u32 {
    let mut count = 0;
    while unsafe { reader.GetNativeMediaType(count, 0) }.is_ok() {
        count += 1;
    }
    count
}

/// The reader's actual index of its first video stream, to tell video samples from audio.
fn video_stream_index(reader: &IMFSourceReader) -> Result<u32> {
    unsafe {
        for index in 0.. {
            match reader.GetNativeMediaType(index, 0) {
                Ok(media_type) => {
                    if media_type.GetGUID(&MF_MT_MAJOR_TYPE)? == MFMediaType_Video {
                        return Ok(index);
                    }
                }
                Err(_) => break,
            }
        }
    }
    bail!("the file has no video stream")
}
