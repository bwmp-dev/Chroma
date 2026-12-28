//! Automatic removal is restricted to unchanged files registered by this recorder.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};
use protocol::ownership::{self, OWNED_DIR, linked, owned, regular_metadata};

use crate::util::log;

static CLEANUP_LOCK: Mutex<()> = Mutex::new(());

pub fn register(path: &Path) -> Result<()> {
    let _guard = CLEANUP_LOCK.lock().unwrap();
    Ok(ownership::register(path)?)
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
            .is_some_and(|e| e.eq_ignore_ascii_case("mp4") || e.eq_ignore_ascii_case("png"))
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

    #[test]
    fn cleanup_treats_kept_screenshots_like_clips_and_leaves_other_pictures() {
        let dir = std::env::temp_dir().join(format!("chroma-cleanup-png-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        for name in ["kept.png", "favorite.png", "edited.png", "imported.png"] {
            fs::write(dir.join(name), b"picture").unwrap();
        }
        for name in ["kept.png", "favorite.png", "edited.png"] {
            register(&dir.join(name)).unwrap();
        }
        fs::write(dir.join("edited.png"), b"changed outside Chroma").unwrap();
        protocol::update_favorites(&dir, |favorites| {
            favorites.insert("favorite.png".into());
        })
        .unwrap();
        assert_eq!(run(&dir, Some(0), None).unwrap(), [dir.join("kept.png")]);
        for name in ["favorite.png", "edited.png", "imported.png"] {
            assert!(dir.join(name).exists());
        }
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
