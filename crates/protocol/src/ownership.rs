//! Receipts for the files Chroma wrote itself. Automatic cleanup removes nothing without one.

use std::fs;
use std::io;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
#[cfg(windows)]
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub const OWNED_DIR: &str = ".chroma-owned";

pub fn linked(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    return metadata.file_attributes() & 0x400 != 0;
    #[cfg(unix)]
    metadata.file_type().is_symlink()
}

pub fn regular_metadata(path: &Path) -> io::Result<fs::Metadata> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || linked(&metadata) {
        return Err(io::Error::other("not a regular clip file"));
    }
    Ok(metadata)
}

fn fingerprint(metadata: &fs::Metadata) -> (u64, u64, u64) {
    #[cfg(unix)]
    return (
        metadata.len(),
        metadata.ino(),
        (metadata.mtime() as u64)
            .wrapping_mul(1_000_000_000)
            .wrapping_add(metadata.mtime_nsec() as u64),
    );
    #[cfg(windows)]
    (
        metadata.len(),
        metadata.last_write_time(),
        metadata.creation_time(),
    )
}

fn ownership_dir(dir: &Path) -> io::Result<PathBuf> {
    let path = dir.join(OWNED_DIR);
    fs::create_dir_all(&path)?;
    let metadata = fs::symlink_metadata(&path)?;
    if !metadata.is_dir() || linked(&metadata) {
        return Err(io::Error::other("ownership folder must not be a link"));
    }
    Ok(path)
}

/// Lets automatic cleanup remove this file for as long as it stays unchanged.
pub fn register(path: &Path) -> io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("clip has no folder"))?;
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::other("clip has no name"))?;
    let marker = ownership_dir(dir)?.join(name);
    let metadata = regular_metadata(path)?;
    let mut file = fs::File::options()
        .write(true)
        .create_new(true)
        .open(marker)?;
    serde_json::to_writer(&mut file, &fingerprint(&metadata))?;
    Ok(())
}

pub fn owned(path: &Path, markers: &Path, metadata: &fs::Metadata) -> bool {
    let Some(name) = path.file_name() else {
        return false;
    };
    let marker = markers.join(name);
    regular_metadata(&marker).is_ok()
        && fs::read(marker)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<(u64, u64, u64)>(&bytes).ok())
            .is_some_and(|saved| saved == fingerprint(metadata))
}
