use std::iter;
use std::ops::Range;
use std::path::{Path, PathBuf};

use library::browse::{self, Direction, Group, Library as Contents, Row};
use library::clips::Clip;
use library::session::{Change, Session};
use library::thumbnail::{Cache, LIMIT};

use super::keys::Motion;

/// Rows to replace, by their old position, with some of the new ones.
#[derive(Debug, PartialEq)]
pub struct Splice {
    pub position: usize,
    pub removed: usize,
    pub added: Range<usize>,
}

/// The change that turns `old` into `new`. It is a single one, because the list takes some time for
/// each, however small.
fn splice(old: &[Row], new: &[Row]) -> Option<Splice> {
    if old == new {
        return None;
    }
    let same = |(old, new): &(&Row, &Row)| old == new;
    let start = old.iter().zip(new).take_while(same).count();
    let (old, rest) = (&old[start..], &new[start..]);
    let end = old.iter().rev().zip(rest.iter().rev());
    let end = end.take_while(same).count();
    Some(Splice {
        position: start,
        removed: old.len() - end,
        added: start..new.len() - end,
    })
}

/// The first `LIMIT` of `count` clips to have thumbnails: the visible ones, then their neighbors on
/// both sides by distance.
pub fn load_order(count: usize, visible: Range<usize>) -> impl Iterator<Item = usize> + Clone {
    let end = visible.end.min(count);
    let start = visible.start.min(end);
    let (mut after, mut before) = (end..count, (0..start).rev());
    let mut ahead = false;
    let around = iter::from_fn(move || {
        ahead = !ahead;
        if ahead {
            after.next().or_else(|| before.next())
        } else {
            before.next().or_else(|| after.next())
        }
    });
    (start..end).chain(around).take(LIMIT)
}

/// Keeps a loaded thumbnail, without ever holding more than `LIMIT`. `wanted` are the clips to have
/// thumbnails now.
pub fn store<'a, I>(
    thumbnails: &mut Cache<I>,
    wanted: impl Iterator<Item = &'a Clip>,
    clip: &Clip,
    image: Option<I>,
    duration: Option<f64>,
) {
    if thumbnails.count() >= LIMIT {
        thumbnails.keep(wanted);
        // All that are wanted are there, so this is no longer one of them.
        if thumbnails.count() >= LIMIT {
            return;
        }
    }
    thumbnails.insert(clip, image, duration);
}

/// The shown clips in rows of cards, and which of them is selected.
#[derive(Default)]
pub struct Shelf {
    groups: Vec<Group>,
    columns: usize,
    rows: Vec<Row>,
    selected: Option<PathBuf>,
}

impl Shelf {
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub fn columns(&self) -> usize {
        self.columns
    }

    pub fn clips(&self) -> impl Iterator<Item = &Clip> {
        self.groups.iter().flat_map(|group| &group.clips)
    }

    pub fn selected(&self) -> Option<&Path> {
        self.selected.as_deref()
    }

    pub fn select(&mut self, path: PathBuf) {
        self.selected = Some(path);
    }

    pub fn position(&self, path: &Path) -> Option<usize> {
        self.clips().position(|clip| clip.path == path)
    }

    /// The row that has a clip's card.
    pub fn row(&self, path: &Path) -> Option<usize> {
        self.rows.iter().position(|row| match row {
            Row::Heading(_) => false,
            Row::Clips(clips) => clips.iter().any(|clip| clip.path == path),
        })
    }

    pub fn set_columns(&mut self, columns: usize) -> Option<Splice> {
        self.columns = columns;
        // Even a row that keeps its clips needs another number of places for cards.
        for row in &mut self.rows {
            if let Row::Clips(clips) = row {
                clips.clear();
            }
        }
        self.arrange()
    }

    /// Follows what changed in the session. When the selected clip goes away, or its
    /// card does while it has the keyboard focus, the one in its place is selected.
    pub fn follow(
        &mut self,
        session: &Session,
        changes: &[Change],
        focused: bool,
    ) -> Option<Splice> {
        for change in changes {
            match change {
                Change::Renamed(old, new) if self.selected.as_ref() == Some(old) => {
                    self.selected = Some(new.clone());
                }
                Change::Removed(path, next) if self.selected.as_ref() == Some(path) => {
                    self.selected = next.clone();
                }
                _ => {}
            }
        }
        let place = self.selected().and_then(|path| self.position(path));
        self.groups = session.groups().to_vec();
        let splice = self.arrange();
        let Some(path) = self.selected() else {
            return splice;
        };
        // One that this page doesn't show stays selected for a page that does.
        if self.position(path).is_none() && (focused || !exists(session.contents(), path)) {
            let last = self.clips().count().checked_sub(1);
            let instead = place.zip(last).map(|(place, last)| place.min(last));
            let instead = instead.and_then(|index| self.clips().nth(index));
            self.selected = instead.map(|clip| clip.path.clone());
        }
        splice
    }

    fn arrange(&mut self) -> Option<Splice> {
        let rows = browse::rows(&self.groups, self.columns);
        let splice = splice(&self.rows, &rows);
        self.rows = rows;
        splice
    }

    /// The clip that a key moves to from the selected one, or `start` if that isn't shown.
    pub fn target(&self, motion: Motion, page: usize, start: usize) -> Option<&Path> {
        let count = self.clips().count();
        let selected = self.selected().and_then(|path| self.position(path));
        let index = match (motion, selected) {
            (Motion::First, _) => 0,
            (Motion::Last, _) => count.checked_sub(1)?,
            (_, None) => start.min(count.checked_sub(1)?),
            (Motion::By(direction), Some(index)) => self.step(index, direction)?,
            (Motion::PageUp | Motion::PageDown, Some(index)) => {
                let direction = match motion {
                    Motion::PageUp => Direction::Up,
                    _ => Direction::Down,
                };
                let steps = iter::successors(Some(index), |index| self.step(*index, direction));
                steps.take(page + 1).last()?
            }
        };
        self.clips().nth(index).map(|clip| clip.path.as_path())
    }

    /// The position beside a clip's.
    fn step(&self, mut index: usize, direction: Direction) -> Option<usize> {
        let days: Vec<_> = self.groups.iter().map(|group| group.clips.len()).collect();
        let mut day = 0;
        while index >= days[day] {
            index -= days[day];
            day += 1;
        }
        let (day, index) = browse::step(&days, (day, index), self.columns, direction)?;
        Some(days[..day].iter().sum::<usize>() + index)
    }
}

fn exists(contents: &Contents, path: &Path) -> bool {
    match contents {
        Contents::Ready(clips) => clips.iter().any(|clip| clip.path == path),
        Contents::Loading | Contents::MissingFolder => false,
        // The folder may be readable again soon.
        Contents::Failed(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::io;
    use std::time::{Duration, SystemTime};

    use library::browse::Filter;
    use library::session::{ClipAction, Event, Scan, Work};
    use protocol::Config;

    use super::*;

    const DAY: u64 = 24 * 60;

    fn clip(name: &str, minutes_ago: u64) -> Clip {
        let modified = Duration::from_secs(60 * (100 * DAY - minutes_ago));
        Clip {
            path: path(name),
            name: name.into(),
            modified: SystemTime::UNIX_EPOCH + modified,
            size: 1024,
        }
    }

    fn path(name: &str) -> PathBuf {
        Path::new("/clips").join(name)
    }

    fn heading(label: &str) -> Row {
        Row::Heading(label.into())
    }

    fn row(names: &[&str]) -> Row {
        Row::Clips(names.iter().map(|name| clip(name, 0)).collect())
    }

    /// Applies the change as the list does, and returns how many rows were replaced.
    fn apply(rows: &mut Vec<Row>, new: &[Row], splice: Option<Splice>) -> usize {
        let Some(splice) = splice else {
            return 0;
        };
        let added = new[splice.added].to_vec();
        let count = added.len();
        rows.splice(splice.position..splice.position + splice.removed, added);
        count
    }

    #[test]
    fn rows_around_the_changed_ones_stay() {
        let old = [
            heading("Today"),
            row(&["a", "b"]),
            row(&["c"]),
            heading("Yesterday"),
            row(&["d", "e"]),
            row(&["f"]),
        ];
        let without_b_and_f = [
            heading("Today"),
            row(&["a", "c"]),
            heading("Yesterday"),
            row(&["d", "e"]),
        ];
        let with_a_day = [
            heading("Today"),
            row(&["g"]),
            heading("Yesterday"),
            row(&["a", "b"]),
            row(&["c"]),
            heading("Friday"),
            row(&["d", "e"]),
            row(&["f"]),
        ];
        for (new, replaced) in [
            (&old[..], 0),
            (&without_b_and_f, 3),
            (&with_a_day, 5),
            (&[], 0),
        ] {
            let mut rows = old.to_vec();
            assert_eq!(apply(&mut rows, new, splice(&old, new)), replaced);
            assert_eq!(rows, new);

            let mut rows = new.to_vec();
            apply(&mut rows, &old, splice(new, &old));
            assert_eq!(rows, old);
        }
    }

    #[test]
    fn other_columns_replace_every_row_of_cards() {
        let day = |label: &str, names: &[&str]| Group {
            label: label.into(),
            clips: names.iter().map(|name| clip(name, 0)).collect(),
        };
        let mut shelf = Shelf {
            groups: vec![day("Today", &["a"]), day("Yesterday", &["b", "c"])],
            ..Shelf::default()
        };
        shelf.set_columns(3);
        let mut rows = shelf.rows().to_vec();
        let splice = shelf.set_columns(2);
        assert_eq!(apply(&mut rows, shelf.rows(), splice), 3);
        assert_eq!(rows, shelf.rows());
    }

    #[test]
    fn thumbnails_load_from_the_visible_clips_outwards() {
        let order = |count, visible| load_order(count, visible).collect::<Vec<_>>();
        assert_eq!(order(8, 3..5), [3, 4, 5, 2, 6, 1, 7, 0]);
        assert_eq!(order(4, 0..2), [0, 1, 2, 3]);
        assert_eq!(order(2, 5..9), [1, 0]);
        assert_eq!(order(0, 0..0), [0; 0]);
        for visible in [0..12, 700..712, 1990..2000usize] {
            let order: HashSet<_> = load_order(2000, visible.clone()).collect();
            assert_eq!(order.len(), LIMIT);
            assert!(visible.into_iter().all(|index| order.contains(&index)));
        }
    }

    #[test]
    fn no_more_than_the_limit_of_thumbnails_is_held() {
        let clips: Vec<_> = (0..2 * LIMIT)
            .map(|i| clip(&format!("{i}.png"), i as u64))
            .collect();
        let mut thumbnails = Cache::<()>::default();
        for visible in [0..10, LIMIT..LIMIT + 10, 2 * LIMIT - 10..2 * LIMIT] {
            let wanted = load_order(clips.len(), visible.clone()).map(|index| &clips[index]);
            while let Some(clip) = thumbnails.next(wanted.clone()) {
                store(&mut thumbnails, wanted.clone(), clip, Some(()), None);
                assert!(thumbnails.count() <= LIMIT);
            }
            assert_eq!(thumbnails.count(), LIMIT);
            let far = if visible.start == 0 { 2 * LIMIT - 1 } else { 0 };
            assert!(
                visible
                    .into_iter()
                    .all(|i| thumbnails.get(&clips[i]).is_some())
            );
            // Such as one that was scrolled out of reach while it loaded.
            store(&mut thumbnails, wanted, &clips[far], Some(()), None);
            assert_eq!(thumbnails.count(), LIMIT);
        }
    }

    fn scan(work: Vec<Work>) -> Scan {
        let scans = work.into_iter().filter_map(|work| match work {
            Work::Scan(scan) => Some(scan),
            _ => None,
        });
        let [scan] = scans.collect::<Vec<_>>().try_into().unwrap();
        scan
    }

    struct Page {
        session: Session,
        shelf: Shelf,
        focused: bool,
    }

    impl Page {
        fn new(clips: &[Clip]) -> Self {
            let mut session = Session::default();
            let config = Config {
                clips_dir: "/clips".into(),
                ..Config::default()
            };
            let work = session.handle(Event::ConfigRead(Ok(Box::new(config))));
            session.handle(scanned(scan(work), clips, &[]));
            let mut page = Self {
                session,
                shelf: Shelf::default(),
                focused: true,
            };
            page.shelf.set_columns(2);
            page.follow();
            page
        }

        fn follow(&mut self) {
            let changes = self.session.take_changes();
            self.shelf.follow(&self.session, &changes, self.focused);
        }

        fn handle(&mut self, event: Event) -> Vec<Work> {
            let work = self.session.handle(event);
            self.follow();
            work
        }

        /// The folder changed without this window.
        fn rescan(&mut self, clips: &[Clip], favorites: &[&str]) {
            let work = self.handle(Event::Refresh);
            self.handle(scanned(scan(work), clips, favorites));
        }

        fn selected(&self) -> Option<&str> {
            self.shelf.selected()?.file_name()?.to_str()
        }
    }

    fn scanned(scan: Scan, clips: &[Clip], favorites: &[&str]) -> Event {
        let favorites = favorites.iter().map(|name| name.to_string()).collect();
        Event::Scanned(scan, Contents::Ready(clips.to_vec()), favorites)
    }

    fn three() -> [Clip; 3] {
        [clip("a.png", 1), clip("b.png", 2), clip("c.png", 3)]
    }

    #[test]
    fn a_renamed_clip_stays_selected() {
        let mut page = Page::new(&three());
        page.shelf.select(path("b.png"));
        page.handle(Event::Rename(path("b.png"), "z".into()));
        page.handle(Event::Renamed(path("b.png"), Ok(path("z.png"))));
        assert_eq!(page.selected(), Some("z.png"));
        assert_eq!(page.shelf.row(&path("z.png")), Some(1));
        assert_eq!(page.shelf.row(&path("b.png")), None);
    }

    #[test]
    fn deleting_moves_on_to_the_next_clip_or_the_previous_at_the_end() {
        for focused in [true, false] {
            let mut page = Page::new(&three());
            page.focused = focused;
            page.shelf.select(path("b.png"));
            for (name, next) in [
                ("b.png", Some("c.png")),
                ("c.png", Some("a.png")),
                ("a.png", None),
            ] {
                page.handle(Event::Delete(path(name)));
                page.handle(Event::Finished(ClipAction::Delete, path(name), Ok(())));
                assert_eq!(page.selected(), next);
            }
        }
    }

    #[test]
    fn a_failed_delete_keeps_the_selection() {
        let mut page = Page::new(&three());
        page.shelf.select(path("b.png"));
        page.handle(Event::Delete(path("b.png")));
        let denied = Err(io::Error::other("denied"));
        page.handle(Event::Finished(ClipAction::Delete, path("b.png"), denied));
        assert_eq!(page.selected(), Some("b.png"));
    }

    #[test]
    fn a_clip_deleted_elsewhere_gives_way_to_the_one_in_its_place() {
        let [a, b, c] = three();
        for focused in [true, false] {
            let mut page = Page::new(&[a.clone(), b.clone(), c.clone()]);
            page.focused = focused;
            page.shelf.select(path("b.png"));
            page.rescan(&[a.clone(), c.clone()], &[]);
            assert_eq!(page.selected(), Some("c.png"));
            page.rescan(&[], &[]);
            assert_eq!(page.selected(), None);
        }
    }

    #[test]
    fn a_focused_card_hidden_by_its_new_name_gives_way() {
        let mut page = Page::new(&three());
        page.session.show(&Filter::All, "png");
        page.follow();
        page.shelf.select(path("b.png"));
        page.session.show(&Filter::All, "a.png");
        page.follow();
        assert_eq!(page.selected(), Some("a.png"));
    }

    #[test]
    fn a_new_clip_leaves_the_selection_alone() {
        let mut page = Page::new(&three());
        page.shelf.select(path("b.png"));
        let mut clips = vec![clip("new.png", 0)];
        clips.extend(three());
        page.rescan(&clips, &[]);
        assert_eq!(page.selected(), Some("b.png"));
        assert_eq!(page.shelf.position(&path("b.png")), Some(2));
    }

    #[test]
    fn the_selection_survives_a_page_that_does_not_show_it() {
        let mut page = Page::new(&three());
        page.focused = false;
        page.shelf.select(path("b.png"));
        page.session.show(&Filter::Clips, "");
        page.follow();
        assert_eq!(page.shelf.clips().count(), 0);
        page.session.show(&Filter::All, "");
        page.follow();
        assert_eq!(page.selected(), Some("b.png"));
    }

    #[test]
    fn keys_move_through_days_and_pages() {
        // Two columns: the first day has rows ab, c and the second de.
        let mut page = Page::new(&[
            clip("a.png", 1),
            clip("b.png", 2),
            clip("c.png", 3),
            clip("d.png", 3 * DAY),
            clip("e.png", 3 * DAY + 1),
        ]);
        let mut target = |from: &str, motion, start| {
            page.shelf.select(path(from));
            let target = page.shelf.target(motion, 2, start)?;
            Some(target.file_name()?.to_str()?.to_owned())
        };
        for (from, motion, to) in [
            ("a.png", Motion::By(Direction::Next), Some("b.png")),
            ("c.png", Motion::By(Direction::Next), Some("d.png")),
            ("a.png", Motion::By(Direction::Previous), None),
            ("b.png", Motion::By(Direction::Down), Some("c.png")),
            ("d.png", Motion::By(Direction::Up), Some("c.png")),
            ("a.png", Motion::PageDown, Some("d.png")),
            ("c.png", Motion::PageDown, Some("d.png")),
            ("e.png", Motion::PageUp, Some("a.png")),
            ("c.png", Motion::First, Some("a.png")),
            ("a.png", Motion::Last, Some("e.png")),
            ("gone.png", Motion::By(Direction::Down), Some("d.png")),
            ("gone.png", Motion::Last, Some("e.png")),
        ] {
            let moved = target(from, motion, 3);
            assert_eq!(moved.as_deref(), to, "{motion:?} from {from}");
        }
        assert_eq!(Shelf::default().target(Motion::First, 1, 0), None);
    }
}
