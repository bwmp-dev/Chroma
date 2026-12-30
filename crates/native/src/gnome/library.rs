use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib::{self, BoxedAnyObject, Propagation, clone};
use gtk::{gdk, gio, graphene};
use library::browse::{self, Filter, Library as Contents, Row};
use library::clips::Clip;
use library::preview::HOVER_DELAY;
use library::selection::Selection;
use library::session::{Change, ClipAction, Session};
use library::thumbnail::{self, Cache};

use super::card::{self, Card};
use super::details::texture;
use super::games::GameFilter;
use super::keys::{self, Command, Held, Motion};
use super::shelf::{self, Shelf, Splice};
use super::widgets::Grid;
use crate::shared::hover::{Hover, Preview};

const CLIP_ICON: &str = "video-x-generic-symbolic";
/// The least width of a card, and the space around each.
const CARD_WIDTH: i32 = 200;
const GAP: i32 = 12;
const WARNING_ICON: &str = "dialog-warning-symbolic";

/// What a library page says instead of showing clips.
#[derive(Debug, PartialEq)]
pub struct Message {
    /// `None` while loading, which shows a spinner.
    pub icon: Option<&'static str>,
    pub title: String,
    pub detail: String,
}

/// Why the page has no clips to show, if it has none.
pub fn message(session: &Session, screenshots_only: bool) -> Option<Message> {
    let explain = |icon, title: &str, detail| {
        Some(Message {
            icon: Some(icon),
            title: title.into(),
            detail,
        })
    };
    match session.contents() {
        Contents::Loading => Some(Message {
            icon: None,
            title: "Loading Library…".into(),
            detail: String::new(),
        }),
        Contents::MissingFolder => {
            let dir = session.dir().unwrap_or(Path::new("")).display();
            explain(
                WARNING_ICON,
                "Clips Folder Not Found",
                format!("The folder {dir} doesn't exist."),
            )
        }
        Contents::Failed(e) => explain(WARNING_ICON, "Can't Read the Clips Folder", e.clone()),
        Contents::Ready(clips) if clips.is_empty() => {
            let config = session.config()?;
            if screenshots_only {
                let shortcut = &config.screenshot_hotkeys[0];
                let detail = format!("Press {shortcut} to take a screenshot.");
                return explain("camera-photo-symbolic", "No Screenshots Yet", detail);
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
            explain(CLIP_ICON, "No Clips Yet", detail)
        }
        Contents::Ready(_) if !session.groups().is_empty() => None,
        Contents::Ready(_) => {
            let game = session.game().filter(|_| session.has_games());
            let detail = match (session.query().trim(), game) {
                ("", None) => return explain(CLIP_ICON, "Nothing Here Yet", String::new()),
                ("", Some(game)) => format!("There is nothing from {game} here."),
                (query, None) => format!("Nothing matches “{query}”."),
                (query, Some(game)) => format!("Nothing from {game} matches “{query}”."),
            };
            explain("system-search-symbolic", "No Results Found", detail)
        }
    }
}

/// A change of which clips are selected.
pub enum Select {
    /// See `Selection::toggle`.
    Toggle(PathBuf, Option<PathBuf>),
    /// See `Selection::extend`.
    Extend(PathBuf, Option<PathBuf>),
    All,
    Clear,
}

/// Which clips a page shows. Another choice starts at the top.
type View = (Filter, String, Option<String>);

fn view(session: &Session) -> View {
    (
        session.filter().clone(),
        session.query().into(),
        session.game().map(String::from),
    )
}

/// What the page shows next, taken from the session.
pub struct Update {
    splice: Option<Splice>,
    focused: bool,
    view: View,
    message: Option<Message>,
    games: Vec<String>,
}

/// A row of the list: a day's heading, or cards side by side.
struct RowView {
    root: gtk::Box,
    heading: gtk::Label,
    cards: gtk::Box,
    /// Each in a place that also takes its room while no clip is left for it.
    places: RefCell<Vec<(adw::Bin, Rc<Card>)>>,
}

impl RowView {
    fn new() -> Self {
        let heading = gtk::Label::builder()
            .css_classes(["heading"])
            .xalign(0.0)
            .margin_top(GAP)
            .margin_bottom(GAP)
            .accessible_role(gtk::AccessibleRole::Heading)
            .build();
        let cards = gtk::Box::builder()
            .spacing(GAP)
            .homogeneous(true)
            .margin_bottom(GAP)
            .build();
        let root = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .margin_start(GAP)
            .margin_end(GAP)
            .build();
        root.append(&heading);
        root.append(&cards);
        Self {
            root,
            heading,
            cards,
            places: RefCell::default(),
        }
    }

    /// Shows the heading, or else as many places for cards as `columns`.
    fn show(&self, heading: Option<&str>, columns: usize, new_card: impl Fn() -> Rc<Card>) {
        self.heading.set_label(heading.unwrap_or_default());
        self.heading.set_visible(heading.is_some());
        self.cards.set_visible(heading.is_none());
        if heading.is_some() {
            return;
        }
        let count = self.places.borrow().len();
        let extra = self.places.borrow_mut().split_off(columns.min(count));
        for (place, _) in &extra {
            self.cards.remove(place);
        }
        for _ in count..columns {
            let card = new_card();
            let place = adw::Bin::builder().child(card.widget()).build();
            self.cards.append(&place);
            self.places.borrow_mut().push((place, card));
        }
    }

    fn clear(&self) {
        for (_, card) in &*self.places.borrow() {
            card.clear();
        }
    }
}

/// The library pages, which show either a message or the clips.
pub struct LibraryPage {
    pages: gtk::Stack,
    status: adw::StatusPage,
    spinner: gtk::Spinner,
    grid: Grid,
    scroll: gtk::ScrolledWindow,
    list: gtk::ListView,
    /// The rows of `shelf`, each in a `BoxedAnyObject`.
    rows: gio::ListStore,
    /// Those the list has made.
    row_views: RefCell<HashMap<gtk::ListItem, RowView>>,
    shelf: RefCell<Shelf>,
    favorites: RefCell<HashSet<String>>,
    /// The clips to change together, apart from the one selected in `shelf`.
    selection: RefCell<Selection>,
    thumbnails: RefCell<Cache<gdk::Texture>>,
    loading: Cell<bool>,
    hover: RefCell<Hover>,
    preview: RefCell<Option<Preview>>,
    view: RefCell<Option<View>>,
    /// As `visible` last found it.
    visible: RefCell<Range<usize>>,
    /// Whether the rows are changing, when the focus passes cards that the user didn't choose.
    changing: Cell<bool>,
    held: Rc<Held>,
    on_action: OnceCell<Box<dyn Fn(ClipAction, PathBuf)>>,
    on_select: OnceCell<Box<dyn Fn(Select)>>,
    games: GameFilter,
}

impl LibraryPage {
    pub fn new() -> Rc<Self> {
        let spinner = gtk::Spinner::builder()
            .width_request(32)
            .height_request(32)
            .halign(gtk::Align::Center)
            .build();
        let status = adw::StatusPage::builder().child(&spinner).build();
        let rows = gio::ListStore::new::<BoxedAnyObject>();
        let list = gtk::ListView::builder()
            .model(&gtk::NoSelection::new(Some(rows.clone())))
            .build();
        // The cards stand on the window's own background.
        list.remove_css_class("view");
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&list)
            .build();
        let grid = Grid::new(&scroll);
        let pages = gtk::Stack::new();
        pages.add_child(&status);
        pages.add_child(&grid);

        let this = Rc::new(Self {
            pages,
            status,
            spinner,
            grid,
            scroll,
            list,
            rows,
            row_views: RefCell::default(),
            shelf: RefCell::default(),
            favorites: RefCell::default(),
            selection: RefCell::default(),
            thumbnails: RefCell::default(),
            loading: Cell::new(false),
            hover: RefCell::default(),
            preview: RefCell::default(),
            view: RefCell::default(),
            visible: RefCell::default(),
            changing: Cell::new(false),
            held: Rc::default(),
            on_action: OnceCell::new(),
            on_select: OnceCell::new(),
            games: GameFilter::new(),
        });
        this.connect();
        this
    }

    fn connect(self: &Rc<Self>) {
        let factory = gtk::SignalListItemFactory::new();
        let on_item = |run: fn(&Rc<Self>, &gtk::ListItem)| {
            clone!(
                #[weak(rename_to = this)]
                self,
                move |_: &gtk::SignalListItemFactory, item: &glib::Object| {
                    run(&this, item.downcast_ref().expect("the list has list items"));
                }
            )
        };
        factory.connect_setup(on_item(|this, item| {
            // The cards take the focus instead of the row.
            item.set_activatable(false);
            item.set_focusable(false);
            item.set_selectable(false);
            let view = RowView::new();
            item.set_child(Some(&view.root));
            this.row_views.borrow_mut().insert(item.clone(), view);
        }));
        factory.connect_bind(on_item(Self::show_row));
        factory.connect_unbind(on_item(|this, item| {
            if let Some(view) = this.row_views.borrow().get(item) {
                view.clear();
            }
        }));
        factory.connect_teardown(on_item(|this, item| {
            let view = this.row_views.borrow_mut().remove(item);
            item.set_child(gtk::Widget::NONE);
            drop(view);
        }));
        self.list.set_factory(Some(&factory));

        self.scroll.hadjustment().connect_page_size_notify(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.queue_fit_columns()
        ));
        self.list.connect_map(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.queue_fit_columns()
        ));
        self.scroll.vadjustment().connect_value_changed(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                this.stop_preview();
                this.load_thumbnails();
            }
        ));
        self.list.connect_unmap(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.stop_preview()
        ));

        let shortcuts = gtk::ShortcutController::new();
        shortcuts.set_propagation_phase(gtk::PropagationPhase::Capture);
        for (keys, command) in keys::keys() {
            let run = clone!(
                #[weak(rename_to = this)]
                self,
                #[upgrade_or]
                Propagation::Proceed,
                move |_: &gtk::Widget, _: Option<&glib::Variant>| this.key(command)
            );
            shortcuts.add_shortcut(gtk::Shortcut::new(
                gtk::ShortcutTrigger::parse_string(&keys),
                Some(gtk::CallbackAction::new(run)),
            ));
        }
        self.list.add_controller(shortcuts);
        self.grid.connect_tab(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            false,
            move |forward| this.tab(forward)
        ));
        self.grid.menu().connect_closed(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                for card in this.cards() {
                    card.allow_tooltip(true);
                }
                this.focus_selected();
            }
        ));
    }

    pub fn widget(&self) -> &gtk::Stack {
        &self.pages
    }

    pub fn games(&self) -> &GameFilter {
        &self.games
    }

    pub fn connect_action(&self, on_action: impl Fn(ClipAction, PathBuf) + 'static) {
        _ = self.on_action.set(Box::new(on_action));
    }

    pub fn connect_select(&self, on_select: impl Fn(Select) + 'static) {
        _ = self.on_select.set(Box::new(on_select));
    }

    /// Whether the last key press is the repeat of a held key.
    pub fn is_key_repeating(&self) -> bool {
        self.held.repeating()
    }

    /// Makes a clip the one that gets the focus when its page is closed.
    pub fn select_card(&self, path: &Path) {
        self.select(path.into());
    }

    /// Notices which keys are held anywhere in the window.
    pub fn watch_keys(&self, window: &adw::ApplicationWindow) {
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let held = Rc::clone(&self.held);
        keys.connect_key_pressed(move |_, _, code, _| {
            held.press(code);
            Propagation::Proceed
        });
        let held = Rc::clone(&self.held);
        keys.connect_key_released(move |_, _, code, _| held.release(code));
        window.add_controller(keys);
        let held = Rc::clone(&self.held);
        window.connect_is_active_notify(move |_| held.clear());
    }

    /// Follows the session. What it returns is for `show`, once nothing borrows the session: showing
    /// it can move the focus and so run other code.
    pub fn follow(
        &self,
        session: &Session,
        changes: &[Change],
        screenshots_only: bool,
    ) -> Option<Update> {
        for change in changes {
            match change {
                Change::Renamed(old, new) => self.thumbnails.borrow_mut().rename(old, new),
                Change::Contents => {
                    if let Contents::Ready(clips) = session.contents() {
                        self.thumbnails.borrow_mut().keep(clips);
                    }
                }
                Change::Removed(..) | Change::Shown => {}
            }
        }
        if !changes.contains(&Change::Shown) {
            return None;
        }
        let focused = self.has_focus();
        self.favorites.borrow_mut().clone_from(session.favorites());
        self.selection.borrow_mut().clone_from(session.selection());
        let mut shelf = self.shelf.borrow_mut();
        Some(Update {
            splice: shelf.follow(session, changes, focused),
            focused,
            view: view(session),
            message: message(session, screenshots_only),
            games: session.games().to_vec(),
        })
    }

    /// Returns whether the focus was on a card and no card is left to take it.
    pub fn show(self: &Rc<Self>, update: Update) -> bool {
        let lost_focus = update.focused && update.message.is_some();
        self.update(update.splice, update.focused);
        let view = Some(update.view);
        if self.view.borrow().as_ref() != view.as_ref() {
            self.scroll_to_top();
        }
        match &update.message {
            Some(message) => self.show_message(message),
            None => self.pages.set_visible_child(&self.grid),
        }
        let game = view.as_ref().and_then(|(_, _, game)| game.as_deref());
        self.games.show(&update.games, game);
        self.view.replace(view);
        lost_focus
    }

    fn show_message(&self, message: &Message) {
        let loading = message.icon.is_none();
        self.spinner.set_visible(loading);
        self.spinner.set_spinning(loading);
        self.status.set_icon_name(message.icon);
        self.status.set_title(&message.title);
        // The page reads its description as markup.
        let detail = glib::markup_escape_text(&message.detail);
        self.status.set_description(Some(&detail));
        self.pages.set_visible_child(&self.status);
    }

    /// Changes the list's rows. The scroll position and the focus stay where they are.
    fn update(self: &Rc<Self>, splice: Option<Splice>, focused: bool) {
        let Some(splice) = splice else {
            for card in self.cards() {
                self.show_state(&card);
            }
            self.load_thumbnails();
            return;
        };
        self.stop_preview();
        let at_top = self.scroll.vadjustment().value() == 0.0;
        // Taking the focus again scrolls to its card, unless this row is scrolled to after that.
        let seen = self.first_seen();
        let scrolled_away = !self
            .selected_card()
            .is_some_and(|card| self.sees(card.widget()));
        self.changing.set(true);
        let shelf = self.shelf.borrow();
        let added = shelf.rows()[splice.added].iter();
        let added: Vec<_> = added.cloned().map(BoxedAnyObject::new).collect();
        drop(shelf);
        self.rows
            .splice(splice.position as u32, splice.removed as u32, &added);
        self.changing.set(false);
        for card in self.cards() {
            self.show_state(&card);
        }
        if focused {
            self.focus_selected();
        }
        if at_top {
            self.scroll_to_top();
        } else if focused
            && scrolled_away
            && let Some(seen) = seen
        {
            self.keep_in_view(seen);
        }
        self.load_thumbnails();
    }

    /// Scrolls to a clip as soon as the list has given its new rows their places, before it draws
    /// them.
    fn keep_in_view(self: &Rc<Self>, path: PathBuf) {
        let Some(clock) = self.list.frame_clock() else {
            return;
        };
        let handler = Rc::new(Cell::new(None));
        let own_handler = Rc::clone(&handler);
        let this = Rc::downgrade(self);
        handler.set(Some(clock.connect_layout(move |clock| {
            if let Some(handler) = own_handler.take() {
                clock.disconnect(handler);
            }
            let Some(this) = this.upgrade() else {
                return;
            };
            let row = this.shelf.borrow().row(&path);
            if let Some(row) = row {
                // The first cards are in view below their heading.
                let row = if row == 1 { 0 } else { row };
                this.list
                    .scroll_to(row as u32, gtk::ListScrollFlags::NONE, None);
            }
            // The list got the focus if the selected card had no place yet when it was focused.
            glib::idle_add_local_once(move || {
                if this.list.is_focus() {
                    this.focus_if_seen();
                }
            });
        })));
        clock.request_phase(gdk::FrameClockPhase::LAYOUT);
    }

    fn scroll_to_top(&self) {
        if self.rows.n_items() > 0 {
            self.list.scroll_to(0, gtk::ListScrollFlags::NONE, None);
        }
    }

    /// The rows can't change while they are given their size.
    fn queue_fit_columns(self: &Rc<Self>) {
        let this = Rc::downgrade(self);
        glib::idle_add_local_full(glib::Priority::HIGH_IDLE, move || {
            if let Some(this) = this.upgrade() {
                this.fit_columns();
            }
            glib::ControlFlow::Break
        });
    }

    fn fit_columns(self: &Rc<Self>) {
        let width = self.scroll.hadjustment().page_size() - 2.0 * f64::from(GAP);
        let columns = browse::columns(width, CARD_WIDTH.into(), GAP.into());
        // The cards have no places while the list isn't on the screen, as when the window gets narrow.
        if !self.list.is_mapped() || width <= 0.0 || self.shelf.borrow().columns() == columns {
            return;
        }
        // The list itself gets the focus of a card that leaves the view.
        let focused = self.list.is_focus() || self.has_focus();
        let at_top = self.scroll.vadjustment().value() == 0.0;
        let visible = self.visible();
        let selected = self.selected().filter(|path| {
            let position = self.shelf.borrow().position(path);
            focused && position.is_some_and(|position| visible.contains(&position))
        });
        let kept = selected.or_else(|| self.first_seen().filter(|_| !at_top));
        let splice = self.shelf.borrow_mut().set_columns(columns);
        self.update(splice, focused);
        if let Some(path) = kept {
            self.keep_in_view(path);
        }
    }

    fn show_row(self: &Rc<Self>, item: &gtk::ListItem) {
        let row = item.item().and_downcast::<BoxedAnyObject>();
        let row = row.expect("the list's rows are boxed");
        let row = row.borrow::<Row>();
        let views = self.row_views.borrow();
        let view = &views[item];
        let columns = self.shelf.borrow().columns();
        let new_card = || {
            let card = Card::new(clone!(
                #[weak(rename_to = this)]
                self,
                move |path, event| this.card_event(path, event)
            ));
            card.connect_drag(clone!(
                #[weak(rename_to = this)]
                self,
                #[upgrade_or_default]
                move |path| {
                    this.stop_preview();
                    this.selection.borrow().dragged(path)
                }
            ));
            card
        };
        match &*row {
            Row::Heading(label) => view.show(Some(label), columns, new_card),
            Row::Clips(clips) => {
                view.show(None, columns, new_card);
                let places = view.places.borrow();
                for ((_, card), clip) in places.iter().zip(clips) {
                    card.show(clip);
                    self.show_state(card);
                }
            }
        }
    }

    /// Shows what isn't part of a card's row.
    fn show_state(&self, card: &Card) {
        let Some(clip) = card.clip() else {
            return;
        };
        card.show_favorite(browse::is_favorite(&self.favorites.borrow(), &clip.path));
        self.show_marks(card);
        card.show_thumbnail(self.thumbnails.borrow().get(&clip));
    }

    fn show_marks(&self, card: &Card) {
        let selection = self.selection.borrow();
        let picked = card
            .clip()
            .is_some_and(|clip| selection.contains(&clip.path));
        let selected = self
            .shelf
            .borrow()
            .selected()
            .is_some_and(|path| card.shows(path));
        let picking = !selection.is_empty();
        card.show_selected(if picking { picked } else { selected });
        card.show_picked(picked, picking || selected);
    }

    /// The cards in the list that show a clip. A row that had the focus outlives its removal from the
    /// list for a moment, while another row may already show the same clips.
    fn cards(&self) -> Vec<Rc<Card>> {
        let views = self.row_views.borrow();
        let mut cards = Vec::new();
        for view in views.values() {
            let places = view.places.borrow();
            let shown = places
                .iter()
                .filter(|(_, card)| card.widget().root().is_some() && card.clip().is_some());
            cards.extend(shown.map(|(_, card)| Rc::clone(card)));
        }
        cards
    }

    fn card(&self, path: &Path) -> Option<Rc<Card>> {
        self.cards().into_iter().find(|card| card.shows(path))
    }

    fn selected(&self) -> Option<PathBuf> {
        self.shelf.borrow().selected().map(Path::to_owned)
    }

    fn selected_card(&self) -> Option<Rc<Card>> {
        self.card(&self.selected()?)
    }

    fn select(&self, path: PathBuf) {
        let cards = [self.selected_card(), self.card(&path)];
        self.shelf.borrow_mut().select(path);
        for card in cards.into_iter().flatten() {
            self.show_marks(&card);
        }
    }

    /// Whether a card, or its favorite button, has the keyboard focus.
    fn has_focus(&self) -> bool {
        let focus = self.list.root().and_then(|root| root.focus());
        focus.is_some_and(|focus| focus.is_ancestor(&self.list))
    }

    /// Gives the selected card, if it is shown, the keyboard focus.
    pub fn focus_selected(&self) {
        if let Some(path) = self.selected() {
            self.focus(&path);
        }
    }

    /// Gives the selected card the keyboard focus if that needs no scrolling.
    pub fn focus_if_seen(&self) {
        if let Some(card) = self.selected_card()
            && self.sees(card.widget())
        {
            card.grab_focus();
        }
    }

    fn focus(&self, path: &Path) -> bool {
        let Some(row) = self.shelf.borrow().row(path) else {
            return false;
        };
        if self.card(path).is_none() {
            // Makes the row's cards at once, but may give the focus to any of them.
            self.changing.set(true);
            self.list
                .scroll_to(row as u32, gtk::ListScrollFlags::FOCUS, None);
            self.changing.set(false);
        }
        self.card(path).is_some_and(|card| card.grab_focus())
    }

    /// Where a widget is on the visible part of the list, from its top. The list leaves rows that
    /// are out of view where they last were, but unmapped.
    fn extent(&self, widget: &gtk::Widget) -> Option<Range<f32>> {
        if !widget.is_mapped() {
            return None;
        }
        let bounds = widget.compute_bounds(&self.scroll)?;
        Some(bounds.y()..bounds.y() + bounds.height())
    }

    /// Whether a widget is fully visible.
    fn sees(&self, widget: &gtk::Widget) -> bool {
        let height = self.scroll.height() as f32;
        self.extent(widget)
            .is_some_and(|extent| extent.start >= 0.0 && extent.end <= height)
    }

    /// The first clip in the first fully visible row.
    fn first_seen(&self) -> Option<PathBuf> {
        let cards = self.cards().into_iter();
        let seen = cards.filter(|card| self.sees(card.widget()));
        let positions = seen.filter_map(|card| {
            let path = card.clip()?.path;
            Some((self.shelf.borrow().position(&path)?, path))
        });
        positions.min().map(|(_, path)| path)
    }

    /// The positions of the clips that are at least partly visible, or were before the list had to
    /// place its rows again.
    fn visible(&self) -> Range<usize> {
        let height = self.scroll.height() as f32;
        let shelf = self.shelf.borrow();
        let mut visible = None::<Range<usize>>;
        for card in self.cards() {
            let extent = self.extent(card.widget());
            if !extent.is_some_and(|extent| extent.end > 0.0 && extent.start < height) {
                continue;
            }
            if let Some(index) = card.clip().and_then(|clip| shelf.position(&clip.path)) {
                let range = visible.get_or_insert(index..index + 1);
                *range = range.start.min(index)..range.end.max(index + 1);
            }
        }
        if let Some(visible) = visible {
            self.visible.replace(visible);
        }
        self.visible.borrow().clone()
    }

    /// Loads the missing thumbnails one after the other.
    fn load_thumbnails(self: &Rc<Self>) {
        if self.loading.get() {
            return;
        }
        let visible = self.visible();
        let shelf = self.shelf.borrow();
        let clips: Vec<_> = shelf.clips().collect();
        let mut wanted = shelf::load_order(clips.len(), visible).map(|index| clips[index]);
        let Some(clip) = self.thumbnails.borrow().next(&mut wanted).cloned() else {
            return;
        };
        self.loading.set(true);
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let file = clip.clone();
            let loaded = gio::spawn_blocking(move || {
                let mut loaded = thumbnail::load(&file, thumbnail::WIDTH);
                if let Some(frame) = &mut loaded.frame {
                    premultiply(&mut frame.bgra);
                }
                loaded
            });
            // A decoder that panics on a file is like one that can't read it.
            let loaded = loaded.await.unwrap_or(thumbnail::Thumbnail {
                frame: None,
                duration: None,
            });
            if let Some(this) = this.upgrade() {
                this.loading.set(false);
                let image = loaded.frame.map(|frame| {
                    let (width, height) = (frame.width, frame.height);
                    gdk::MemoryTexture::new(
                        width as i32,
                        height as i32,
                        gdk::MemoryFormat::B8g8r8a8Premultiplied,
                        &glib::Bytes::from_owned(frame.bgra),
                        width as usize * 4,
                    )
                    .upcast()
                });
                this.store_thumbnail(&clip, image, loaded.duration);
                this.load_thumbnails();
            }
        });
    }

    fn store_thumbnail(&self, clip: &Clip, image: Option<gdk::Texture>, duration: Option<f64>) {
        let count = self.thumbnails.borrow().count();
        let visible = self.visible();
        let shelf = self.shelf.borrow();
        let clips: Vec<_> = shelf.clips().collect();
        let wanted = shelf::load_order(clips.len(), visible).map(|index| clips[index]);
        shelf::store(
            &mut self.thumbnails.borrow_mut(),
            wanted,
            clip,
            image,
            duration,
        );
        let thumbnails = self.thumbnails.borrow();
        let forgotten = thumbnails.count() <= count;
        for card in self.cards() {
            if forgotten || card.shows(&clip.path) {
                card.show_thumbnail(card.clip().and_then(|clip| thumbnails.get(&clip)));
            }
        }
    }

    /// Plays a clip on its card once the pointer has rested on it.
    fn hover(self: &Rc<Self>, path: PathBuf) {
        if self.hover.borrow().is_over(&path) {
            return;
        }
        self.stop_preview();
        let clip = self.card(&path).and_then(|card| card.clip());
        let is_video = clip.is_some_and(|clip| !clip.screenshot());
        if !is_video || !self.list.settings().is_gtk_enable_animations() {
            return;
        }
        let Some(number) = self.hover.borrow_mut().enter(path) else {
            return;
        };
        glib::timeout_add_local_once(
            HOVER_DELAY,
            clone!(
                #[weak(rename_to = this)]
                self,
                move || {
                    this.hover.borrow_mut().rested(number);
                    this.start_preview();
                }
            ),
        );
    }

    fn start_preview(self: &Rc<Self>) {
        let hover = self.hover.borrow();
        let Some((path, number)) = hover.playing() else {
            return;
        };
        let last = self.preview.borrow().as_ref().map(|preview| preview.number);
        if last == Some(number) {
            return;
        }
        let Some(clip) = self.card(path).and_then(|card| card.clip()) else {
            return;
        };
        let thumbnails = self.thumbnails.borrow();
        let duration = thumbnails
            .get(&clip)
            .and_then(|thumbnail| thumbnail.duration);
        let (sender, frames) = async_channel::unbounded();
        let ready = move |number| sender.try_send(number).is_ok();
        let preview = Preview::start(number, clip.path, duration.unwrap_or_default(), ready);
        self.preview.replace(Some(preview));
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            while let Ok(number) = frames.recv().await {
                let Some(this) = this.upgrade() else {
                    return;
                };
                this.show_preview(number);
            }
        });
    }

    fn show_preview(&self, number: u32) {
        let mut preview = self.preview.borrow_mut();
        let Some(preview) = preview.as_mut().filter(|preview| preview.number == number) else {
            return;
        };
        preview.show(number);
        let card = self.hover.borrow().over().and_then(|path| self.card(path));
        if let Some(card) = card
            && let Some((image, progress)) = &preview.shown
        {
            card.show_playing(Some((texture(image, false), *progress)));
        }
    }

    fn stop_preview(&self) {
        self.hover.borrow_mut().stop();
        if self.preview.take().is_some() {
            for card in self.cards() {
                card.show_playing(None);
            }
        }
    }

    fn card_event(self: &Rc<Self>, path: PathBuf, event: card::Event) {
        match event {
            card::Event::Focused if self.changing.get() => {}
            card::Event::Focused => self.select(path),
            card::Event::Click => self.clear_selection(),
            card::Event::Pick { range: true } => {
                self.change_selection(Select::Extend(path, self.selected()));
            }
            card::Event::Pick { range: false } => {
                self.change_selection(Select::Toggle(path, self.selected()));
            }
            card::Event::Check { range } => {
                self.change_selection(if range {
                    Select::Extend(path.clone(), self.selected())
                } else {
                    Select::Toggle(path.clone(), None)
                });
                self.focus(&path);
            }
            card::Event::Hover => self.hover(path),
            card::Event::Leave => {
                if self.hover.borrow().is_over(&path) {
                    self.stop_preview();
                }
            }
            card::Event::Open => self.act(ClipAction::Open, path),
            card::Event::Favorite => self.act(ClipAction::Favorite, path),
            card::Event::Menu(x, y) => {
                self.focus(&path);
                self.open_menu(&path, Some((x, y)));
            }
        }
    }

    fn act(&self, action: ClipAction, path: PathBuf) {
        if let Some(on_action) = self.on_action.get() {
            on_action(action, path);
        }
    }

    fn change_selection(&self, change: Select) {
        if let Some(on_select) = self.on_select.get() {
            on_select(change);
        }
    }

    fn clear_selection(&self) {
        if !self.selection.borrow().is_empty() {
            self.change_selection(Select::Clear);
        }
    }

    /// The menu of a clip, or of the whole selection if the clip is in it.
    fn menu(&self, path: &Path) -> gio::Menu {
        if !self.selection.borrow().contains(path) {
            self.clear_selection();
        }
        let selection = self.selection.borrow();
        if selection.len() < 2 {
            return card::menu(path);
        }
        let shelf = self.shelf.borrow();
        let favorites = self.favorites.borrow();
        let mut selected = shelf.clips().filter(|clip| selection.contains(&clip.path));
        card::selection_menu(selected.all(|clip| browse::is_favorite(&favorites, &clip.path)))
    }

    /// Opens a clip's menu at a point of its card, or in the middle of the card.
    fn open_menu(&self, path: &Path, at: Option<(f64, f64)>) {
        let Some(card) = self.card(path) else {
            return;
        };
        let widget = card.widget();
        let (x, y) = at.unwrap_or_else(|| {
            let (width, height) = (widget.width(), widget.height());
            (f64::from(width) / 2.0, f64::from(height) / 2.0)
        });
        let point = graphene::Point::new(x as f32, y as f32);
        let Some(point) = widget.compute_point(&self.grid, &point) else {
            return;
        };
        self.stop_preview();
        // It would cover the menu.
        card.allow_tooltip(false);
        let menu = self.grid.menu();
        menu.set_menu_model(Some(&self.menu(path)));
        menu.set_pointing_to(Some(&gdk::Rectangle::new(
            point.x() as i32,
            point.y() as i32,
            1,
            1,
        )));
        menu.popup();
    }

    /// Does what a key pressed within the list stands for.
    fn key(self: &Rc<Self>, command: Command) -> Propagation {
        if !command.repeats() && self.held.repeating() {
            return Propagation::Stop;
        }
        if let Some(motion) = command.motion() {
            self.move_focus(command, motion);
            return Propagation::Stop;
        }
        let selecting = !self.selection.borrow().is_empty();
        match command {
            Command::SelectAll => {
                self.change_selection(Select::All);
                return Propagation::Stop;
            }
            Command::ClearSelection if selecting => {
                self.change_selection(Select::Clear);
                return Propagation::Stop;
            }
            Command::ClearSelection => return Propagation::Proceed,
            Command::Act(ClipAction::Delete) if selecting => {
                let action = format!("win.{}", card::DELETE_SELECTION);
                // It is turned off while the last one is being done.
                _ = self.list.activate_action(&action, None);
                return Propagation::Stop;
            }
            _ => {}
        }
        let Some(card) = self.selected_card() else {
            return Propagation::Proceed;
        };
        let Some(path) = card.clip().map(|clip| clip.path) else {
            return Propagation::Proceed;
        };
        match command {
            // Enter and Space press the favorite button.
            Command::Act(ClipAction::Open) if card.on_favorite() => return Propagation::Proceed,
            Command::Act(action) => self.act(action, path),
            Command::Menu => self.open_menu(&path, None),
            Command::ToggleSelected => self.change_selection(Select::Toggle(path, None)),
            _ => {}
        }
        Propagation::Stop
    }

    fn move_focus(&self, command: Command, motion: Motion) {
        let shelf = self.shelf.borrow();
        let height = self
            .selected_card()
            .map_or(0, |card| card.widget().height())
            + GAP;
        let page = (self.scroll.height() / height).max(1) as usize;
        let first = self.visible().start;
        let target = shelf.target(motion, page, first);
        let Some(path) = target.map(Path::to_owned) else {
            return;
        };
        let row = shelf.row(&path);
        let first = shelf.clips().nth(first);
        let up = row <= first.and_then(|clip| shelf.row(&clip.path));
        let heading = row.and_then(|row| row.checked_sub(1)).filter(|_| up);
        let heading = heading.filter(|row| matches!(shelf.rows()[*row], Row::Heading(_)));
        drop(shelf);
        match command {
            Command::Extend(_) => {
                self.change_selection(Select::Extend(path.clone(), self.selected()));
            }
            Command::Move(_) => self.clear_selection(),
            _ => {}
        }
        self.focus(&path);
        // Shows the day along with its first row. It is in view already on the way down, where
        // scrolling to it would undo scrolling to the row.
        if let Some(heading) = heading {
            self.list
                .scroll_to(heading as u32, gtk::ListScrollFlags::NONE, None);
        }
    }

    /// The Tab key goes to the selected card, then to its favorite button and then on.
    fn tab(&self, forward: bool) -> bool {
        if self.has_focus() {
            return self.selected_card().is_some_and(|card| card.tab(forward));
        }
        let selected = self.selected();
        if selected.is_some_and(|path| self.focus(&path)) {
            return true;
        }
        let first = self.visible().start;
        let path = self
            .shelf
            .borrow()
            .clips()
            .nth(first)
            .map(|clip| clip.path.clone());
        path.is_some_and(|path| self.focus(&path))
    }
}

/// Multiplies colors by their opacity, as GTK draws them.
fn premultiply(bgra: &mut [u8]) {
    for pixel in bgra.as_chunks_mut::<4>().0 {
        let alpha = u16::from(pixel[3]);
        for color in &mut pixel[..3] {
            *color = ((u16::from(*color) * alpha + 127) / 255) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::time::SystemTime;

    use library::browse::{Filter, Library as Contents};
    use library::clips::Clip;
    use library::session::{Event, Work};
    use protocol::Config;

    use super::*;

    fn session(contents: Contents) -> Session {
        let mut session = Session::default();
        let config = Config {
            clips_dir: "/clips".into(),
            hotkey: "Alt+F10".into(),
            replay_seconds: 30,
            voice_clip: false,
            ..Config::default()
        };
        let work = session.handle(Event::ConfigRead(Ok(Box::new(config))));
        let scan = work.into_iter().find_map(|work| match work {
            Work::Scan(scan) => Some(scan),
            _ => None,
        });
        session.handle(Event::Scanned(scan.unwrap(), contents, HashSet::new()));
        session
    }

    fn text(session: &Session, screenshots_only: bool) -> (String, String) {
        let message = message(session, screenshots_only).unwrap();
        (message.title, message.detail)
    }

    #[test]
    fn a_page_without_clips_says_why() {
        let loading = message(&Session::default(), false).unwrap();
        assert_eq!(
            (loading.icon, loading.title.as_str()),
            (None, "Loading Library…")
        );

        assert_eq!(
            text(&session(Contents::MissingFolder), false),
            (
                "Clips Folder Not Found".into(),
                "The folder /clips doesn't exist.".into()
            )
        );
        assert_eq!(
            text(&session(Contents::Failed("denied".into())), false),
            ("Can't Read the Clips Folder".into(), "denied".into())
        );
        let empty = session(Contents::Ready(Vec::new()));
        assert_eq!(
            text(&empty, false),
            (
                "No Clips Yet".into(),
                "Press Alt+F10 while you play to save the last 30 seconds.".into()
            )
        );
        assert_eq!(text(&empty, true).0, "No Screenshots Yet");
    }

    #[test]
    fn a_page_names_a_search_without_results() {
        let mut session = session(Contents::Ready(vec![Clip {
            path: "/clips/Match.mp4".into(),
            name: "Match.mp4".into(),
            modified: SystemTime::UNIX_EPOCH,
            size: 1,
        }]));
        assert_eq!(message(&session, false), None);
        session.show(&Filter::All, "a < b");
        assert_eq!(
            text(&session, false),
            ("No Results Found".into(), "Nothing matches “a < b”.".into())
        );
        session.show(&Filter::Favorites, " ");
        assert_eq!(
            text(&session, false),
            ("Nothing Here Yet".into(), String::new())
        );
    }

    #[test]
    fn a_page_without_results_names_the_chosen_game() {
        let name = "Elden Ring_2026-12-27_20-30-00.mp4";
        let mut session = session(Contents::Ready(vec![Clip {
            path: Path::new("/clips").join(name),
            name: name.into(),
            modified: SystemTime::UNIX_EPOCH,
            size: 1,
        }]));
        session.show_game(Some("Elden Ring".into()));
        session.show(&Filter::All, "minecraft");
        assert_eq!(
            text(&session, false).1,
            "Nothing from Elden Ring matches “minecraft”."
        );
        session.show(&Filter::Favorites, "");
        assert_eq!(
            text(&session, false).1,
            "There is nothing from Elden Ring here."
        );
        session.show(&Filter::Screenshots, "minecraft");
        assert_eq!(text(&session, false).1, "Nothing matches “minecraft”.");
    }
}
