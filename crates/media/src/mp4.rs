//! A small MP4 writer and reader covering what Chroma produces: one H.264, HEVC or AV1 video
//! track and any number of AAC audio tracks. The writer puts `moov` before `mdat`, so clips start
//! playing before they finish downloading when shared.

use std::fs::{self, File};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, bail};
use bytes::Bytes;

use crate::bitstream::{BitReader, unescape};

mod recording;
pub use recording::Recording;

const MOVIE_TIMESCALE: u32 = 1000;
static NEXT_WRITE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VideoCodec {
    /// Parameter sets without start codes.
    H264 { sps: Vec<u8>, pps: Vec<u8> },
    Hevc {
        vps: Vec<u8>,
        sps: Vec<u8>,
        pps: Vec<u8>,
    },
    /// A complete sequence header OBU, with its size field.
    Av1 { sequence_header: Vec<u8> },
}

#[derive(Clone, Debug)]
pub enum SampleEntry {
    Video(VideoCodec),
    Aac {
        channels: u16,
        sample_rate: u32,
        bitrate: u32,
    },
    /// A sample description box copied verbatim from another file.
    Raw(Vec<u8>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Media {
    Video { width: u32, height: u32 },
    Audio,
}

#[derive(Clone)]
pub struct Sample<D = Bytes> {
    pub duration: u32,
    pub sync: bool,
    pub data: D,
}

/// The bytes of a sample, which may still be in another file.
pub trait SampleData {
    fn size(&self) -> usize;
    fn write_to(&self, out: &mut impl Write) -> Result<()>;
}

impl SampleData for Bytes {
    fn size(&self) -> usize {
        self.len()
    }

    fn write_to(&self, out: &mut impl Write) -> Result<()> {
        Ok(out.write_all(self)?)
    }
}

/// Copied straight from another file, so that long recordings don't have to fit in memory.
#[derive(Clone)]
pub enum Stored {
    File {
        file: Arc<File>,
        offset: u64,
        size: u32,
    },
    Memory(Bytes),
}

impl SampleData for Stored {
    fn size(&self) -> usize {
        match self {
            Self::File { size, .. } => *size as usize,
            Self::Memory(data) => data.len(),
        }
    }

    fn write_to(&self, out: &mut impl Write) -> Result<()> {
        match self {
            Self::File { file, offset, size } => {
                let mut file = file.as_ref();
                file.seek(SeekFrom::Start(*offset))?;
                let copied = std::io::copy(&mut file.take(u64::from(*size)), out)
                    .context("copying sample data")?;
                if copied != u64::from(*size) {
                    bail!("the file ends in the middle of a sample");
                }
                Ok(())
            }
            Self::Memory(data) => data.write_to(out),
        }
    }
}

pub struct Track<D = Bytes> {
    pub media: Media,
    /// Shown by players and editors as the track name.
    pub name: String,
    pub timescale: u32,
    pub entry: SampleEntry,
    /// Only one audio track should be enabled; the others are alternatives players can switch to.
    pub enabled: bool,
    pub samples: Vec<Sample<D>>,
}

/// What a track's sample tables hold, without the samples themselves.
#[derive(Default)]
struct SampleTable {
    /// Runs of samples with the same duration.
    durations: Vec<(u32, u32)>,
    sizes: Vec<u32>,
    /// One-based indexes of the sync samples.
    sync: Vec<u32>,
    /// File offset and sample count of each run of adjacent samples.
    chunks: Vec<(u64, u32)>,
}

impl SampleTable {
    fn push(&mut self, duration: u32, sync: bool, size: u32) {
        match self.durations.last_mut() {
            Some((count, delta)) if *delta == duration => *count += 1,
            _ => self.durations.push((1, duration)),
        }
        self.sizes.push(size);
        if sync {
            self.sync.push(self.sizes.len() as u32);
        }
    }

    fn duration(&self) -> u64 {
        self.durations
            .iter()
            .map(|&(count, delta)| count as u64 * delta as u64)
            .sum()
    }
}

/// Writes under a temporary name and renames, so a clip library never lists a half-written file.
pub fn write_file<D: SampleData>(path: &Path, tracks: &[Track<D>]) -> Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let mut partial = path.as_os_str().to_owned();
    partial.push(format!(
        ".{}.{}.part",
        std::process::id(),
        NEXT_WRITE.fetch_add(1, Ordering::Relaxed)
    ));
    let partial = Path::new(&partial);
    let file = File::options()
        .write(true)
        .create_new(true)
        .open(partial)
        .with_context(|| format!("creating {}", partial.display()))?;
    let result = write(file, tracks).and_then(|()| {
        fs::rename(partial, path).with_context(|| format!("renaming to {}", path.display()))
    });
    if result.is_err() {
        let _ = fs::remove_file(partial);
    }
    result
}

fn write<D: SampleData>(file: File, tracks: &[Track<D>]) -> Result<()> {
    if tracks.iter().all(|t| t.samples.is_empty()) {
        bail!("nothing to write");
    }
    let order = interleave(tracks);
    let payload: u64 = order
        .iter()
        .map(|&(t, s)| tracks[t].samples[s].data.size() as u64)
        .sum();
    let large = payload + 8 > u32::MAX as u64;
    let mdat_header = if large { 16 } else { 8 };

    let ftyp = ftyp(tracks);
    // Chunk offsets are stored as 64-bit values, so the moov size doesn't depend on them.
    let moov_size = moov(tracks, &sample_tables(tracks, &order, 0), &[]).len() as u64;
    let data_start = ftyp.len() as u64 + moov_size + mdat_header;
    let moov = moov(tracks, &sample_tables(tracks, &order, data_start), &[]);

    let mut out = BufWriter::with_capacity(1 << 20, file);
    out.write_all(&ftyp)?;
    out.write_all(&moov)?;
    if large {
        out.write_all(&1u32.to_be_bytes())?;
        out.write_all(b"mdat")?;
        out.write_all(&(payload + 16).to_be_bytes())?;
    } else {
        out.write_all(&((payload + 8) as u32).to_be_bytes())?;
        out.write_all(b"mdat")?;
    }
    for &(t, s) in &order {
        tracks[t].samples[s].data.write_to(&mut out)?;
    }
    out.flush()?;
    Ok(())
}

/// Sample order in the file: by decode time across tracks, so players read sequentially.
fn interleave<D>(tracks: &[Track<D>]) -> Vec<(usize, usize)> {
    let mut cursors = vec![(0usize, 0u64); tracks.len()];
    let total: usize = tracks.iter().map(|t| t.samples.len()).sum();
    let mut order = Vec::with_capacity(total);
    while order.len() < total {
        let next = (0..tracks.len())
            .filter(|&t| cursors[t].0 < tracks[t].samples.len())
            .min_by_key(|&t| cursors[t].1 as u128 * 1_000_000 / tracks[t].timescale as u128)
            .expect("a track still has samples");
        let (index, time) = &mut cursors[next];
        order.push((next, *index));
        *time += tracks[next].samples[*index].duration as u64;
        *index += 1;
    }
    order
}

fn ftyp<D>(tracks: &[Track<D>]) -> Vec<u8> {
    let video_brand: &[u8; 4] = match tracks.iter().find_map(|t| match &t.entry {
        SampleEntry::Video(codec) => Some(codec),
        _ => None,
    }) {
        Some(VideoCodec::Hevc { .. }) => b"hvc1",
        Some(VideoCodec::Av1 { .. }) => b"av01",
        _ => b"avc1",
    };
    let mut out = Vec::new();
    write_box(&mut out, b"ftyp", |b| {
        b.extend_from_slice(b"isom");
        put_u32(b, 512);
        for brand in [b"isom", b"iso2", video_brand, b"mp41"] {
            b.extend_from_slice(brand);
        }
    });
    out
}

fn sample_tables<D: SampleData>(
    tracks: &[Track<D>],
    order: &[(usize, usize)],
    data_start: u64,
) -> Vec<SampleTable> {
    let mut tables: Vec<SampleTable> = tracks.iter().map(|_| SampleTable::default()).collect();
    let mut position = data_start;
    for &(t, s) in order {
        let sample = &tracks[t].samples[s];
        tables[t].chunks.push((position, 1));
        tables[t].push(sample.duration, sample.sync, sample.data.size() as u32);
        position += sample.data.size() as u64;
    }
    tables
}

/// `extra` is appended to the box as it is.
fn moov<D>(tracks: &[Track<D>], tables: &[SampleTable], extra: &[u8]) -> Vec<u8> {
    let durations: Vec<u64> = tables.iter().map(SampleTable::duration).collect();
    let movie_duration = tracks
        .iter()
        .zip(&durations)
        .map(|(t, &d)| d * MOVIE_TIMESCALE as u64 / t.timescale as u64)
        .max()
        .unwrap_or(0);

    let mut out = Vec::new();
    write_box(&mut out, b"moov", |b| {
        write_full_box(b, b"mvhd", 0, 0, |b| {
            put_u32(b, 0);
            put_u32(b, 0);
            put_u32(b, MOVIE_TIMESCALE);
            put_u32(b, movie_duration as u32);
            put_u32(b, 0x0001_0000);
            put_u16(b, 0x0100);
            b.extend_from_slice(&[0; 10]);
            put_matrix(b);
            b.extend_from_slice(&[0; 24]);
            put_u32(b, tracks.len() as u32 + 1);
        });
        for (index, track) in tracks.iter().enumerate() {
            let duration = durations[index];
            let movie = duration * MOVIE_TIMESCALE as u64 / track.timescale as u64;
            trak(b, track, index as u32 + 1, duration, movie, &tables[index]);
        }
        b.extend_from_slice(extra);
    });
    out
}

fn trak<D>(
    out: &mut Vec<u8>,
    track: &Track<D>,
    id: u32,
    duration: u64,
    movie_duration: u64,
    table: &SampleTable,
) {
    write_box(out, b"trak", |b| {
        let flags = if track.enabled { 0x3 } else { 0x2 };
        write_full_box(b, b"tkhd", 0, flags, |b| {
            put_u32(b, 0);
            put_u32(b, 0);
            put_u32(b, id);
            put_u32(b, 0);
            put_u32(b, movie_duration as u32);
            b.extend_from_slice(&[0; 8]);
            put_u16(b, 0);
            let (group, volume, width, height) = match track.media {
                Media::Video { width, height } => (0, 0, width, height),
                Media::Audio => (1, 0x0100, 0, 0),
            };
            put_u16(b, group);
            put_u16(b, volume);
            put_u16(b, 0);
            put_matrix(b);
            put_u32(b, width << 16);
            put_u32(b, height << 16);
        });
        write_box(b, b"mdia", |b| {
            write_full_box(b, b"mdhd", 0, 0, |b| {
                put_u32(b, 0);
                put_u32(b, 0);
                put_u32(b, track.timescale);
                put_u32(b, duration as u32);
                put_u16(b, 0x55c4); // "und"
                put_u16(b, 0);
            });
            write_full_box(b, b"hdlr", 0, 0, |b| {
                put_u32(b, 0);
                b.extend_from_slice(match track.media {
                    Media::Video { .. } => b"vide",
                    Media::Audio => b"soun",
                });
                b.extend_from_slice(&[0; 12]);
                b.extend_from_slice(track.name.as_bytes());
                b.push(0);
            });
            write_box(b, b"minf", |b| {
                match track.media {
                    Media::Video { .. } => {
                        write_full_box(b, b"vmhd", 0, 1, |b| b.extend_from_slice(&[0; 8]))
                    }
                    Media::Audio => write_full_box(b, b"smhd", 0, 0, |b| put_u32(b, 0)),
                }
                write_box(b, b"dinf", |b| {
                    write_full_box(b, b"dref", 0, 0, |b| {
                        put_u32(b, 1);
                        write_full_box(b, b"url ", 0, 1, |_| {});
                    });
                });
                stbl(b, track, table);
            });
        });
    });
}

fn stbl<D>(out: &mut Vec<u8>, track: &Track<D>, table: &SampleTable) {
    write_box(out, b"stbl", |b| {
        write_full_box(b, b"stsd", 0, 0, |b| {
            put_u32(b, 1);
            sample_entry(b, track);
        });
        write_full_box(b, b"stts", 0, 0, |b| {
            put_u32(b, table.durations.len() as u32);
            for (count, delta) in &table.durations {
                put_u32(b, *count);
                put_u32(b, *delta);
            }
        });
        if table.sync.len() < table.sizes.len() {
            write_full_box(b, b"stss", 0, 0, |b| {
                put_u32(b, table.sync.len() as u32);
                for index in &table.sync {
                    put_u32(b, *index);
                }
            });
        }
        write_full_box(b, b"stsc", 0, 0, |b| {
            let mut runs: Vec<(u32, u32)> = Vec::new();
            for (chunk, &(_, count)) in (1..).zip(&table.chunks) {
                if runs.last().is_none_or(|run| run.1 != count) {
                    runs.push((chunk, count));
                }
            }
            put_u32(b, runs.len() as u32);
            for (first_chunk, count) in runs {
                put_u32(b, first_chunk);
                put_u32(b, count);
                put_u32(b, 1);
            }
        });
        write_full_box(b, b"stsz", 0, 0, |b| {
            put_u32(b, 0);
            put_u32(b, table.sizes.len() as u32);
            for size in &table.sizes {
                put_u32(b, *size);
            }
        });
        write_full_box(b, b"co64", 0, 0, |b| {
            put_u32(b, table.chunks.len() as u32);
            for (offset, _) in &table.chunks {
                b.extend_from_slice(&offset.to_be_bytes());
            }
        });
    });
}

fn sample_entry<D>(out: &mut Vec<u8>, track: &Track<D>) {
    match (&track.entry, track.media) {
        (SampleEntry::Raw(entry), _) => out.extend_from_slice(entry),
        (SampleEntry::Video(codec), Media::Video { width, height }) => {
            let kind = match codec {
                VideoCodec::H264 { .. } => b"avc1",
                VideoCodec::Hevc { .. } => b"hvc1",
                VideoCodec::Av1 { .. } => b"av01",
            };
            write_box(out, kind, |b| {
                b.extend_from_slice(&[0; 6]);
                put_u16(b, 1);
                b.extend_from_slice(&[0; 16]);
                put_u16(b, width as u16);
                put_u16(b, height as u16);
                put_u32(b, 0x0048_0000);
                put_u32(b, 0x0048_0000);
                put_u32(b, 0);
                put_u16(b, 1);
                b.extend_from_slice(&[0; 32]);
                put_u16(b, 0x0018);
                put_u16(b, 0xffff);
                match codec {
                    VideoCodec::H264 { sps, pps } => write_box(b, b"avcC", |b| avcc(b, sps, pps)),
                    VideoCodec::Hevc { vps, sps, pps } => {
                        write_box(b, b"hvcC", |b| hvcc(b, vps, sps, pps))
                    }
                    VideoCodec::Av1 { sequence_header } => {
                        write_box(b, b"av1C", |b| av1c(b, sequence_header))
                    }
                }
                // BT.709 limited range, matching what the recorder's converter produces.
                write_box(b, b"colr", |b| {
                    b.extend_from_slice(b"nclx");
                    put_u16(b, 1);
                    put_u16(b, 1);
                    put_u16(b, 1);
                    b.push(0);
                });
            });
        }
        (
            SampleEntry::Aac {
                channels,
                sample_rate,
                bitrate,
            },
            _,
        ) => {
            write_box(out, b"mp4a", |b| {
                b.extend_from_slice(&[0; 6]);
                put_u16(b, 1);
                b.extend_from_slice(&[0; 8]);
                put_u16(b, *channels);
                put_u16(b, 16);
                put_u32(b, 0);
                put_u32(b, sample_rate << 16);
                write_full_box(b, b"esds", 0, 0, |b| {
                    esds(b, *channels, *sample_rate, *bitrate)
                });
            });
        }
        (SampleEntry::Video(_), Media::Audio) => {
            unreachable!("video sample entry on an audio track")
        }
    }
}

fn avcc(out: &mut Vec<u8>, sps: &[u8], pps: &[u8]) {
    let profile = sps.get(1).copied().unwrap_or(100);
    out.push(1);
    out.push(profile);
    out.push(sps.get(2).copied().unwrap_or(0));
    out.push(sps.get(3).copied().unwrap_or(0));
    out.push(0xff);
    out.push(0xe1);
    put_u16(out, sps.len() as u16);
    out.extend_from_slice(sps);
    out.push(1);
    put_u16(out, pps.len() as u16);
    out.extend_from_slice(pps);
    if matches!(profile, 100 | 110 | 122 | 144) {
        // High profiles carry chroma format and bit depth: 4:2:0, 8-bit.
        out.extend_from_slice(&[0xfd, 0xf8, 0xf8, 0]);
    }
}

fn hvcc(out: &mut Vec<u8>, vps: &[u8], sps: &[u8], pps: &[u8]) {
    // profile_tier_level follows the 2-byte NAL header and one byte of SPS ids.
    let raw = unescape(sps);
    let mut ptl = [0u8; 12];
    if raw.len() >= 15 {
        ptl.copy_from_slice(&raw[3..15]);
    }
    let sub_layers = raw.get(2).map_or(1, |b| ((b >> 1) & 0x07) + 1);
    let temporal_nesting = raw.get(2).map_or(1, |b| b & 1);
    out.push(1);
    out.extend_from_slice(&ptl);
    put_u16(out, 0xf000);
    out.push(0xfc);
    out.push(0xfd); // 4:2:0
    out.push(0xf8); // 8-bit luma
    out.push(0xf8); // 8-bit chroma
    put_u16(out, 0);
    out.push((sub_layers << 3) | (temporal_nesting << 2) | 3);
    out.push(3);
    for (kind, nal) in [(32u8, vps), (33, sps), (34, pps)] {
        out.push(0x80 | kind);
        put_u16(out, 1);
        put_u16(out, nal.len() as u16);
        out.extend_from_slice(nal);
    }
}

fn av1c(out: &mut Vec<u8>, sequence_header: &[u8]) {
    let (profile, level, tier) = av1_profile_level(sequence_header);
    out.push(0x81);
    out.push((profile << 5) | (level & 0x1f));
    // 8-bit 4:2:0 with unknown chroma position: the only format the recorder encodes.
    out.push((tier << 7) | 0b0000_1100);
    out.push(0);
    out.extend_from_slice(sequence_header);
}

/// Reads seq_profile and the first operating point's level and tier from a sequence header OBU.
fn av1_profile_level(obu: &[u8]) -> (u8, u8, u8) {
    let header_len = if obu.first().is_some_and(|h| h & 0x04 != 0) {
        2
    } else {
        1
    };
    let mut size_len = 0;
    if obu.first().is_some_and(|h| h & 0x02 != 0) {
        while obu
            .get(header_len + size_len)
            .is_some_and(|b| b & 0x80 != 0)
        {
            size_len += 1;
        }
        size_len += 1;
    }
    let payload = obu.get(header_len + size_len..).unwrap_or(&[]);
    let mut bits = BitReader::new(payload);
    let profile = bits.bits(3) as u8;
    let _still_picture = bits.bits(1);
    if bits.bits(1) == 1 {
        return (profile, bits.bits(5) as u8, 0);
    }
    // timing_info: skipped. The per-operating-point decoder model fields it enables come after
    // the first operating point's level and tier, so they never need reading.
    if bits.bits(1) == 1 {
        bits.bits(32);
        bits.bits(32);
        if bits.bits(1) == 1 {
            // uvlc num_ticks_per_picture_minus_1
            let mut zeros = 0;
            while bits.bits(1) == 0 && zeros < 32 {
                zeros += 1;
            }
            bits.bits(zeros);
        }
        if bits.bits(1) == 1 {
            bits.bits(5);
            bits.bits(32);
            bits.bits(5);
            bits.bits(5);
        }
    }
    let _initial_display_delay = bits.bits(1);
    let _operating_points = bits.bits(5);
    let _idc = bits.bits(12);
    let level = bits.bits(5) as u8;
    let tier = if level > 7 { bits.bits(1) as u8 } else { 0 };
    (profile, level, tier)
}

fn esds(out: &mut Vec<u8>, channels: u16, sample_rate: u32, bitrate: u32) {
    const RATES: [u32; 13] = [
        96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
    ];
    let rate_index = RATES.iter().position(|&r| r == sample_rate).unwrap_or(3) as u16;
    // AudioSpecificConfig: AAC-LC (2), sample rate index, channel configuration.
    let asc = (2u16 << 11) | (rate_index << 7) | ((channels & 0x0f) << 3);

    let mut decoder_specific = Vec::new();
    descriptor(&mut decoder_specific, 0x05, &asc.to_be_bytes());
    let mut decoder_config = vec![0x40, 0x15, 0, 0, 0];
    decoder_config.extend_from_slice(&bitrate.to_be_bytes());
    decoder_config.extend_from_slice(&bitrate.to_be_bytes());
    decoder_config.extend_from_slice(&decoder_specific);
    let mut es = vec![0, 0, 0];
    descriptor(&mut es, 0x04, &decoder_config);
    descriptor(&mut es, 0x06, &[0x02]);
    descriptor(out, 0x03, &es);
}

fn descriptor(out: &mut Vec<u8>, tag: u8, body: &[u8]) {
    out.push(tag);
    let mut length = body.len();
    let mut bytes = vec![(length & 0x7f) as u8];
    length >>= 7;
    while length > 0 {
        bytes.push(0x80 | (length & 0x7f) as u8);
        length >>= 7;
    }
    bytes.reverse();
    out.extend_from_slice(&bytes);
    out.extend_from_slice(body);
}

fn write_box(out: &mut Vec<u8>, kind: &[u8; 4], body: impl FnOnce(&mut Vec<u8>)) {
    let start = out.len();
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(kind);
    body(out);
    let size = (out.len() - start) as u32;
    out[start..start + 4].copy_from_slice(&size.to_be_bytes());
}

fn write_full_box(
    out: &mut Vec<u8>,
    kind: &[u8; 4],
    version: u8,
    flags: u32,
    body: impl FnOnce(&mut Vec<u8>),
) {
    write_box(out, kind, |b| {
        put_u32(b, (version as u32) << 24 | flags);
        body(b);
    });
}

fn put_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn put_matrix(out: &mut Vec<u8>) {
    for value in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
        put_u32(out, value);
    }
}

/// A track as found in an existing file; samples are located by file offset.
pub struct SourceTrack {
    pub media: Media,
    pub name: String,
    pub timescale: u32,
    pub enabled: bool,
    pub entry: Vec<u8>,
    pub samples: Vec<SourceSample>,
    /// Frames are shown in another order than they are stored in, which copying doesn't keep.
    pub reordered: bool,
}

#[derive(Clone, Copy)]
pub struct SourceSample {
    pub offset: u64,
    pub size: u32,
    pub duration: u32,
    pub sync: bool,
}

impl SourceTrack {
    pub fn duration_seconds(&self) -> f64 {
        let ticks: u64 = self.samples.iter().map(|s| s.duration as u64).sum();
        ticks as f64 / self.timescale as f64
    }

    /// Four-character code of the sample description, e.g. `avc1` or `mp4a`.
    pub fn codec(&self) -> String {
        self.entry
            .get(4..8)
            .map(|c| String::from_utf8_lossy(c).into_owned())
            .unwrap_or_default()
    }
}

/// Whether a sample description is for 48 kHz stereo AAC-LC, which is what Chroma records.
pub fn is_standard_audio(entry: &[u8]) -> bool {
    const SOUND_FIELDS: usize = 28;
    let config = entry
        .get(8 + SOUND_FIELDS..)
        .filter(|_| entry.get(4..8) == Some(b"mp4a"))
        .and_then(|boxes| child(boxes, &[b"esds"]))
        .and_then(|esds| esds.get(4..))
        .and_then(|es| es_descriptor(es, 0x03))
        .and_then(|es| es_descriptor(es.get(3..)?, 0x04))
        .and_then(|decoder| es_descriptor(decoder.get(13..)?, 0x05));
    config.is_some_and(|config| config.starts_with(&[0x11, 0x90]))
}

fn es_descriptor(data: &[u8], tag: u8) -> Option<&[u8]> {
    let mut rest = data.strip_prefix(&[tag])?;
    let mut length = 0;
    loop {
        let (&byte, next) = rest.split_first()?;
        rest = next;
        length = length << 7 | usize::from(byte & 0x7f);
        if byte & 0x80 == 0 {
            return rest.get(..length);
        }
    }
}

#[cfg(any(windows, test))]
#[derive(Debug, PartialEq)]
pub(crate) struct VideoFormat {
    pub codec: [u8; 4],
    pub width: u32,
    pub height: u32,
}

// Preview readers only need the visual sample entry. Avoid building the per-frame
// sample tables for every thumbnail and filmstrip seek.
#[cfg(any(windows, test))]
pub(crate) fn video_format(path: &Path) -> Result<VideoFormat> {
    let moov = read_moov(&mut File::open(path)?)?;
    for (kind, track) in children(&moov) {
        if &kind != b"trak"
            || child(track, &[b"mdia", b"hdlr"]).and_then(|h| h.get(8..12)) != Some(b"vide")
        {
            continue;
        }
        let stsd =
            child(track, &[b"mdia", b"minf", b"stbl", b"stsd"]).context("missing video format")?;
        let entries = stsd.get(8..).context("truncated video format")?;
        let (codec, entry) = children(entries)
            .next()
            .context("missing video sample entry")?;
        let dimensions = be32(entry, 24)?;
        let (width, height) = (dimensions >> 16, dimensions & 0xffff);
        if width == 0 || height == 0 {
            bail!("empty video dimensions");
        }
        return Ok(VideoFormat {
            codec,
            width,
            height,
        });
    }
    bail!("no video track")
}

pub fn read_tracks(file: &mut File) -> Result<Vec<SourceTrack>> {
    let moov = read_moov(file)?;
    children(&moov)
        .filter(|(kind, _)| kind == b"trak")
        .map(|(_, body)| parse_trak(body))
        .collect()
}

fn read_moov(file: &mut File) -> Result<Vec<u8>> {
    let length = file.metadata()?.len();
    let mut position = 0;
    while position < length {
        file.seek(SeekFrom::Start(position))?;
        let (kind, size, header) = read_header(file, length - position)?;
        if size < header || size > length - position {
            bail!("invalid MP4 box length");
        }
        if &kind == b"moov" {
            let mut moov = Vec::new();
            file.take(size - header).read_to_end(&mut moov)?;
            return Ok(moov);
        }
        position += size;
    }
    bail!("not an MP4 file: no moov box")
}

fn read_header(file: &mut File, remaining: u64) -> Result<([u8; 4], u64, u64)> {
    let mut header = [0u8; 8];
    file.read_exact(&mut header)?;
    let kind = [header[4], header[5], header[6], header[7]];
    let size = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as u64;
    match size {
        0 => Ok((kind, remaining, 8)),
        1 => {
            let mut large = [0u8; 8];
            file.read_exact(&mut large)?;
            Ok((kind, u64::from_be_bytes(large), 16))
        }
        size if size < 8 => bail!("corrupt MP4 box size"),
        size => Ok((kind, size, 8)),
    }
}

/// Child boxes of an in-memory box body; stops quietly at a truncated box.
fn children(data: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    let mut rest = data;
    std::iter::from_fn(move || {
        if rest.len() < 8 {
            return None;
        }
        let size = u32::from_be_bytes([rest[0], rest[1], rest[2], rest[3]]) as usize;
        let kind = [rest[4], rest[5], rest[6], rest[7]];
        let (header, size) = match size {
            0 => (8, rest.len()),
            1 if rest.len() >= 16 => {
                let large = u64::from_be_bytes(rest[8..16].try_into().unwrap()) as usize;
                (16, large)
            }
            size => (8, size),
        };
        if size < header || size > rest.len() {
            return None;
        }
        let body = &rest[header..size];
        rest = &rest[size..];
        Some((kind, body))
    })
}

fn child<'a>(data: &'a [u8], path: &[&[u8; 4]]) -> Option<&'a [u8]> {
    let (first, rest) = path.split_first()?;
    let body = children(data).find(|(kind, _)| kind == *first)?.1;
    if rest.is_empty() {
        Some(body)
    } else {
        child(body, rest)
    }
}

fn be32(data: &[u8], at: usize) -> Result<u32> {
    data.get(at..at + 4)
        .map(|b| u32::from_be_bytes(b.try_into().unwrap()))
        .context("truncated MP4 table")
}

fn be64(data: &[u8], at: usize) -> Result<u64> {
    data.get(at..at + 8)
        .map(|b| u64::from_be_bytes(b.try_into().unwrap()))
        .context("truncated MP4 table")
}

fn parse_trak(trak: &[u8]) -> Result<SourceTrack> {
    let tkhd = child(trak, &[b"tkhd"]).context("track without tkhd")?;
    let enabled = be32(tkhd, 0)? & 1 != 0;
    let mdhd = child(trak, &[b"mdia", b"mdhd"]).context("track without mdhd")?;
    let timescale = if mdhd.first() == Some(&1) {
        be32(mdhd, 20)?
    } else {
        be32(mdhd, 12)?
    };
    let hdlr = child(trak, &[b"mdia", b"hdlr"]).context("track without hdlr")?;
    let handler = hdlr.get(8..12).context("truncated hdlr")?;
    let name = hdlr
        .get(24..)
        .map(|n| String::from_utf8_lossy(n.split(|&b| b == 0).next().unwrap_or(&[])).into_owned())
        .unwrap_or_default();
    let media = match handler {
        b"vide" => {
            let width = be32(tkhd, tkhd.len() - 8)? >> 16;
            let height = be32(tkhd, tkhd.len() - 4)? >> 16;
            Media::Video { width, height }
        }
        b"soun" => Media::Audio,
        other => bail!("unsupported track type {}", String::from_utf8_lossy(other)),
    };

    let stbl = child(trak, &[b"mdia", b"minf", b"stbl"]).context("track without stbl")?;
    let table = |kind: &[u8; 4]| child(stbl, &[kind]);
    let stsd = table(b"stsd").context("track without stsd")?;
    let entry_size = be32(stsd, 8)? as usize;
    let entry = stsd
        .get(8..8 + entry_size)
        .context("truncated stsd")?
        .to_vec();

    let stsz = table(b"stsz").context("track without stsz")?;
    let uniform = be32(stsz, 4)?;
    let count = be32(stsz, 8)? as usize;
    let sizes: Vec<u32> = if uniform != 0 {
        vec![uniform; count]
    } else {
        (0..count)
            .map(|i| be32(stsz, 12 + 4 * i))
            .collect::<Result<_>>()?
    };

    let stts = table(b"stts").context("track without stts")?;
    let mut durations = Vec::with_capacity(count);
    for run in 0..be32(stts, 4)? as usize {
        let n = be32(stts, 8 + 8 * run)?;
        let delta = be32(stts, 12 + 8 * run)?;
        durations.extend(std::iter::repeat_n(delta, n as usize));
    }
    durations.resize(count, durations.last().copied().unwrap_or(0));

    let sync: Option<Vec<u32>> = match table(b"stss") {
        Some(stss) => Some(
            (0..be32(stss, 4)? as usize)
                .map(|i| be32(stss, 8 + 4 * i))
                .collect::<Result<_>>()?,
        ),
        None => None,
    };

    let reordered = match table(b"ctts") {
        Some(ctts) => {
            let offsets = (0..be32(ctts, 4)? as usize)
                .map(|run| be32(ctts, 12 + 8 * run))
                .collect::<Result<Vec<_>>>()?;
            offsets.windows(2).any(|pair| pair[0] != pair[1])
        }
        None => false,
    };

    let chunks: Vec<u64> = if let Some(co64) = table(b"co64") {
        (0..be32(co64, 4)? as usize)
            .map(|i| be64(co64, 8 + 8 * i))
            .collect::<Result<_>>()?
    } else {
        let stco = table(b"stco").context("track without chunk offsets")?;
        (0..be32(stco, 4)? as usize)
            .map(|i| be32(stco, 8 + 4 * i).map(u64::from))
            .collect::<Result<_>>()?
    };
    let stsc = table(b"stsc").context("track without stsc")?;
    let runs: Vec<(u32, u32)> = (0..be32(stsc, 4)? as usize)
        .map(|i| Ok((be32(stsc, 8 + 12 * i)?, be32(stsc, 12 + 12 * i)?)))
        .collect::<Result<_>>()?;

    let mut samples = Vec::with_capacity(count);
    let mut index = 0;
    for (chunk_index, &chunk_offset) in chunks.iter().enumerate() {
        let chunk_number = chunk_index as u32 + 1;
        let per_chunk = runs
            .iter()
            .rev()
            .find(|(first, _)| *first <= chunk_number)
            .map_or(1, |&(_, n)| n);
        let mut offset = chunk_offset;
        for _ in 0..per_chunk {
            if index >= count {
                break;
            }
            samples.push(SourceSample {
                offset,
                size: sizes[index],
                duration: durations[index],
                sync: sync
                    .as_ref()
                    .is_none_or(|s| s.binary_search(&(index as u32 + 1)).is_ok()),
            });
            offset += sizes[index] as u64;
            index += 1;
        }
    }

    Ok(SourceTrack {
        media,
        name,
        timescale,
        enabled,
        entry,
        samples,
        reordered,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(duration: u32, sync: bool, byte: u8) -> Sample {
        Sample {
            duration,
            sync,
            data: Bytes::from(vec![byte; 3]),
        }
    }

    pub(super) fn test_tracks() -> Vec<Track> {
        vec![
            Track {
                media: Media::Video {
                    width: 64,
                    height: 48,
                },
                name: "Video".into(),
                timescale: 90_000,
                entry: SampleEntry::Video(VideoCodec::H264 {
                    sps: vec![0x67, 0x64, 0, 0x1f],
                    pps: vec![0x68, 0xee],
                }),
                enabled: true,
                samples: (0..6).map(|i| sample(1500, i % 3 == 0, i as u8)).collect(),
            },
            Track {
                media: Media::Audio,
                name: "Microphone".into(),
                timescale: 48_000,
                entry: SampleEntry::Aac {
                    channels: 2,
                    sample_rate: 48_000,
                    bitrate: 160_000,
                },
                enabled: false,
                samples: (0..4).map(|i| sample(1024, true, 0x80 + i as u8)).collect(),
            },
        ]
    }

    #[test]
    fn written_file_reads_back_with_offsets_pointing_at_samples() {
        let dir = std::env::temp_dir().join(format!("chroma-mp4-test-{}", std::process::id()));
        let path = dir.join("clip.mp4");
        let tracks = test_tracks();
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("clip.mp4.part"), b"pre-existing user file").unwrap();
        write_file(&path, &tracks).unwrap();
        assert_eq!(
            fs::read(dir.join("clip.mp4.part")).unwrap(),
            b"pre-existing user file"
        );

        let mut file = File::open(&path).unwrap();
        let read = read_tracks(&mut file).unwrap();
        assert_eq!(read.len(), 2);
        assert_eq!(
            read[0].media,
            Media::Video {
                width: 64,
                height: 48
            }
        );
        assert_eq!(read[0].codec(), "avc1");
        assert_eq!(
            video_format(&path).unwrap(),
            VideoFormat {
                codec: *b"avc1",
                width: 64,
                height: 48
            }
        );
        assert_eq!(read[1].codec(), "mp4a");
        assert_eq!(read[1].name, "Microphone");
        assert!(read[0].enabled && !read[1].enabled);
        let sync: Vec<bool> = read[0].samples.iter().map(|s| s.sync).collect();
        assert_eq!(sync, [true, false, false, true, false, false]);
        for (track, original) in read.iter().zip(&tracks) {
            for (found, expected) in track.samples.iter().zip(&original.samples) {
                let mut data = vec![0; found.size as usize];
                file.seek(SeekFrom::Start(found.offset)).unwrap();
                file.read_exact(&mut data).unwrap();
                assert_eq!(data, expected.data);
                assert_eq!(found.duration, expected.duration);
            }
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn samples_are_interleaved_by_time() {
        let order = interleave(&test_tracks());
        // Video frames last 1/60 s and audio frames ~1/47 s, so tracks alternate.
        assert_eq!(&order[..4], &[(0, 0), (1, 0), (0, 1), (1, 1)]);
    }

    #[test]
    fn descriptor_lengths_use_continuation_bytes() {
        let mut out = Vec::new();
        descriptor(&mut out, 3, &[0; 200]);
        assert_eq!(&out[..3], &[3, 0x81, 0x48]);
    }

    #[test]
    fn av1_level_is_read_from_sequence_header() {
        // OBU header + size, then profile 0, not still, not reduced, no timing info,
        // no display delay, 1 operating point, idc 0, level 8 (4.0), tier 0.
        let mut bits = 0u64;
        let fields: [(u32, u64); 8] = [
            (3, 0),
            (1, 0),
            (1, 0),
            (1, 0),
            (1, 0),
            (5, 0),
            (12, 0),
            (5, 8),
        ];
        let mut count = 0;
        for (width, value) in fields {
            bits = (bits << width) | value;
            count += width;
        }
        bits = (bits << 1) << (40 - count - 1);
        let payload = &bits.to_be_bytes()[3..];
        let mut obu = vec![0x0a, payload.len() as u8];
        obu.extend_from_slice(payload);
        assert_eq!(av1_profile_level(&obu), (0, 8, 0));
    }
}
