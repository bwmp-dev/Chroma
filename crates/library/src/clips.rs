use crate::platform::recycle;
pub use crate::platform::{
    autostart_enabled, copy_to_clipboard, open_with_default_app, set_autostart, show_in_explorer,
};
use chrono::{DateTime, Datelike, Local, NaiveDate};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
const INVALID_NAME_CHARS: &str = "\\/:*?\"<>|";
#[derive(Clone, Debug, PartialEq)]
pub struct Clip {
    pub path: PathBuf,
    pub name: String,
    pub modified: SystemTime,
    pub size: u64,
}

impl Clip {
    pub fn recorded_at(&self) -> String {
        DateTime::<Local>::from(self.modified)
            .format("%Y-%m-%d %H:%M:%S")
            .to_string()
    }

    pub fn size_label(&self) -> String {
        format_size(self.size)
    }

    pub fn day(&self) -> NaiveDate {
        DateTime::<Local>::from(self.modified).date_naive()
    }

    pub fn screenshot(&self) -> bool {
        self.path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("png"))
    }

    pub fn title(&self) -> &str {
        self.name
            .rsplit_once('.')
            .map_or(&self.name, |(stem, _)| stem)
    }

    /// What to show for the clip: "Fortnite · 21:14" for names Chroma generated, otherwise the
    /// name the user gave it.
    pub fn display_title(&self) -> String {
        if self.screenshot() {
            return self.title().to_owned();
        }
        match protocol::parse_clip_stem(self.title()) {
            Some(auto) => format!(
                "{} · {:02}:{:02}",
                auto.game.as_deref().unwrap_or("Clip"),
                auto.hour,
                auto.minute
            ),
            None => self.title().to_string(),
        }
    }

    /// The game it was recorded from, when Chroma named it.
    pub fn game(&self) -> Option<String> {
        if self.screenshot() {
            return None;
        }
        protocol::parse_clip_stem(self.title()).and_then(|auto| auto.game)
    }

    /// Case-insensitive match on the file name or the displayed title; empty matches everything.
    pub fn matches(&self, query: &str) -> bool {
        let query = query.trim().to_lowercase();
        query.is_empty()
            || self.name.to_lowercase().contains(&query)
            || self.display_title().to_lowercase().contains(&query)
    }
}

/// `Clip::display_title` for the clip at `path`.
pub fn display_title(path: &Path) -> String {
    let clip = Clip {
        path: path.to_owned(),
        name: path.file_name().unwrap_or_default().display().to_string(),
        modified: SystemTime::UNIX_EPOCH,
        size: 0,
    };
    clip.display_title()
}

/// Parses a time typed as `m:ss.s`, `h:mm:ss` or plain seconds.
pub fn parse_time(text: &str) -> Option<f64> {
    let mut total = 0.0;
    for part in text.trim().split(':') {
        let value: f64 = part.trim().parse().ok()?;
        if value < 0.0 || !value.is_finite() {
            return None;
        }
        total = total * 60.0 + value;
    }
    Some(total)
}

pub fn set_favorite(path: &Path, favorite: bool) -> io::Result<()> {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return Ok(());
    };
    let name = name.to_string_lossy().into_owned();
    protocol::update_favorites(dir, |favorites| {
        if favorite {
            favorites.insert(name);
        } else {
            favorites.remove(&name);
        }
    })
}

/// Heading for a group of clips: "Today", "Yesterday", a weekday within the last week, else a date.
pub fn day_label(day: NaiveDate, today: NaiveDate) -> String {
    match (today - day).num_days() {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        2..=6 => day.format("%A").to_string(),
        _ if day.year() == today.year() => day.format("%B %-d").to_string(),
        _ => day.format("%B %-d, %Y").to_string(),
    }
}

/// `m:ss` for duration badges, e.g. `0:22` or `10:05`.
pub fn format_duration(seconds: f64) -> String {
    let total = seconds.max(0.0).round() as u64;
    format!("{}:{:02}", total / 60, total % 60)
}

/// Track names written by other tools are often generic ("SoundHandler"); number those instead.
pub fn track_label(name: &str, index: usize) -> String {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.ends_with("Handler") || trimmed.contains("Media Audio") {
        format!("Audio {}", index + 1)
    } else {
        trimmed.to_string()
    }
}

/// Newest first. Files that disappear mid-scan (e.g. deleted by another process) are skipped.
pub fn scan(dir: &Path) -> io::Result<Vec<Clip>> {
    let mut clips = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("mp4") || ext.eq_ignore_ascii_case("png"))
        {
            continue;
        }
        let metadata = match entry.metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            result => result?,
        };
        if !metadata.is_file() {
            continue;
        }
        clips.push(Clip {
            name: entry.file_name().to_string_lossy().into_owned(),
            modified: metadata.modified()?,
            size: metadata.len(),
            path,
        });
    }
    clips.sort_by_key(|clip| std::cmp::Reverse(clip.modified));
    Ok(clips)
}

pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// `m:ss.s`, e.g. `1:05.3`.
pub fn format_time(seconds: f64) -> String {
    let tenths = (seconds.max(0.0) * 10.0).round() as u64;
    format!("{}:{:02}.{}", tenths / 600, tenths / 10 % 60, tenths % 10)
}

/// Moves the clip, and any muted audio saved for it, to the Recycle Bin, so a mistaken delete
/// can be undone.
pub fn move_to_recycle_bin(path: &Path) -> io::Result<()> {
    recycle(path)?;
    let muted = protocol::muted_audio_path(path);
    if muted.exists() {
        recycle(&muted)?;
    }
    set_favorite(path, false)
}

/// Keep the original file type on rename.
pub fn rename(path: &Path, new_name: &str) -> io::Result<PathBuf> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("mp4");
    let name = new_name.trim();
    let stem = match name.len().checked_sub(4) {
        Some(split)
            if name.is_char_boundary(split)
                && name[split..].eq_ignore_ascii_case(&format!(".{ext}")) =>
        {
            name[..split].trim()
        }
        _ => name,
    };
    if stem.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The name can't be empty.",
        ));
    }
    if let Some(bad) = stem
        .chars()
        .find(|c| INVALID_NAME_CHARS.contains(*c) || c.is_control())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("Names can't contain {bad}"),
        ));
    }
    let target = path.with_file_name(format!("{stem}.{ext}"));
    if target == path {
        return Ok(target);
    }
    if target.exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{stem}.{ext} already exists."),
        ));
    }
    fs::rename(path, &target)?;
    let muted = protocol::muted_audio_path(path);
    if muted.exists() {
        fs::rename(&muted, protocol::muted_audio_path(&target))?;
    }
    // A favorite stays a favorite under its new name.
    if let (Some(dir), Some(old), Some(new)) = (path.parent(), path.file_name(), target.file_name())
    {
        let (old, new) = (
            old.to_string_lossy().into_owned(),
            new.to_string_lossy().into_owned(),
        );
        protocol::update_favorites(dir, |favorites| {
            if favorites.remove(&old) {
                favorites.insert(new);
            }
        })?;
    }
    Ok(target)
}

/// A free name next to the clip for a copy made from it, e.g. `clip_trim.mp4`, `clip_trim2.mp4`.
pub fn sibling_path(path: &Path, suffix: &str) -> PathBuf {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let ext = path.extension().unwrap_or_default().to_string_lossy();
    let mut candidate = path.with_file_name(format!("{stem}_{suffix}.{ext}"));
    let mut n = 2;
    while candidate.exists() {
        candidate = path.with_file_name(format!("{stem}_{suffix}{n}.{ext}"));
        n += 1;
    }
    candidate
}

/// A free name next to the clip for a GIF of it.
pub fn gif_path(clip: &Path) -> PathBuf {
    let path = clip.with_extension("gif");
    if path.exists() {
        sibling_path(&path, "copy")
    } else {
        path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_library_preserves_screenshot_format_and_originals() {
        let folder = tempfile::tempdir().unwrap();
        let dir = folder.path();
        fs::write(dir.join("clip.MP4"), b"video").unwrap();
        fs::write(dir.join("clip.notes.PNG"), b"picture").unwrap();
        fs::create_dir(dir.join("folder.png")).unwrap();
        fs::write(dir.join("notes.txt"), b"notes").unwrap();
        let library = scan(dir).unwrap();
        assert_eq!(library.len(), 2);
        let png = library.iter().find(|c| c.screenshot()).unwrap();
        assert_eq!(png.display_title(), "clip.notes");
        assert!(png.game().is_none());
        let renamed = rename(&png.path, "new.png").unwrap();
        assert_eq!(renamed, dir.join("new.PNG"));
        let copy = sibling_path(&renamed, "annotated");
        fs::write(&copy, b"first edit").unwrap();
        assert_eq!(
            sibling_path(&renamed, "annotated"),
            dir.join("new_annotated2.PNG")
        );
        assert_eq!(fs::read(renamed).unwrap(), b"picture");
    }

    #[test]
    fn formats_sizes() {
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1536), "1.5 KB");
        assert_eq!(format_size(25 * 1024 * 1024), "25.0 MB");
        assert_eq!(format_size(3 * 1024 * 1024 * 1024), "3.0 GB");
    }

    #[test]
    fn labels_days_relative_to_today() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let day = |m, d| NaiveDate::from_ymd_opt(2026, m, d).unwrap();
        assert_eq!(day_label(today, today), "Today");
        assert_eq!(day_label(day(11, 30), today), "Yesterday");
        assert_eq!(day_label(day(11, 28), today), "Saturday");
        assert_eq!(day_label(day(11, 2), today), "November 2");
        assert_eq!(
            day_label(NaiveDate::from_ymd_opt(2025, 7, 4).unwrap(), today),
            "July 4, 2025"
        );
    }

    #[test]
    fn formats_durations_and_track_names() {
        assert_eq!(format_duration(22.4), "0:22");
        assert_eq!(format_duration(605.0), "10:05");
        assert_eq!(track_label("SoundHandler", 0), "Audio 1");
        assert_eq!(track_label("Microphone", 2), "Microphone");
    }

    #[test]
    fn search_matches_names_case_insensitively() {
        let clip = Clip {
            path: PathBuf::from("Clutch 1v3.mp4"),
            name: "Clutch 1v3.mp4".into(),
            modified: SystemTime::UNIX_EPOCH,
            size: 0,
        };
        assert!(clip.matches(""));
        assert!(clip.matches("CLUTCH"));
        assert!(!clip.matches("ragdoll"));
        assert_eq!(clip.title(), "Clutch 1v3");
    }

    #[test]
    fn generated_names_show_game_and_time() {
        let clip = |name: &str| Clip {
            path: PathBuf::from(name),
            name: name.into(),
            modified: SystemTime::UNIX_EPOCH,
            size: 0,
        };
        let game = clip("Fortnite_2026-11-30_21-14-02.mp4");
        assert_eq!(game.display_title(), "Fortnite · 21:14");
        assert_eq!(game.game().as_deref(), Some("Fortnite"));
        assert!(game.matches("fortnite"));
        assert_eq!(
            clip("Chroma_2026-11-30_09-05-59_2.mp4").display_title(),
            "Clip · 09:05"
        );
        assert_eq!(clip("Clutch 1v3.mp4").display_title(), "Clutch 1v3");
        assert_eq!(clip("Clutch 1v3.mp4").game(), None);
    }

    #[test]
    fn parses_typed_times() {
        assert_eq!(parse_time("1:05.5"), Some(65.5));
        assert_eq!(parse_time(" 12.25 "), Some(12.25));
        assert_eq!(parse_time("1:00:01"), Some(3601.0));
        assert_eq!(parse_time("abc"), None);
        assert_eq!(parse_time("-3"), None);
    }

    #[test]
    fn favorites_follow_renames_and_deletes() {
        let dir = std::env::temp_dir().join(format!("chroma-favorites-ui-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let clip = dir.join("a.mp4");
        fs::write(&clip, b"x").unwrap();
        set_favorite(&clip, true).unwrap();
        let renamed = rename(&clip, "b").unwrap();
        let favorites = protocol::load_favorites(&dir).unwrap();
        assert!(favorites.contains("b.mp4") && !favorites.contains("a.mp4"));
        set_favorite(&renamed, false).unwrap();
        assert!(protocol::load_favorites(&dir).unwrap().is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn favorite_changes_at_the_same_time_are_all_kept() {
        let folder = tempfile::tempdir().unwrap();
        std::thread::scope(|scope| {
            for i in 0..16 {
                let path = folder.path().join(format!("{i}.png"));
                scope.spawn(move || set_favorite(&path, true).unwrap());
            }
        });
        assert_eq!(protocol::load_favorites(folder.path()).unwrap().len(), 16);
    }

    #[test]
    fn formats_times() {
        assert_eq!(format_time(0.0), "0:00.0");
        assert_eq!(format_time(65.34), "1:05.3");
    }

    #[test]
    fn rename_keeps_extension_and_rejects_bad_names() {
        let dir = std::env::temp_dir().join(format!("chroma-rename-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let original = dir.join("Chroma_1.mp4");
        fs::write(&original, b"x").unwrap();
        fs::write(dir.join("taken.mp4"), b"y").unwrap();

        assert!(rename(&original, "  ").is_err());
        assert!(rename(&original, "a/b").is_err());
        assert_eq!(
            rename(&original, "taken").unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        let renamed = rename(&original, "Big play.MP4").unwrap();
        assert_eq!(renamed, dir.join("Big play.mp4"));
        assert!(renamed.exists() && !original.exists());
        assert_eq!(
            sibling_path(&renamed, "trim"),
            dir.join("Big play_trim.mp4")
        );
        fs::write(dir.join("Big play_trim.mp4"), b"z").unwrap();
        assert_eq!(
            sibling_path(&renamed, "trim"),
            dir.join("Big play_trim2.mp4")
        );
        assert_eq!(gif_path(&renamed), dir.join("Big play.gif"));
        fs::write(dir.join("Big play.gif"), b"g").unwrap();
        assert_eq!(gif_path(&renamed), dir.join("Big play_copy.gif"));
        fs::remove_dir_all(dir).unwrap();
    }
}
