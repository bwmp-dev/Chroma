use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use library::batch::{Batch, Removal};
use library::browse::{self, Direction, Filter, Library as Contents, Row};
use library::clips::Clip;
use library::session::{self, Change, ClipAction, Session};
use library::thumbnail::{Cache, LIMIT};
use protocol::WindowTarget;
use windows_reactor::*;

use super::card::{Card, CardAction, CardInput, DETAILS_HEIGHT, SelectionAction, SelectionMenu};
use super::dialogs::{self, Dialog, Dialogs};
use super::hover::Hover;
use super::keys::Command;
use super::shell::{Message, PAGE_MARGIN, SECONDARY_OPACITY, Shell};

pub const CARD_MIN_WIDTH: f64 = 200.0;
pub const GAP: f64 = 16.0;
const SECTION_SIZE: f64 = 14.0;
/// About how much a day's heading takes, for finding rows that aren't loaded.
const HEADING_HEIGHT: f64 = 39.0;
const SUBTITLE_SIZE: f64 = 20.0;

const LIBRARY_GLYPH: &str = "\u{E8F1}";
const SEARCH_GLYPH: &str = "\u{E721}";
const WARNING_GLYPH: &str = "\u{E7BA}";
const SELECT_ALL_GLYPH: &str = "\u{E8B3}";
const STAR_GLYPH: &str = "\u{E734}";
const MOVE_GLYPH: &str = "\u{E8DE}";
const JOIN_GLYPH: &str = "\u{EA3C}";
const DELETE_GLYPH: &str = "\u{E74D}";
const ALL_GAMES: &str = "All games";

type ThumbnailCache = Cache<EncodedImage>;

/// Which of `count` clips have thumbnails while clip `visible` is at the top, first to load first.
fn load_order(count: usize, visible: usize) -> impl Iterator<Item = usize> {
    let first = visible
        .saturating_sub(LIMIT / 3)
        .min(count.saturating_sub(LIMIT));
    let end = count.min(first + LIMIT);
    (visible..end).chain((first..visible).rev())
}

/// Unlike its display form, the debug form of a path is unique for names that aren't valid text.
pub fn clip_key(clip: &Clip) -> String {
    format!("{:?}", clip.path)
}

enum GridRow {
    Heading(String),
    Clips {
        /// The position of the first clip among all shown.
        first: usize,
        clips: Vec<Rc<Clip>>,
    },
}

impl GridRow {
    fn key(&self) -> String {
        match self {
            Self::Heading(label) => label.clone(),
            Self::Clips { clips, .. } => clip_key(&clips[0]),
        }
    }
}

/// The part of the grid on screen.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Viewport {
    /// The width available to cards; zero until known.
    width: f64,
    offset: f64,
    height: f64,
    extent: f64,
}

impl Viewport {
    /// Whether moving here from `old` can change the layout or which thumbnails to load.
    fn differs(&self, old: &Self) -> bool {
        self.width != old.width
            || (self.offset - old.offset).abs() > self.height / 4.0
            || (self.extent - old.extent).abs() > self.height
    }
}

pub enum Event {
    Session(session::Event),
    Viewed(Viewport),
    /// The pointer was over a card for long enough, with the number from `Work::WaitToPreview`.
    Rested(u32),
    /// The grid moved under the pointer.
    Scrolled,
    ThumbnailLoaded(Clip, Option<EncodedImage>, Option<f64>),
    /// The position chosen in the game filter.
    Game(Option<usize>),
    Card(CardAction),
    /// The folder to move the selected clips to, or None if the user canceled.
    Folder(Option<PathBuf>),
    Dialog(dialogs::Event),
}

/// What `Shell` must do after an event.
#[derive(Debug, PartialEq)]
pub enum Work {
    Session(session::Work),
    LoadThumbnail(Clip),
    /// Send `Event::Rested` after `preview::HOVER_DELAY`.
    WaitToPreview(u32),
    /// Show the clip on its own page.
    Open(Clip),
    /// Ask for the folder in `Event::Folder`.
    ChooseFolder,
    /// Let the user drop these files on another app.
    Drag(Vec<PathBuf>),
    /// Call `Library::scroll_to`.
    Scroll(f64),
}

/// Why no cards are shown.
pub struct Explanation {
    /// `None` while loading.
    pub glyph: Option<&'static str>,
    pub title: &'static str,
    pub detail: String,
}

/// What the library pages show. `Shell` owns it, so it survives changing pages.
pub struct Library {
    session: Session,
    /// The clip that most keys act on. `Session` has those selected to be changed together.
    selected: Option<PathBuf>,
    /// `selected` from before a card was pressed, until it is clicked.
    before_press: Option<PathBuf>,
    choosing_folder: bool,
    /// The card that has the keyboard focus.
    focused: Option<PathBuf>,
    /// The card about to take the keyboard focus, and the number of that request.
    focus: Option<(PathBuf, u32)>,
    focuses: u32,
    dialogs: Dialogs,
    hover: Hover,
    /// Whether to report the next move of the grid, however small.
    hovering: Rc<Cell<bool>>,
    thumbnails: Rc<RefCell<ThumbnailCache>>,
    loading: bool,

    viewport: Viewport,
    /// The last view reported in `Event::Viewed`.
    reported: Rc<Cell<Viewport>>,
    /// Where the grid is scrolled to. More exact than `viewport`, which leaves out small moves.
    offset: Rc<Cell<f64>>,
    /// Where to scroll once the grid is shown again.
    restore: Option<f64>,
    scroll: ElementRef<ScrollView>,
    shown: Vec<Rc<Clip>>,
    rows: Rc<Vec<GridRow>>,
    /// Built only when the cards change, so other updates leave them alone.
    source: Option<VirtualSource>,
    revision: u64,
    on_action: Callback<CardAction>,
}

impl Library {
    pub fn new(on_action: Callback<CardAction>) -> Self {
        Self {
            session: Session::default(),
            selected: None,
            before_press: None,
            choosing_folder: false,
            focused: None,
            focus: None,
            focuses: 0,
            dialogs: Dialogs::default(),
            hover: Hover::default(),
            hovering: Rc::default(),
            thumbnails: Rc::default(),
            loading: false,
            viewport: Viewport::default(),
            reported: Rc::default(),
            offset: Rc::default(),
            restore: None,
            scroll: ElementRef::new(),
            shown: Vec::new(),
            rows: Rc::default(),
            source: None,
            revision: 0,
            on_action,
        }
    }

    pub fn handle(&mut self, event: Event) -> Vec<Work> {
        let mut work = Vec::new();
        match event {
            Event::Session(session::Event::Scanned(scan, contents, favorites)) => {
                let wanted = self.session.wants(&scan);
                self.update(
                    session::Event::Scanned(scan, contents, favorites),
                    &mut work,
                );
                if !wanted {
                    return work;
                }
                if self.scroll_to_focus().is_some() {
                    // The user scrolled away from the card.
                    self.focus = None;
                }
                work.extend(self.load_thumbnail());
            }
            Event::Session(session::Event::Renamed(path, result)) => {
                let open = self.dialogs.is_open();
                let error = result.as_ref().err().map(|e| e.to_string());
                self.update(session::Event::Renamed(path.clone(), result), &mut work);
                let notify =
                    |result| Work::Session(session::Work::Notify(ClipAction::Rename, path, result));
                match self.dialogs.renamed(error) {
                    Some(e) => work.push(notify(Err(ClipAction::Rename.failure(&e)))),
                    None if open && !self.dialogs.is_open() => {
                        work.push(notify(Ok(None)));
                        work.extend(self.focus_selected());
                    }
                    None => {}
                }
            }
            Event::Session(event @ session::Event::BatchDone(_)) => {
                let on_card = self.focused.is_some() || self.focus.is_some();
                self.update(event, &mut work);
                if !on_card {
                    // The user went on with something else, such as typing in the search box.
                    self.focus = None;
                    work.retain(|work| !matches!(work, Work::Scroll(_)));
                    self.redraw();
                }
            }
            Event::Session(event) => self.update(event, &mut work),
            Event::Viewed(viewport) => {
                let columns = self.columns();
                let resized = self.viewport.width != viewport.width;
                self.viewport = viewport;
                if self.columns() != columns {
                    self.arrange();
                } else if resized {
                    self.redraw();
                }
                let restore = self.restore.take_if(|_| viewport.extent > viewport.height);
                work.extend(match restore {
                    Some(offset) => Some(Work::Scroll(offset)),
                    None => self.scroll_to_focus(),
                });
                work.extend(self.load_thumbnail());
            }
            Event::Rested(number) => {
                self.hover.rested(number);
                self.redraw();
            }
            Event::Scrolled => self.stop_preview(),
            Event::ThumbnailLoaded(clip, image, duration) => {
                self.loading = false;
                self.thumbnails.borrow_mut().insert(&clip, image, duration);
                if self.thumbnails.borrow().count() > LIMIT {
                    let order = load_order(self.shown.len(), self.visible());
                    self.thumbnails
                        .borrow_mut()
                        .keep(order.map(|index| self.shown[index].as_ref()));
                }
                self.redraw();
                work.extend(self.load_thumbnail());
            }
            Event::Game(Some(index)) => {
                let game = index
                    .checked_sub(1)
                    .and_then(|index| self.session.games().get(index).cloned());
                self.session.show_game(game);
                work.extend(self.follow());
                work.extend(self.load_thumbnail());
            }
            // The list reports no selection while its items are replaced.
            Event::Game(None) => {}
            Event::Card(action) => self.act(action, &mut work),
            Event::Folder(folder) => {
                self.choosing_folder = false;
                self.redraw();
                if let Some(folder) = folder {
                    self.start(Batch::Move(folder), &mut work);
                }
                work.extend(self.focus_selected());
            }
            Event::Dialog(event) => {
                let open = self.dialogs.is_open();
                if let Some(event) = self.dialogs.handle(event) {
                    self.update(event, &mut work);
                }
                if open && !self.dialogs.is_open() {
                    work.extend(self.focus_selected());
                }
            }
        }
        work
    }

    fn update(&mut self, event: session::Event, work: &mut Vec<Work>) {
        work.extend(self.session.handle(event).into_iter().map(Work::Session));
        work.extend(self.follow());
    }

    /// Follows what changed in the session.
    fn follow(&mut self) -> Option<Work> {
        let mut next = None;
        for change in self.session.take_changes() {
            match change {
                Change::Renamed(old, new) => {
                    self.thumbnails.borrow_mut().rename(&old, &new);
                    for path in [&mut self.selected, &mut self.focused] {
                        if path.as_ref() == Some(&old) {
                            *path = Some(new.clone());
                        }
                    }
                }
                Change::Removed(path, neighbor) => {
                    if self.selected.as_ref() == Some(&path) {
                        next = neighbor;
                    }
                }
                Change::Contents => match self.session.contents() {
                    Contents::Ready(clips) => {
                        self.thumbnails.borrow_mut().keep(clips);
                        self.selected
                            .take_if(|path| !clips.iter().any(|clip| clip.path == *path));
                    }
                    Contents::Loading | Contents::MissingFolder => self.selected = None,
                    Contents::Failed(_) => {}
                },
                Change::Shown => self.arrange(),
            }
        }
        self.focus(next?)
    }

    fn act(&mut self, action: CardAction, work: &mut Vec<Work>) {
        match action {
            CardAction::Select(path) => {
                self.clear_selection();
                if self.selected.as_ref() != Some(&path) {
                    work.extend(self.focus(path));
                }
            }
            CardAction::Pick(path) => {
                let current = self.before_press.take().or(self.selected.clone());
                self.session.toggle(&path, current.as_deref());
                work.extend(self.picked(path));
            }
            CardAction::PickRange(path) => {
                let current = self.before_press.take().or(self.selected.clone());
                self.session.extend(&path, current.as_deref());
                work.extend(self.picked(path));
            }
            CardAction::Check(path) => {
                self.session.toggle(&path, None);
                work.extend(self.picked(path));
            }
            CardAction::Menu(path) => {
                if !self.session.selection().contains(&path) {
                    self.act(CardAction::Select(path), work);
                } else if self.selected.as_ref() != Some(&path) {
                    work.extend(self.focus(path));
                }
            }
            CardAction::Selection(action) => self.act_on_selection(action, work),
            CardAction::Pressed(path) => {
                let before = self.selected.clone();
                self.act(CardAction::Focused(path), work);
                self.before_press = before;
            }
            CardAction::Focused(path) => {
                self.before_press = None;
                self.focused = Some(path.clone());
                // Windows focuses some other card when the focused one is replaced.
                if self.focus.as_ref().is_some_and(|(next, _)| *next != path) {
                    return;
                }
                let requested = self.focus.take().is_some();
                if requested || self.selected.as_ref() != Some(&path) {
                    self.selected = Some(path);
                    self.redraw();
                }
            }
            CardAction::FocusFailed(request) => {
                if self.focus.take_if(|(_, last)| *last == request).is_some() {
                    self.redraw();
                }
            }
            CardAction::Unfocused(path) => _ = self.focused.take_if(|focused| *focused == path),
            CardAction::Entered(path) => {
                let video = matches!(self.find(&path), Some(Some(clip)) if !clip.screenshot());
                // A preview holds its file open, which can keep it from being moved or deleted.
                if !video || self.dialogs.is_open() || self.is_busy() {
                    self.stop_preview();
                    return;
                }
                let played = self.hover.playing().is_some();
                work.extend(self.hover.enter(path).map(Work::WaitToPreview));
                self.hovering.set(true);
                if played {
                    self.redraw();
                }
            }
            CardAction::Left(path) => {
                if self.hover.is_over(&path) {
                    self.stop_preview();
                }
            }
            CardAction::Drag(path) => {
                self.stop_preview();
                let files = self.session.selection().dragged(&path);
                if !files.is_empty() {
                    work.push(Work::Drag(files));
                }
            }
            CardAction::Key(command) if !self.dialogs.is_open() => self.key(command, work),
            CardAction::Key(_) => {}
            CardAction::Open(path) => {
                if let Some(Some(clip)) = self.find(&path) {
                    self.session.clear_selection();
                    self.selected = Some(path);
                    self.focus = None;
                    self.restore = Some(self.offset.get());
                    // The grid is shown anew afterwards, even if its size and position are the same.
                    self.reported.set(Viewport::default());
                    self.stop_preview();
                    self.redraw();
                    work.push(Work::Open(clip));
                }
            }
            CardAction::OpenInApp(path) => work.push(Work::Session(session::Work::Open(path))),
            CardAction::Copy(path) => work.push(Work::Session(session::Work::Copy(path))),
            CardAction::Reveal(path) => work.push(Work::Session(session::Work::Reveal(path))),
            CardAction::Favorite(path) => self.update(session::Event::Favorite(path), work),
            CardAction::Rename(path) => {
                if let Some(Some(clip)) = self.find(&path) {
                    self.stop_preview();
                    self.dialogs.show(Dialog::Rename {
                        path,
                        name: clip.title().into(),
                        error: None,
                    });
                }
            }
            CardAction::Delete(path) => {
                if let Some(Some(clip)) = self.find(&path) {
                    self.stop_preview();
                    self.dialogs.show(Dialog::Delete {
                        path,
                        title: clip.display_title(),
                    });
                }
            }
        }
    }

    /// Follows a change of the selection at a clip.
    fn picked(&mut self, path: PathBuf) -> Option<Work> {
        if self.selected.as_ref() != Some(&path) {
            return self.focus(path);
        }
        self.redraw();
        None
    }

    fn clear_selection(&mut self) {
        if !self.session.selection().is_empty() {
            self.session.clear_selection();
            self.redraw();
        }
    }

    pub fn stop_preview(&mut self) {
        let played = self.hover.playing().is_some();
        self.hover.stop();
        self.hovering.set(false);
        if played {
            self.redraw();
        }
    }

    fn act_on_selection(&mut self, action: SelectionAction, work: &mut Vec<Work>) {
        match action {
            SelectionAction::All => {
                self.session.select_all();
                self.redraw();
            }
            SelectionAction::Clear => {
                self.clear_selection();
                work.extend(self.focus_selected());
            }
            _ if self.is_busy() || self.session.selection().is_empty() => {}
            SelectionAction::Favorite => {
                let clips = self.session.selected_clips();
                let batch = Batch::favorite(&clips, self.session.favorites());
                self.start(batch, work);
            }
            SelectionAction::Move => {
                self.stop_preview();
                self.choosing_folder = true;
                self.redraw();
                work.push(Work::ChooseFolder);
            }
            SelectionAction::Join => self.start(Batch::Join, work),
            SelectionAction::Delete => {
                let clips = self.session.selected_clips();
                let removal = Removal::new(clips, self.session.favorites());
                self.stop_preview();
                self.dialogs.show(Dialog::DeleteSelected(removal));
            }
        }
    }

    fn start(&mut self, batch: Batch, work: &mut Vec<Work>) {
        let clips = self.session.selected_clips();
        self.update(session::Event::Batch(batch, clips), work);
    }

    /// Whether another change to several clips has to wait.
    fn is_busy(&self) -> bool {
        self.choosing_folder || self.session.batch().is_some()
    }

    fn key(&mut self, command: Command, work: &mut Vec<Work>) {
        // The selected card may not have the focus yet.
        let requested = self.focus.as_ref().map(|(path, _)| path);
        let current = requested.or(self.focused.as_ref()).cloned();
        let action = match command {
            Command::Move(direction)
            | Command::Extend(direction)
            | Command::MoveFocus(direction) => {
                let from = current.or_else(|| self.selected.clone());
                let Some(to) = self.step(from.as_deref(), direction) else {
                    return;
                };
                match command {
                    Command::Extend(_) => self.session.extend(&to, from.as_deref()),
                    Command::Move(_) => self.session.clear_selection(),
                    _ => {}
                }
                work.extend(self.focus(to));
                return;
            }
            Command::SelectAll => {
                return self.act_on_selection(SelectionAction::All, work);
            }
            Command::Cancel => {
                if !self.session.selection().is_empty() {
                    self.act_on_selection(SelectionAction::Clear, work);
                }
                return;
            }
            Command::Delete if !self.session.selection().is_empty() => {
                return self.act_on_selection(SelectionAction::Delete, work);
            }
            Command::ToggleSelected => CardAction::Check,
            Command::Open => CardAction::Open,
            Command::Copy => CardAction::Copy,
            Command::Rename => CardAction::Rename,
            Command::Delete => CardAction::Delete,
            // `Shell` handles these.
            Command::Search
            | Command::Settings
            | Command::Back
            | Command::PlayPause
            | Command::Tool(_)
            | Command::Undo
            | Command::Redo
            | Command::Save => return,
        };
        if let Some(path) = current {
            self.act(action(path), work);
        }
    }

    /// The clip beside another, or the first if `from` isn't shown.
    fn step(&self, from: Option<&Path>, direction: Direction) -> Option<PathBuf> {
        let Some(mut index) = from.and_then(|path| self.position(path)) else {
            return Some(self.shown.first()?.path.clone());
        };
        let groups = self.session.groups().iter();
        let days: Vec<_> = groups.map(|group| group.clips.len()).collect();
        let mut day = 0;
        while index >= days[day] {
            index -= days[day];
            day += 1;
        }
        let (day, index) = browse::step(&days, (day, index), self.columns(), direction)?;
        let index = days[..day].iter().sum::<usize>() + index;
        Some(self.shown[index].path.clone())
    }

    /// Selects a clip and gives its card the keyboard focus.
    fn focus(&mut self, path: PathBuf) -> Option<Work> {
        self.selected = Some(path);
        self.focus_selected()
    }

    /// Gives the selected card, if it is shown, the keyboard focus.
    pub fn focus_selected(&mut self) -> Option<Work> {
        self.request_focus();
        self.redraw();
        self.scroll_to_focus()
    }

    fn request_focus(&mut self) {
        let selected = self.selected.clone();
        self.focus = selected
            .filter(|path| self.position(path).is_some())
            .map(|path| {
                self.focuses += 1;
                (path, self.focuses)
            });
    }

    /// The row and column of a clip's card.
    fn place(&self, path: &Path) -> Option<(String, usize)> {
        self.rows.iter().find_map(|row| match row {
            GridRow::Heading(_) => None,
            GridRow::Clips { clips, .. } => {
                let column = clips.iter().position(|clip| clip.path == path)?;
                Some((row.key(), column))
            }
        })
    }

    /// Brings the card about to take the focus near enough to be loaded. Taking the focus then
    /// scrolls it fully into view.
    fn scroll_to_focus(&self) -> Option<Work> {
        let (path, _) = self.focus.as_ref()?;
        let index = self.position(path)?;
        let Viewport { offset, height, .. } = self.viewport;
        if height <= 0.0 {
            return None;
        }
        let row_height = self.card_height() + GAP;
        let mut top = 0.0;
        for row in self.rows.iter() {
            match row {
                GridRow::Heading(_) => top += HEADING_HEIGHT,
                GridRow::Clips { first, clips } if index >= first + clips.len() => {
                    top += row_height;
                }
                GridRow::Clips { .. } => break,
            }
        }
        let near = offset - height / 2.0..offset + height * 1.5 - row_height;
        (!near.contains(&top)).then(|| Work::Scroll((top - (height - row_height) / 2.0).max(0.0)))
    }

    pub fn scroll_to(&self, offset: f64) {
        // Before the list is loaded this does nothing, and is asked for again once it is.
        _ = self.scroll.request_scroll_to(0.0, offset, false, |_| {});
    }

    fn position(&self, path: &Path) -> Option<usize> {
        self.shown.iter().position(|clip| clip.path == path)
    }

    /// The clip at a path, shown or not. None if the folder's contents aren't known.
    pub fn find(&self, path: &Path) -> Option<Option<Clip>> {
        match self.session.contents() {
            Contents::Ready(clips) => Some(clips.iter().find(|clip| clip.path == path).cloned()),
            Contents::MissingFolder => Some(None),
            Contents::Loading | Contents::Failed(_) => None,
        }
    }

    pub fn is_favorite(&self, path: &Path) -> bool {
        browse::is_favorite(self.session.favorites(), path)
    }

    /// Changes which clips are shown.
    pub fn show(&mut self, filter: &Filter, query: &str) -> Option<Work> {
        if self.session.filter() == filter && self.session.query() == query {
            return None;
        }
        if self.session.filter() != filter {
            // Each page starts at the top.
            self.viewport.offset = 0.0;
        }
        self.focus = None;
        self.restore = None;
        self.session.show(filter, query);
        self.follow();
        self.load_thumbnail()
    }

    pub fn filter(&self) -> &Filter {
        self.session.filter()
    }

    pub fn dialogs(&self) -> &Dialogs {
        &self.dialogs
    }

    pub fn dialogs_mut(&mut self) -> &mut Dialogs {
        &mut self.dialogs
    }

    fn columns(&self) -> usize {
        browse::columns(self.viewport.width, CARD_MIN_WIDTH, GAP)
    }

    fn card_width(&self) -> f64 {
        (self.viewport.width + GAP) / self.columns() as f64 - GAP
    }

    fn card_height(&self) -> f64 {
        (self.card_width() * 9.0 / 16.0).round() + DETAILS_HEIGHT
    }

    /// The first clip on screen, or slightly before it.
    fn visible(&self) -> usize {
        let Viewport {
            offset,
            height,
            extent,
            ..
        } = self.viewport;
        if extent <= 0.0 {
            return 0;
        }
        let row = (offset - height / 4.0) / extent * self.rows.len() as f64;
        self.rows
            .iter()
            .skip(row.max(0.0) as usize)
            .find_map(|row| match row {
                GridRow::Clips { first, .. } => Some(*first),
                GridRow::Heading(_) => None,
            })
            .unwrap_or(0)
    }

    fn load_thumbnail(&mut self) -> Option<Work> {
        if self.loading {
            return None;
        }
        let order = load_order(self.shown.len(), self.visible());
        let clip = self
            .thumbnails
            .borrow()
            .next(order.map(|index| self.shown[index].as_ref()))?
            .clone();
        self.loading = true;
        Some(Work::LoadThumbnail(clip))
    }

    /// Divides the clips to show into rows.
    fn arrange(&mut self) {
        let mut shown = Vec::new();
        let rows = browse::rows(self.session.groups(), self.columns()).into_iter();
        let rows = rows.map(|row| match row {
            Row::Heading(label) => GridRow::Heading(label),
            Row::Clips(clips) => {
                let clips: Vec<_> = clips.into_iter().map(Rc::new).collect();
                let first = shown.len();
                shown.extend(clips.iter().cloned());
                GridRow::Clips { first, clips }
            }
        });
        let rows = Rc::new(rows.collect());
        let focused = self
            .focused
            .clone()
            .filter(|path| self.selected.as_ref() == Some(path) && self.focus.is_none());
        let place = focused.as_ref().and_then(|path| self.place(path));
        let over = self.hover.over().cloned();
        let under_pointer = over.as_ref().and_then(|path| self.place(path));
        self.rows = rows;
        self.shown = shown;
        let hidden = |path: &PathBuf| !self.shown.iter().any(|clip| clip.path == *path);
        self.focused.take_if(|path| hidden(path));
        self.focus.take_if(|(path, _)| hidden(path));
        // A card that moves or goes away may never report that the pointer left it.
        if over.is_some_and(|path| self.place(&path) != under_pointer) {
            self.stop_preview();
        }
        // Replacing or moving a card can take the focus from it.
        if let Some(path) = focused
            && self.place(&path) != place
        {
            self.request_focus();
        }
        self.redraw();
    }

    /// Shows the current rows, selection, favorites and thumbnails.
    fn redraw(&mut self) {
        if self.viewport.width <= 0.0 {
            return;
        }
        self.revision += 1;
        let columns = self.columns();
        let card_height = self.card_height();
        let rows = Rc::clone(&self.rows);
        let keys = Rc::clone(&self.rows);
        let thumbnails = Rc::clone(&self.thumbnails);
        let favorites = self.session.favorites().clone();
        let selected = self.selected.clone();
        let focus = self.focus.clone();
        let selection = self.session.selection().clone();
        let menu = (selection.len() > 1).then(|| self.selection_menu());
        let playing = self.hover.playing();
        let playing = playing.map(|(path, number)| (path.clone(), number));
        let on_action = self.on_action.clone();
        let card = move |clip: &Rc<Clip>| {
            let thumbnails = thumbnails.borrow();
            let thumbnail = thumbnails.get(clip);
            View::component::<Card>(CardInput {
                clip: Rc::clone(clip),
                image: thumbnail.and_then(|thumbnail| thumbnail.image.clone()),
                duration: thumbnail.and_then(|thumbnail| thumbnail.duration),
                favorite: browse::is_favorite(&favorites, &clip.path),
                selected: selected.as_ref() == Some(&clip.path),
                picked: selection.contains(&clip.path),
                picking: !selection.is_empty(),
                selection_menu: menu.filter(|_| selection.contains(&clip.path)),
                focus: focus
                    .as_ref()
                    .filter(|(path, _)| *path == clip.path)
                    .map(|(_, request)| *request),
                preview: playing
                    .as_ref()
                    .filter(|(path, _)| *path == clip.path)
                    .map(|(_, number)| *number),
                on_action: on_action.clone(),
            })
        };
        self.source = Some(VirtualSource::new(
            self.revision,
            rows.len(),
            move |index| keys[index].key(),
            move |index| -> View {
                match &rows[index] {
                    GridRow::Heading(label) => heading(label),
                    GridRow::Clips { clips, .. } => Grid::new()
                        .columns(vec![GridLength::STAR; columns])
                        .column_spacing(GAP)
                        .height(card_height)
                        .margin(Thickness::new(0.0, 0.0, 0.0, GAP))
                        // Without a key, a card would be reused for another clip along with its
                        // focus and open menu.
                        .keyed_children(clips.iter().zip(0..).map(|(clip, column)| {
                            let card = Border::new().grid_column(column).content(card(clip));
                            keyed(clip_key(clip), card)
                        }))
                        .into(),
                }
            },
        ));
    }

    fn message(&self, screenshots_only: bool) -> Option<Explanation> {
        let explain = |glyph, title, detail| {
            Some(Explanation {
                glyph: Some(glyph),
                title,
                detail,
            })
        };
        match self.session.contents() {
            Contents::Loading => Some(Explanation {
                glyph: None,
                title: "Loading library…",
                detail: String::new(),
            }),
            Contents::MissingFolder => {
                let dir = self.session.dir().unwrap_or(Path::new("")).display();
                explain(
                    WARNING_GLYPH,
                    "Clips folder not found",
                    format!("The folder {dir} doesn't exist."),
                )
            }
            Contents::Failed(e) => explain(WARNING_GLYPH, "Can't read the clips folder", e.clone()),
            Contents::Ready(clips) if clips.is_empty() => {
                let config = self.session.config()?;
                if screenshots_only {
                    let shortcut = &config.screenshot_hotkeys[0];
                    let detail = format!("Press {shortcut} to take a screenshot.");
                    return explain(LIBRARY_GLYPH, "No screenshots yet", detail);
                }
                let mut detail = format!(
                    "Press {} while you play to save the last {} seconds.",
                    config.hotkey, config.replay_seconds
                );
                if config.voice_clip
                    && let Some(phrase) = config.voice_phrases.first()
                {
                    detail += &format!("\nOr just say “{}”.", phrase.phrase);
                }
                explain(LIBRARY_GLYPH, "No clips yet", detail)
            }
            Contents::Ready(_) if !self.shown.is_empty() => None,
            Contents::Ready(_) => match self.session.query().trim() {
                "" => explain(LIBRARY_GLYPH, "Nothing in this view yet", String::new()),
                query => explain(
                    SEARCH_GLYPH,
                    "No results",
                    format!("Nothing matches “{query}”."),
                ),
            },
        }
    }

    /// Whether only screenshots are taken, according to the config.
    pub fn screenshots_only(&self) -> bool {
        self.session
            .config()
            .is_some_and(|config| config.screenshots_only)
    }

    pub fn games(&self) -> &[WindowTarget] {
        self.session.config().map_or(&[], |config| &config.games)
    }

    /// Reports the grid's size and position until the result is dropped.
    pub fn observe(
        &self,
        sender: LocalSender<Message>,
    ) -> impl FnOnce() -> ElementObservation + use<> {
        let scroll = self.scroll.clone();
        let last = Rc::clone(&self.reported);
        let offset = Rc::clone(&self.offset);
        let hovering = Rc::clone(&self.hovering);
        move || {
            scroll.observe_view(move |view| {
                let viewport = Viewport {
                    width: view.viewport_width - 2.0 * PAGE_MARGIN,
                    offset: view.vertical_offset,
                    height: view.viewport_height,
                    extent: view.extent_height,
                };
                if viewport.width <= 0.0 {
                    return;
                }
                if offset.replace(viewport.offset) != viewport.offset && hovering.take() {
                    _ = sender.send(Message::Library(Event::Scrolled));
                }
                if viewport.differs(&last.get()) {
                    last.set(viewport);
                    _ = sender.send(Message::Library(Event::Viewed(viewport)));
                }
            })
        }
    }

    pub fn game_filter(&self, context: &ViewContext<Shell>) -> Option<View> {
        if !self.session.has_games() {
            return None;
        }
        let games = self.session.games();
        let selected = self
            .session
            .game()
            .and_then(|game| games.iter().position(|other| other == game));
        let names = std::iter::once(ALL_GAMES).chain(games.iter().map(String::as_str));
        Some(
            ComboBox::new()
                .automation_name("Game")
                .items_source(names)
                .selected_index(selected.map_or(0, |index| index + 1))
                .on_selection_changed(
                    context.callback(|index| Message::Library(Event::Game(index))),
                )
                .into(),
        )
    }

    fn selection_menu(&self) -> SelectionMenu {
        let clips = self.session.selected_clips();
        SelectionMenu {
            favorite: match Batch::favorite(&clips, self.session.favorites()) {
                Batch::Favorite(false) => "Remove from favorites",
                _ => "Add to favorites",
            },
            can_join: Batch::can_join(&clips),
            is_enabled: !self.is_busy(),
        }
    }

    /// The text and buttons for the selected clips, or for what is being done to them. None if
    /// there is neither.
    pub fn selection_bar(&self, on_action: Callback<CardAction>) -> Option<(String, View)> {
        let selected = self.session.selection().len();
        let text = match self.session.batch() {
            Some(progress) => progress.to_owned(),
            None if selected == 0 => return None,
            None => format!("{selected} selected"),
        };
        let run = move |action| {
            let on_action = on_action.clone();
            move || on_action.call(CardAction::Selection(action))
        };
        let menu = self.selection_menu();
        let can_change = menu.is_enabled && selected > 0;
        let button = |glyph, label: &str, action, is_enabled| {
            Button::new()
                .automation_name(label)
                .is_enabled(is_enabled)
                .on_click(run(action))
                .content(FontIcon::new().glyph(glyph).font_size(16.0))
                .tooltip(label)
        };
        let glyph = |action| match action {
            SelectionAction::Move => MOVE_GLYPH,
            SelectionAction::Join => JOIN_GLYPH,
            SelectionAction::Favorite => STAR_GLYPH,
            _ => DELETE_GLYPH,
        };
        let mut buttons = vec![button(
            SELECT_ALL_GLYPH,
            "Select all",
            SelectionAction::All,
            true,
        )];
        buttons.extend(
            menu.items()
                .into_iter()
                .map(|(label, action)| button(glyph(action), label, action, can_change)),
        );
        buttons.push(
            Button::new()
                .content("Clear")
                .automation_name("Clear selection")
                .is_enabled(selected > 0)
                .on_click(run(SelectionAction::Clear))
                .into(),
        );
        let buttons = StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(8.0)
            .children(buttons);
        Some((text, buttons.into()))
    }

    pub fn page(&self, screenshots_only: bool) -> View {
        if let Some(explanation) = self.message(screenshots_only) {
            return explanation.view();
        }
        let mut cards = ItemsRepeater::new().margin(Thickness::new(
            PAGE_MARGIN,
            0.0,
            PAGE_MARGIN,
            PAGE_MARGIN - GAP,
        ));
        if let Some(source) = &self.source {
            cards = cards.virtual_source(source.clone());
        }
        ScrollView::new()
            .element_ref(&self.scroll)
            // Puts the scroll bar at the window's edge.
            .margin(Thickness::new(-PAGE_MARGIN, 0.0, -PAGE_MARGIN, 0.0))
            .content(cards)
            .into()
    }
}

impl Explanation {
    pub fn view(self) -> View {
        let mut parts: Vec<View> = vec![
            match self.glyph {
                Some(glyph) => FontIcon::new()
                    .glyph(glyph)
                    .font_size(40.0)
                    .opacity(SECONDARY_OPACITY)
                    .into(),
                None => ProgressRing::new().into(),
            },
            TextBlock::new()
                .text(self.title)
                .font_size(SUBTITLE_SIZE)
                .font_weight(FontWeight::SEMI_BOLD)
                .text_alignment(TextAlignment::Center)
                .into(),
        ];
        if !self.detail.is_empty() {
            parts.push(
                TextBlock::new()
                    .text(self.detail)
                    .opacity(SECONDARY_OPACITY)
                    .text_wrapping(TextWrapping::Wrap)
                    .text_alignment(TextAlignment::Center)
                    .into(),
            );
        }
        StackPanel::new()
            .spacing(12.0)
            .max_width(480.0)
            .margin(Thickness::new(0.0, 0.0, 0.0, PAGE_MARGIN))
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .children(parts)
            .into()
    }
}

fn heading(label: &str) -> View {
    TextBlock::new()
        .text(label)
        .font_size(SECTION_SIZE)
        .font_weight(FontWeight::SEMI_BOLD)
        .automation_heading_level(AutomationHeadingLevel::Level2)
        .margin(Thickness::new(0.0, 12.0, 0.0, 8.0))
        .into()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::io;

    use std::time::{Duration, SystemTime};

    use library::session::Scan;
    use protocol::Config;

    use super::*;

    const WIDTH: f64 = 632.0;

    fn clip(name: &str, minutes_ago: u64) -> Clip {
        Clip {
            path: Path::new("clips").join(name),
            name: name.into(),
            modified: SystemTime::UNIX_EPOCH + Duration::from_secs(60 * (1_000_000 - minutes_ago)),
            size: 1024,
        }
    }

    fn image() -> Option<EncodedImage> {
        Some(EncodedImage::from_static(b"png"))
    }

    fn library() -> Library {
        Library::new(Callback::new(|_| ()))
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
            Work::Session(session::Work::Scan(scan)) => Some(scan.clone()),
            _ => None,
        });
        let [scan] = scans.collect::<Vec<_>>().try_into().unwrap();
        scan
    }

    fn refresh(library: &mut Library) -> Scan {
        scan(&library.handle(Event::Session(session::Event::Refresh)))
    }

    fn scanned(scan: Scan, clips: Vec<Clip>, names: &[&str]) -> Event {
        Event::Session(session::Event::Scanned(
            scan,
            Contents::Ready(clips),
            favorites(names),
        ))
    }

    /// A library showing `clips` from the folder `clips`.
    fn showing(clips: Vec<Clip>) -> Library {
        let mut library = library();
        library.handle(Event::Viewed(Viewport {
            width: WIDTH,
            ..Viewport::default()
        }));
        let work = library.handle(Event::Session(session::Event::ConfigRead(Ok(config(
            "clips",
        )))));
        library.handle(scanned(scan(&work), clips, &[]));
        library
    }

    /// `showing` with all of its cards on screen.
    fn on_screen(clips: Vec<Clip>) -> Library {
        let mut library = showing(clips);
        library.handle(Event::Viewed(Viewport {
            width: WIDTH,
            offset: 0.0,
            height: 10_000.0,
            extent: 10_000.0,
        }));
        library
    }

    fn path(name: &str) -> PathBuf {
        Path::new("clips").join(name)
    }

    /// Presses a key on a clip's card.
    fn key(library: &mut Library, name: &str, command: Command) -> Vec<Work> {
        library.handle(Event::Card(CardAction::Focused(path(name))));
        library.handle(Event::Card(CardAction::Key(command)))
    }

    fn finished(action: ClipAction, name: &str, result: io::Result<()>) -> Event {
        Event::Session(session::Event::Finished(action, path(name), result))
    }

    fn denied() -> io::Error {
        io::Error::other("denied")
    }

    fn focused(library: &Library) -> Option<PathBuf> {
        library.focus.as_ref().map(|(path, _)| path.clone())
    }

    fn shown(library: &Library) -> Vec<&str> {
        library.shown.iter().map(|c| c.name.as_str()).collect()
    }

    #[test]
    fn thumbnails_load_from_the_visible_clips_and_stay_bounded() {
        assert_eq!(
            load_order(5, 2).collect::<Vec<_>>(),
            [2, 3, 4, 1, 0],
            "visible and later clips come first"
        );
        for start in [0, 700, 1999] {
            let order = load_order(2000, start).collect::<HashSet<_>>();
            assert_eq!(order.len(), LIMIT);
            assert!(order.contains(&start));
        }

        let count = 2 * LIMIT;
        let clips = (0..count).map(|i| clip(&format!("{i}.png"), i as u64));
        let mut library = showing(clips.collect());
        let mut work = Vec::new();
        for offset in [0.0, 1000.0] {
            library.loading = false;
            work.extend(library.handle(Event::Viewed(Viewport {
                width: WIDTH,
                offset,
                height: 10.0,
                extent: 1000.0,
            })));
            while let Some(Work::LoadThumbnail(clip)) = work.pop() {
                work = library.handle(Event::ThumbnailLoaded(clip, image(), None));
            }
        }
        let cache = library.thumbnails.borrow();
        assert_eq!(cache.count(), LIMIT);
        assert!(cache.get(library.shown.last().unwrap()).is_some());
    }

    #[test]
    fn nothing_plays_while_selected_clips_are_moved_or_deleted() {
        for action in [SelectionAction::Move, SelectionAction::Delete] {
            let mut library = showing(vec![clip("a.mp4", 1), clip("b.mp4", 2)]);
            library.handle(Event::Card(CardAction::Selection(SelectionAction::All)));
            let enter = || Event::Card(CardAction::Entered(path("a.mp4")));
            let work = library.handle(enter());
            let [Work::WaitToPreview(number)] = work[..] else {
                panic!("no wait among {work:?}");
            };
            library.handle(Event::Rested(number));
            assert!(library.hover.playing().is_some());

            library.handle(Event::Card(CardAction::Selection(action)));
            assert_eq!(library.hover.playing(), None);
            assert_eq!(library.handle(enter()), []);
            library.handle(match action {
                SelectionAction::Move => Event::Folder(Some("Archive".into())),
                _ => Event::Dialog(dialogs::Event::Closed(ContentDialogResult::Primary)),
            });
            assert!(library.session.batch().is_some());
            assert_eq!(library.handle(enter()), []);
        }
    }

    #[test]
    fn opening_or_scrolling_stops_the_preview() {
        let clips = || vec![clip("a.mp4", 1), clip("b.png", 2)];
        let play = |library: &mut Library| {
            let work = library.handle(Event::Card(CardAction::Entered(path("a.mp4"))));
            let [Work::WaitToPreview(number)] = work[..] else {
                panic!("no wait among {work:?}");
            };
            assert_eq!(library.hover.playing(), None);
            library.handle(Event::Rested(number));
            assert_eq!(library.hover.playing(), Some((&path("a.mp4"), number)));
        };
        for stop in [
            Event::Scrolled,
            Event::Card(CardAction::Open(path("a.mp4"))),
            Event::Card(CardAction::Left(path("a.mp4"))),
            Event::Card(CardAction::Delete(path("a.mp4"))),
        ] {
            let mut library = showing(clips());
            play(&mut library);
            library.handle(stop);
            assert_eq!(library.hover.playing(), None);
        }

        let mut library = showing(clips());
        play(&mut library);
        let next = refresh(&mut library);
        library.handle(scanned(next, vec![clip("b.png", 2)], &[]));
        assert_eq!(library.hover.playing(), None);

        let mut library = showing(clips());
        play(&mut library);
        let next = refresh(&mut library);
        let moved = vec![clip("new.mp4", 0), clip("a.mp4", 1), clip("b.png", 2)];
        library.handle(scanned(next, moved, &[]));
        assert_eq!(library.hover.playing(), None);

        let mut library = showing(clips());
        play(&mut library);
        let over = Event::Card(CardAction::Entered(path("b.png")));
        assert!(library.handle(over).is_empty());
        assert_eq!(library.hover.playing(), None);
    }

    #[test]
    fn columns_follow_the_width() {
        let clips = (0..7).map(|i| clip(&format!("{i}.png"), i));
        let mut library = showing(clips.collect());
        let mut columns = |width| {
            library.handle(Event::Viewed(Viewport {
                width,
                ..Viewport::default()
            }));
            let GridRow::Clips { clips, .. } = &library.rows[1] else {
                panic!("a heading is followed by clips");
            };
            clips.len()
        };
        assert_eq!([columns(415.0), columns(416.0), columns(1064.0)], [1, 2, 5]);
    }

    #[test]
    fn an_unchanged_scan_keeps_the_cards() {
        let mut library = showing(vec![clip("a.png", 1)]);
        let revision = library.revision;
        let next = refresh(&mut library);
        library.handle(scanned(next, vec![clip("a.png", 1)], &[]));
        assert_eq!(library.revision, revision);
    }

    #[test]
    fn the_selection_lasts_until_its_file_is_gone() {
        let mut library = showing(vec![clip("a.png", 1), clip("b.png", 2)]);
        let path = clip("b.png", 0).path;
        library.handle(Event::Card(CardAction::Select(path.clone())));
        let next = refresh(&mut library);
        library.handle(scanned(next, vec![clip("b.png", 0)], &[]));
        assert_eq!(library.selected, Some(path));
        let next = refresh(&mut library);
        library.handle(scanned(next, vec![clip("a.png", 1)], &[]));
        assert_eq!(library.selected, None);
    }

    #[test]
    fn every_state_without_cards_is_explained() {
        let text = |library: &Library, screenshots_only| {
            let message = library.message(screenshots_only).unwrap();
            (message.title, message.detail)
        };
        let missing = "The folder clips doesn't exist.".to_string();
        let mut library = library();
        assert_eq!(text(&library, false).0, "Loading library…");
        let work = library.handle(Event::Session(session::Event::ConfigRead(Ok(config(
            "clips",
        )))));
        library.handle(Event::Session(session::Event::Scanned(
            scan(&work),
            Contents::MissingFolder,
            HashSet::new(),
        )));
        assert_eq!(text(&library, false), ("Clips folder not found", missing));
        library.handle(Event::Session(session::Event::ConfigRead(Err(
            "not JSON".into()
        ))));
        assert_eq!(
            text(&library, false),
            ("Can't read the clips folder", "not JSON".into())
        );

        let mut library = showing(Vec::new());
        assert_eq!(
            text(&library, false),
            (
                "No clips yet",
                "Press Alt+F10 while you play to save the last 30 seconds.".into()
            )
        );
        let shortcut = Config::default().screenshot_hotkeys[0].clone();
        assert_eq!(
            text(&library, true),
            (
                "No screenshots yet",
                format!("Press {shortcut} to take a screenshot.")
            )
        );
        let next = refresh(&mut library);
        library.handle(scanned(next, vec![clip("a.png", 1)], &[]));
        assert!(library.message(false).is_none());
        library.show(&Filter::Favorites, "");
        assert_eq!(text(&library, false).0, "Nothing in this view yet");
        library.show(&Filter::All, " zzz ");
        assert_eq!(
            text(&library, false),
            ("No results", "Nothing matches “zzz”.".into())
        );
    }

    #[test]
    fn each_menu_command_acts_on_its_own_clip() {
        let mut library = showing(vec![clip("a.png", 1), clip("b.png", 2)]);
        library.handle(Event::Card(CardAction::Select(path("a.png"))));
        for (action, work) in [
            (CardAction::Open as fn(_) -> _, Work::Open(clip("b.png", 2))),
            (
                CardAction::OpenInApp,
                Work::Session(session::Work::Open(path("b.png"))),
            ),
            (
                CardAction::Copy,
                Work::Session(session::Work::Copy(path("b.png"))),
            ),
            (
                CardAction::Reveal,
                Work::Session(session::Work::Reveal(path("b.png"))),
            ),
        ] {
            assert_eq!(library.handle(Event::Card(action(path("b.png")))), [work]);
        }
    }

    #[test]
    fn a_renamed_clip_keeps_its_selection_favorite_and_thumbnail() {
        let mut library = on_screen(vec![clip("a.png", 1), clip("b.png", 2)]);
        library.handle(Event::ThumbnailLoaded(clip("a.png", 1), image(), None));
        library.handle(Event::Card(CardAction::Favorite(path("a.png"))));
        let before = scan(&library.handle(finished(ClipAction::Favorite, "a.png", Ok(()))));
        library.handle(Event::Card(CardAction::Select(path("a.png"))));

        key(&mut library, "a.png", Command::Rename);
        library.handle(Event::Dialog(dialogs::Event::Name("c".into())));
        assert_eq!(
            library.handle(Event::Dialog(dialogs::Event::Submit)),
            [Work::Session(session::Work::Rename(
                path("a.png"),
                "c".into()
            ))]
        );
        let work = library.handle(Event::Session(session::Event::Renamed(
            path("a.png"),
            Ok(path("c.png")),
        )));
        assert!(!library.dialogs.is_open());
        assert_eq!(shown(&library), ["c.png", "b.png"]);
        assert_eq!(library.selected, Some(path("c.png")));
        assert_eq!(focused(&library), Some(path("c.png")));
        assert_eq!(*library.session.favorites(), favorites(&["c.png"]));
        assert!(
            library
                .thumbnails
                .borrow()
                .get(&clip("c.png", 1))
                .is_some_and(|thumbnail| thumbnail.image.is_some())
        );
        assert_ne!(scan(&work), before);
        library.handle(scanned(before, vec![clip("a.png", 1)], &[]));
        assert_eq!(shown(&library), ["c.png", "b.png"]);
    }

    #[test]
    fn removing_the_focused_star_on_the_favorites_page_moves_on() {
        let clips = || vec![clip("a.png", 1), clip("b.png", 2), clip("c.png", 3)];
        let mut library = on_screen(clips());
        let next = refresh(&mut library);
        library.handle(scanned(next, clips(), &["a.png", "b.png", "c.png"]));
        library.show(&Filter::Favorites, "");
        for (name, next) in [
            ("b.png", Some("c.png")),
            ("c.png", Some("a.png")),
            ("a.png", None),
        ] {
            library.handle(Event::Card(CardAction::Focused(path(name))));
            library.handle(Event::Card(CardAction::Favorite(path(name))));
            assert_eq!(focused(&library), next.map(path), "after {name}");
            library.focus = None;
        }
    }

    #[test]
    fn the_game_filter_lists_all_games_first() {
        let fortnite = "Fortnite_2026-12-02_21-14-02.mp4";
        let mut library = showing(vec![
            clip(fortnite, 1),
            clip("apex_2026-12-02_21-14-02.mp4", 2),
        ]);
        library.handle(Event::Game(Some(2)));
        assert_eq!(shown(&library), [fortnite]);
        library.handle(Event::Game(None));
        assert_eq!(shown(&library), [fortnite]);
        library.handle(Event::Game(Some(0)));
        assert_eq!(library.shown.len(), 2);
    }

    #[test]
    fn a_rename_error_is_a_notice_once_its_dialog_is_closed() {
        let mut library = showing(vec![clip("a.png", 1)]);
        library.handle(Event::Card(CardAction::Rename(path("a.png"))));
        library.handle(Event::Dialog(dialogs::Event::Submit));
        library.handle(Event::Dialog(dialogs::Event::Cancel));
        let renamed = session::Event::Renamed(path("a.png"), Err(denied()));
        let work = library.handle(Event::Session(renamed));
        assert!(work.contains(&Work::Session(session::Work::Notify(
            ClipAction::Rename,
            path("a.png"),
            Err("Couldn't rename the clip: denied".into())
        ))));
    }

    #[test]
    fn a_rename_error_stays_in_the_dialog_and_rescans() {
        let mut library = showing(vec![clip("a.png", 1)]);
        library.handle(Event::Card(CardAction::Rename(path("a.png"))));
        library.handle(Event::Dialog(dialogs::Event::Submit));
        let work = library.handle(Event::Session(session::Event::Renamed(
            path("a.png"),
            Err(denied()),
        )));
        assert!(library.dialogs.is_open());
        assert!(
            !work
                .iter()
                .any(|work| matches!(work, Work::Session(session::Work::Notify(..))))
        );
        let next = scan(&work);
        library.handle(scanned(next, Vec::new(), &[]));
        assert_eq!(shown(&library), [""; 0]);
        assert!(library.dialogs.is_open());
    }

    /// Confirms deleting `name` and finishes it.
    fn delete(library: &mut Library, name: &str, result: io::Result<()>) -> Vec<Work> {
        key(library, name, Command::Delete);
        let confirm = dialogs::Event::Closed(ContentDialogResult::Primary);
        assert_eq!(
            library.handle(Event::Dialog(confirm)),
            [Work::Session(session::Work::Delete(path(name)))]
        );
        library.handle(finished(ClipAction::Delete, name, result))
    }

    #[test]
    fn deleting_moves_on_to_the_next_clip_or_the_previous_at_the_end() {
        let clips = ["a.png", "b.png", "c.png"].iter().zip(1..);
        let mut library = on_screen(clips.map(|(name, i)| clip(name, i)).collect());
        library.handle(Event::Card(CardAction::Select(path("b.png"))));
        for (name, next) in [("b.png", Some("c.png")), ("c.png", Some("a.png"))] {
            scan(&delete(&mut library, name, Ok(())));
            assert_eq!(library.selected, next.map(path));
            assert_eq!(focused(&library), next.map(path));
        }
        delete(&mut library, "a.png", Ok(()));
        assert_eq!((library.selected.clone(), focused(&library)), (None, None));
    }

    #[test]
    fn a_clip_selected_while_deleting_another_stays_selected() {
        let mut library = on_screen(vec![clip("a.png", 1), clip("b.png", 2), clip("c.png", 3)]);
        key(&mut library, "a.png", Command::Delete);
        library.handle(Event::Card(CardAction::Focused(path("c.png"))));
        let confirm = dialogs::Event::Closed(ContentDialogResult::Primary);
        library.handle(Event::Dialog(confirm));
        library.handle(finished(ClipAction::Delete, "a.png", Ok(())));
        assert_eq!(library.selected, Some(path("c.png")));
        assert_eq!(shown(&library), ["b.png", "c.png"]);
    }

    #[test]
    fn arrows_move_by_the_columns_on_screen_and_across_days() {
        let day = 24 * 60;
        let mut clips: Vec<_> = (0..4).map(|i| clip(&format!("{i}.png"), i)).collect();
        clips.push(clip("old.png", day * 2));
        let mut library = on_screen(clips);
        assert_eq!(library.columns(), 3);
        for (from, direction, to) in [
            ("0.png", Direction::Next, "1.png"),
            ("1.png", Direction::Down, "3.png"),
            ("3.png", Direction::Down, "old.png"),
            ("old.png", Direction::Down, "old.png"),
            ("old.png", Direction::Up, "3.png"),
            ("3.png", Direction::Previous, "2.png"),
        ] {
            key(&mut library, from, Command::Move(direction));
            assert_eq!(library.selected, Some(path(to)), "{from} {direction:?}");
            library.handle(Event::Card(CardAction::Focused(path(to))));
            assert_eq!(focused(&library), None);
        }
    }

    #[test]
    fn a_key_pressed_before_focus_arrives_acts_on_the_selected_card() {
        let clips = (0..3).map(|i| clip(&format!("{i}.png"), i));
        let mut library = on_screen(clips.collect());
        key(&mut library, "0.png", Command::Move(Direction::Next));
        key(&mut library, "0.png", Command::Move(Direction::Next));
        assert_eq!(library.selected, Some(path("2.png")));
        // Windows focuses some other card when the focused one is replaced.
        library.handle(Event::Card(CardAction::Focused(path("1.png"))));
        assert_eq!(library.selected, Some(path("2.png")));
        assert_eq!(
            key(&mut library, "0.png", Command::Open),
            [Work::Open(clip("2.png", 2))]
        );
    }

    #[test]
    fn moving_scrolls_only_to_cards_out_of_view() {
        let clips = (0..90).map(|i| clip(&format!("{i}.png"), i));
        let mut library = showing(clips.collect());
        library.handle(Event::Viewed(Viewport {
            width: WIDTH,
            offset: 3000.0,
            height: 400.0,
            extent: 5800.0,
        }));
        let scrolls = |work: Vec<Work>| {
            work.into_iter().find_map(|work| match work {
                Work::Scroll(offset) => Some(offset),
                _ => None,
            })
        };
        let work = key(&mut library, "48.png", Command::Move(Direction::Next));
        assert_eq!(scrolls(work), None);
        library.focus = None;
        let work = key(&mut library, "0.png", Command::Move(Direction::Next));
        assert!(scrolls(work).is_some_and(|offset| offset < 100.0));
    }

    #[test]
    fn returning_from_a_clip_restores_the_scroll_position_and_focus() {
        let view = |offset| {
            Event::Viewed(Viewport {
                width: WIDTH,
                offset,
                height: 400.0,
                extent: 5800.0,
            })
        };
        let clips = (0..90).map(|i| clip(&format!("{i}.png"), i));
        let mut library = showing(clips.collect());
        library.handle(view(3000.0));
        library.offset.set(3050.0);
        library.handle(Event::Card(CardAction::Open(path("48.png"))));
        library.focus_selected();
        assert_eq!(focused(&library), Some(path("48.png")));
        let work = library.handle(view(0.0));
        assert!(work.contains(&Work::Scroll(3050.0)));
        let work = library.handle(view(3050.0));
        assert!(!work.iter().any(|work| matches!(work, Work::Scroll(_))));
    }

    #[test]
    fn a_clip_off_the_shown_page_can_still_be_renamed_and_deleted() {
        for action in [CardAction::Rename, CardAction::Delete] {
            let mut library = showing(vec![clip("a.png", 1)]);
            library.show(&Filter::Favorites, "");
            library.handle(Event::Card(action(path("a.png"))));
            assert!(library.dialogs.is_open());
        }
    }

    #[test]
    fn a_focused_card_keeps_the_focus_when_its_row_is_replaced() {
        let clips = || vec![clip("a.png", 1), clip("b.png", 2), clip("c.png", 3)];
        let with_new = || [vec![clip("new.png", 0)], clips()].concat();
        let after_scan = |library: &mut Library, clips| {
            let next = refresh(library);
            library.handle(scanned(next, clips, &[]));
            focused(library)
        };
        let focus_b = || Event::Card(CardAction::Focused(path("b.png")));

        let mut library = on_screen(clips());
        library.handle(focus_b());
        assert_eq!(after_scan(&mut library, clips()), None);
        assert_eq!(after_scan(&mut library, with_new()), Some(path("b.png")));

        let mut library = on_screen(clips());
        library.handle(focus_b());
        library.handle(Event::Card(CardAction::Unfocused(path("b.png"))));
        assert_eq!(after_scan(&mut library, with_new()), None);

        let mut library = on_screen(clips());
        library.handle(focus_b());
        library.viewport.offset = 5000.0;
        library.viewport.height = 100.0;
        assert_eq!(after_scan(&mut library, with_new()), None);
    }

    #[test]
    fn a_focused_card_keeps_the_focus_when_an_earlier_one_in_its_row_is_removed() {
        let mut library = on_screen(vec![clip("a.png", 1), clip("b.png", 2), clip("c.png", 3)]);
        library.handle(Event::Card(CardAction::Focused(path("b.png"))));
        let next = refresh(&mut library);
        library.handle(scanned(next, vec![clip("a.png", 1), clip("b.png", 2)], &[]));
        assert_eq!(focused(&library), None, "its place is the same");

        let mut library = on_screen(vec![clip("a.png", 1), clip("b.png", 2), clip("c.png", 3)]);
        library.handle(Event::Card(CardAction::Focused(path("c.png"))));
        let next = refresh(&mut library);
        library.handle(scanned(next, vec![clip("a.png", 1), clip("c.png", 3)], &[]));
        assert_eq!(focused(&library), Some(path("c.png")));
        assert_eq!(library.selected, Some(path("c.png")));
    }

    #[test]
    fn only_a_scan_that_is_used_ends_a_focus_request_out_of_view() {
        let clips = || (0..90).map(|i| clip(&format!("{i}.png"), i)).collect();
        let mut library = showing(clips());
        library.handle(Event::Viewed(Viewport {
            width: WIDTH,
            offset: 3000.0,
            height: 400.0,
            extent: 5800.0,
        }));
        let dropped = refresh(&mut library);
        let used = scan(
            &library.handle(Event::Session(session::Event::ConfigRead(Ok(config(
                "other",
            ))))),
        );
        library.handle(scanned(used, clips(), &[]));
        library.handle(Event::Card(CardAction::Select(path("0.png"))));
        library.handle(scanned(dropped, clips(), &[]));
        assert_eq!(focused(&library), Some(path("0.png")));
        let used = refresh(&mut library);
        library.handle(scanned(used, clips(), &[]));
        assert_eq!(focused(&library), None);
    }

    #[test]
    fn a_failed_focus_request_is_forgotten() {
        let mut library = on_screen(vec![clip("a.png", 1), clip("b.png", 2)]);
        library.handle(Event::Card(CardAction::Select(path("a.png"))));
        let (_, first) = library.focus.clone().unwrap();
        library.handle(Event::Card(CardAction::Select(path("b.png"))));
        library.handle(Event::Card(CardAction::FocusFailed(first)));
        assert_eq!(focused(&library), Some(path("b.png")));
        library.handle(Event::Card(CardAction::FocusFailed(first + 1)));
        assert_eq!(focused(&library), None);
        library.handle(Event::Card(CardAction::Focused(path("a.png"))));
        assert_eq!(library.selected, Some(path("a.png")));
    }

    fn picked(library: &Library) -> Vec<String> {
        let clips = library.session.selected_clips().into_iter();
        clips.map(|clip| clip.name).collect()
    }

    fn four() -> Library {
        let clips = ["a.png", "b.png", "c.png", "d.png"].iter().zip(1..);
        on_screen(clips.map(|(name, i)| clip(name, i)).collect())
    }

    /// Clicks a card with Ctrl or Shift, which first gives it the focus.
    fn click(library: &mut Library, name: &str, action: fn(PathBuf) -> CardAction) {
        library.handle(Event::Card(CardAction::Pressed(path(name))));
        library.handle(Event::Card(action(path(name))));
    }

    #[test]
    fn ctrl_and_shift_clicks_start_at_the_card_selected_before() {
        let mut library = four();
        library.handle(Event::Card(CardAction::Select(path("a.png"))));
        click(&mut library, "c.png", CardAction::Pick);
        assert_eq!(picked(&library), ["a.png", "c.png"]);
        click(&mut library, "a.png", CardAction::Pick);
        assert_eq!(picked(&library), ["c.png"]);

        let mut library = four();
        library.handle(Event::Card(CardAction::Select(path("b.png"))));
        click(&mut library, "d.png", CardAction::PickRange);
        assert_eq!(picked(&library), ["b.png", "c.png", "d.png"]);
        click(&mut library, "a.png", CardAction::PickRange);
        assert_eq!(picked(&library), ["a.png", "b.png"]);

        // A card that has the focus already isn't added with the one from before.
        let mut library = four();
        library.handle(Event::Card(CardAction::Focused(path("a.png"))));
        library.handle(Event::Card(CardAction::Focused(path("b.png"))));
        library.handle(Event::Card(CardAction::Pick(path("b.png"))));
        assert_eq!(picked(&library), ["b.png"]);
    }

    #[test]
    fn a_check_box_selects_only_its_own_clip() {
        let mut library = four();
        library.handle(Event::Card(CardAction::Select(path("a.png"))));
        click(&mut library, "c.png", CardAction::Check);
        assert_eq!(picked(&library), ["c.png"]);
        assert_eq!(library.selected, Some(path("c.png")));
    }

    #[test]
    fn keys_select_ranges_and_single_clips() {
        let mut library = four();
        key(&mut library, "a.png", Command::Extend(Direction::Next));
        key(&mut library, "b.png", Command::Extend(Direction::Next));
        assert_eq!(picked(&library), ["a.png", "b.png", "c.png"]);
        key(&mut library, "c.png", Command::Extend(Direction::Previous));
        assert_eq!(picked(&library), ["a.png", "b.png"]);
        key(&mut library, "b.png", Command::MoveFocus(Direction::Next));
        key(&mut library, "c.png", Command::MoveFocus(Direction::Next));
        key(&mut library, "d.png", Command::ToggleSelected);
        assert_eq!(picked(&library), ["a.png", "b.png", "d.png"]);
        key(&mut library, "d.png", Command::SelectAll);
        assert_eq!(picked(&library).len(), 4);
        key(&mut library, "d.png", Command::Cancel);
        assert_eq!(picked(&library), [""; 0]);
        key(&mut library, "d.png", Command::SelectAll);
        key(&mut library, "d.png", Command::Move(Direction::Previous));
        assert_eq!(picked(&library), [""; 0]);
    }

    #[test]
    fn a_menu_opened_outside_the_selection_ends_it() {
        let mut library = four();
        library.handle(Event::Card(CardAction::Select(path("a.png"))));
        click(&mut library, "b.png", CardAction::Pick);
        library.handle(Event::Card(CardAction::Menu(path("a.png"))));
        assert_eq!(picked(&library), ["a.png", "b.png"]);
        library.handle(Event::Card(CardAction::Menu(path("d.png"))));
        assert_eq!(picked(&library), [""; 0]);
        assert_eq!(library.selected, Some(path("d.png")));
    }

    #[test]
    fn a_folder_is_asked_for_once_and_moves_what_is_selected_by_then() {
        let mut library = four();
        library.handle(Event::Card(CardAction::Selection(SelectionAction::All)));
        let ask = || Event::Card(CardAction::Selection(SelectionAction::Move));
        assert_eq!(library.handle(ask()), [Work::ChooseFolder]);
        assert_eq!(library.handle(ask()), []);
        assert_eq!(library.handle(Event::Folder(None)), []);
        assert_eq!(library.handle(ask()), [Work::ChooseFolder]);
        let next = refresh(&mut library);
        let left = vec![clip("a.png", 1), clip("c.png", 3)];
        library.handle(scanned(next, left.clone(), &[]));
        let moving = Batch::Move("other".into());
        assert_eq!(
            library.handle(Event::Folder(Some("other".into()))),
            [Work::Session(session::Work::Batch(moving, left))]
        );
        assert!(library.is_busy());
        assert_eq!(library.handle(ask()), []);
    }

    #[test]
    fn deleting_the_selection_asks_once_and_takes_the_focus_only_from_a_card() {
        for on_card in [true, false] {
            let mut library = four();
            key(&mut library, "a.png", Command::Extend(Direction::Next));
            key(&mut library, "b.png", Command::Delete);
            assert!(library.dialogs.is_open());
            let confirm = dialogs::Event::Closed(ContentDialogResult::Primary);
            let work = library.handle(Event::Dialog(confirm));
            let [Work::Session(session::Work::Batch(batch, clips))] = work.as_slice() else {
                panic!("the clips are deleted");
            };
            assert_eq!(clips.len(), 2);
            // The files don't exist, so this only makes a report.
            let mut report = library::batch::run(batch.clone(), clips);
            report.done = clips.iter().map(|clip| clip.path.clone()).collect();
            library.handle(Event::Card(CardAction::Focused(path("b.png"))));
            if !on_card {
                library.handle(Event::Card(CardAction::Unfocused(path("b.png"))));
            }
            library.handle(Event::Session(session::Event::BatchDone(report)));
            assert_eq!(shown(&library), ["c.png", "d.png"]);
            assert_eq!(library.selected, Some(path("c.png")));
            assert_eq!(focused(&library), on_card.then(|| path("c.png")));
        }
    }

    #[test]
    fn arrows_start_at_the_first_clip_when_none_is_selected() {
        let mut library = on_screen(vec![clip("a.png", 1), clip("b.png", 2)]);
        let mut press = |command| {
            let work = library.handle(Event::Card(CardAction::Key(command)));
            (work, library.selected.clone())
        };
        assert_eq!(press(Command::Delete), (vec![], None));
        let down = Command::Move(Direction::Down);
        assert_eq!(press(down), (vec![], Some(path("a.png"))));
        let next = Command::Move(Direction::Next);
        assert_eq!(press(next), (vec![], Some(path("b.png"))));
        assert_eq!(
            showing(vec![]).handle(Event::Card(CardAction::Key(next))),
            []
        );
    }

    #[test]
    fn closing_a_dialog_returns_focus_to_the_selected_card() {
        let mut library = on_screen(vec![clip("a.png", 1), clip("b.png", 2)]);
        for close in [
            dialogs::Event::Cancel,
            dialogs::Event::Closed(ContentDialogResult::None),
        ] {
            library.handle(Event::Card(CardAction::Select(path("b.png"))));
            library.handle(Event::Card(CardAction::Focused(path("b.png"))));
            key(&mut library, "b.png", Command::Rename);
            // Library keys are off while a dialog is open.
            key(&mut library, "b.png", Command::Move(Direction::Previous));
            assert_eq!(focused(&library), None);
            library.handle(Event::Dialog(close));
            assert_eq!(focused(&library), Some(path("b.png")));
        }
    }
}
