use std::collections::{HashMap, HashSet};
use std::io;
use std::path::PathBuf;

use protocol::{GameInfo, OpenWindow, Request, Response, WindowTarget};

use crate::config::Choice;

/// A game in the settings. `Q` holds the fields of its own quality, and `I` its loaded icon.
pub struct Game<Q, I> {
    pub target: WindowTarget,
    /// `None` for a game the user added.
    pub id: Option<String>,
    pub ignored: bool,
    pub quality: Option<Q>,
    /// Artwork and program file an icon can be loaded from.
    pub art: Option<(Option<PathBuf>, Option<PathBuf>)>,
    pub icon: Option<I>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Custom,
    Manual,
    Ignored,
    Detected,
}

impl<Q, I> Game<Q, I> {
    pub fn kind(&self) -> Kind {
        if self.ignored {
            Kind::Ignored
        } else if self.quality.is_some() {
            Kind::Custom
        } else if self.id.is_none() {
            Kind::Manual
        } else {
            Kind::Detected
        }
    }

    pub fn use_window_icon(&mut self, binary: Option<PathBuf>) {
        if self.art.is_none() && self.icon.is_none() && binary.is_some() {
            self.art = Some((None, binary));
        }
    }

    pub fn has_error(&self, message: &str) -> bool {
        ["Game frame rate", "Game bitrate", "Game output height"]
            .iter()
            .any(|label| message.starts_with(&format!("{label} for {} must ", self.target.title)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    All,
    Custom,
    Ignored,
}

/// Indices of the games to show, changed ones first. `query` must be lowercase.
pub fn visible<Q, I>(games: &[Game<Q, I>], filter: Filter, query: &str) -> Vec<usize> {
    let mut indices: Vec<_> = games
        .iter()
        .enumerate()
        .filter(|(_, g)| match filter {
            Filter::All => true,
            Filter::Custom => g.kind() == Kind::Custom,
            Filter::Ignored => g.kind() == Kind::Ignored,
        })
        .filter(|(_, g)| {
            query.is_empty()
                || g.target.title.to_lowercase().contains(query)
                || g.target.executable.to_lowercase().contains(query)
        })
        .map(|(i, _)| i)
        .collect();
    indices.sort_by_cached_key(|&i| (games[i].kind(), games[i].target.title.to_lowercase()));
    indices
}

/// How many games there are in total, with custom quality, and ignored.
pub fn counts<Q, I>(games: &[Game<Q, I>]) -> [usize; 3] {
    let mut counts = [games.len(), 0, 0];
    for game in games {
        match game.kind() {
            Kind::Custom => counts[1] += 1,
            Kind::Ignored => counts[2] += 1,
            _ => {}
        }
    }
    counts
}

/// The games on this PC, and a note when the running recorder couldn't list them.
pub fn find() -> (Vec<GameInfo>, Option<&'static str>) {
    match protocol::send(&Request::ListGames) {
        Ok(Response::Games(games)) => (games, None),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            (games::Catalog::discover().entries(), None)
        }
        _ => (
            games::Catalog::discover().entries(),
            Some("Recorder unavailable. Showing locally installed games."),
        ),
    }
}

/// Adds newly found games and drops detected ones that are gone. Games the user added or changed
/// always stay.
pub fn merge<Q, I>(games: &mut Vec<Game<Q, I>>, found: Vec<GameInfo>) {
    let ids: HashSet<_> = found.iter().map(|g| g.id.as_str()).collect();
    games.retain(|game| {
        game.kind() != Kind::Detected || game.id.as_deref().is_some_and(|id| ids.contains(id))
    });
    let mut index: HashMap<_, _> = games
        .iter()
        .enumerate()
        .filter_map(|(i, game)| Some((game.id.clone()?, i)))
        .collect();
    let manual_entries: Vec<_> = games
        .iter()
        .enumerate()
        .filter(|(_, game)| game.id.is_none())
        .map(|(i, _)| i)
        .collect();
    for info in found {
        let exe = info.executable().to_owned();
        let manual = manual_entries
            .iter()
            .copied()
            .find(|&i| games::manual_match(&games[i].target, &exe, &info.title));
        let i = if let Some(i) = index.get(&info.id).copied().or(manual) {
            i
        } else {
            index.insert(info.id.clone(), games.len());
            games.push(Game {
                target: WindowTarget {
                    title: info.title,
                    executable: exe.clone(),
                    quality: None,
                },
                id: Some(info.id),
                ignored: false,
                quality: None,
                art: None,
                icon: None,
            });
            games.len() - 1
        };
        let game = &mut games[i];
        if game.id.is_some() {
            game.target.executable = exe;
        }
        if game.icon.is_none() {
            game.art = Some((info.artwork, info.binary));
        }
    }
}

/// Open windows that aren't in the list yet, by their position in `windows`.
pub fn addable<Q, I>(windows: &[OpenWindow], games: &[Game<Q, I>]) -> Vec<Choice<usize>> {
    windows
        .iter()
        .map(|w| &w.target)
        .enumerate()
        .filter(|(_, w)| {
            !games
                .iter()
                .any(|g| games::manual_match(&g.target, &w.executable, &w.title))
        })
        .map(|(value, w)| Choice {
            value,
            title: format!("{} ({})", w.title, w.executable),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(title: &str, exe: &str, id: Option<&str>, ignored: bool) -> Game<(), ()> {
        Game {
            target: WindowTarget {
                executable: exe.into(),
                title: title.into(),
                quality: None,
            },
            ignored,
            id: id.map(String::from),
            quality: None,
            art: None,
            icon: None,
        }
    }

    fn found(id: &str, title: &str, exe: &str) -> GameInfo {
        GameInfo {
            id: id.into(),
            title: title.into(),
            binary: Some(PathBuf::from(exe)),
            artwork: None,
        }
    }

    #[test]
    fn changed_games_sort_first_and_search_combines_with_filters() {
        let games = [
            game("Beta", "engine.exe", Some("steam:2"), false),
            game("Manual", "manual.exe", None, false),
            game("Alpha", "alpha.exe", Some("steam:1"), false),
            game("Hidden", "Game.exe", Some("epic:4"), true),
        ];
        assert_eq!(visible(&games, Filter::All, ""), [1, 3, 2, 0]);
        assert_eq!(visible(&games, Filter::Ignored, "game."), [3]);
        assert_eq!(visible(&games, Filter::All, "alpha"), [2]);
        assert!(visible(&games, Filter::Ignored, "beta").is_empty());
        assert!(visible(&games, Filter::Custom, "").is_empty());
        assert_eq!(counts(&games), [4, 0, 1]);
    }

    #[test]
    fn a_new_scan_keeps_the_users_games_and_drops_removed_ones() {
        let mut custom = game("Custom", "", Some("steam:3"), false);
        custom.quality = Some(());
        let mut games = vec![
            game("Gone", "gone.exe", Some("steam:1"), false),
            game("Mine", "mine.exe", None, false),
            game("Ignored", "", Some("steam:2"), true),
            custom,
        ];
        merge(
            &mut games,
            vec![
                found("steam:3", "Custom", "custom.exe"),
                found("epic:9", "Mine", "mine.exe"),
                found("steam:4", "New", "new.exe"),
            ],
        );
        let list: Vec<_> = games
            .iter()
            .map(|g| (g.target.title.as_str(), g.target.executable.as_str()))
            .collect();
        assert_eq!(
            list,
            [
                ("Mine", "mine.exe"),
                ("Ignored", ""),
                ("Custom", "custom.exe"),
                ("New", "new.exe"),
            ]
        );
        assert_eq!(counts(&games), [4, 1, 1]);
    }
}
