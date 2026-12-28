use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};

use anyhow::{Context, Result, bail, ensure};

use super::{
    Sample, SampleEntry, SampleTable, Track, be32, child, children, ftyp, moov, parse_trak,
    put_u32, read_header, write_box, write_full_box,
};

const PLACEHOLDER_SIZE: u64 = 16;
const SYNC_SAMPLE: u32 = 0x0200_0000;
const DEPENDENT_SAMPLE: u32 = 0x0101_0000;
/// Data offset, then duration, size and flags for every sample.
const TRUN_FLAGS: u32 = 0x701;
/// Making room for the index frees this much more than its size, as disks allocate whole clusters.
const SPARE_ROOM: u64 = 1 << 20;

/// An MP4 file written while recording. Until it's finished it is a fragmented MP4, so everything
/// up to the last complete fragment survives a crash. Finishing appends an ordinary index and
/// hides the fragment headers inside one `mdat`, giving a file any player and editor can use.
pub struct Recording {
    file: File,
    tracks: Vec<Track>,
    tables: Vec<SampleTable>,
    fragments: Vec<Fragment>,
    /// Where the placeholder that becomes the `mdat` header is.
    placeholder: u64,
    /// End of the last complete fragment.
    end: u64,
}

struct Fragment {
    start: u64,
    /// Samples added to each track.
    samples: Vec<u32>,
}

impl Recording {
    /// Starts an empty recording; the samples in `tracks` are ignored.
    pub fn create(mut file: File, tracks: Vec<Track>) -> Result<Self> {
        let tables: Vec<SampleTable> = tracks.iter().map(|_| SampleTable::default()).collect();
        let mut mvex = Vec::new();
        write_box(&mut mvex, b"mvex", |b| {
            for id in 1..=tracks.len() as u32 {
                write_full_box(b, b"trex", 0, 0, |b| {
                    for value in [id, 1, 0, 0, 0] {
                        put_u32(b, value);
                    }
                });
            }
        });
        let mut header = ftyp(&tracks);
        let placeholder = header.len() as u64;
        write_box(&mut header, b"free", |b| b.extend_from_slice(&[0; 8]));
        header.extend(moov(&tracks, &tables, &mvex));
        file.write_all(&header)?;
        Ok(Self {
            file,
            tracks,
            tables,
            fragments: Vec::new(),
            placeholder,
            end: header.len() as u64,
        })
    }

    /// Writes one fragment with the next samples of each track. A failed write leaves the
    /// recording as it was before, so it can still be finished.
    pub fn append(&mut self, samples: &[Vec<Sample>]) -> Result<()> {
        ensure!(samples.len() == self.tracks.len(), "wrong number of tracks");
        if samples.iter().all(Vec::is_empty) {
            return Ok(());
        }
        // The data offsets have a fixed size, so the header's length doesn't depend on them.
        let header_len = self.fragment_header(samples, 0).len() as u64;
        let mut fragment = self.fragment_header(samples, header_len as u32 + 8);
        let payload: usize = samples.iter().flatten().map(|s| s.data.len()).sum();
        fragment.reserve(payload + 8);
        write_box(&mut fragment, b"mdat", |b| {
            for sample in samples.iter().flatten() {
                b.extend_from_slice(&sample.data);
            }
        });
        if let Err(error) = self.file.write_all(&fragment) {
            self.file.set_len(self.end)?;
            self.file.seek(SeekFrom::Start(self.end))?;
            return Err(error.into());
        }

        let mut offset = self.end + header_len + 8;
        for (table, samples) in self.tables.iter_mut().zip(samples) {
            if samples.is_empty() {
                continue;
            }
            table.chunks.push((offset, samples.len() as u32));
            for sample in samples {
                table.push(sample.duration, sample.sync, sample.data.len() as u32);
                offset += sample.data.len() as u64;
            }
        }
        self.fragments.push(Fragment {
            start: self.end,
            samples: samples.iter().map(|s| s.len() as u32).collect(),
        });
        self.end = offset;
        Ok(())
    }

    /// Asks the system to put what was written so far on the disk.
    pub fn sync(&self) -> Result<()> {
        Ok(self.file.sync_data()?)
    }

    fn fragment_header(&self, samples: &[Vec<Sample>], mut data_offset: u32) -> Vec<u8> {
        let mut out = Vec::new();
        write_box(&mut out, b"moof", |b| {
            write_full_box(b, b"mfhd", 0, 0, |b| {
                put_u32(b, self.fragments.len() as u32 + 1)
            });
            for (index, samples) in samples.iter().enumerate() {
                if samples.is_empty() {
                    continue;
                }
                write_box(b, b"traf", |b| {
                    // default-base-is-moof: data offsets count from the start of this fragment.
                    write_full_box(b, b"tfhd", 0, 0x02_0000, |b| put_u32(b, index as u32 + 1));
                    write_full_box(b, b"tfdt", 1, 0, |b| {
                        b.extend_from_slice(&self.tables[index].duration().to_be_bytes())
                    });
                    write_full_box(b, b"trun", 0, TRUN_FLAGS, |b| {
                        put_u32(b, samples.len() as u32);
                        put_u32(b, data_offset);
                        for sample in samples {
                            put_u32(b, sample.duration);
                            put_u32(b, sample.data.len() as u32);
                            put_u32(
                                b,
                                if sample.sync {
                                    SYNC_SAMPLE
                                } else {
                                    DEPENDENT_SAMPLE
                                },
                            );
                        }
                    });
                });
                data_offset += samples.iter().map(|s| s.data.len() as u32).sum::<u32>();
            }
        });
        out
    }

    /// Turns the fragments into an ordinary MP4. When the disk is too full for the index, the
    /// newest fragments make room for it.
    pub fn finish(mut self) -> Result<()> {
        ensure!(!self.fragments.is_empty(), "nothing was recorded");
        self.remove_empty_tracks();
        if self.write_index().is_err() {
            self.make_room();
            self.write_index()?;
        }
        Ok(())
    }

    fn write_index(&mut self) -> Result<()> {
        let index = moov(&self.tracks, &self.tables, &[]);
        self.file.set_len(self.end)?;
        self.file.seek(SeekFrom::Start(self.end))?;
        self.file.write_all(&index)?;
        // The index has to be complete before the fragments it replaces are hidden.
        self.file.sync_data()?;
        let mut mdat = 1u32.to_be_bytes().to_vec();
        mdat.extend_from_slice(b"mdat");
        mdat.extend_from_slice(&(self.end - self.placeholder).to_be_bytes());
        self.file.seek(SeekFrom::Start(self.placeholder))?;
        self.file.write_all(&mdat)?;
        self.file.sync_all()?;
        Ok(())
    }

    /// Players may reject a track without samples, such as a source that never started.
    fn remove_empty_tracks(&mut self) {
        for index in (0..self.tables.len()).rev() {
            if self.tables[index].sizes.is_empty() {
                self.tables.remove(index);
                self.tracks.remove(index);
                for fragment in &mut self.fragments {
                    fragment.samples.remove(index);
                }
            }
        }
    }

    fn make_room(&mut self) {
        let needed = moov(&self.tracks, &self.tables, &[]).len() as u64 + SPARE_ROOM;
        let full_end = self.end;
        while self.fragments.len() > 1 && full_end - self.end < needed {
            let Some(fragment) = self.fragments.pop() else {
                return;
            };
            for (table, count) in self.tables.iter_mut().zip(fragment.samples) {
                if count > 0 {
                    table.remove_chunk(count);
                }
            }
            self.end = fragment.start;
        }
    }

    /// Finishes a recording that was interrupted, up to its last complete fragment. Returns
    /// `false` when it has none.
    pub fn recover(mut file: File) -> Result<bool> {
        let length = file.metadata()?.len();
        let mut position = 0;
        let mut recording: Option<Self> = None;
        let mut placeholder = None;
        let mut header: Option<(u64, Vec<u8>)> = None;
        while position + 8 <= length {
            file.seek(SeekFrom::Start(position))?;
            let Ok((kind, size, header_len)) = read_header(&mut file, length - position) else {
                break;
            };
            if size < header_len || size > length - position {
                break;
            }
            let body = || -> Result<Vec<u8>> {
                let mut body = Vec::new();
                (&file).take(size - header_len).read_to_end(&mut body)?;
                Ok(body)
            };
            match (&kind, &mut recording) {
                (b"ftyp", None) => {}
                (b"free", None) if size == PLACEHOLDER_SIZE => placeholder = Some(position),
                (b"moov", None) => {
                    let moov = body()?;
                    let tracks = children(&moov)
                        .filter(|(kind, _)| kind == b"trak")
                        .map(|(_, trak)| {
                            let track = parse_trak(trak)?;
                            Ok(Track {
                                media: track.media,
                                name: track.name,
                                timescale: track.timescale,
                                entry: SampleEntry::Raw(track.entry),
                                enabled: track.enabled,
                                samples: Vec::new(),
                            })
                        })
                        .collect::<Result<Vec<_>>>()?;
                    recording = Some(Self {
                        file: file.try_clone()?,
                        tables: tracks.iter().map(|_| SampleTable::default()).collect(),
                        tracks,
                        fragments: Vec::new(),
                        placeholder: placeholder.context("not a Chroma recording")?,
                        end: position + size,
                    });
                }
                (b"moof", Some(_)) => header = Some((position, body()?)),
                (b"mdat", Some(recording)) => {
                    let Some((start, moof)) = header.take() else {
                        break;
                    };
                    recording.restore_fragment(start, &moof, position + size)?;
                }
                // It was finished, but still had its temporary name.
                (b"mdat", None) => return Ok(true),
                // An index that never came into use, or space the disk never filled in.
                (_, Some(_)) => break,
                _ => bail!("not a Chroma recording"),
            }
            position += size;
        }
        match recording {
            Some(recording) if !recording.fragments.is_empty() => {
                recording.finish()?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn restore_fragment(&mut self, start: u64, moof: &[u8], end: u64) -> Result<()> {
        let mut added = vec![0; self.tracks.len()];
        for (_, traf) in children(moof).filter(|(kind, _)| kind == b"traf") {
            let tfhd = child(traf, &[b"tfhd"]).context("fragment without tfhd")?;
            let index = be32(tfhd, 4)? as usize;
            let trun = child(traf, &[b"trun"]).context("fragment without trun")?;
            ensure!(be32(trun, 0)? == TRUN_FLAGS, "unexpected fragment layout");
            let table = index
                .checked_sub(1)
                .and_then(|index| self.tables.get_mut(index))
                .context("fragment for an unknown track")?;
            let count = be32(trun, 4)?;
            table.chunks.push((start + be32(trun, 8)? as u64, count));
            for sample in 0..count as usize {
                let field = |n: usize| be32(trun, 12 + 12 * sample + 4 * n);
                table.push(field(0)?, field(2)? == SYNC_SAMPLE, field(1)?);
            }
            added[index - 1] = count;
        }
        self.fragments.push(Fragment {
            start,
            samples: added,
        });
        self.end = end;
        Ok(())
    }
}

impl SampleTable {
    fn remove_chunk(&mut self, mut count: u32) {
        self.chunks.pop();
        self.sizes.truncate(self.sizes.len() - count as usize);
        let kept = self.sizes.len() as u32;
        while self.sync.last().is_some_and(|&index| index > kept) {
            self.sync.pop();
        }
        while count > 0
            && let Some((run, _)) = self.durations.last_mut()
        {
            let removed = count.min(*run);
            *run -= removed;
            count -= removed;
            if *run == 0 {
                self.durations.pop();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{SourceTrack, read_tracks, tests::test_tracks};
    use super::*;
    use std::path::Path;

    fn open(path: &Path) -> File {
        File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .unwrap()
    }

    /// Two video frames and an audio frame per fragment; the last track never gets any.
    fn fragment(n: u8) -> Vec<Vec<Sample>> {
        let sample = |duration, sync, byte| Sample {
            duration,
            sync,
            data: vec![byte; 5].into(),
        };
        vec![
            vec![sample(1500, true, n), sample(1600, false, n + 100)],
            vec![sample(1024, true, n + 200)],
            Vec::new(),
        ]
    }

    fn record(path: &Path, fragments: u8) -> Recording {
        let mut tracks = test_tracks();
        tracks.push(Track {
            name: "Discord".into(),
            samples: Vec::new(),
            ..test_tracks().remove(1)
        });
        let mut recording = Recording::create(open(path), tracks).unwrap();
        for n in 0..fragments {
            recording.append(&fragment(n)).unwrap();
        }
        recording
    }

    fn read(path: &Path) -> Vec<(SourceTrack, Vec<u8>)> {
        let mut file = File::open(path).unwrap();
        read_tracks(&mut file)
            .unwrap()
            .into_iter()
            .map(|track| {
                let first_bytes = track
                    .samples
                    .iter()
                    .map(|sample| {
                        assert_eq!(sample.size, 5);
                        let mut data = [0; 5];
                        file.seek(SeekFrom::Start(sample.offset)).unwrap();
                        file.read_exact(&mut data).unwrap();
                        assert_eq!(data, [data[0]; 5]);
                        data[0]
                    })
                    .collect();
                (track, first_bytes)
            })
            .collect()
    }

    fn assert_holds(path: &Path, fragments: u8) {
        let tracks = read(path);
        // The track without samples is left out.
        assert_eq!(tracks.len(), 2);
        let (video, bytes) = &tracks[0];
        let expected: Vec<u8> = (0..fragments).flat_map(|n| [n, n + 100]).collect();
        assert_eq!(*bytes, expected);
        assert!(video.samples.iter().step_by(2).all(|s| s.sync));
        assert!(video.samples.iter().skip(1).step_by(2).all(|s| !s.sync));
        assert_eq!(video.samples[1].duration, 1600);
        assert_eq!(video.codec(), "avc1");
        let (audio, bytes) = &tracks[1];
        assert_eq!(audio.name, "Microphone");
        assert_eq!(*bytes, (200..200 + fragments).collect::<Vec<u8>>());
    }

    #[test]
    fn a_finished_recording_is_an_ordinary_mp4() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.mp4");
        record(&path, 3).finish().unwrap();
        assert_holds(&path, 3);
    }

    #[test]
    fn an_interrupted_recording_is_recovered_up_to_its_last_complete_fragment() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.mp4");
        let two = record(&path, 2).end;
        let three = record(&path, 3).end;
        let whole = std::fs::read(&path).unwrap();
        for length in two..three {
            std::fs::write(&path, &whole[..length as usize]).unwrap();
            assert!(Recording::recover(open(&path)).unwrap());
            assert_holds(&path, 2);
        }
        // Space the file system reserved but never filled in reads as zeros.
        let mut padded = whole.clone();
        padded.extend([0; 4096]);
        std::fs::write(&path, padded).unwrap();
        assert!(Recording::recover(open(&path)).unwrap());
        assert_holds(&path, 3);
    }

    #[test]
    fn recovery_continues_an_interrupted_finish() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.mp4");
        let recording = record(&path, 3);
        let (placeholder, end) = (recording.placeholder as usize, recording.end as usize);
        let fragments = std::fs::read(&path).unwrap();
        recording.finish().unwrap();
        let finished = std::fs::read(&path).unwrap();
        for length in [end + 4, end + 40, finished.len()] {
            let mut partial = finished[..length].to_vec();
            partial[placeholder..placeholder + 16]
                .copy_from_slice(&fragments[placeholder..placeholder + 16]);
            std::fs::write(&path, partial).unwrap();
            assert!(Recording::recover(open(&path)).unwrap());
            assert_eq!(std::fs::read(&path).unwrap(), finished);
        }
        assert!(Recording::recover(open(&path)).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), finished);
    }

    #[test]
    fn a_recording_without_fragments_has_nothing_to_recover() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.mp4");
        assert!(record(&path, 0).finish().is_err());
        assert!(!Recording::recover(open(&path)).unwrap());
        std::fs::write(&path, b"\0\0\0\x08abcd").unwrap();
        assert!(Recording::recover(open(&path)).is_err());
    }

    #[test]
    fn the_newest_fragments_make_room_for_the_index() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.mp4");
        let mut recording = record(&path, 3);
        let mut large = fragment(3);
        large[0][0].data = vec![1; 2 << 20].into();
        recording.append(&large).unwrap();
        recording.remove_empty_tracks();
        recording.make_room();
        recording.write_index().unwrap();
        assert_holds(&path, 3);
    }
}
