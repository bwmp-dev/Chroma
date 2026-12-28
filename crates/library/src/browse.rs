use std::collections::HashSet;
use std::io;
use std::path::Path;

use chrono::NaiveDate;

use crate::clips::{self, Clip, day_label};

/// Which clips the grid shows, besides the search.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Filter {
    All,
    Clips,
    Screenshots,
    Favorites,
    Game(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Library {
    Loading,
    Ready(Vec<Clip>),
    MissingFolder,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub label: String,
    pub clips: Vec<Clip>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Row {
    Heading(String),
    Clips(Vec<Clip>),
}

/// The games that have clips, sorted ignoring case.
pub fn games(clips: &[Clip]) -> Vec<String> {
    let mut games: Vec<_> = clips.iter().filter_map(Clip::game).collect();
    games.sort_by_key(|s| s.to_lowercase());
    games.dedup();
    games
}

pub fn is_favorite(favorites: &HashSet<String>, path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| favorites.contains(name.to_string_lossy().as_ref()))
}

/// Clips matching the filter and search, grouped by day. `clips` must already be newest first.
pub fn groups(
    clips: &[Clip],
    query: &str,
    filter: &Filter,
    favorites: &HashSet<String>,
    today: NaiveDate,
) -> Vec<Group> {
    let wanted = |clip: &Clip| match filter {
        Filter::All => true,
        Filter::Clips => !clip.screenshot(),
        Filter::Screenshots => clip.screenshot(),
        Filter::Favorites => is_favorite(favorites, &clip.path),
        Filter::Game(game) => clip.game().as_deref() == Some(game.as_str()),
    };
    let mut days: Vec<(NaiveDate, Vec<Clip>)> = Vec::new();
    for clip in clips.iter().filter(|c| c.matches(query) && wanted(c)) {
        let day = clip.day();
        match days.last_mut() {
            Some((last, members)) if *last == day => members.push(clip.clone()),
            _ => days.push((day, vec![clip.clone()])),
        }
    }
    days.into_iter()
        .map(|(day, clips)| Group {
            label: day_label(day, today),
            clips,
        })
        .collect()
}

/// Each group's heading followed by its clips, `columns` to a row.
pub fn rows(groups: &[Group], columns: usize) -> Vec<Row> {
    let columns = columns.max(1);
    let mut rows = Vec::new();
    for group in groups {
        rows.push(Row::Heading(group.label.clone()));
        rows.extend(
            group
                .clips
                .chunks(columns)
                .map(|clips| Row::Clips(clips.to_vec())),
        );
    }
    rows
}

/// How many cards at least `min_card` wide fit side by side.
pub fn columns(width: f64, min_card: f64, gap: f64) -> usize {
    (((width + gap) / (min_card + gap)).floor() as usize).max(1)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Next,
    Previous,
    Up,
    Down,
}

/// Moves a `(group, index)` position through day groups laid out in grids of `columns`.
/// Up and down keep the column where possible, crossing into the neighbouring group at its edges.
pub fn step(
    lengths: &[usize],
    (group, index): (usize, usize),
    columns: usize,
    direction: Direction,
) -> Option<(usize, usize)> {
    let columns = columns.max(1);
    match direction {
        Direction::Next if index + 1 < lengths[group] => Some((group, index + 1)),
        Direction::Next => (group + 1 < lengths.len()).then_some((group + 1, 0)),
        Direction::Previous if index > 0 => Some((group, index - 1)),
        Direction::Previous => group.checked_sub(1).map(|g| (g, lengths[g] - 1)),
        Direction::Down if index + columns < lengths[group] => Some((group, index + columns)),
        Direction::Down => {
            // On the last row of this group, but a shorter row below may still exist.
            let last_row_start = (lengths[group] - 1) / columns * columns;
            if index < last_row_start {
                Some((group, lengths[group] - 1))
            } else if group + 1 < lengths.len() {
                Some((group + 1, (index % columns).min(lengths[group + 1] - 1)))
            } else {
                None
            }
        }
        Direction::Up if index >= columns => Some((group, index - columns)),
        Direction::Up => group.checked_sub(1).map(|g| {
            let last_row_start = (lengths[g] - 1) / columns * columns;
            (g, (last_row_start + index % columns).min(lengths[g] - 1))
        }),
    }
}

/// Reads the clips folder and its favorites.
pub fn load(dir: &Path) -> (Library, HashSet<String>) {
    // An unreadable favorites file shows as no favorites; cleanup reports it.
    let favorites = protocol::load_favorites(dir).unwrap_or_default();
    let library = match clips::scan(dir) {
        Ok(clips) => Library::Ready(clips),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Library::MissingFolder,
        Err(e) => Library::Failed(e.to_string()),
    };
    (library, favorites)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use chrono::{Local, TimeZone};

    use super::*;

    fn clip(name: &str, day: u32) -> Clip {
        Clip {
            path: PathBuf::from(name),
            name: name.into(),
            modified: Local
                .with_ymd_and_hms(2026, 12, day, 12, 0, 0)
                .unwrap()
                .into(),
            size: 0,
        }
    }

    fn names(groups: &[Group]) -> Vec<(&str, Vec<&str>)> {
        groups
            .iter()
            .map(|g| {
                let clips = g.clips.iter().map(|c| c.name.as_str()).collect();
                (g.label.as_str(), clips)
            })
            .collect()
    }

    #[test]
    fn groups_filter_and_search_together() {
        let clips = [
            clip("normal.mp4", 3),
            clip("picture.png", 3),
            clip("Fortnite_2026-12-02_21-14-02.mp4", 2),
        ];
        let favorites = HashSet::from(["Fortnite_2026-12-02_21-14-02.mp4".to_string()]);
        let today = NaiveDate::from_ymd_opt(2026, 12, 3).unwrap();
        let view = |query: &str, filter: Filter| groups(&clips, query, &filter, &favorites, today);

        assert_eq!(
            names(&view("", Filter::All)),
            [
                ("Today", vec!["normal.mp4", "picture.png"]),
                ("Yesterday", vec!["Fortnite_2026-12-02_21-14-02.mp4"]),
            ]
        );
        assert_eq!(
            names(&view("", Filter::Favorites)),
            [("Yesterday", vec!["Fortnite_2026-12-02_21-14-02.mp4"])]
        );
        assert_eq!(
            names(&view("", Filter::Screenshots)),
            [("Today", vec!["picture.png"])]
        );
        assert_eq!(
            names(&view("NORM", Filter::Clips)),
            [("Today", vec!["normal.mp4"])]
        );
        assert_eq!(
            names(&view("", Filter::Game("Fortnite".into()))),
            [("Yesterday", vec!["Fortnite_2026-12-02_21-14-02.mp4"])]
        );
        assert_eq!(view("normal", Filter::Favorites), []);
        assert_eq!(view("nothing", Filter::All), []);
    }

    #[test]
    fn games_are_listed_once_ignoring_case_order() {
        let clips = [
            clip("Valorant_2026-12-02_21-14-02.mp4", 2),
            clip("apex_2026-12-02_21-14-02.mp4", 2),
            clip("Valorant_2026-12-01_21-14-02.mp4", 1),
            clip("picture.png", 1),
        ];
        assert_eq!(games(&clips), ["apex", "Valorant"]);
    }

    #[test]
    fn rows_split_each_day() {
        let group = |label: &str, count: usize| Group {
            label: label.into(),
            clips: (0..count).map(|i| clip(&format!("{i}.mp4"), 1)).collect(),
        };
        let shape: Vec<String> = rows(&[group("Today", 3), group("Yesterday", 1)], 2)
            .into_iter()
            .map(|row| match row {
                Row::Heading(label) => label,
                Row::Clips(clips) => clips.len().to_string(),
            })
            .collect();
        assert_eq!(shape, ["Today", "2", "1", "Yesterday", "1"]);
    }

    #[test]
    fn columns_never_reach_zero() {
        assert_eq!(columns(0., 200., 16.), 1);
        assert_eq!(columns(416., 200., 16.), 2);
    }

    #[test]
    fn horizontal_steps_cross_group_edges() {
        let lengths = [3, 2];
        assert_eq!(step(&lengths, (0, 2), 3, Direction::Next), Some((1, 0)));
        assert_eq!(step(&lengths, (1, 0), 3, Direction::Previous), Some((0, 2)));
        assert_eq!(step(&lengths, (1, 1), 3, Direction::Next), None);
        assert_eq!(step(&lengths, (0, 0), 3, Direction::Previous), None);
    }

    #[test]
    fn vertical_steps_keep_the_column() {
        // Group 0 has two rows of three (one short), group 1 one row of two.
        let lengths = [5, 2];
        assert_eq!(step(&lengths, (0, 1), 3, Direction::Down), Some((0, 4)));
        assert_eq!(step(&lengths, (0, 2), 3, Direction::Down), Some((0, 4)));
        assert_eq!(step(&lengths, (0, 4), 3, Direction::Down), Some((1, 1)));
        assert_eq!(step(&lengths, (1, 1), 3, Direction::Up), Some((0, 4)));
        assert_eq!(step(&lengths, (1, 0), 3, Direction::Up), Some((0, 3)));
        assert_eq!(step(&lengths, (0, 4), 3, Direction::Up), Some((0, 1)));
        assert_eq!(step(&lengths, (1, 1), 3, Direction::Down), None);
    }

    #[test]
    fn missing_folder_is_not_empty_library() {
        let folder = tempfile::tempdir().unwrap();
        let empty = (Library::Ready(Vec::new()), HashSet::new());
        assert_eq!(load(folder.path()), empty);
        assert_eq!(load(&folder.path().join("gone")).0, Library::MissingFolder);
        let file = folder.path().join("file");
        fs::write(&file, b"x").unwrap();
        assert!(matches!(load(&file).0, Library::Failed(e) if !e.is_empty()));
    }
}
