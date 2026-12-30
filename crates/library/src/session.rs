use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::Duration;
use std::{io, mem};

use chrono::{Local, NaiveDate};
use protocol::Config;

use crate::batch::{self, Batch, Report};
use crate::browse::{self, Filter, Group, Library as Contents};
use crate::clips::{self, Clip};
use crate::recorder;
use crate::selection::Selection;

/// How long `Work::Wait` lasts.
pub const INTERVAL: Duration = Duration::from_secs(2);
/// How long after the first `Event::Tick` to send `Event::ConfigLate`.
pub const CONFIG_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Debug, PartialEq)]
pub struct Scan {
    id: u32,
    /// `Session::saves` when it began.
    saves: u32,
    pub dir: PathBuf,
}

#[derive(Debug)]
pub enum Event {
    /// Time to read the config and scan the folder again.
    Tick,
    /// The running recorder's config, or the saved one if it isn't running.
    ConfigRead(Result<Box<Config>, String>),
    /// The first read of the config has had enough time.
    ConfigLate,
    SavedConfigRead(Result<Box<Config>, String>),
    /// The folder may have changed.
    Refresh,
    Scanned(Scan, Contents, HashSet<String>),
    /// Add the clip to the favorites, or remove it.
    Favorite(PathBuf),
    /// Rename the clip to a name the user entered.
    Rename(PathBuf, String),
    Delete(PathBuf),
    /// An action on a clip is done, other than a rename.
    Finished(ClipAction, PathBuf, io::Result<()>),
    /// The clip, and its new path. There is no `Work::Notify` for this, because an error belongs in
    /// the rename dialog while that is open.
    Renamed(PathBuf, io::Result<PathBuf>),
    /// Change several clips. Ignored while others are being changed.
    Batch(Batch, Vec<Clip>),
    BatchDone(Report),
}

/// Something done to a clip's file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ClipAction {
    Open,
    Copy,
    Reveal,
    Rename,
    Delete,
    Favorite,
    Move,
    Join,
    Drag,
}

impl ClipAction {
    pub fn failure(self, e: &str) -> String {
        let failure = match self {
            Self::Open => "Couldn't open clip",
            Self::Copy => "Couldn't copy the clip",
            Self::Reveal => "Couldn't open file manager",
            Self::Rename => "Couldn't rename the clip",
            Self::Delete => "Couldn't delete the capture",
            Self::Favorite => "Couldn't update favorites",
            Self::Move => "Couldn't move the clip",
            Self::Join => "Couldn't join the clips",
            Self::Drag => "Couldn't drag the clip",
        };
        format!("{failure}: {e}")
    }

    /// What to say when it succeeds, if that can't be seen otherwise.
    fn success(self, path: &Path) -> Option<String> {
        let name = path.file_name().unwrap_or_default().display();
        (self == Self::Copy).then(|| format!("Copied {name}. Paste it into Discord or a folder."))
    }
}

/// What the window must do after an event. It does `Wait`, `ShowFolder`, `Notify` and `NotifyBatch`
/// itself, and passes the others to `run` in the background.
#[derive(Debug, PartialEq)]
pub enum Work {
    ReadConfig,
    ReadSavedConfig,
    /// Send `Event::Tick` after `INTERVAL`.
    Wait,
    /// Show the clips folder in the settings, or why it isn't known.
    ShowFolder(Result<PathBuf, String>),
    Scan(Scan),
    SaveFavorite(PathBuf, bool),
    Open(PathBuf),
    Copy(PathBuf),
    Reveal(PathBuf),
    /// This and `Delete` only come from `handle`, which waits for each result.
    Rename(PathBuf, String),
    Delete(PathBuf),
    /// Show an action's error, or the text it succeeded with.
    Notify(ClipAction, PathBuf, Result<Option<String>, String>),
    Batch(Batch, Vec<Clip>),
    /// `Notify` for several clips.
    NotifyBatch(ClipAction, Result<Option<String>, String>),
}

/// Does work that may block, and returns the event to send back. None for work that only a window
/// can do.
pub fn run(work: Work) -> Option<Event> {
    Some(match work {
        Work::ReadConfig => Event::ConfigRead(recorder::config().map(Box::new)),
        Work::ReadSavedConfig => {
            let config = protocol::load_config().map(Box::new);
            Event::SavedConfigRead(config.map_err(|e| e.to_string()))
        }
        Work::Scan(scan) => {
            let (contents, favorites) = browse::load(&scan.dir);
            Event::Scanned(scan, contents, favorites)
        }
        Work::SaveFavorite(path, favorite) => act(ClipAction::Favorite, path, |path| {
            clips::set_favorite(path, favorite)
        }),
        Work::Open(path) => act(ClipAction::Open, path, clips::open_with_default_app),
        Work::Copy(path) => act(ClipAction::Copy, path, clips::copy_to_clipboard),
        Work::Reveal(path) => act(ClipAction::Reveal, path, clips::show_in_explorer),
        Work::Delete(path) => act(ClipAction::Delete, path, clips::move_to_recycle_bin),
        Work::Rename(path, name) => {
            let result = existing(&path).and_then(|()| clips::rename(&path, &name));
            Event::Renamed(path, result)
        }
        Work::Batch(batch, clips) => Event::BatchDone(batch::run(batch, &clips)),
        Work::Wait | Work::ShowFolder(_) | Work::Notify(..) | Work::NotifyBatch(..) => return None,
    })
}

/// Runs an action on an existing file.
fn act(action: ClipAction, path: PathBuf, run: impl FnOnce(&Path) -> io::Result<()>) -> Event {
    let result = existing(&path).and_then(|()| run(&path));
    Event::Finished(action, path, result)
}

/// Explorer opens another folder for a missing file, and Copy accepts one.
pub fn existing(path: &Path) -> io::Result<()> {
    if path.is_file() {
        return Ok(());
    }
    let name = path.file_name().unwrap_or_default().display();
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("{name} no longer exists"),
    ))
}

/// Something for the window to follow with its selection, thumbnails and cards.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// The clip's old and new path.
    Renamed(PathBuf, PathBuf),
    /// A shown clip was deleted or taken off the favorites page. With the clip to move on to if it
    /// was selected: the next one, or the previous one at the end.
    Removed(PathBuf, Option<PathBuf>),
    /// Which clips exist, so what a window keeps about any others can go.
    Contents,
    /// Anything that `Session` gives a window to draw. Always the last change.
    Shown,
}

/// The clips folder and which of its clips a window shows. It does no work itself: `handle` returns
/// what to do, and `take_changes` what to draw again.
pub struct Session {
    config: Option<Config>,
    reading_config: bool,
    /// Whether any read of the config, other than of the saved one, is done.
    config_answered: bool,
    contents: Contents,
    games: Vec<String>,
    /// As last read from or written to the folder.
    saved_favorites: HashSet<String>,
    /// Changes not saved yet, oldest first.
    favorite_changes: VecDeque<(PathBuf, bool)>,
    /// Whether the first of them is being saved.
    saving: bool,
    /// `saved_favorites` with the changes applied.
    favorites: HashSet<String>,
    /// How many favorite changes were saved.
    saves: u32,
    scans: u32,
    /// The scan whose result is wanted.
    scanning: Option<u32>,
    scan_again: bool,
    /// How many renames and deletes are being done or waiting.
    changing: u32,
    /// Renames, deletes and batches to start once a favorite is saved.
    waiting: Vec<Work>,
    /// What is being done to several clips. Unlike a rename or delete this can take minutes, so
    /// scans and favorites go on.
    batch: Option<String>,

    filter: Filter,
    query: String,
    game: Option<String>,
    today: NaiveDate,
    groups: Vec<Group>,
    /// Of the shown clips.
    selection: Selection,
    /// Those not taken yet, without `Change::Shown`.
    changes: Vec<Change>,
    /// Whether `Change::Shown` is the last of them.
    arranged: bool,
}

impl Default for Session {
    fn default() -> Self {
        Self {
            config: None,
            reading_config: false,
            config_answered: false,
            contents: Contents::Loading,
            games: Vec::new(),
            saved_favorites: HashSet::new(),
            favorite_changes: VecDeque::new(),
            saving: false,
            favorites: HashSet::new(),
            saves: 0,
            scans: 0,
            scanning: None,
            scan_again: false,
            changing: 0,
            waiting: Vec::new(),
            batch: None,
            filter: Filter::All,
            query: String::new(),
            game: None,
            today: Local::now().date_naive(),
            groups: Vec::new(),
            selection: Selection::default(),
            changes: Vec::new(),
            arranged: false,
        }
    }
}

impl Session {
    pub fn handle(&mut self, event: Event) -> Vec<Work> {
        let mut work = Vec::new();
        match event {
            Event::Tick => {
                // A busy recorder may take any time to answer, and must not hold up the scans.
                if !self.reading_config {
                    self.reading_config = true;
                    work.push(Work::ReadConfig);
                }
                if self.scanning.is_none() {
                    work.extend(self.scan());
                }
                work.push(Work::Wait);
            }
            Event::ConfigRead(config) => {
                self.reading_config = false;
                self.config_answered = true;
                self.set_config(config, &mut work);
            }
            Event::ConfigLate if !self.config_answered => work.push(Work::ReadSavedConfig),
            Event::SavedConfigRead(config) if !self.config_answered => {
                self.set_config(config, &mut work);
            }
            Event::ConfigLate | Event::SavedConfigRead(_) => {}
            Event::Refresh => work.extend(self.refresh()),
            Event::Scanned(scan, contents, favorites) => {
                let wanted = self.wants(&scan);
                self.scanning.take_if(|id| *id == scan.id);
                if !wanted {
                    return work;
                }
                self.apply_scan(&scan, contents, favorites);
                if self.scan_again {
                    work.extend(self.scan());
                }
            }
            Event::Favorite(path) => {
                let next = self.neighbor(&path);
                let shown = self.position(&path).is_some();
                let favorite = !browse::is_favorite(&self.favorites, &path);
                self.favorite_changes.push_back((path.clone(), favorite));
                self.arrange();
                if shown && self.position(&path).is_none() {
                    self.changes.push(Change::Removed(path, next));
                }
                work.extend(self.save_favorite());
            }
            Event::Rename(path, name) => work.extend(self.change(Work::Rename(path, name))),
            Event::Delete(path) => work.extend(self.change(Work::Delete(path))),
            Event::Finished(action, path, result) => {
                match action {
                    ClipAction::Favorite => work.extend(self.finish_favorite(result.is_ok())),
                    ClipAction::Delete => {
                        self.finish_change();
                        if result.is_ok() {
                            self.remove(std::slice::from_ref(&path));
                        }
                        work.extend(self.save_favorite());
                    }
                    _ => {}
                }
                let shown = match result {
                    Err(e) => Err(action.failure(&e.to_string())),
                    Ok(()) => Ok(action.success(&path)),
                };
                work.push(Work::Notify(action, path, shown));
                // Even a failure may mean the folder changed.
                work.extend(self.refresh());
            }
            Event::Renamed(path, result) => {
                self.finish_change();
                if let Ok(new) = result {
                    self.rename(&path, &new);
                }
                work.extend(self.save_favorite());
                work.extend(self.refresh());
            }
            Event::Batch(batch, clips) if self.batch.is_none() && !clips.is_empty() => {
                self.batch = Some(batch.progress(clips.len()));
                self.arranged = true;
                work.extend(self.once_saved(Work::Batch(batch, clips)));
            }
            Event::Batch(..) => {}
            Event::BatchDone(report) => {
                self.batch = None;
                self.arranged = true;
                // A running scan may have read the folder before it was done.
                self.scanning = None;
                work.push(Work::NotifyBatch(report.batch.action(), report.result()));
                match report.batch {
                    Batch::Favorite(favorite) => self.favorites_saved(&report.done, favorite),
                    Batch::Delete { .. } | Batch::Move(_) => self.remove(&report.done),
                    Batch::Join => {}
                }
                work.extend(self.refresh());
            }
        }
        work
    }

    /// What changed since the last call. To be called after each `handle`, `show` and `show_game`.
    pub fn take_changes(&mut self) -> Vec<Change> {
        let mut changes = mem::take(&mut self.changes);
        if mem::take(&mut self.arranged) {
            changes.push(Change::Shown);
        }
        changes
    }

    /// Changes which clips are shown.
    pub fn show(&mut self, filter: &Filter, query: &str) {
        if self.filter != *filter || self.query != query {
            self.filter = filter.clone();
            self.query = query.into();
            self.arrange();
        }
    }

    /// Shows only the clips of a game, or of all games.
    pub fn show_game(&mut self, game: Option<String>) {
        if self.game != game {
            self.game = game;
            self.arrange();
        }
    }

    pub fn config(&self) -> Option<&Config> {
        self.config.as_ref()
    }

    pub fn dir(&self) -> Option<&Path> {
        self.config
            .as_ref()
            .map(|config| config.clips_dir.as_path())
    }

    /// Everything in the folder, shown or not.
    pub fn contents(&self) -> &Contents {
        &self.contents
    }

    /// The shown clips by day.
    pub fn groups(&self) -> &[Group] {
        &self.groups
    }

    /// The clips to change together, always among the shown ones.
    pub fn selection(&self) -> &Selection {
        &self.selection
    }

    pub fn selected_clips(&self) -> Vec<Clip> {
        self.selection.clips(&self.groups)
    }

    /// See `Selection::toggle`.
    pub fn toggle(&mut self, path: &Path, current: Option<&Path>) {
        self.selection.toggle(&self.groups, path, current);
    }

    /// See `Selection::extend`.
    pub fn extend(&mut self, path: &Path, current: Option<&Path>) {
        self.selection.extend(&self.groups, path, current);
    }

    pub fn select_all(&mut self) {
        self.selection.select_all(&self.groups);
    }

    pub fn clear_selection(&mut self) {
        self.selection.clear();
    }

    /// What is being done to several clips, if anything.
    pub fn batch(&self) -> Option<&str> {
        self.batch.as_deref()
    }

    /// The file names of the favorites, including those not saved yet.
    pub fn favorites(&self) -> &HashSet<String> {
        &self.favorites
    }

    pub fn filter(&self) -> &Filter {
        &self.filter
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn games(&self) -> &[String] {
        &self.games
    }

    pub fn game(&self) -> Option<&str> {
        self.game.as_deref()
    }

    /// Whether the game filter applies. Screenshots don't record their game.
    pub fn has_games(&self) -> bool {
        matches!(self.contents, Contents::Ready(_))
            && self.filter != Filter::Screenshots
            && !self.games.is_empty()
    }

    /// Whether the scan's result will be used. One that ran during a rename or delete may have read
    /// the folder halfway through the change, which scans again when done.
    pub fn wants(&self, scan: &Scan) -> bool {
        self.scanning == Some(scan.id) && self.changing == 0
    }

    fn shown(&self) -> impl Iterator<Item = &Clip> {
        self.groups.iter().flat_map(|group| &group.clips)
    }

    fn position(&self, path: &Path) -> Option<usize> {
        self.shown().position(|clip| clip.path == path)
    }

    /// The clip to move on to when a shown one goes away.
    fn neighbor(&self, path: &Path) -> Option<PathBuf> {
        let index = self.position(path)?;
        let next = self.shown().nth(index + 1);
        let clip = next.or_else(|| self.shown().nth(index.checked_sub(1)?))?;
        Some(clip.path.clone())
    }

    fn set_config(&mut self, config: Result<Box<Config>, String>, work: &mut Vec<Work>) {
        match config {
            Ok(config) if self.dir() == Some(&config.clips_dir) => {
                if self.config.as_ref() != Some(&*config) {
                    self.config = Some(*config);
                    self.arranged = true;
                }
            }
            Ok(config) => {
                work.push(Work::ShowFolder(Ok(config.clips_dir.clone())));
                self.config = Some(*config);
                self.saved_favorites.clear();
                self.set_contents(Contents::Loading);
                work.extend(self.scan());
            }
            Err(e) => {
                work.push(Work::ShowFolder(Err(e.clone())));
                self.config = None;
                self.scanning = None;
                let failed = Contents::Failed(e);
                if self.contents != failed {
                    self.set_contents(failed);
                }
            }
        }
    }

    /// Starts a rename or delete, or keeps it for when the running favorite change is saved.
    fn change(&mut self, change: Work) -> Option<Work> {
        self.changing += 1;
        self.once_saved(change)
    }

    fn once_saved(&mut self, work: Work) -> Option<Work> {
        if self.saving {
            self.waiting.push(work);
            return None;
        }
        Some(work)
    }

    /// Ends a rename or delete. A scan from before then may be out of date.
    fn finish_change(&mut self) {
        self.changing -= 1;
        self.scanning = None;
    }

    fn finish_favorite(&mut self, saved: bool) -> Vec<Work> {
        self.saves += 1;
        self.saving = false;
        if let Some((path, favorite)) = self.favorite_changes.pop_front()
            && saved
            && path.parent() == self.dir()
        {
            set_favorite(&mut self.saved_favorites, &path, favorite);
        }
        self.arrange();
        let mut work = mem::take(&mut self.waiting);
        work.extend(self.save_favorite());
        work
    }

    /// Follows a renamed file.
    fn rename(&mut self, old: &Path, new: &Path) {
        for (path, _) in &mut self.favorite_changes {
            if path == old {
                *path = new.into();
            }
        }
        if old.parent() != self.dir() {
            return;
        }
        if browse::is_favorite(&self.saved_favorites, old) {
            set_favorite(&mut self.saved_favorites, old, false);
            set_favorite(&mut self.saved_favorites, new, true);
        }
        self.selection.rename(old, new);
        self.changes.push(Change::Renamed(old.into(), new.into()));
        self.change_clips(|clips| {
            if let Some(clip) = clips.iter_mut().find(|clip| clip.path == old) {
                clip.path = new.into();
                clip.name = new
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
            }
        });
    }

    /// Forgets files that are gone.
    fn remove(&mut self, paths: &[PathBuf]) {
        let gone: HashSet<_> = paths.iter().collect();
        self.favorite_changes
            .retain(|(path, _)| !gone.contains(path));
        if paths.iter().all(|path| path.parent() != self.dir()) {
            return;
        }
        for path in paths {
            set_favorite(&mut self.saved_favorites, path, false);
        }
        let removed = self.removed(&gone);
        self.changes.extend(removed);
        self.change_clips(|clips| clips.retain(|clip| !gone.contains(&clip.path)));
    }

    /// The changes for shown clips that go away together.
    fn removed(&self, gone: &HashSet<&PathBuf>) -> Vec<Change> {
        let shown: Vec<_> = self.shown().map(|clip| &clip.path).collect();
        let last = shown.iter().rev().find(|path| !gone.contains(*path));
        let mut next = None;
        let mut changes = Vec::new();
        for &path in shown.iter().rev() {
            if gone.contains(path) {
                let neighbor = next.or(last.copied()).cloned();
                changes.push(Change::Removed(path.clone(), neighbor));
            } else {
                next = Some(path);
            }
        }
        changes
    }

    fn favorites_saved(&mut self, paths: &[PathBuf], favorite: bool) {
        self.saves += 1;
        if paths.iter().all(|path| path.parent() != self.dir()) {
            return;
        }
        for path in paths {
            set_favorite(&mut self.saved_favorites, path, favorite);
        }
        if self.filter == Filter::Favorites && !favorite {
            let removed = self.removed(&paths.iter().collect());
            self.changes.extend(removed);
        }
        self.arrange();
    }

    fn change_clips(&mut self, change: impl FnOnce(&mut Vec<Clip>)) {
        let mut contents = mem::replace(&mut self.contents, Contents::Loading);
        if let Contents::Ready(clips) = &mut contents {
            change(clips);
        }
        self.set_contents(contents);
    }

    /// Scans now, or again after the running scan.
    fn refresh(&mut self) -> Option<Work> {
        if self.scanning.is_some() {
            self.scan_again = true;
            return None;
        }
        self.scan()
    }

    fn scan(&mut self) -> Option<Work> {
        let dir = self.dir()?.to_owned();
        self.scans += 1;
        self.scanning = Some(self.scans);
        self.scan_again = false;
        Some(Work::Scan(Scan {
            id: self.scans,
            saves: self.saves,
            dir,
        }))
    }

    fn apply_scan(&mut self, scan: &Scan, contents: Contents, favorites: HashSet<String>) {
        let today = Local::now().date_naive();
        let mut changed = self.today != today;
        self.today = today;
        // Otherwise it may have read the favorites before or while a change was saved.
        let settled = scan.saves == self.saves && self.favorite_changes.is_empty();
        if settled && self.saved_favorites != favorites {
            self.saved_favorites = favorites;
            changed = true;
        }
        if self.contents != contents {
            self.set_contents(contents);
        } else if changed {
            self.arrange();
        }
    }

    fn set_contents(&mut self, contents: Contents) {
        self.contents = contents;
        if let Contents::Ready(clips) = &self.contents {
            self.games = browse::games(clips);
            self.game.take_if(|game| !self.games.contains(game));
        }
        self.changes.push(Change::Contents);
        self.arrange();
    }

    /// Starts saving the oldest favorite change. One at a time, and not during a rename or delete,
    /// which could take the file away first.
    fn save_favorite(&mut self) -> Option<Work> {
        if self.saving || self.changing > 0 {
            return None;
        }
        let (path, favorite) = self.favorite_changes.front()?;
        self.saving = true;
        Some(Work::SaveFavorite(path.clone(), *favorite))
    }

    /// Chooses the clips to show.
    fn arrange(&mut self) {
        self.favorites = self.saved_favorites.clone();
        for (path, favorite) in &self.favorite_changes {
            if path.parent() == self.dir() {
                set_favorite(&mut self.favorites, path, *favorite);
            }
        }
        let clips: &[Clip] = match &self.contents {
            Contents::Ready(clips) => clips,
            _ => &[],
        };
        let favorites = &self.favorites;
        let mut groups = browse::groups(clips, &self.query, &self.filter, favorites, self.today);
        if let Some(game) = self.game.as_ref().filter(|_| self.has_games()) {
            for group in &mut groups {
                group
                    .clips
                    .retain(|clip| clip.game().as_ref() == Some(game));
            }
            groups.retain(|group| !group.clips.is_empty());
        }
        self.groups = groups;
        self.selection.retain_shown(&self.groups);
        self.arranged = true;
    }
}

fn set_favorite(favorites: &mut HashSet<String>, path: &Path, favorite: bool) {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    if favorite {
        favorites.insert(name.into_owned());
    } else {
        favorites.remove(name.as_ref());
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::SystemTime;

    use super::*;

    fn clip(name: &str, minutes_ago: u64) -> Clip {
        Clip {
            path: Path::new("clips").join(name),
            name: name.into(),
            modified: SystemTime::UNIX_EPOCH + Duration::from_secs(60 * (1_000_000 - minutes_ago)),
            size: 1024,
        }
    }

    fn config(dir: &str) -> Box<Config> {
        Box::new(Config {
            clips_dir: dir.into(),
            ..Config::default()
        })
    }

    fn favorites(names: &[&str]) -> HashSet<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    /// The scan among `work`.
    fn scan(work: &[Work]) -> Scan {
        let scans = work.iter().filter_map(|work| match work {
            Work::Scan(scan) => Some(scan.clone()),
            _ => None,
        });
        let [scan] = scans.collect::<Vec<_>>().try_into().unwrap();
        scan
    }

    fn scanned(scan: Scan, clips: Vec<Clip>, names: &[&str]) -> Event {
        Event::Scanned(scan, Contents::Ready(clips), favorites(names))
    }

    /// A session showing `clips` from the folder `clips`.
    fn showing(clips: Vec<Clip>) -> Session {
        let mut session = Session::default();
        let work = session.handle(Event::ConfigRead(Ok(config("clips"))));
        session.handle(scanned(scan(&work), clips, &[]));
        session.take_changes();
        session
    }

    fn path(name: &str) -> PathBuf {
        Path::new("clips").join(name)
    }

    fn finished(action: ClipAction, name: &str, result: io::Result<()>) -> Event {
        Event::Finished(action, path(name), result)
    }

    fn denied() -> io::Error {
        io::Error::other("denied")
    }

    fn delete(session: &mut Session, name: &str, result: io::Result<()>) -> Vec<Work> {
        assert_eq!(
            session.handle(Event::Delete(path(name))),
            [Work::Delete(path(name))]
        );
        session.handle(finished(ClipAction::Delete, name, result))
    }

    fn shown(session: &Session) -> Vec<&str> {
        session.shown().map(|clip| clip.name.as_str()).collect()
    }

    #[test]
    fn a_scan_from_an_older_folder_is_ignored() {
        let mut session = showing(vec![clip("a.png", 1)]);
        let old = scan(&session.handle(Event::Refresh));
        let new = scan(&session.handle(Event::ConfigRead(Ok(config("other")))));
        assert_eq!(session.contents, Contents::Loading);
        session.handle(scanned(old, vec![clip("a.png", 1)], &[]));
        assert_eq!(session.contents, Contents::Loading);
        session.handle(scanned(new, vec![clip("b.png", 1)], &[]));
        assert_eq!(shown(&session), ["b.png"]);
    }

    #[test]
    fn a_busy_recorder_does_not_stop_scans() {
        let mut session = showing(Vec::new());
        let work = session.handle(Event::Tick);
        assert!(work.contains(&Work::ReadConfig) && work.contains(&Work::Wait));
        session.handle(scanned(scan(&work), Vec::new(), &[]));

        // The config read is still running.
        let work = session.handle(Event::Tick);
        assert!(!work.contains(&Work::ReadConfig) && work.contains(&Work::Wait));
        session.handle(scanned(scan(&work), vec![clip("new.png", 0)], &[]));
        assert_eq!(shown(&session), ["new.png"]);

        session.handle(Event::ConfigRead(Ok(config("clips"))));
        assert!(session.handle(Event::Tick).contains(&Work::ReadConfig));
    }

    #[test]
    fn a_tick_does_not_start_a_second_scan() {
        let mut session = showing(Vec::new());
        scan(&session.handle(Event::Tick));
        let work = session.handle(Event::Tick);
        assert!(!work.iter().any(|work| matches!(work, Work::Scan(_))));
    }

    #[test]
    fn a_changed_config_in_the_same_folder_is_shown() {
        let mut session = Session::default();
        session.handle(Event::ConfigRead(Ok(config("clips"))));
        session.take_changes();
        session.handle(Event::ConfigRead(Ok(config("clips"))));
        assert_eq!(session.take_changes(), []);
        let mut changed = config("clips");
        changed.hotkey = "Ctrl+F9".into();
        session.handle(Event::ConfigRead(Ok(changed)));
        assert_eq!(session.take_changes(), [Change::Shown]);
    }

    #[test]
    fn a_repeated_config_error_changes_nothing() {
        let mut session = Session::default();
        session.handle(Event::ConfigRead(Err("unreadable".into())));
        session.take_changes();
        session.handle(Event::ConfigRead(Err("unreadable".into())));
        assert_eq!(session.take_changes(), []);
    }

    #[test]
    fn the_saved_config_is_used_until_the_recorder_answers() {
        let mut session = Session::default();
        assert_eq!(session.handle(Event::Tick), [Work::ReadConfig, Work::Wait]);
        assert_eq!(session.handle(Event::ConfigLate), [Work::ReadSavedConfig]);
        let work = session.handle(Event::SavedConfigRead(Ok(config("saved"))));
        assert!(work.contains(&Work::ShowFolder(Ok("saved".into()))));
        let saved = scan(&work);
        assert_eq!(saved.dir, Path::new("saved"));
        session.handle(scanned(saved, vec![clip("a.png", 1)], &[]));
        assert_eq!(shown(&session), ["a.png"]);

        let work = session.handle(Event::ConfigRead(Ok(config("clips"))));
        assert!(work.contains(&Work::ShowFolder(Ok("clips".into()))));
        assert_eq!(scan(&work).dir, Path::new("clips"));
        assert_eq!(session.contents, Contents::Loading);
    }

    #[test]
    fn the_saved_config_never_replaces_an_answer() {
        let mut session = Session::default();
        session.handle(Event::Tick);
        session.handle(Event::ConfigLate);
        session.handle(Event::ConfigRead(Ok(config("clips"))));
        assert_eq!(
            session.handle(Event::SavedConfigRead(Ok(config("saved")))),
            []
        );
        assert_eq!(session.dir(), Some(Path::new("clips")));
        assert_eq!(session.handle(Event::ConfigLate), []);
    }

    #[test]
    fn a_new_clip_is_scanned_for_again_after_a_running_scan() {
        let mut session = showing(Vec::new());
        let running = scan(&session.handle(Event::Refresh));
        assert!(session.handle(Event::Refresh).is_empty());
        let work = session.handle(scanned(running, Vec::new(), &[]));
        let again = scan(&work);
        let work = session.handle(scanned(again, vec![clip("new.png", 0)], &[]));
        assert!(!work.iter().any(|work| matches!(work, Work::Scan(_))));
        assert_eq!(shown(&session), ["new.png"]);
    }

    #[test]
    fn a_favorite_shows_at_once_and_reverts_when_saving_fails() {
        let mut session = showing(vec![clip("a.png", 1), clip("b.png", 2)]);
        let toggle =
            |session: &mut Session, name: &str| session.handle(Event::Favorite(path(name)));
        assert_eq!(
            toggle(&mut session, "a.png"),
            [Work::SaveFavorite(path("a.png"), true)]
        );
        // One save at a time, because each rewrites the whole favorites file.
        assert_eq!(toggle(&mut session, "b.png"), []);
        assert_eq!(session.favorites, favorites(&["a.png", "b.png"]));

        let work = session.handle(finished(ClipAction::Favorite, "a.png", Err(denied())));
        assert!(work.contains(&Work::SaveFavorite(path("b.png"), true)));
        assert!(work.contains(&Work::Notify(
            ClipAction::Favorite,
            path("a.png"),
            Err("Couldn't update favorites: denied".into())
        )));
        assert_eq!(session.favorites, favorites(&["b.png"]));
        session.handle(finished(ClipAction::Favorite, "b.png", Ok(())));
        assert_eq!(session.saved_favorites, favorites(&["b.png"]));
    }

    #[test]
    fn a_running_scan_does_not_undo_a_newer_favorite() {
        let clips = || vec![clip("a.png", 1)];
        let mut session = showing(clips());
        let toggle = || Event::Favorite(path("a.png"));
        let before = scan(&session.handle(Event::Refresh));
        session.handle(toggle());
        session.handle(finished(ClipAction::Favorite, "a.png", Ok(())));
        let work = session.handle(scanned(before, clips(), &[]));
        assert_eq!(session.favorites, favorites(&["a.png"]));

        session.handle(toggle());
        session.handle(scanned(scan(&work), clips(), &["a.png"]));
        assert_eq!(session.favorites, favorites(&[]));

        let after = scan(&session.handle(finished(ClipAction::Favorite, "a.png", Ok(()))));
        session.handle(scanned(after, clips(), &["a.png"]));
        assert_eq!(session.favorites, favorites(&["a.png"]));
    }

    #[test]
    fn a_scan_during_a_favorite_change_keeps_the_stars() {
        let clips = || vec![clip("a.png", 1), clip("b.png", 2)];
        let mut session = showing(clips());
        let next = scan(&session.handle(Event::Refresh));
        session.handle(scanned(next, clips(), &["a.png"]));
        session.handle(Event::Favorite(clip("b.png", 2).path));
        let during = scan(&session.handle(Event::Refresh));
        session.handle(scanned(during, clips(), &[]));
        assert_eq!(session.favorites, favorites(&["a.png", "b.png"]));
    }

    #[test]
    fn games_are_offered_only_once_the_library_is_read() {
        let mut session = showing(vec![clip("Fortnite_2026-12-02_21-14-02.mp4", 1)]);
        assert!(session.has_games());
        session.handle(Event::ConfigRead(Ok(config("other"))));
        assert!(!session.has_games());
        session.handle(Event::ConfigRead(Err("not JSON".into())));
        assert!(!session.has_games());
    }

    #[test]
    fn the_game_filter_narrows_a_page() {
        let mut session = showing(vec![
            clip("Fortnite_2026-12-02_21-14-02.mp4", 1),
            clip("apex_2026-12-02_21-14-02.mp4", 2),
            clip("picture.png", 3),
        ]);
        assert_eq!(session.games, ["apex", "Fortnite"]);
        session.show_game(Some("Fortnite".into()));
        assert_eq!(shown(&session), ["Fortnite_2026-12-02_21-14-02.mp4"]);
        session.show(&Filter::Screenshots, "");
        assert_eq!(shown(&session), ["picture.png"]);
        session.show(&Filter::Clips, "");
        session.show_game(None);
        assert_eq!(shown(&session).len(), 2);

        session.show_game(Some("apex".into()));
        let next = scan(&session.handle(Event::Refresh));
        session.handle(scanned(next, vec![clip("picture.png", 3)], &[]));
        session.show(&Filter::All, "");
        assert_eq!(shown(&session), ["picture.png"]);
    }

    #[test]
    fn a_missing_file_is_named_before_acting_on_it() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("gone.png");
        let error = || existing(&path).unwrap_err().to_string();
        assert_eq!(error(), "gone.png no longer exists");
        fs::create_dir(&path).unwrap();
        assert_eq!(error(), "gone.png no longer exists");
        fs::remove_dir(&path).unwrap();
        fs::write(&path, b"x").unwrap();
        assert!(existing(&path).is_ok());
    }

    #[test]
    fn a_failed_rename_rescans_and_leaves_its_error_to_the_window() {
        let mut session = showing(vec![clip("a.png", 1)]);
        session.handle(Event::Rename(path("a.png"), "b".into()));
        let work = session.handle(Event::Renamed(path("a.png"), Err(denied())));
        assert_eq!(work.len(), 1);
        scan(&work);
        assert_eq!(shown(&session), ["a.png"]);
        assert_eq!(
            ClipAction::Rename.failure("denied"),
            "Couldn't rename the clip: denied"
        );
    }

    #[test]
    fn a_finished_action_reports_and_rescans() {
        let mut session = showing(vec![clip("a.png", 1)]);
        for (action, result, expected) in [
            (ClipAction::Open, Ok(()), Ok(None)),
            (
                ClipAction::Open,
                Err(denied()),
                Err("Couldn't open clip: denied"),
            ),
            (
                ClipAction::Copy,
                Ok(()),
                Ok(Some("Copied a.png. Paste it into Discord or a folder.")),
            ),
            (
                ClipAction::Copy,
                Err(denied()),
                Err("Couldn't copy the clip: denied"),
            ),
            (
                ClipAction::Reveal,
                Err(denied()),
                Err("Couldn't open file manager: denied"),
            ),
        ] {
            let work = session.handle(finished(action, "a.png", result));
            let expected = expected
                .map(|text| text.map(String::from))
                .map_err(String::from);
            assert!(work.contains(&Work::Notify(action, path("a.png"), expected)));
            session.handle(scanned(scan(&work), vec![clip("a.png", 1)], &[]));
        }
    }

    #[test]
    fn a_rename_waits_for_a_favorite_being_saved_and_later_ones_wait_for_it() {
        let mut session = showing(vec![clip("a.png", 1)]);
        let star = || Event::Favorite(path("a.png"));
        session.handle(star());
        let rename = Event::Rename(path("a.png"), "c".into());
        assert_eq!(session.handle(rename), []);
        let work = session.handle(finished(ClipAction::Favorite, "a.png", Ok(())));
        assert!(work.contains(&Work::Rename(path("a.png"), "c".into())));

        assert_eq!(session.handle(star()), []);
        let work = session.handle(Event::Renamed(path("a.png"), Ok(path("c.png"))));
        assert!(work.contains(&Work::SaveFavorite(path("c.png"), false)));
        assert_eq!(session.favorites, favorites(&[]));
    }

    #[test]
    fn a_deleted_clip_is_no_longer_made_a_favorite() {
        let mut session = showing(vec![clip("a.png", 1), clip("b.png", 2)]);
        session.handle(Event::Delete(path("a.png")));
        session.handle(Event::Favorite(path("a.png")));
        session.handle(Event::Favorite(path("b.png")));
        let work = session.handle(finished(ClipAction::Delete, "a.png", Ok(())));
        assert!(work.contains(&Work::SaveFavorite(path("b.png"), true)));
        assert_eq!(session.favorite_changes.len(), 1);
    }

    #[test]
    fn a_change_in_an_older_folder_leaves_the_same_names_in_this_one_alone() {
        let other = |name: &str| Path::new("other").join(name);
        let in_other = |names: &[&str]| {
            let mut session = showing(vec![clip("a.png", 1)]);
            let next = scan(&session.handle(Event::ConfigRead(Ok(config("other")))));
            let a = Clip {
                path: other("a.png"),
                ..clip("a.png", 1)
            };
            session.handle(scanned(next, vec![a], names));
            session.changing = 1;
            session
        };
        let mut session = in_other(&["a.png"]);
        session.handle(Event::Renamed(path("a.png"), Ok(path("c.png"))));
        assert_eq!(session.favorites, favorites(&["a.png"]));
        let mut session = in_other(&["a.png"]);
        session.handle(finished(ClipAction::Delete, "a.png", Ok(())));
        assert_eq!(session.favorites, favorites(&["a.png"]));
        assert_eq!(shown(&session), ["a.png"]);
    }

    #[test]
    fn a_failed_delete_keeps_the_clip_and_says_why() {
        let mut session = showing(vec![clip("a.png", 1)]);
        let work = delete(&mut session, "a.png", Err(denied()));
        assert!(work.contains(&Work::Notify(
            ClipAction::Delete,
            path("a.png"),
            Err("Couldn't delete the capture: denied".into())
        )));
        assert_eq!(shown(&session), ["a.png"]);
        scan(&work);
    }

    #[test]
    fn a_scan_during_a_delete_is_ignored() {
        let clips = || vec![clip("a.png", 1), clip("b.png", 2)];
        let mut session = showing(clips());
        session.handle(Event::Favorite(path("b.png")));
        let during = scan(&session.handle(finished(ClipAction::Favorite, "b.png", Ok(()))));
        session.handle(Event::Delete(path("a.png")));
        session.handle(scanned(during, vec![clip("b.png", 2)], &[]));
        assert_eq!(session.favorites, favorites(&["b.png"]));
        session.handle(finished(ClipAction::Delete, "a.png", Ok(())));
        assert_eq!(shown(&session), ["b.png"]);
    }

    #[test]
    fn a_window_draws_again_only_after_a_change() {
        let clips = || vec![clip("a.png", 1)];
        let mut session = showing(clips());
        let next = scan(&session.handle(Event::Refresh));
        session.handle(scanned(next, clips(), &[]));
        assert_eq!(session.take_changes(), []);
        let next = scan(&session.handle(Event::Refresh));
        session.handle(scanned(next, clips(), &["a.png"]));
        assert_eq!(session.take_changes(), [Change::Shown]);
        assert_eq!(session.take_changes(), []);
        let next = scan(&session.handle(Event::Refresh));
        session.handle(scanned(next, vec![clip("a.png", 0)], &["a.png"]));
        assert_eq!(session.take_changes(), [Change::Contents, Change::Shown]);

        session.show(&Filter::All, "");
        assert_eq!(session.take_changes(), []);
        session.show(&Filter::All, "zzz");
        assert_eq!(session.take_changes(), [Change::Shown]);
        assert_eq!(session.groups(), []);
    }

    #[test]
    fn a_renamed_clip_keeps_its_favorite_and_is_reported() {
        let mut session = showing(vec![clip("a.png", 1), clip("b.png", 2)]);
        session.handle(Event::Favorite(path("a.png")));
        let before = scan(&session.handle(finished(ClipAction::Favorite, "a.png", Ok(()))));
        session.take_changes();
        assert_eq!(
            session.handle(Event::Rename(path("a.png"), "c".into())),
            [Work::Rename(path("a.png"), "c".into())]
        );
        assert_eq!(session.take_changes(), []);
        let work = session.handle(Event::Renamed(path("a.png"), Ok(path("c.png"))));
        assert_eq!(
            session.take_changes(),
            [
                Change::Renamed(path("a.png"), path("c.png")),
                Change::Contents,
                Change::Shown
            ]
        );
        assert_eq!(shown(&session), ["c.png", "b.png"]);
        assert_eq!(session.favorites, favorites(&["c.png"]));

        assert!(!session.wants(&before) && session.wants(&scan(&work)));
        session.handle(scanned(before, vec![clip("a.png", 1)], &[]));
        assert_eq!(shown(&session), ["c.png", "b.png"]);
    }

    #[test]
    fn a_deleted_clip_is_reported_with_its_neighbor() {
        let names = ["a.png", "b.png", "c.png"].into_iter().zip(1..);
        let mut session = showing(names.map(|(name, i)| clip(name, i)).collect());
        for (name, next) in [
            ("b.png", Some("c.png")),
            ("c.png", Some("a.png")),
            ("a.png", None),
        ] {
            delete(&mut session, name, Ok(()));
            assert_eq!(
                session.take_changes(),
                [
                    Change::Removed(path(name), next.map(path)),
                    Change::Contents,
                    Change::Shown
                ]
            );
        }
    }

    #[test]
    fn only_the_favorites_page_loses_a_clip_with_its_star() {
        let clips = || vec![clip("a.png", 1), clip("b.png", 2)];
        let mut session = showing(clips());
        let next = scan(&session.handle(Event::Refresh));
        session.handle(scanned(next, clips(), &["a.png", "b.png"]));
        session.take_changes();
        session.handle(Event::Favorite(path("a.png")));
        assert_eq!(session.take_changes(), [Change::Shown]);
        session.show(&Filter::Favorites, "");
        assert_eq!(shown(&session), ["b.png"]);
        session.take_changes();
        session.handle(Event::Favorite(path("b.png")));
        assert_eq!(
            session.take_changes(),
            [Change::Removed(path("b.png"), None), Change::Shown]
        );
    }

    #[test]
    fn work_acts_on_the_file_it_was_made_for() {
        let folder = tempfile::tempdir().unwrap();
        let dir = folder.path();
        let (a, b) = (dir.join("a.png"), dir.join("b.png"));
        fs::write(&a, b"x").unwrap();
        let saved = run(Work::SaveFavorite(a.clone(), true));
        assert!(matches!(
            saved,
            Some(Event::Finished(ClipAction::Favorite, path, Ok(()))) if path == a
        ));
        let renamed = run(Work::Rename(a.clone(), "b".into()));
        assert!(matches!(
            renamed,
            Some(Event::Renamed(old, Ok(new))) if old == a && new == b
        ));

        let next = Scan {
            id: 1,
            saves: 0,
            dir: dir.into(),
        };
        let Some(Event::Scanned(done, Contents::Ready(clips), names)) =
            run(Work::Scan(next.clone()))
        else {
            panic!("the folder is read");
        };
        assert_eq!((done, clips[0].path.as_path()), (next, b.as_path()));
        assert_eq!(names, favorites(&["b.png"]));

        let gone = |event| match event {
            Some(Event::Finished(_, path, Err(e)) | Event::Renamed(path, Err(e))) if path == a => {
                e.to_string()
            }
            _ => panic!("a missing file is an error"),
        };
        for work in [
            Work::SaveFavorite(a.clone(), true),
            Work::Open(a.clone()),
            Work::Copy(a.clone()),
            Work::Reveal(a.clone()),
            Work::Rename(a.clone(), "c".into()),
            Work::Delete(a.clone()),
        ] {
            assert_eq!(gone(run(work)), "a.png no longer exists");
        }
        assert!(b.exists());
        assert!(run(Work::Wait).is_none());
    }

    fn paths(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(|name| path(name)).collect()
    }

    fn selected(session: &Session) -> Vec<String> {
        let clips = session.selected_clips().into_iter();
        clips.map(|clip| clip.name).collect()
    }

    /// A folder of its own with these files.
    fn folder(names: &[&str]) -> (tempfile::TempDir, Session) {
        let folder = tempfile::tempdir().unwrap();
        for name in names {
            fs::write(folder.path().join(name), name).unwrap();
        }
        let mut session = Session::default();
        let config = config(folder.path().to_str().unwrap());
        let work = session.handle(Event::ConfigRead(Ok(config)));
        finish(&mut session, work);
        session.take_changes();
        (folder, session)
    }

    /// Does the work and all that follows, and returns the results to show.
    fn finish(session: &mut Session, mut work: Vec<Work>) -> Vec<Result<Option<String>, String>> {
        let mut results = Vec::new();
        while !work.is_empty() {
            let events: Vec<_> = work
                .into_iter()
                .filter_map(|work| match work {
                    Work::NotifyBatch(_, result) => {
                        results.push(result);
                        None
                    }
                    work => run(work),
                })
                .collect();
            work = events
                .into_iter()
                .flat_map(|event| session.handle(event))
                .collect();
        }
        results
    }

    #[test]
    fn a_filter_search_or_scan_drops_hidden_clips_from_the_selection() {
        let clips = || {
            vec![
                clip("a.png", 1),
                clip("b.mp4", 2),
                clip("c.png", 3),
                clip("d.png", 4),
            ]
        };
        let mut session = showing(clips());
        session.select_all();
        session.show(&Filter::Screenshots, "");
        assert_eq!(selected(&session), ["a.png", "c.png", "d.png"]);
        session.show(&Filter::Screenshots, "c");
        assert_eq!(selected(&session), ["c.png"]);
        session.show(&Filter::All, "");
        assert_eq!(selected(&session), ["c.png"]);

        session.select_all();
        let next = scan(&session.handle(Event::Refresh));
        session.handle(scanned(next, clips()[1..].to_vec(), &[]));
        assert_eq!(selected(&session), ["b.mp4", "c.png", "d.png"]);
        session.handle(Event::Rename(path("b.mp4"), "e".into()));
        session.handle(Event::Renamed(path("b.mp4"), Ok(path("e.mp4"))));
        assert_eq!(selected(&session), ["e.mp4", "c.png", "d.png"]);
        delete(&mut session, "c.png", Ok(()));
        assert_eq!(selected(&session), ["e.mp4", "d.png"]);
        session.handle(Event::ConfigRead(Ok(config("other"))));
        assert!(session.selection().is_empty());
    }

    #[test]
    fn a_partly_failed_move_keeps_only_the_failed_clips_selected() {
        let (folder, mut session) = folder(&["a.mp4", "b.mp4", "c.mp4"]);
        let target = tempfile::tempdir().unwrap();
        fs::write(target.path().join("b.mp4"), "taken").unwrap();
        session.select_all();
        let batch = Batch::Move(target.path().into());
        let work = session.handle(Event::Batch(batch, session.selected_clips()));
        assert_eq!(session.batch(), Some("Moving 3…"));
        let results = finish(&mut session, work);
        assert_eq!(
            results,
            [Err(
                "Couldn't move 1 of 3: b.mp4 (the folder already has a file with this name)".into()
            )]
        );
        assert_eq!(session.batch(), None);
        assert_eq!(shown(&session), ["b.mp4"]);
        assert_eq!(selected(&session), ["b.mp4"]);
        assert!(folder.path().join("b.mp4").exists());
        assert!(target.path().join("c.mp4").exists());
    }

    #[test]
    fn unstarred_clips_leave_the_favorites_page_together() {
        let (folder, mut session) = folder(&["a.mp4", "b.mp4", "c.mp4"]);
        let clips = |session: &Session| session.shown().cloned().collect::<Vec<_>>();
        let all = clips(&session);
        let work = session.handle(Event::Batch(Batch::Favorite(true), all));
        assert_eq!(finish(&mut session, work), [Ok(None)]);
        session.show(&Filter::Favorites, "");
        let all = clips(&session);
        assert_eq!(all.len(), 3);
        session.take_changes();
        session.select_all();
        session.toggle(&all[2].path, None);
        let batch = Batch::favorite(&session.selected_clips(), session.favorites());
        assert_eq!(batch, Batch::Favorite(false));
        let work = session.handle(Event::Batch(batch, session.selected_clips()));
        finish(&mut session, work);
        let next = Some(all[2].path.clone());
        assert!(
            session
                .take_changes()
                .contains(&Change::Removed(all[0].path.clone(), next))
        );
        assert_eq!(clips(&session), all[2..]);
        assert!(session.selection().is_empty());
        assert_eq!(protocol::load_favorites(folder.path()).unwrap().len(), 1);
    }

    #[test]
    fn clips_removed_together_give_way_to_the_nearest_that_stays() {
        let names = ["a.png", "b.png", "c.png", "d.png"];
        let clips = || names.iter().zip(1..).map(|(name, i)| clip(name, i));
        let removed = |gone: &[&str]| {
            let mut session = showing(clips().collect());
            session.remove(&paths(gone));
            let changes = session.take_changes().into_iter();
            let mut removed: Vec<_> = changes
                .filter_map(|change| match change {
                    Change::Removed(path, next) => Some((path, next)),
                    _ => None,
                })
                .collect();
            removed.sort();
            removed
        };
        let change = |name, next: Option<&str>| (path(name), next.map(path));
        assert_eq!(
            removed(&["b.png", "a.png", "d.png"]),
            [
                change("a.png", Some("c.png")),
                change("b.png", Some("c.png")),
                change("d.png", Some("c.png"))
            ]
        );
        assert!(removed(&names).iter().all(|(_, next)| next.is_none()));
    }

    #[test]
    fn a_batch_waits_for_a_favorite_being_saved_and_runs_alone() {
        let mut session = showing(vec![clip("a.png", 1), clip("b.png", 2)]);
        session.handle(Event::Favorite(path("a.png")));
        let batch = || Event::Batch(Batch::Delete { favorites: true }, vec![clip("a.png", 1)]);
        assert_eq!(session.handle(batch()), []);
        assert_eq!(session.handle(batch()), []);
        let work = session.handle(finished(ClipAction::Favorite, "a.png", Ok(())));
        let batches = work.iter().filter(|work| matches!(work, Work::Batch(..)));
        assert_eq!(batches.count(), 1);
        // It may take minutes, in which new clips still show up.
        let next = scan(&work);
        session.handle(scanned(next, vec![clip("new.png", 0)], &[]));
        assert_eq!(shown(&session), ["new.png"]);
    }
}
