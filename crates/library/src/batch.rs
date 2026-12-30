use std::collections::HashSet;
use std::fs::{self, File, FileTimes};
use std::io;
use std::path::{Path, PathBuf};

use crate::browse;
use crate::clips::{self, Clip};
use crate::editing;
use crate::platform::rename_new;
use crate::session::ClipAction;

/// Something done to several clips.
#[derive(Clone, Debug, PartialEq)]
pub enum Batch {
    Delete {
        /// Whether the user chose to delete favorites too.
        favorites: bool,
    },
    Favorite(bool),
    /// Move them to this folder.
    Move(PathBuf),
    /// Make one clip of them, oldest first, and keep the originals.
    Join,
}

impl Batch {
    pub fn can_join(clips: &[Clip]) -> bool {
        clips.len() > 1 && !clips.iter().any(Clip::screenshot)
    }

    /// Adds the clips to the favorites, or removes them if they all are favorites.
    pub fn favorite(clips: &[Clip], favorites: &HashSet<String>) -> Self {
        let all = clips
            .iter()
            .all(|clip| browse::is_favorite(favorites, &clip.path));
        Self::Favorite(!all)
    }

    pub fn action(&self) -> ClipAction {
        match self {
            Self::Delete { .. } => ClipAction::Delete,
            Self::Favorite(_) => ClipAction::Favorite,
            Self::Move(_) => ClipAction::Move,
            Self::Join => ClipAction::Join,
        }
    }

    /// What to say while it runs.
    pub fn progress(&self, count: usize) -> String {
        match self {
            Self::Delete { .. } => format!("Deleting {count}…"),
            Self::Favorite(_) => "Updating favorites…".into(),
            Self::Move(_) => format!("Moving {count}…"),
            Self::Join => format!("Joining {count} clips…"),
        }
    }
}

/// How many clips, screenshots or both there are, such as "3 clips".
pub fn count_label(clips: &[Clip]) -> String {
    let screenshots = clips.iter().filter(|clip| clip.screenshot()).count();
    let kind = match screenshots {
        0 => "clip",
        _ if screenshots == clips.len() => "screenshot",
        _ => "item",
    };
    counted(clips.len(), kind)
}

fn counted(count: usize, kind: &str) -> String {
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {kind}{plural}")
}

/// A question whether to delete several clips. Favorites are kept unless the user includes them.
#[derive(Clone, Debug, PartialEq)]
pub struct Removal {
    favorites: Vec<Clip>,
    others: Vec<Clip>,
    pub include_favorites: bool,
}

impl Removal {
    pub fn new(clips: Vec<Clip>, favorites: &HashSet<String>) -> Self {
        let (favorites, others) = clips
            .into_iter()
            .partition(|clip| browse::is_favorite(favorites, &clip.path));
        Self {
            favorites,
            others,
            include_favorites: false,
        }
    }

    pub fn clips(&self) -> Vec<Clip> {
        let favorites = self.favorites.iter().filter(|_| self.include_favorites);
        self.others.iter().chain(favorites).cloned().collect()
    }

    /// Whether there is anything to delete.
    pub fn is_ready(&self) -> bool {
        self.include_favorites || !self.others.is_empty()
    }

    /// The clips it is about, such as "3 clips".
    pub fn label(&self) -> String {
        count_label(&if self.is_ready() {
            self.clips()
        } else {
            self.favorites.clone()
        })
    }

    /// The label of the choice to include the favorites, if there are any.
    pub fn favorites_label(&self) -> Option<String> {
        let count = self.favorites.len();
        (count > 0).then(|| format!("Also delete {}", counted(count, "favorite")))
    }

    /// What happens to the favorites, if there are any.
    pub fn note(&self) -> Option<String> {
        let count = self.favorites.len();
        if count == 0 {
            return None;
        }
        Some(if self.include_favorites {
            format!("This includes {}.", counted(count, "favorite"))
        } else if self.others.is_empty() {
            "Only favorites are selected, and they are kept.".into()
        } else {
            let verb = if count == 1 { "is" } else { "are" };
            format!("{} {verb} kept.", counted(count, "favorite"))
        })
    }

    pub fn batch(&self) -> Batch {
        Batch::Delete {
            favorites: self.include_favorites,
        }
    }
}

/// What became of the clips of a batch.
#[derive(Debug, PartialEq)]
pub struct Report {
    pub batch: Batch,
    total: usize,
    /// Those that are deleted, moved or changed, or the new clip that was made of all.
    pub done: Vec<PathBuf>,
    /// Why the others aren't. A clip that left the folder with something left undone is in both.
    pub failed: Vec<(PathBuf, String)>,
}

impl Report {
    /// The error to show, or the text it succeeded with if that can't be seen otherwise.
    pub fn result(&self) -> Result<Option<String>, String> {
        if !self.failed.is_empty() {
            return Err(self.failure());
        }
        Ok(match &self.batch {
            Batch::Move(folder) => {
                let count = counted(self.done.len(), "item");
                let folder = folder.file_name().unwrap_or(folder.as_os_str()).display();
                Some(format!("Moved {count} to {folder}"))
            }
            Batch::Join => {
                let name = self.done.first().and_then(|path| path.file_name());
                let name = name.unwrap_or_default().display();
                Some(format!("Joined {} clips into {name}", self.total))
            }
            Batch::Delete { .. } | Batch::Favorite(_) => None,
        })
    }

    fn failure(&self) -> String {
        const NAMES: usize = 3;
        let mut reasons: Vec<(&str, Vec<String>)> = Vec::new();
        for (path, reason) in &self.failed {
            let name = path.file_name().unwrap_or_default().display().to_string();
            match reasons.iter_mut().find(|(other, _)| other == reason) {
                Some((_, names)) => names.push(name),
                None => reasons.push((reason, vec![name])),
            }
        }
        let list = |names: &[String]| match names.len().saturating_sub(NAMES) {
            0 => names.join(", "),
            more => format!("{} and {more} more", names[..NAMES].join(", ")),
        };
        let more = reasons.len().saturating_sub(NAMES);
        let shown = reasons.iter().take(NAMES);
        let mut shown: Vec<_> = shown
            .map(|(reason, names)| format!("{} ({reason})", list(names)))
            .collect();
        if more > 0 {
            shown.push(format!("and {more} other reasons"));
        }
        let verb = match self.batch {
            Batch::Delete { .. } => "delete",
            Batch::Favorite(_) => "update",
            Batch::Move(_) => "move",
            Batch::Join => return format!("Couldn't join the clips: {}", self.failed[0].1),
        };
        format!(
            "Couldn't {verb} {} of {}: {}",
            self.failed.len(),
            self.total,
            shown.join("; ")
        )
    }
}

/// Does what it can to each clip. This may take long.
pub fn run(batch: Batch, clips: &[Clip]) -> Report {
    let (done, failed) = match &batch {
        Batch::Delete { favorites } => delete(clips, *favorites, clips::move_to_recycle_bin),
        Batch::Favorite(favorite) => set_favorites(clips, *favorite),
        Batch::Move(folder) => move_all(clips, folder, rename_new),
        Batch::Join => join(clips),
    };
    Report {
        batch,
        total: clips.len(),
        done,
        failed,
    }
}

type Outcome = (Vec<PathBuf>, Vec<(PathBuf, String)>);

fn all_failed(clips: &[Clip], reason: &str) -> Outcome {
    let failed = clips.iter().map(|clip| (clip.path.clone(), reason.into()));
    (Vec::new(), failed.collect())
}

/// Runs something that takes each clip away from its folder.
fn take_away(clips: &[Clip], run: impl Fn(&Clip) -> io::Result<()>) -> Outcome {
    let (mut done, mut failed) = (Vec::new(), Vec::new());
    for clip in clips {
        let exists = clip.path.is_file();
        let result = if exists {
            run(clip)
        } else {
            Err(io::Error::other("it no longer exists"))
        };
        if exists && !clip.path.exists() {
            done.push(clip.path.clone());
        }
        if let Err(e) = result {
            failed.push((clip.path.clone(), e.to_string()));
        }
    }
    (done, failed)
}

fn delete(
    clips: &[Clip],
    include_favorites: bool,
    recycle: impl Fn(&Path) -> io::Result<()>,
) -> Outcome {
    let Some(dir) = clips.first().and_then(|clip| clip.path.parent()) else {
        return Default::default();
    };
    // The library shows no favorites if it can't read them, so the user can't have seen them.
    let favorites = match protocol::load_favorites(dir) {
        _ if include_favorites => HashSet::new(),
        Ok(favorites) => favorites,
        Err(e) => return all_failed(clips, &format!("the favorites can't be read: {e}")),
    };
    take_away(clips, |clip| {
        if browse::is_favorite(&favorites, &clip.path) {
            return Err(io::Error::other("it is a favorite now"));
        }
        let metadata = fs::metadata(&clip.path)?;
        if (metadata.len(), metadata.modified()?) != (clip.size, clip.modified) {
            return Err(io::Error::other("it changed in the meantime"));
        }
        recycle(&clip.path)
    })
}

fn set_favorites(clips: &[Clip], favorite: bool) -> Outcome {
    let (existing, missing): (Vec<_>, Vec<_>) = clips.iter().partition(|clip| clip.path.is_file());
    let Some(dir) = existing.first().and_then(|clip| clip.path.parent()) else {
        return all_failed(clips, "it no longer exists");
    };
    let changed = protocol::update_favorites(dir, |favorites| {
        for name in existing.iter().filter_map(|clip| clip.path.file_name()) {
            let name = name.to_string_lossy();
            if favorite {
                favorites.insert(name.into_owned());
            } else {
                favorites.remove(name.as_ref());
            }
        }
    });
    if let Err(e) = changed {
        return all_failed(clips, &e.to_string());
    }
    let missing = missing.into_iter().map(|clip| {
        let reason = "it no longer exists".to_string();
        (clip.path.clone(), reason)
    });
    let done = existing.into_iter().map(|clip| clip.path.clone());
    (done.collect(), missing.collect())
}

fn join(clips: &[Clip]) -> Outcome {
    let mut ordered: Vec<_> = clips.iter().collect();
    ordered.sort_by(|a, b| (a.modified, &a.name).cmp(&(b.modified, &b.name)));
    let paths: Vec<_> = ordered.iter().map(|clip| clip.path.clone()).collect();
    let Some(first) = paths.first() else {
        return Default::default();
    };
    let joined = clips::sibling_path(first, "joined");
    match editing::join(&paths, &joined) {
        Ok(()) => (vec![joined], Vec::new()),
        Err(e) => (Vec::new(), vec![(first.clone(), format!("{e:#}"))]),
    }
}

type Rename = fn(&Path, &Path) -> io::Result<()>;

fn move_all(clips: &[Clip], folder: &Path, rename: Rename) -> Outcome {
    let folder = match fs::canonicalize(folder) {
        Ok(folder) if folder.is_dir() => folder,
        Ok(_) => return all_failed(clips, "the destination isn't a folder"),
        Err(e) => return all_failed(clips, &format!("the folder can't be opened: {e}")),
    };
    let dir = clips.first().and_then(|clip| clip.path.parent());
    if dir.is_some_and(|dir| fs::canonicalize(dir).is_ok_and(|dir| dir == folder)) {
        return all_failed(clips, "it is already in this folder");
    }
    take_away(clips, |clip| {
        move_file(&clip.path, &folder, rename)?;
        forget(&clip.path)
            .map_err(|e| io::Error::other(format!("it was moved, but still has records: {e}")))
    })
}

/// Removes what the library's folder records about a clip that left it.
fn forget(path: &Path) -> io::Result<()> {
    clips::set_favorite(path, false)?;
    let name = path.file_name().unwrap_or_default();
    match fs::remove_file(
        path.with_file_name(protocol::ownership::OWNED_DIR)
            .join(name),
    ) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// A file at its new place. It can go back until `finish`.
struct Placed<'a> {
    from: &'a Path,
    to: &'a Path,
    /// Whether the original is still there.
    copied: bool,
}

impl<'a> Placed<'a> {
    fn new(from: &'a Path, to: &'a Path, rename: Rename) -> io::Result<Self> {
        let copied = match rename(from, to) {
            Ok(()) => false,
            Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
                copy_new(from, to)?;
                true
            }
            Err(e) => return Err(e),
        };
        Ok(Self { from, to, copied })
    }

    fn undo(&self, rename: Rename) -> io::Result<()> {
        if self.copied {
            fs::remove_file(self.to)
        } else {
            rename(self.to, self.from)
        }
    }

    fn finish(&self) -> io::Result<()> {
        if self.copied {
            fs::remove_file(self.from)?;
        }
        Ok(())
    }
}

/// Moves a clip and any muted audio saved for it into another folder. Either both go or none, and
/// nothing is removed before it is complete in the other place.
fn move_file(path: &Path, folder: &Path, rename: Rename) -> io::Result<()> {
    let target = folder.join(path.file_name().unwrap_or_default());
    let muted = protocol::muted_audio_path(path);
    let muted_target = protocol::muted_audio_path(&target);
    for target in [&target, &muted_target] {
        if target.try_exists()? {
            return Err(already_exists());
        }
    }
    let audio = if muted.try_exists()? {
        fs::create_dir_all(muted_target.parent().unwrap_or(folder))?;
        Some(Placed::new(&muted, &muted_target, rename)?)
    } else {
        None
    };
    let moved = Placed::new(path, &target, rename).and_then(|clip| {
        clip.finish().map_err(|e| match clip.undo(rename) {
            Ok(()) => e,
            Err(undo) => io::Error::other(format!("{e}, and its copy stays there: {undo}")),
        })
    });
    if let Err(e) = moved {
        let undone = audio.map_or(Ok(()), |audio| audio.undo(rename));
        return Err(match undone {
            Ok(()) => explained(e),
            Err(undo) => {
                let place = muted_target.display();
                io::Error::other(format!(
                    "{e}, and its muted audio is now at {place}: {undo}"
                ))
            }
        });
    }
    audio.map_or(Ok(()), |audio| audio.finish()).map_err(|e| {
        let place = muted.display();
        io::Error::other(format!(
            "it was moved, but its muted audio is also still at {place}: {e}"
        ))
    })
}

fn already_exists() -> io::Error {
    let kind = io::ErrorKind::AlreadyExists;
    io::Error::new(kind, "the folder already has a file with this name")
}

fn explained(e: io::Error) -> io::Error {
    match e.kind() {
        io::ErrorKind::AlreadyExists => already_exists(),
        _ => e,
    }
}

/// Copies a file with its date to a name that isn't taken. The name only ever has the whole file.
fn copy_new(from: &Path, to: &Path) -> io::Result<()> {
    let mut source = File::open(from)?;
    let before = source.metadata()?;
    let mut copy = tempfile::Builder::new()
        .prefix(".chroma-move-")
        .tempfile_in(to.parent().unwrap_or(Path::new("")))?;
    let copied = io::copy(&mut source, &mut copy)?;
    let file = copy.as_file();
    // The file is private to the user otherwise. Drives without permissions refuse this.
    #[cfg(unix)]
    let _ = file.set_permissions(before.permissions());
    file.set_times(FileTimes::new().set_modified(before.modified()?))?;
    file.sync_all()?;
    let after = fs::metadata(from)?;
    if copied != after.len() || before.modified()? != after.modified()? {
        return Err(io::Error::other("it changed while it was copied"));
    }
    copy.persist_noclobber(to)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use tempfile::TempDir;

    use super::*;

    /// A library with these clips, and an empty folder on the same drive.
    fn library(names: &[&str]) -> (TempDir, TempDir, Vec<Clip>) {
        let (library, folder) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        for name in names {
            let path = library.path().join(name);
            fs::write(&path, name).unwrap();
            let file = File::options().write(true).open(path).unwrap();
            file.set_modified(modified).unwrap();
        }
        let mut clips = clips::scan(library.path()).unwrap();
        clips.sort_by(|a, b| a.name.cmp(&b.name));
        (library, folder, clips)
    }

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn read(path: &Path) -> String {
        fs::read_to_string(path).unwrap()
    }

    /// The names of the files in a folder other than the favorites and their lock.
    fn files(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| !name.starts_with(".chroma-favorites"))
            .collect();
        names.sort();
        names
    }

    fn names(paths: &[PathBuf]) -> Vec<&str> {
        let names = paths.iter().map(|path| path.file_name().unwrap());
        names.map(|name| name.to_str().unwrap()).collect()
    }

    fn reasons(failed: &[(PathBuf, String)]) -> Vec<(&str, &str)> {
        let failed = failed.iter();
        failed
            .map(|(path, reason)| (path.file_name().unwrap().to_str().unwrap(), reason.as_str()))
            .collect()
    }

    fn other_drive(_: &Path, _: &Path) -> io::Result<()> {
        Err(io::ErrorKind::CrossesDevices.into())
    }

    #[test]
    fn moved_clips_leave_the_library_with_their_audio_and_records() {
        for rename in [rename_new, other_drive] {
            let (library, folder, clips) = library(&["a.mp4", "b.png", "c.mp4"]);
            let dir = library.path();
            for clip in &clips {
                clips::set_favorite(&clip.path, true).unwrap();
                write(
                    &dir.join(protocol::ownership::OWNED_DIR).join(&clip.name),
                    "receipt",
                );
            }
            let audio = protocol::muted_audio_path(&clips[0].path);
            write(&audio, "audio");

            let (done, failed) = move_all(&clips[..2], folder.path(), rename);
            assert_eq!(reasons(&failed), []);
            assert_eq!(names(&done), ["a.mp4", "b.png"]);
            assert_eq!(files(folder.path()), [".chroma-muted", "a.mp4", "b.png"]);
            let target = folder.path().join("a.mp4");
            assert_eq!(read(&target), "a.mp4");
            assert_eq!(read(&protocol::muted_audio_path(&target)), "audio");
            let modified = fs::metadata(&target).unwrap().modified().unwrap();
            assert_eq!(modified, clips[0].modified);

            assert!(!audio.exists());
            assert_eq!(files(dir), [".chroma-muted", ".chroma-owned", "c.mp4"]);
            assert_eq!(files(&dir.join(protocol::ownership::OWNED_DIR)), ["c.mp4"]);
            let favorites = protocol::load_favorites(dir).unwrap();
            assert_eq!(favorites, ["c.mp4".to_string()].into());
        }
    }

    #[test]
    fn a_partly_failed_move_overwrites_and_loses_nothing() {
        for rename in [rename_new, other_drive] {
            let (library, folder, clips) = library(&["a.mp4", "b.mp4", "c.mp4", "d.mp4"]);
            clips::set_favorite(&clips[0].path, true).unwrap();
            let taken = folder.path().join("a.mp4");
            write(&taken, "another a");
            // Only the muted audio of this one has a name that is taken.
            let taken_audio = protocol::muted_audio_path(&folder.path().join("b.mp4"));
            write(&taken_audio, "another b");
            write(&protocol::muted_audio_path(&clips[1].path), "audio of b");
            fs::remove_file(&clips[2].path).unwrap();

            let (done, failed) = move_all(&clips, folder.path(), rename);
            assert_eq!(names(&done), ["d.mp4"]);
            let exists = "the folder already has a file with this name";
            assert_eq!(
                reasons(&failed),
                [
                    ("a.mp4", exists),
                    ("b.mp4", exists),
                    ("c.mp4", "it no longer exists")
                ]
            );
            assert_eq!(read(&taken), "another a");
            assert_eq!(read(&taken_audio), "another b");
            assert_eq!(read(&clips[0].path), "a.mp4");
            assert_eq!(read(&clips[1].path), "b.mp4");
            let audio = protocol::muted_audio_path(&clips[1].path);
            assert_eq!(read(&audio), "audio of b");
            assert_eq!(files(folder.path()), [".chroma-muted", "a.mp4", "d.mp4"]);
            assert_eq!(protocol::load_favorites(library.path()).unwrap().len(), 1);
        }
    }

    #[test]
    fn muted_audio_goes_back_when_its_clip_cannot_follow() {
        fn only_audio(from: &Path, to: &Path) -> io::Result<()> {
            if from.parent().unwrap().ends_with(".chroma-muted") {
                return rename_new(from, to);
            }
            Err(io::Error::other("denied"))
        }
        let (_library, folder, clips) = library(&["a.mp4"]);
        let audio = protocol::muted_audio_path(&clips[0].path);
        write(&audio, "audio");
        let (done, failed) = move_all(&clips, folder.path(), only_audio);
        assert_eq!(names(&done), [""; 0]);
        assert_eq!(reasons(&failed), [("a.mp4", "denied")]);
        assert_eq!(read(&audio), "audio");
        assert_eq!(read(&clips[0].path), "a.mp4");
    }

    #[cfg(windows)]
    #[test]
    fn a_clip_in_use_stays_and_leaves_no_copy() {
        use std::os::windows::fs::OpenOptionsExt;
        const SHARE_READ: u32 = 1;
        for rename in [rename_new, other_drive] {
            let (_library, folder, clips) = library(&["a.mp4"]);
            let open = File::options()
                .read(true)
                .share_mode(SHARE_READ)
                .open(&clips[0].path);
            let open = open.unwrap();
            let (done, failed) = move_all(&clips, folder.path(), rename);
            assert_eq!((done.len(), failed.len()), (0, 1));
            drop(open);
            assert_eq!(files(folder.path()), [""; 0]);
            assert_eq!(read(&clips[0].path), "a.mp4");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_clip_moves_to_another_drive() {
        let (_library, _, clips) = library(&["a.mp4"]);
        // Always a file system of its own, where there is one.
        let Ok(folder) = tempfile::tempdir_in("/dev/shm") else {
            return;
        };
        let (done, failed) = move_all(&clips, folder.path(), rename_new);
        assert_eq!((done.len(), reasons(&failed)), (1, vec![]));
        assert_eq!(read(&folder.path().join("a.mp4")), "a.mp4");
        assert!(!clips[0].path.exists());
    }

    #[test]
    fn a_folder_that_cannot_take_clips_is_refused() {
        let (library, folder, clips) = library(&["a.mp4"]);
        let refused = |folder: &Path| {
            let (done, failed) = move_all(&clips, folder, rename_new);
            assert_eq!((done.len(), failed.len()), (0, 1));
            failed[0].1.clone()
        };
        let same = library.path().join(".");
        assert_eq!(refused(&same), "it is already in this folder");
        assert_eq!(refused(&clips[0].path), "the destination isn't a folder");
        assert!(refused(&folder.path().join("gone")).starts_with("the folder can't be opened"));
        assert!(clips[0].path.exists());
    }

    #[test]
    fn deleting_keeps_favorites_and_changed_clips() {
        let (library, _, clips) = library(&["a.mp4", "b.mp4", "c.mp4", "d.mp4"]);
        clips::set_favorite(&clips[1].path, true).unwrap();
        fs::write(&clips[2].path, "another clip").unwrap();
        let recycle = |path: &Path| {
            fs::remove_file(path)?;
            if path.ends_with("d.mp4") {
                return Err(io::Error::other("its audio is in use"));
            }
            Ok(())
        };
        let (done, failed) = delete(&clips, false, recycle);
        assert_eq!(names(&done), ["a.mp4", "d.mp4"]);
        assert_eq!(
            reasons(&failed),
            [
                ("b.mp4", "it is a favorite now"),
                ("c.mp4", "it changed in the meantime"),
                ("d.mp4", "its audio is in use")
            ]
        );
        assert_eq!(files(library.path()), ["b.mp4", "c.mp4"]);

        let (done, _) = delete(&clips[1..2], true, recycle);
        assert_eq!(names(&done), ["b.mp4"]);
    }

    #[test]
    fn nothing_is_deleted_while_the_favorites_are_unreadable() {
        let (library, _, clips) = library(&["a.mp4"]);
        write(&library.path().join(".chroma-favorites.json"), "not JSON");
        let (done, failed) = delete(&clips, false, |path| fs::remove_file(path));
        assert_eq!(names(&done), [""; 0]);
        assert!(failed[0].1.starts_with("the favorites can't be read"));
        assert!(clips[0].path.exists());
    }

    #[test]
    fn favorites_change_together() {
        let (library, _, clips) = library(&["a.mp4", "b.mp4", "c.mp4"]);
        let favorites = || protocol::load_favorites(library.path()).unwrap();
        clips::set_favorite(&clips[0].path, true).unwrap();
        assert_eq!(Batch::favorite(&clips, &favorites()), Batch::Favorite(true));
        fs::remove_file(&clips[2].path).unwrap();
        let report = run(Batch::Favorite(true), &clips);
        assert_eq!(names(&report.done), ["a.mp4", "b.mp4"]);
        assert_eq!(
            report.result().unwrap_err(),
            "Couldn't update 1 of 3: c.mp4 (it no longer exists)"
        );
        assert_eq!(favorites().len(), 2);
        let both = &clips[..2];
        assert_eq!(Batch::favorite(both, &favorites()), Batch::Favorite(false));
        assert_eq!(run(Batch::Favorite(false), both).result(), Ok(None));
        assert!(favorites().is_empty());
    }

    #[test]
    fn a_failed_join_says_why_and_leaves_nothing() {
        let (library, _, clips) = library(&["a.mp4", "b.mp4", "c.png"]);
        assert!(Batch::can_join(&clips[..2]));
        assert!(!Batch::can_join(&clips[..1]) && !Batch::can_join(&clips));
        let report = run(Batch::Join, &clips[..2]);
        assert!(report.done.is_empty());
        let error = report.result().unwrap_err();
        assert!(
            error.starts_with("Couldn't join the clips: reading "),
            "{error}"
        );
        assert_eq!(files(library.path()), ["a.mp4", "b.mp4", "c.png"]);

        let report = Report {
            batch: Batch::Join,
            total: 2,
            done: vec!["a_joined.mp4".into()],
            failed: Vec::new(),
        };
        let text = "Joined 2 clips into a_joined.mp4".to_string();
        assert_eq!(report.result(), Ok(Some(text)));
    }

    #[test]
    #[ignore = "requires FFmpeg and a video encoder"]
    fn clips_are_joined_oldest_first_whatever_their_sound() {
        let (library, _, _) = library(&[]);
        let clip = |name: &str, seconds: &str, rate: &str, day: u64| {
            let path = library.path().join(name);
            let made = std::process::Command::new("ffmpeg")
                .args(["-v", "error", "-nostdin", "-f", "lavfi", "-i"])
                .arg("testsrc2=size=320x180:rate=30")
                .args(["-f", "lavfi", "-i", "sine=frequency=440"])
                .args(["-t", seconds, "-ar", rate, "-ac", "2", "-c:a", "aac"])
                .args(["-c:v", "libx264", "-bf", "0"])
                .arg(&path)
                .status();
            assert!(made.unwrap().success());
            let file = File::options().write(true).open(&path).unwrap();
            let time = SystemTime::UNIX_EPOCH + Duration::from_secs(day * 86_400);
            file.set_modified(time).unwrap();
        };
        clip("a.mp4", "1", "48000", 2);
        clip("b.mp4", "2", "44100", 1);
        let clips = clips::scan(library.path()).unwrap();
        let report = run(Batch::Join, &clips);
        let joined = library.path().join("b_joined.mp4");
        assert_eq!(
            (report.failed, &report.done),
            (vec![], &vec![joined.clone()])
        );
        let info = media::trim::probe(&joined).unwrap();
        assert!((info.duration - 3.0).abs() < 0.05, "{}", info.duration);
        assert_eq!(info.audio_tracks.len(), 1);
        assert_eq!(files(library.path()), ["a.mp4", "b.mp4", "b_joined.mp4"]);
    }

    #[test]
    fn favorites_are_deleted_only_when_included() {
        let (_library, _, clips) = library(&["a.mp4", "b.mp4", "c.png"]);
        let favorites = HashSet::from(["b.mp4".to_string()]);
        let mut removal = Removal::new(clips.clone(), &favorites);
        assert_eq!(removal.label(), "2 items");
        assert_eq!(
            removal.favorites_label().as_deref(),
            Some("Also delete 1 favorite")
        );
        assert_eq!(removal.note().as_deref(), Some("1 favorite is kept."));
        assert_eq!(removal.clips().len(), 2);
        assert_eq!(removal.batch(), Batch::Delete { favorites: false });
        removal.include_favorites = true;
        assert_eq!(removal.label(), "3 items");
        assert_eq!(removal.clips().len(), 3);
        assert_eq!(removal.batch(), Batch::Delete { favorites: true });

        let mut only = Removal::new(clips[1..2].to_vec(), &favorites);
        assert!(!only.is_ready() && only.clips().is_empty());
        assert_eq!(only.label(), "1 clip");
        only.include_favorites = true;
        assert!(only.is_ready());

        let none = Removal::new(clips[2..].to_vec(), &favorites);
        assert_eq!(none.label(), "1 screenshot");
        assert_eq!((none.favorites_label(), none.note()), (None, None));
    }

    #[test]
    fn a_failure_names_files_and_reasons_but_not_all_of_many() {
        let failed = |count: usize, reason: &str| {
            let names = (0..count).map(|i| (PathBuf::from(format!("{reason}{i}")), reason.into()));
            names.collect::<Vec<_>>()
        };
        let report = |failed: Vec<_>| Report {
            batch: Batch::Move("Archive".into()),
            total: 20,
            done: vec!["done.mp4".into()],
            failed,
        };
        assert_eq!(
            report([failed(5, "denied"), failed(1, "full")].concat()).result(),
            Err(
                "Couldn't move 6 of 20: denied0, denied1, denied2 and 2 more (denied); full0 (full)"
                    .into()
            )
        );
        assert_eq!(
            report(Vec::new()).result(),
            Ok(Some("Moved 1 item to Archive".into()))
        );
    }
}
