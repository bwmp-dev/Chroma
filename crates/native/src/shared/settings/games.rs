use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Cursor;
use std::path::PathBuf;

use library::game_icon;
use library::game_list::{self, Filter, Game, Kind};
use protocol::{Config, GameInfo, GameRule, OpenWindow, Quality, WindowTarget};

use super::super::image::{Thumbnail, thumbnail};
use super::number;

/// Icons load this many at a time, so the first ones show up soon.
const ICON_BATCH: usize = 16;

/// How many games are listed until the user asks for more. A recycled list would hold them all, but
/// each of its rows takes the keyboard focus once without showing it.
const PAGE: usize = 50;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum GameKey {
    /// The identifier of a detected game.
    Found(String),
    /// A game the user added.
    Added { executable: String, title: String },
}

impl From<&WindowTarget> for GameKey {
    fn from(target: &WindowTarget) -> Self {
        Self::Added {
            executable: target.executable.clone(),
            title: target.title.clone(),
        }
    }
}

/// A game's own quality, with numbers as typed.
#[derive(Clone, Debug, PartialEq)]
pub struct QualityText {
    pub frame_rate: String,
    pub bitrate: String,
    pub resolution: Option<u32>,
}

impl From<Quality> for QualityText {
    fn from(quality: Quality) -> Self {
        Self {
            frame_rate: quality.fps.to_string(),
            bitrate: quality.bitrate_kbps.to_string(),
            resolution: quality.output_height,
        }
    }
}

impl QualityText {
    fn parse(&self, title: &str) -> Result<Quality, String> {
        Ok(Quality {
            fps: number(&self.frame_rate, &format!("Game frame rate for {title}"))?,
            bitrate_kbps: number(&self.bitrate, &format!("Game bitrate for {title}"))?,
            output_height: self.resolution,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GameForm {
    added: Vec<WindowTarget>,
    ignored: BTreeSet<String>,
    qualities: BTreeMap<GameKey, QualityText>,
}

impl From<&Config> for GameForm {
    fn from(config: &Config) -> Self {
        let added = config.games.iter().map(|game| WindowTarget {
            quality: None,
            ..game.clone()
        });
        let ignored = config.game_rules.iter().filter(|rule| rule.ignored);
        let games = config.games.iter().map(|game| (game.into(), game.quality));
        let rules = config
            .game_rules
            .iter()
            .map(|rule| (GameKey::Found(rule.id.clone()), rule.quality));
        let qualities = games.chain(rules);
        Self {
            added: added.collect(),
            ignored: ignored.map(|rule| rule.id.clone()).collect(),
            qualities: qualities
                .filter_map(|(key, quality)| Some((key, quality?.into())))
                .collect(),
        }
    }
}

impl GameForm {
    pub fn quality(&self, key: &GameKey) -> Option<QualityText> {
        self.qualities.get(key).cloned()
    }

    pub fn has_quality(&self, key: &GameKey) -> bool {
        self.qualities.contains_key(key)
    }
}

fn is_listed(games: &[WindowTarget], new: &WindowTarget) -> bool {
    games
        .iter()
        .any(|game| games::manual_match(game, &new.executable, &new.title))
}

#[derive(Clone, Debug, PartialEq)]
pub enum GameEdit {
    /// Whether an app is one of the user's games.
    Listed(WindowTarget, bool),
    Ignored {
        id: String,
        title: String,
        ignored: bool,
    },
    Quality {
        key: GameKey,
        title: String,
        quality: Option<QualityText>,
    },
}

/// Changes what is saved for a detected game, and drops it if nothing differs from the defaults.
fn change_rule(config: &mut Config, id: &str, title: &str, change: impl FnOnce(&mut GameRule)) {
    let rules = &mut config.game_rules;
    let index = rules
        .iter()
        .position(|rule| rule.id == id)
        .unwrap_or_else(|| {
            rules.push(GameRule {
                id: id.into(),
                title: title.into(),
                ignored: false,
                quality: None,
            });
            rules.len() - 1
        });
    change(&mut rules[index]);
    if !rules[index].ignored && rules[index].quality.is_none() {
        rules.remove(index);
    }
}

impl GameEdit {
    pub fn apply(&self, config: &mut Config) -> Result<(), String> {
        match self {
            Self::Listed(target, true) => {
                if !is_listed(&config.games, target) {
                    config.games.push(target.clone());
                }
            }
            Self::Listed(target, false) => {
                let key = GameKey::from(target);
                config.games.retain(|game| GameKey::from(game) != key);
            }
            Self::Ignored { id, title, ignored } => {
                change_rule(config, id, title, |rule| rule.ignored = *ignored);
            }
            Self::Quality {
                key,
                title,
                quality,
            } => {
                let quality = quality.as_ref().map(|text| text.parse(title)).transpose()?;
                match key {
                    GameKey::Found(id) => {
                        change_rule(config, id, title, |rule| rule.quality = quality);
                    }
                    GameKey::Added { .. } => {
                        let mut games = config.games.iter_mut();
                        if let Some(game) = games.find(|game| GameKey::from(&**game) == *key) {
                            game.quality = quality;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    pub fn put(self, form: &mut GameForm) {
        match self {
            Self::Listed(target, true) => {
                if !is_listed(&form.added, &target) {
                    form.added.push(target);
                }
            }
            Self::Listed(target, false) => {
                let key = GameKey::from(&target);
                form.added.retain(|game| GameKey::from(game) != key);
                form.qualities.remove(&key);
            }
            Self::Ignored { id, ignored, .. } => {
                if ignored {
                    form.ignored.insert(id);
                } else {
                    form.ignored.remove(&id);
                }
            }
            Self::Quality { key, quality, .. } => match quality {
                Some(quality) => _ = form.qualities.insert(key, quality),
                None => _ = form.qualities.remove(&key),
            },
        }
    }

    pub fn same_setting(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Listed(a, _), Self::Listed(b, _)) => GameKey::from(a) == GameKey::from(b),
            (Self::Ignored { id: a, .. }, Self::Ignored { id: b, .. }) => a == b,
            (Self::Quality { key: a, .. }, Self::Quality { key: b, .. }) => a == b,
            _ => false,
        }
    }

    pub fn is_quality_of(&self, game: &GameKey) -> bool {
        matches!(self, Self::Quality { key, .. } if key == game)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum GameAction {
    Search(String),
    Filter(Filter),
    Expand(GameKey, bool),
    ShowMore,
    Refresh,
    Add(WindowTarget),
    Remove(GameKey),
    Ignore(GameKey, bool),
    Customize(GameKey, bool),
    FrameRate(GameKey, String),
    Bitrate(GameKey, String),
    Resolution(GameKey, Option<u32>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct IconSource {
    key: GameKey,
    artwork: Option<PathBuf>,
    binary: Option<PathBuf>,
}

impl IconSource {
    pub fn load(self) -> (GameKey, Option<Thumbnail>) {
        let image = game_icon::load(self.artwork, self.binary).and_then(|image| {
            let mut png = Vec::new();
            image
                .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
                .ok()?;
            thumbnail(png)
        });
        (self.key, image)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct GameRow {
    pub key: GameKey,
    pub title: String,
    /// Its program file, or where it was found.
    pub detail: String,
    pub ignored: bool,
    pub quality: Option<QualityText>,
    pub icon: Option<Thumbnail>,
    pub expanded: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ListRow {
    Heading(&'static str),
    Game(GameRow),
}

/// The list of games and what the user sees of it. The saved settings decide the order and what a
/// filter shows, so that a game stays in place while it is edited.
pub struct Games {
    found: Vec<GameInfo>,
    pub note: Option<&'static str>,
    pub scanning: bool,
    /// Raised by each scan, so replies to earlier ones are ignored.
    scans: u32,
    pub search: String,
    pub filter: Filter,
    pub expanded: Option<GameKey>,
    pub list: Vec<Game<(), ()>>,
    /// Loaded icons, or `None` for games without one.
    icons: HashMap<GameKey, Option<Thumbnail>>,
    loading_icons: bool,
    pub rows: Vec<ListRow>,
    limit: usize,
    /// How many more games match than are listed.
    pub more: usize,
}

impl Default for Games {
    fn default() -> Self {
        Self {
            found: Vec::new(),
            note: None,
            scanning: false,
            scans: 0,
            search: String::new(),
            filter: Filter::All,
            expanded: None,
            list: Vec::new(),
            icons: HashMap::new(),
            loading_icons: false,
            rows: Vec::new(),
            limit: PAGE,
            more: 0,
        }
    }
}

fn key_of(game: &Game<(), ()>) -> GameKey {
    match &game.id {
        Some(id) => GameKey::Found(id.clone()),
        None => (&game.target).into(),
    }
}

fn merged(
    saved: &Config,
    form: &GameForm,
    found: &[GameInfo],
    windows: &[OpenWindow],
) -> Vec<Game<(), ()>> {
    let quality_of = |key: &GameKey| match key {
        GameKey::Found(id) => saved
            .game_rules
            .iter()
            .find(|rule| rule.id == *id)
            .and_then(|rule| rule.quality),
        GameKey::Added { .. } => saved
            .games
            .iter()
            .find(|game| GameKey::from(*game) == *key)
            .and_then(|game| game.quality),
    };
    let added = form.added.iter().map(|game| (game.clone(), None, false));
    let rules = saved.game_rules.iter().map(|rule| {
        let target = WindowTarget {
            title: rule.title.clone(),
            executable: String::new(),
            quality: None,
        };
        (target, Some(rule.id.clone()), rule.ignored)
    });
    // A config file edited by hand can list a game twice.
    let mut keys = HashSet::new();
    let mut games: Vec<_> = added
        .chain(rules)
        .map(|(target, id, ignored)| Game {
            target,
            id,
            ignored,
            quality: None,
            art: None,
            icon: None,
        })
        .filter(|game| keys.insert(key_of(game)))
        .collect();
    for game in &mut games {
        game.quality = quality_of(&key_of(game)).map(|_| ());
    }
    game_list::merge(&mut games, found.to_vec());
    for game in games.iter_mut().filter(|game| game.id.is_none()) {
        let window = windows.iter().find(|window| {
            games::manual_match(
                &game.target,
                &window.target.executable,
                &window.target.title,
            )
        });
        game.use_window_icon(window.and_then(|window| window.binary.clone()));
    }
    games
}

impl Games {
    /// Starts a scan and returns its number.
    pub fn scan(&mut self) -> u32 {
        self.scans += 1;
        self.scanning = true;
        self.scans
    }

    pub fn found(&mut self, scan: u32, found: Vec<GameInfo>, note: Option<&'static str>) {
        if scan == self.scans {
            self.scanning = false;
            self.found = found;
            self.note = note;
        }
    }

    pub fn reset_view(&mut self) {
        self.search.clear();
        self.filter = Filter::All;
        self.expanded = None;
        self.limit = PAGE;
    }

    pub fn search(&mut self, text: String) {
        self.search = text;
        self.limit = PAGE;
    }

    pub fn filter(&mut self, filter: Filter) {
        self.filter = filter;
        self.limit = PAGE;
    }

    pub fn show_more(&mut self) {
        self.limit += PAGE;
    }

    pub fn expand(&mut self, key: GameKey, expanded: bool) {
        if expanded {
            self.expanded = Some(key);
        } else {
            // Another game may have been expanded by now.
            self.expanded.take_if(|open| *open == key);
        }
    }

    pub fn title(&self, key: &GameKey) -> Option<String> {
        let game = self.list.iter().find(|game| key_of(game) == *key)?;
        Some(game.target.title.clone())
    }

    pub fn has_error(&self, key: &GameKey, message: &str) -> bool {
        let mut games = self.list.iter();
        games.any(|game| game.has_error(message) && key_of(game) == *key)
    }

    pub fn show_error(&mut self, message: &str, form: &GameForm) {
        let games = self.list.iter().filter(|game| game.has_error(message));
        let mut keys = games.map(|game| (key_of(game), &game.target.title));
        let Some((key, title)) = keys.find(|(key, _)| form.has_quality(key)) else {
            return;
        };
        let shown = self
            .rows
            .iter()
            .any(|row| matches!(row, ListRow::Game(game) if game.key == key));
        if !shown {
            self.search = title.clone();
            self.filter = Filter::All;
        }
        self.expanded = Some(key);
    }

    pub fn refresh(&mut self, saved: &Config, form: &GameForm, windows: &[OpenWindow]) {
        self.list = merged(saved, form, &self.found, windows);
        let query = self.search.trim().to_lowercase();
        let mut order = game_list::visible(&self.list, self.filter, &query);
        let is_new = |game: &Game<(), ()>| {
            let key = key_of(game);
            game.id.is_none() && !saved.games.iter().any(|game| GameKey::from(game) == key)
        };
        order.sort_by_cached_key(|&index| !is_new(&self.list[index]));
        let detected = |index: &usize| self.list[*index].kind() == Kind::Detected;
        let first_detected = order.iter().position(detected);
        self.more = order.len().saturating_sub(self.limit);
        let mut rows = Vec::new();
        for (position, index) in order.into_iter().take(self.limit).enumerate() {
            if Some(position) == first_detected {
                rows.push(ListRow::Heading("Detected"));
            } else if position == 0 {
                rows.push(ListRow::Heading("Changed by you"));
            }
            rows.push(ListRow::Game(self.row(&self.list[index], form)));
        }
        self.rows = rows;
    }

    fn row(&self, game: &Game<(), ()>, form: &GameForm) -> GameRow {
        let key = key_of(game);
        let detail = if game.target.executable.is_empty() {
            let id = game.id.as_deref().unwrap_or_default();
            id.split_once(':').map_or("", |(provider, _)| provider)
        } else {
            &game.target.executable
        };
        GameRow {
            title: game.target.title.clone(),
            detail: detail.into(),
            ignored: game.id.as_ref().is_some_and(|id| form.ignored.contains(id)),
            quality: form.quality(&key),
            icon: self.icons.get(&key).cloned().flatten(),
            expanded: self.expanded.as_ref() == Some(&key),
            key,
        }
    }

    /// The icons to load next, those at the top of the list first.
    pub fn next_icons(&mut self) -> Option<Vec<IconSource>> {
        if self.loading_icons {
            return None;
        }
        let mut sources: HashMap<_, _> = self
            .list
            .iter()
            .filter_map(|game| Some((key_of(game), game.art.as_ref()?)))
            .collect();
        let shown = self.rows.iter().filter_map(|row| match row {
            ListRow::Game(game) if !self.icons.contains_key(&game.key) => {
                let (artwork, binary) = sources.remove(&game.key)?;
                Some(IconSource {
                    key: game.key.clone(),
                    artwork: artwork.clone(),
                    binary: binary.clone(),
                })
            }
            _ => None,
        });
        let next: Vec<_> = shown.take(ICON_BATCH).collect();
        self.loading_icons = !next.is_empty();
        self.loading_icons.then_some(next)
    }

    pub fn icons_loaded(&mut self, icons: Vec<(GameKey, Option<Thumbnail>)>) {
        self.loading_icons = false;
        self.icons.extend(icons);
    }

    pub fn empty_text(&self) -> &'static str {
        if self.scanning {
            "Finding installed games…"
        } else if !self.search.trim().is_empty() {
            "No games match your search."
        } else {
            match self.filter {
                Filter::Custom => "No custom settings.",
                Filter::Ignored => "No ignored games.",
                Filter::All => "No games found. Add one from your open apps.",
            }
        }
    }
}

pub fn status(game: &GameRow) -> String {
    if game.ignored {
        return "Ignored".into();
    }
    match (&game.quality, &game.key) {
        (Some(quality), _) => {
            let resolution = quality
                .resolution
                .map_or_else(|| "Native".into(), |height| format!("{height}p"));
            format!(
                "{resolution} · {} fps · {} kbps",
                quality.frame_rate, quality.bitrate
            )
        }
        (None, GameKey::Added { .. }) => "Added by you".into(),
        (None, GameKey::Found(_)) => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(title: &str) -> WindowTarget {
        WindowTarget {
            executable: format!("{title}.exe"),
            title: title.into(),
            quality: None,
        }
    }

    fn found(title: &str) -> GameInfo {
        GameInfo {
            id: format!("steam:{title}"),
            title: title.into(),
            binary: Some(format!("{title}.exe").into()),
            artwork: None,
        }
    }

    fn titles(games: &Games) -> Vec<&str> {
        let rows = games.rows.iter().map(|row| match row {
            ListRow::Heading(heading) => heading,
            ListRow::Game(game) => game.title.as_str(),
        });
        rows.collect()
    }

    impl Games {
        pub fn shows(&self, key: &GameKey) -> bool {
            let mut rows = self.rows.iter();
            rows.any(|row| matches!(row, ListRow::Game(game) if game.key == *key && game.expanded))
        }
    }

    #[test]
    fn only_differences_from_the_defaults_are_saved() {
        let mut config = Config::default();
        let ignore = |ignored| GameEdit::Ignored {
            id: "steam:1".into(),
            title: "One".into(),
            ignored,
        };
        ignore(true).apply(&mut config).unwrap();
        assert_eq!(config.game_rules.len(), 1);
        ignore(false).apply(&mut config).unwrap();
        assert_eq!(config, Config::default());
    }

    #[test]
    fn a_game_listed_twice_in_the_config_is_shown_once() {
        let saved = Config {
            games: vec![app("mine"), app("mine")],
            ..Config::default()
        };
        let mut games = Games::default();
        games.refresh(&saved, &(&saved).into(), &[]);
        assert_eq!(titles(&games), ["Changed by you", "mine"]);
    }

    #[test]
    fn a_game_stays_in_place_until_its_changes_are_saved() {
        let mut saved = Config::default();
        let mut games = Games::default();
        let scan = games.scan();
        games.found(scan, vec![found("a"), found("b")], None);
        let mut form = GameForm::from(&saved);
        let edit = GameEdit::Ignored {
            id: "steam:b".into(),
            title: "b".into(),
            ignored: true,
        };
        edit.clone().put(&mut form);
        games.refresh(&saved, &form, &[]);
        assert_eq!(titles(&games), ["Detected", "a", "b"]);
        edit.apply(&mut saved).unwrap();
        games.refresh(&saved, &form, &[]);
        assert_eq!(titles(&games), ["Changed by you", "b", "Detected", "a"]);
    }

    #[test]
    fn a_new_game_is_at_the_top() {
        let saved = Config {
            games: vec![app("a")],
            ..Config::default()
        };
        let mut form = GameForm::from(&saved);
        GameEdit::Listed(app("z"), true).put(&mut form);
        let mut games = Games::default();
        games.refresh(&saved, &form, &[]);
        assert_eq!(titles(&games), ["Changed by you", "z", "a"]);
    }

    #[test]
    fn a_long_list_is_shown_in_parts() {
        let saved = Config::default();
        let form = GameForm::from(&saved);
        let mut games = Games::default();
        let scan = games.scan();
        let all = (0..120).map(|n| found(&format!("{n:03}"))).collect();
        games.found(scan, all, None);
        let mut shown = |change: fn(&mut Games)| {
            change(&mut games);
            games.refresh(&saved, &form, &[]);
            (titles(&games).len() - 1, games.more)
        };
        assert_eq!(shown(|_| ()), (50, 70));
        assert_eq!(shown(Games::show_more), (100, 20));
        assert_eq!(shown(Games::show_more), (120, 0));
        assert_eq!(shown(|games| games.search("1".into())), (39, 0));
        assert_eq!(shown(|games| games.search(String::new())), (50, 70));
    }

    #[test]
    fn icons_load_once_from_the_top() {
        let saved = Config::default();
        let mut games = Games::default();
        let scan = games.scan();
        let all = (0..20).map(|n| found(&format!("{n:02}"))).collect();
        games.found(scan, all, None);
        let mut loaded = Vec::new();
        loop {
            games.refresh(&saved, &(&saved).into(), &[]);
            let Some(next) = games.next_icons() else {
                break;
            };
            assert!(games.next_icons().is_none());
            loaded.extend(next.iter().map(|source| source.key.clone()));
            games.icons_loaded(next.into_iter().map(|source| (source.key, None)).collect());
        }
        let ids = (0..20).map(|n| GameKey::Found(format!("steam:{n:02}")));
        assert_eq!(loaded, ids.collect::<Vec<_>>());
    }
}
