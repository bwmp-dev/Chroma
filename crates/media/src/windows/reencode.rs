use std::path::Path;

use anyhow::{Context, Result, anyhow, bail, ensure};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::core::{GUID, HSTRING};

use super::{Format, Part, fitted};
use crate::frame::{ComScope, video_reader};

const HNS_PER_SEC: f64 = 10_000_000.0;
/// Frames are at least 4 ms apart, so half of that tells them apart despite rounding.
const TOLERANCE: i64 = 20_000;
const VIDEO_STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

pub(super) fn encode(
    parts: &[Part],
    format: &Format,
    destination: &Path,
    progress: &mut dyn FnMut(f32) -> Result<()>,
) -> Result<()> {
    // H.264 plays everywhere, but its encoders stop at about 4096 pixels.
    let large = format.width > 4096 || format.height > 4096;
    let codec = if large {
        MFVideoFormat_HEVC
    } else {
        MFVideoFormat_H264
    };
    encode_as(codec, parts, format, destination, progress)
}

fn encode_as(
    codec: GUID,
    parts: &[Part],
    format: &Format,
    destination: &Path,
    progress: &mut dyn FnMut(f32) -> Result<()>,
) -> Result<()> {
    let _com = ComScope::enter()?;
    crate::frame::media_foundation()?;
    let input = picture_type(MFVideoFormat_NV12, format.width, format.height)?;
    unsafe {
        input.SetUINT64(&MF_MT_FRAME_RATE, (u64::from(format.fps) << 32) | 1)?;
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 2)?;
        let attributes = attributes.context("no attribute store")?;
        attributes.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
        // The name doesn't end in .mp4, so that no library lists the unfinished file.
        attributes.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)?;
        let writer =
            MFCreateSinkWriterFromURL(&HSTRING::from(destination.as_os_str()), None, &attributes)
                .with_context(|| format!("creating {}", destination.display()))?;

        let output = picture_type(codec, format.width, format.height)?;
        output.SetUINT64(&MF_MT_FRAME_RATE, (u64::from(format.fps) << 32) | 1)?;
        output.SetUINT32(&MF_MT_AVG_BITRATE, format.bitrate)?;
        output.SetUINT32(&MF_MT_MAX_KEYFRAME_SPACING, format.fps)?;
        if codec == MFVideoFormat_H264 {
            output.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
        }
        let stream = writer.AddStream(&output)?;
        let mut parameters = None;
        MFCreateAttributes(&mut parameters, 2)?;
        let parameters = parameters.context("no encoder settings")?;
        parameters.SetUINT32(&CODECAPI_AVEncMPVGOPSize, format.fps)?;
        // Chroma's own MP4 files store frames in the order they are shown.
        parameters.SetUINT32(&CODECAPI_AVEncMPVDefaultBPictureCount, 0)?;
        writer
            .SetInputMediaType(stream, &input, &parameters)
            .context("no encoder on this PC accepts this video")?;
        writer.BeginWriting().context("starting the encoder")?;

        let total: f64 = parts.iter().map(|part| part.end - part.start).sum();
        let mut before = 0.0;
        for part in parts {
            let length = part.end - part.start;
            write_part(&writer, stream, part, format, before, &mut |seconds| {
                progress(((before + seconds) / total).clamp(0.0, 1.0) as f32)
            })?;
            before += length;
        }
        writer.Finalize().context("finishing the video")?;
    }
    Ok(())
}

fn picture_type(subtype: GUID, width: u32, height: u32) -> Result<IMFMediaType> {
    unsafe {
        let kind = MFCreateMediaType()?;
        kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        kind.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
        kind.SetUINT64(
            &MF_MT_FRAME_SIZE,
            (u64::from(width) << 32) | u64::from(height),
        )?;
        kind.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        kind.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1 << 32) | 1)?;
        kind.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        kind.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        kind.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
        kind.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        Ok(kind)
    }
}

fn write_part(
    writer: &IMFSinkWriter,
    stream: u32,
    part: &Part,
    format: &Format,
    before: f64,
    progress: &mut dyn FnMut(f64) -> Result<()>,
) -> Result<()> {
    let (reader, source) = video_reader(part.path)?;
    let (width, height) = fitted((source.width, source.height), (format.width, format.height));
    let hns = |seconds: f64| (seconds * HNS_PER_SEC).round() as i64;
    let (start, end, offset) = (hns(part.start), hns(part.end), hns(before));
    unsafe {
        reader
            .SetCurrentMediaType(
                VIDEO_STREAM,
                None,
                &picture_type(MFVideoFormat_NV12, width, height)?,
            )
            .context("no decoder for this video")?;
        reader.SetCurrentPosition(&GUID::zeroed(), &PROPVARIANT::from(start))?;
        let mut written = false;
        loop {
            let (mut flags, mut time, mut sample) = (0u32, 0i64, None);
            reader
                .ReadSample(
                    VIDEO_STREAM,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut time),
                    Some(&mut sample),
                )
                .with_context(|| format!("decoding {}", part.path.display()))?;
            if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                bail!("{} can't be decoded", part.path.display());
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 || time >= end - TOLERANCE {
                break;
            }
            // Seeking lands on a keyframe before the start.
            let Some(sample) = sample.filter(|_| time >= start - TOLERANCE) else {
                continue;
            };
            let sample = if (width, height) == (format.width, format.height) {
                sample
            } else {
                padded(&sample, (width, height), (format.width, format.height))?
            };
            sample.SetSampleTime(offset + (time - start).max(0))?;
            writer
                .WriteSample(stream, &sample)
                .context("encoding the video")?;
            written = true;
            progress((time - start) as f64 / HNS_PER_SEC)?;
        }
        ensure!(written, "there are no frames in this part of the clip");
    }
    Ok(())
}

/// Centers a picture on a larger black one.
fn padded(sample: &IMFSample, size: (u32, u32), target: (u32, u32)) -> Result<IMFSample> {
    let (width, height) = (size.0 as usize, size.1 as usize);
    let (full_width, full_height) = (target.0 as usize, target.1 as usize);
    let left = ((full_width - width) / 2) & !1;
    let top = ((full_height - height) / 2) & !1;
    let bytes = full_width * full_height * 3 / 2;
    unsafe {
        let from = sample.ConvertToContiguousBuffer()?;
        let to = MFCreateMemoryBuffer(bytes as u32)?;
        let (mut source, mut length) = (std::ptr::null_mut(), 0);
        from.Lock(&mut source, None, Some(&mut length))?;
        let copied = (|| {
            ensure!(
                length as usize == width * height * 3 / 2,
                "unexpected picture layout"
            );
            let mut picture = std::ptr::null_mut();
            to.Lock(&mut picture, None, None)?;
            let source = std::slice::from_raw_parts(source, length as usize);
            let picture = std::slice::from_raw_parts_mut(picture, bytes);
            let (luma, color) = picture.split_at_mut(full_width * full_height);
            luma.fill(16);
            color.fill(128);
            let (from_luma, from_color) = source.split_at(width * height);
            for (from, to, top) in [(from_luma, luma, top), (from_color, color, top / 2)] {
                for (y, row) in from.chunks_exact(width).enumerate() {
                    let start = (top + y) * full_width + left;
                    to[start..start + width].copy_from_slice(row);
                }
            }
            to.Unlock()?;
            to.SetCurrentLength(bytes as u32)?;
            Ok(())
        })();
        from.Unlock()?;
        copied?;
        let output = MFCreateSample().map_err(|e| anyhow!(e))?;
        output.AddBuffer(&to)?;
        if let Ok(duration) = sample.GetSampleDuration() {
            output.SetSampleDuration(duration)?;
        }
        Ok(output)
    }
}
