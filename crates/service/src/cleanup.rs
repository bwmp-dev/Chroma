//! Automatic removal is restricted to unchanged files registered by this recorder.

use std::collections::HashSet;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
#[cfg(windows)]
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};

use crate::util::log;

static CLEANUP_LOCK: Mutex<()> = Mutex::new(());
const OWNED_DIR: &str = ".chroma-owned";

fn linked(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    return metadata.file_attributes() & 0x400 != 0;
    #[cfg(unix)]
    metadata.file_type().is_symlink()
}

fn regular_metadata(path: &Path) -> Result<fs::Metadata> {
    let metadata = fs::symlink_metadata(path)?;
    anyhow::ensure!(
        metadata.is_file() && !linked(&metadata),
        "not a regular clip file"
    );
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

fn ownership_dir(dir: &Path) -> Result<PathBuf> {
    let path = dir.join(OWNED_DIR);
    fs::create_dir_all(&path)?;
    let metadata = fs::symlink_metadata(&path)?;
    anyhow::ensure!(
        metadata.is_dir() && !linked(&metadata),
        "ownership folder must not be a link"
    );
    Ok(path)
}

pub fn register(path: &Path) -> Result<()> {
    let _guard = CLEANUP_LOCK.lock().unwrap();
    let dir = path.parent().context("clip has no folder")?;
    let marker = ownership_dir(dir)?.join(path.file_name().context("clip has no name")?);
    let metadata = regular_metadata(path)?;
    let mut file = fs::File::options()
        .write(true)
        .create_new(true)
        .open(marker)?;
    serde_json::to_writer(&mut file, &fingerprint(&metadata))?;
    Ok(())
}

fn owned(path: &Path, markers: &Path, metadata: &fs::Metadata) -> bool {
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

struct ClipFile {
    path: PathBuf,
    name: String,
    size: u64,
    modified: SystemTime,
}

/// Deletes what [`plan`] selects; returns the deleted paths.
pub fn run(dir: &Path, max_gb: Option<u32>, max_days: Option<u32>) -> Result<Vec<PathBuf>> {
    if max_gb.is_none() && max_days.is_none() {
        return Ok(Vec::new());
    }
    let _guard = CLEANUP_LOCK.lock().unwrap();
    // Old/imported clips have no receipt and are deliberately never adopted by cleanup.
    let markers = dir.join(OWNED_DIR);
    match fs::symlink_metadata(&markers) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        result => {
            let metadata = result?;
            anyhow::ensure!(
                metadata.is_dir() && !linked(&metadata),
                "ownership folder must not be a link"
            );
        }
    }
    let favorites = protocol::load_favorites(dir).context("reading favorites")?;
    let mut clips = Vec::new();
    for entry in fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let entry = entry?;
        let path = entry.path();
        if !path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("mp4"))
        {
            continue;
        }
        let Ok(metadata) = regular_metadata(&path) else {
            continue;
        };
        if owned(&path, &markers, &metadata) {
            clips.push(ClipFile {
                name: entry.file_name().to_string_lossy().into_owned(),
                size: metadata.len(),
                modified: metadata.modified()?,
                path,
            });
        }
    }
    let max_bytes = max_gb.map(|gb| gb as u64 * 1_000_000_000);
    let max_age = max_days.map(|days| Duration::from_secs(days as u64 * 86_400));
    let doomed = plan(&clips, &favorites, max_bytes, max_age, SystemTime::now());
    let mut deleted = Vec::new();
    for index in doomed {
        let clip = &clips[index];
        if !regular_metadata(&clip.path)
            .is_ok_and(|metadata| owned(&clip.path, &markers, &metadata))
        {
            continue;
        }
        match fs::remove_file(&clip.path) {
            Ok(()) => {
                log(&format!("cleanup: deleted {}", clip.name));
                if let Err(e) = fs::remove_file(markers.join(&clip.name)) {
                    log(&format!("cleanup: couldn't remove ownership receipt: {e}"));
                }
                deleted.push(clip.path.clone());
            }
            Err(e) => log(&format!("cleanup: couldn't delete {}: {e}", clip.name)),
        }
    }
    Ok(deleted)
}

/// Indexes of clips to delete: those past the age limit, then the oldest remaining ones until the
/// folder fits the size limit. Favorites count towards the size but are never chosen.
fn plan(
    clips: &[ClipFile],
    favorites: &HashSet<String>,
    max_bytes: Option<u64>,
    max_age: Option<Duration>,
    now: SystemTime,
) -> Vec<usize> {
    let mut order: Vec<usize> = (0..clips.len()).collect();
    order.sort_by_key(|&i| clips[i].modified);
    let deletable = |i: &usize| {
        !favorites
            .iter()
            .any(|name| name.eq_ignore_ascii_case(&clips[*i].name))
    };

    let mut doomed: Vec<usize> = order
        .iter()
        .copied()
        .filter(deletable)
        .filter(|&i| {
            max_age.is_some_and(|age| {
                now.duration_since(clips[i].modified)
                    .is_ok_and(|elapsed| elapsed > age)
            })
        })
        .collect();
    if let Some(max_bytes) = max_bytes {
        let mut total: u64 = clips
            .iter()
            .enumerate()
            .filter(|(i, _)| !doomed.contains(i))
            .map(|(_, c)| c.size)
            .sum();
        for i in order.into_iter().filter(deletable) {
            if total <= max_bytes {
                break;
            }
            if !doomed.contains(&i) {
                total -= clips[i].size;
                doomed.push(i);
            }
        }
    }
    doomed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleanup_preserves_imports_changed_files_favorites_and_audio_backups() {
        let dir = std::env::temp_dir().join(format!("chroma-cleanup-test-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        for name in ["import.mp4", "owned.mp4", "changed.mp4", "favorite.mp4"] {
            fs::write(dir.join(name), b"synthetic").unwrap();
        }
        for name in ["owned.mp4", "changed.mp4", "favorite.mp4"] {
            register(&dir.join(name)).unwrap();
        }
        fs::write(dir.join("changed.mp4"), b"replacement personal media").unwrap();
        protocol::update_favorites(&dir, |favorites| {
            favorites.insert("FAVORITE.MP4".into());
        })
        .unwrap();
        let backup = protocol::muted_audio_path(&dir.join("owned.mp4"));
        fs::create_dir(backup.parent().unwrap()).unwrap();
        fs::write(&backup, b"preserved original audio").unwrap();
        assert!(run(&dir, None, None).unwrap().is_empty());
        assert_eq!(run(&dir, Some(0), None).unwrap(), [dir.join("owned.mp4")]);
        for name in ["import.mp4", "changed.mp4", "favorite.mp4"] {
            assert!(dir.join(name).exists());
        }
        assert!(backup.exists());
        fs::write(dir.join(".chroma-favorites.json"), b"invalid JSON").unwrap();
        assert!(run(&dir, Some(0), None).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    fn clip(name: &str, size: u64, days_old: u64, now: SystemTime) -> ClipFile {
        ClipFile {
            path: PathBuf::from(name),
            name: name.into(),
            size,
            modified: now - Duration::from_secs(days_old * 86_400),
        }
    }

    #[test]
    fn deletes_old_clips_then_oldest_until_under_the_size_limit() {
        let now = SystemTime::now();
        let clips = vec![
            clip("new.mp4", 4, 0, now),
            clip("old-favorite.mp4", 5, 40, now),
            clip("old.mp4", 3, 35, now),
            clip("middle.mp4", 3, 10, now),
            clip("recent.mp4", 3, 5, now),
        ];
        let favorites: HashSet<String> = ["old-favorite.mp4".to_string()].into();
        let names = |indexes: Vec<usize>| -> Vec<&str> {
            indexes
                .into_iter()
                .map(|i| clips[i].name.as_str())
                .collect()
        };

        let by_age = plan(
            &clips,
            &favorites,
            None,
            Some(Duration::from_secs(30 * 86_400)),
            now,
        );
        assert_eq!(names(by_age), ["old.mp4"]);

        // 18 bytes total; a 12-byte limit removes the two oldest non-favorites.
        let by_size = plan(&clips, &favorites, Some(12), None, now);
        assert_eq!(names(by_size), ["old.mp4", "middle.mp4"]);

        let none = plan(&clips, &favorites, None, None, now);
        assert!(none.is_empty());
    }
}
