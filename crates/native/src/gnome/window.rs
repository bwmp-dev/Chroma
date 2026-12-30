use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;
use std::{io, panic, thread};

use adw::prelude::*;
use gtk::glib::{self, Propagation, clone};
use gtk::{accessible, gdk, gio};
use library::batch::{Batch, Removal};
use library::browse::{Filter, Library as Contents};
use library::platform::capture_picker;
use library::recorder::{self, RecorderState, query_status};
use library::session::{self, Change, ClipAction, Event, Session, Work};
use media::player::Player;
use protocol::{SourceChoice, WindowTarget};

use super::card::{
    DELETE_SELECTION, FAVORITE_SELECTION, JOIN_SELECTION, MOVE_SELECTION, favorite_label,
    menu_actions,
};
use super::details::{BACK, DetailsPage};
use super::dialogs::{self, RenameDialog};
use super::icons;
use super::library::{LibraryPage, Select};
use super::notices::{Errors, Key};
use super::recorder::{CommandButtons, Commands, Recorder, capture_label};
use super::settings::SettingsPage;
use super::source::{self, ASK, OTHER, PICK, Source, SourceMenu};
use super::uploads::UploadsPage;
use super::{APP_ID, APP_NAME, REPOSITORY};
use crate::shared::details::{Delivery, Details, Event as ClipEvent};
use crate::shared::mixer::Mix;
use crate::shared::settings::{Event as SettingsEvent, Settings};
use crate::shared::uploads::{self, Event as UploadsEvent, Uploads};

mod details;
mod settings;
use self::details::Leaving;

const STATUS_INTERVAL: Duration = Duration::from_secs(1);
const NARROW_WIDTH: f64 = 600.0;
const SELECT_ALL: &str = "select-all";
const CLEAR_SELECTION: &str = "clear-selection";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Page {
    #[default]
    Library,
    Clips,
    Screenshots,
    Favorites,
    Uploads,
    Settings,
}

impl Page {
    /// In the order of the sidebar.
    const ALL: [Self; 6] = [
        Self::Library,
        Self::Clips,
        Self::Screenshots,
        Self::Favorites,
        Self::Uploads,
        Self::Settings,
    ];

    fn title(self) -> &'static str {
        match self {
            Self::Library => "Library",
            Self::Clips => "Clips",
            Self::Screenshots => "Screenshots",
            Self::Favorites => "Favorites",
            Self::Uploads => "Uploads",
            Self::Settings => "Settings",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::Library => "view-grid-symbolic",
            Self::Clips => "video-x-generic-symbolic",
            Self::Screenshots => "image-x-generic-symbolic",
            Self::Favorites => "starred-symbolic",
            Self::Uploads => "send-to-symbolic",
            Self::Settings => "emblem-system-symbolic",
        }
    }

    /// The clips it shows. `None` for the uploads and settings.
    fn filter(self) -> Option<Filter> {
        Some(match self {
            Self::Library => Filter::All,
            Self::Clips => Filter::Clips,
            Self::Screenshots => Filter::Screenshots,
            Self::Favorites => Filter::Favorites,
            Self::Uploads | Self::Settings => return None,
        })
    }
}

#[derive(Default)]
struct Navigation {
    page: Page,
    /// The last page that shows clips.
    library: Page,
}

impl Navigation {
    /// Returns whether the page changed.
    fn open(&mut self, page: Page) -> bool {
        if page.filter().is_some() {
            self.library = page;
        }
        std::mem::replace(&mut self.page, page) != page
    }

    /// The page the settings shortcut opens.
    fn toggled_settings(&self) -> Page {
        if self.page == Page::Settings {
            self.library
        } else {
            Page::Settings
        }
    }
}

#[derive(Default)]
struct State {
    navigation: Navigation,
    session: Session,
    /// Covers the library while a clip is open.
    details: Details,
    recorder: Recorder,
    uploads: Uploads,
    settings: Settings,
    errors: Errors,
    source: Source,
    /// As last shown.
    commands: Commands,
    sources: Option<SourceMenu>,
}

impl State {
    /// Whether the recorder only takes screenshots, according to itself or else to the config.
    fn screenshots_only(&self) -> bool {
        match self.recorder.replay() {
            Some(replay) => !replay,
            None => {
                let config = self.session.config();
                config.is_some_and(|config| config.screenshots_only)
            }
        }
    }

    fn commands(&self) -> Commands {
        if self.navigation.page.filter().is_none() || self.details.path().is_some() {
            return Commands::default();
        }
        self.recorder.commands()
    }

    fn sources(&self) -> Option<SourceMenu> {
        self.commands().save?;
        let current = self.recorder.choice()?;
        if capture_picker() {
            return Some(SourceMenu::asking());
        }
        let games = self
            .session
            .config()
            .map_or(&[][..], |config| &config.games);
        Some(SourceMenu::new(&self.source, current, games))
    }
}

/// The bar for the selected clips. It is at the bottom, so that the clips stay where they are.
struct SelectionBar {
    bar: gtk::ActionBar,
    label: gtk::Label,
    favorite: gtk::Button,
    join: gtk::Button,
}

impl SelectionBar {
    fn new() -> Self {
        let bar = gtk::ActionBar::builder().revealed(false).build();
        let button = |icon: &str, label: &str, action: &str| {
            let button = gtk::Button::builder()
                .icon_name(icon)
                .tooltip_text(label)
                .action_name(format!("win.{action}"))
                // The card keeps the focus, also when the bar goes away.
                .focus_on_click(false)
                .build();
            button.update_property(&[accessible::Property::Label(label)]);
            button
        };
        let label = gtk::Label::builder()
            .accessible_role(gtk::AccessibleRole::Status)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        bar.pack_start(&button(
            "window-close-symbolic",
            "Clear Selection",
            CLEAR_SELECTION,
        ));
        bar.pack_start(&label);
        let favorite = button("star-new-symbolic", "", FAVORITE_SELECTION);
        bar.pack_end(&button(
            "user-trash-symbolic",
            "Move to Trash",
            DELETE_SELECTION,
        ));
        bar.pack_end(&button(
            "folder-symbolic",
            "Move to Folder…",
            MOVE_SELECTION,
        ));
        let join = button("", "Join into One Clip", JOIN_SELECTION);
        join.set_child(Some(&icons::merge()));
        bar.pack_end(&join);
        bar.pack_end(&favorite);
        bar.pack_end(&button(
            "edit-select-all-symbolic",
            "Select All",
            SELECT_ALL,
        ));
        let escape = gtk::ShortcutController::new();
        escape.add_shortcut(gtk::Shortcut::new(
            gtk::ShortcutTrigger::parse_string("Escape"),
            Some(gtk::NamedAction::new(&format!("win.{CLEAR_SELECTION}"))),
        ));
        bar.add_controller(escape);
        Self {
            bar,
            label,
            favorite,
            join,
        }
    }
}

pub struct Window {
    window: adw::ApplicationWindow,
    split: adw::NavigationSplitView,
    sidebar: gtk::ListBox,
    main_menu: gtk::MenuButton,
    search_bar: gtk::SearchBar,
    search_entry: gtk::SearchEntry,
    content: adw::NavigationPage,
    title: adw::WindowTitle,
    toolbar: adw::ToolbarView,
    header: adw::HeaderBar,
    /// Has the game filter in a narrow window, where the header has no room for it.
    game_bar: gtk::Box,
    banners: gtk::Box,
    /// Those shown so far, in the order they are stacked in.
    banner: RefCell<BTreeMap<Key, adw::Banner>>,
    toasts: adw::ToastOverlay,
    pages: gtk::Stack,
    library: Rc<LibraryPage>,
    selection: SelectionBar,
    details: DetailsPage,
    /// With the mix it plays, which has to outlive it.
    player: RefCell<Option<(Player, Option<Mix>)>>,
    /// What the player and other threads report about the open clip.
    player_events: (
        async_channel::Sender<Delivery>,
        async_channel::Receiver<Delivery>,
    ),
    leaving: RefCell<Option<Leaving>>,
    back: gtk::Button,
    choosing_folder: Cell<bool>,
    uploads: UploadsPage,
    settings: SettingsPage,
    header_commands: CommandButtons,
    /// Takes the place of `header_commands` in a narrow window.
    bottom_commands: CommandButtons,
    captures: gio::Menu,
    sources: gio::Menu,
    pick_source: gio::SimpleAction,
    save_clip: gio::SimpleAction,
    /// Whether a dialog is about to be shown.
    opening_dialog: Cell<bool>,
    /// The last one, which may be closed.
    rename_dialog: RefCell<Option<Rc<RenameDialog>>>,
    state: RefCell<State>,
}

impl Window {
    pub fn new(app: &adw::Application) -> Rc<Self> {
        let search_entry = gtk::SearchEntry::builder()
            .placeholder_text("Search clips and screenshots")
            .hexpand(true)
            .build();
        search_entry
            .update_property(&[accessible::Property::Label("Search clips and screenshots")]);
        let search_bar = gtk::SearchBar::builder().child(&search_entry).build();
        search_bar.connect_entry(&search_entry);
        let search_button = gtk::ToggleButton::builder()
            .icon_name("system-search-symbolic")
            .tooltip_text("Search")
            .build();
        search_button
            .bind_property("active", &search_bar, "search-mode-enabled")
            .bidirectional()
            .build();

        let sidebar = sidebar();
        let sidebar_header = adw::HeaderBar::new();
        sidebar_header.pack_start(&search_button);
        let main_menu = main_menu();
        sidebar_header.pack_end(&main_menu);
        let sidebar_view = adw::ToolbarView::new();
        sidebar_view.add_top_bar(&sidebar_header);
        sidebar_view.add_top_bar(&search_bar);
        sidebar_view.set_content(Some(
            &gtk::ScrolledWindow::builder()
                .hscrollbar_policy(gtk::PolicyType::Never)
                .child(&sidebar)
                .build(),
        ));

        let captures = gio::Menu::new();
        let sources = gio::Menu::new();
        let header_commands = CommandButtons::new(&captures, &sources);
        let mut bottom_commands = CommandButtons::new(&captures, &sources);
        bottom_commands.fill_row();

        let library = LibraryPage::new();
        let title = adw::WindowTitle::new("", "");
        let header = adw::HeaderBar::builder().title_widget(&title).build();
        let back = gtk::Button::builder()
            .icon_name("go-previous-symbolic")
            .tooltip_text("Back")
            .action_name(format!("win.{BACK}"))
            .visible(false)
            .build();
        header.pack_start(&back);
        header.pack_start(&header_commands.start);
        header.pack_start(&header_commands.save);
        header.pack_start(&header_commands.source.button);
        header.pack_end(&header_commands.screenshot);
        let details = DetailsPage::new();
        header.pack_end(details.commands());
        let game_bar = gtk::Box::builder().css_classes(["toolbar"]).build();
        let bottom_bar = gtk::Box::builder().css_classes(["toolbar"]).build();
        bottom_bar.append(&bottom_commands.start);
        bottom_bar.append(&bottom_commands.save);
        bottom_bar.append(&bottom_commands.source.button);
        bottom_bar.append(&bottom_commands.screenshot);

        let uploads = UploadsPage::new();
        let settings = SettingsPage::new();
        let pages = gtk::Stack::new();
        pages.add_child(library.widget());
        pages.add_child(uploads.widget());
        pages.add_child(settings.widget());
        pages.add_child(details.widget());
        let toasts = adw::ToastOverlay::new();
        let selection = SelectionBar::new();
        let page_and_bar = gtk::Box::new(gtk::Orientation::Vertical, 0);
        pages.set_vexpand(true);
        page_and_bar.append(&pages);
        page_and_bar.append(&selection.bar);
        toasts.set_child(Some(&page_and_bar));
        let banners = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let toolbar = adw::ToolbarView::builder()
            .content(&toasts)
            .reveal_bottom_bars(false)
            .build();
        toolbar.add_top_bar(&header);
        toolbar.add_top_bar(&game_bar);
        toolbar.add_top_bar(&banners);
        toolbar.add_bottom_bar(&bottom_bar);

        let content = adw::NavigationPage::new(&toolbar, Page::default().title());
        let split = adw::NavigationSplitView::builder()
            .sidebar(&adw::NavigationPage::new(&sidebar_view, APP_NAME))
            .content(&content)
            .show_content(true)
            .build();
        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title(APP_NAME)
            .default_width(1100)
            .default_height(720)
            .width_request(360)
            .height_request(400)
            .content(&split)
            .build();
        window.set_help_overlay(Some(&shortcuts()));
        let narrow = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
            adw::BreakpointConditionLengthType::MaxWidth,
            NARROW_WIDTH,
            adw::LengthUnit::Sp,
        ));
        narrow.add_setter(&split, "collapsed", Some(&true.to_value()));
        window.add_breakpoint(narrow);

        let this = Rc::new(Self {
            window,
            split,
            sidebar,
            main_menu,
            search_bar,
            search_entry,
            content,
            title,
            toolbar,
            header,
            game_bar,
            banners,
            banner: RefCell::default(),
            toasts,
            pages,
            library,
            selection,
            details,
            player: RefCell::default(),
            player_events: async_channel::unbounded(),
            leaving: RefCell::default(),
            back,
            choosing_folder: Cell::new(false),
            uploads,
            settings,
            header_commands,
            bottom_commands,
            captures,
            sources,
            pick_source: gio::SimpleAction::new_stateful(
                PICK,
                Some(glib::VariantTy::UINT32),
                &OTHER.to_variant(),
            ),
            save_clip: gio::SimpleAction::new("save-clip", None),
            opening_dialog: Cell::new(false),
            rename_dialog: RefCell::default(),
            state: RefCell::default(),
        });
        this.connect();
        this.connect_details();
        this.place_game_filter();
        this.show_page();
        this.show_library(&[Change::Shown]);
        this.connect_uploads();
        this.connect_settings();
        this.query_status();
        this.library_event(Event::Tick);
        glib::timeout_add_local_once(
            session::CONFIG_TIMEOUT,
            clone!(
                #[weak]
                this,
                move || this.library_event(Event::ConfigLate)
            ),
        );
        this
    }

    pub fn present(&self) {
        self.window.present();
    }

    pub fn show_toast(&self, text: &str) {
        let toast = adw::Toast::builder().title(text).use_markup(false);
        self.toasts.add_toast(toast.build());
    }

    /// Shows an error until it is dismissed or `finish` gets a success for the same key.
    pub fn show_error(self: &Rc<Self>, key: Key, text: &str) {
        self.finish(key, None, Err(text.into()));
    }

    /// Shows an action's error, or the text it succeeded with.
    pub fn finish(
        self: &Rc<Self>,
        key: Key,
        clip: Option<&Path>,
        result: Result<Option<String>, String>,
    ) {
        let toast = self.state.borrow_mut().errors.finish(key, clip, result);
        if let Some(text) = toast {
            self.show_toast(&text);
        }
        self.show_banner(key);
    }

    fn connect(self: &Rc<Self>) {
        self.sidebar.connect_row_selected(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, row| {
                let open = this.state.borrow().navigation.page;
                // The row of the open page is also selected again after the user stays on it.
                if let Some(page) = row.map(page_of).filter(|page| *page != open) {
                    this.navigate(page);
                }
            }
        ));
        // A narrow window has no selected row, and opens the page over the sidebar.
        self.sidebar.connect_row_activated(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, row| {
                this.navigate(page_of(row));
                this.split.set_show_content(true);
            }
        ));
        self.split.connect_collapsed_notify(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                this.show_selected_row();
                this.show_title();
                this.show_commands();
                this.place_game_filter();
                this.show_game_filter();
                this.details.set_narrow(this.split.is_collapsed());
                this.settings.set_narrow(this.split.is_collapsed());
                this.show_settings();
                this.show_details();
                // The content loses the focus as it moves beside the sidebar.
                if !this.split.is_collapsed() && this.split.shows_content() {
                    glib::idle_add_local_once(move || {
                        if !this.has_dialog() {
                            if this.has_details() {
                                this.focus_details();
                            } else {
                                this.library.focus_if_seen();
                            }
                        }
                    });
                }
            }
        ));
        self.search_bar.connect_search_mode_enabled_notify(clone!(
            #[weak(rename_to = this)]
            self,
            move |bar| {
                if bar.is_search_mode() {
                    let page = this.state.borrow().navigation.library;
                    this.navigate(page);
                }
            }
        ));
        // `search-changed` comes later, when the settings may have been opened.
        self.search_entry.connect_changed(clone!(
            #[weak(rename_to = this)]
            self,
            move |entry| {
                if !entry.text().is_empty() {
                    let page = this.state.borrow().navigation.library;
                    this.navigate(page);
                }
            }
        ));
        self.search_entry.connect_search_changed(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                this.filter_library();
                this.show_title();
            }
        ));
        self.search_entry.connect_activate(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.split.set_show_content(true)
        ));
        self.save_clip.connect_activate(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, _| this.save_clip()
        ));
        self.window.connect_close_request(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            Propagation::Proceed,
            move |_| {
                if this.loss(true).is_none() {
                    return Propagation::Proceed;
                }
                this.leave(true, |this| this.window.close());
                Propagation::Stop
            }
        ));
        self.window.add_action(&self.save_clip);
        self.pick_source.connect_activate(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, index| {
                let index = index.and_then(|index| index.get::<u32>());
                let state = this.state.borrow();
                let choice = index.zip(state.sources.as_ref());
                let choice = choice
                    .and_then(|(index, sources)| sources.choice(index))
                    .cloned();
                drop(state);
                if let Some(choice) = choice {
                    this.choose_source(choice);
                }
            }
        ));
        self.window.add_action(&self.pick_source);
        self.add_action(ASK, None, |this, _| {
            this.choose_source(SourceChoice::Monitor)
        });
        for commands in [&self.header_commands, &self.bottom_commands] {
            commands.source.button.connect_active_notify(clone!(
                #[weak(rename_to = this)]
                self,
                move |button| {
                    this.state.borrow_mut().source.hold(button.is_active());
                    // Choosing an item closes the menu before its action runs.
                    glib::idle_add_local_once(move || this.show_commands());
                }
            ));
        }
        self.add_action("start-recorder", None, |this, _| this.start_recorder());
        self.add_action(
            "screenshot",
            Some(glib::VariantTy::UINT32),
            |this, index| {
                let index = index.and_then(|index| index.get::<u32>());
                this.take_screenshot(index.expect("the menu names a capture"));
            },
        );
        self.add_action("search", None, |this, _| this.search());
        self.add_action("main-menu", None, |this, _| this.open_main_menu());
        self.add_action("settings", None, |this, _| this.toggle_settings());
        self.add_action("about", None, |this, _| this.show_dialog(&about()));

        self.library.watch_keys(&self.window);
        self.library.connect_action(clone!(
            #[weak(rename_to = this)]
            self,
            move |action, path| this.act(action, path)
        ));
        self.library.connect_select(clone!(
            #[weak(rename_to = this)]
            self,
            move |change| this.select(change)
        ));
        self.add_action(SELECT_ALL, None, |this, _| this.select(Select::All));
        self.add_action(CLEAR_SELECTION, None, |this, _| {
            this.select(Select::Clear);
            this.library.focus_selected();
        });
        self.add_action(FAVORITE_SELECTION, None, |this, _| {
            this.favorite_selection()
        });
        self.add_action(MOVE_SELECTION, None, |this, _| this.move_selection());
        self.add_action(JOIN_SELECTION, None, |this, _| {
            let clips = this.state.borrow().session.selected_clips();
            this.library_event(Event::Batch(Batch::Join, clips));
        });
        self.add_action(DELETE_SELECTION, None, |this, _| this.delete_selection());
        for (action, name) in menu_actions() {
            let path = PathBuf::static_variant_type();
            self.add_action(&name, Some(&path), move |this, path| {
                let path = path.and_then(|path| path.get::<PathBuf>());
                this.act(action, path.expect("the menu names a clip"));
            });
        }
        self.library.games().connect_select(clone!(
            #[weak(rename_to = this)]
            self,
            move |game| {
                this.state.borrow_mut().session.show_game(game);
                this.follow_library();
            }
        ));
    }

    fn add_action(
        self: &Rc<Self>,
        name: &str,
        parameter: Option<&glib::VariantTy>,
        run: impl Fn(&Rc<Self>, Option<&glib::Variant>) + 'static,
    ) {
        let action = gio::SimpleAction::new(name, parameter);
        action.connect_activate(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, parameter| run(&this, parameter)
        ));
        self.window.add_action(&action);
    }

    fn set_action_enabled(&self, name: &str, enabled: bool) {
        let action = self.window.lookup_action(name);
        if let Some(action) = action.and_downcast::<gio::SimpleAction>() {
            action.set_enabled(enabled);
        }
    }

    /// Opens a dialog, also from a menu. A dialog gives the focus back to where it was, and keys stop
    /// working if that is a menu closed since, so this waits until the menu has given it up.
    fn show_dialog(self: &Rc<Self>, dialog: &impl IsA<adw::Dialog>) {
        if self.has_dialog() {
            return;
        }
        self.opening_dialog.set(true);
        let dialog = dialog.clone();
        glib::idle_add_local_once(clone!(
            #[weak(rename_to = this)]
            self,
            move || {
                this.opening_dialog.set(false);
                dialog.present(Some(&this.window));
            }
        ));
    }

    fn has_dialog(&self) -> bool {
        self.opening_dialog.get() || self.window.visible_dialog().is_some()
    }

    /// Does work that may block, then handles its result on the interface thread.
    fn in_background<T: Send + 'static>(
        self: &Rc<Self>,
        work: impl FnOnce() -> T + Send + 'static,
        done: impl FnOnce(&Rc<Self>, T) + 'static,
    ) {
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(work).await;
            let result = result.unwrap_or_else(|e| panic::resume_unwind(e));
            if let Some(this) = this.upgrade() {
                done(&this, result);
            }
        });
    }

    /// Opens a page, unless the user stays on the open clip instead.
    fn navigate(self: &Rc<Self>, page: Page) {
        self.leave(true, move |this| this.open(page));
    }

    fn open(self: &Rc<Self>, page: Page) {
        self.close_details();
        if !self.state.borrow_mut().navigation.open(page) {
            return;
        }
        self.settings_event(if page == Page::Settings {
            SettingsEvent::Open
        } else {
            SettingsEvent::Close
        });
        self.show_page();
        self.uploads_event(if page == Page::Uploads {
            UploadsEvent::Open
        } else {
            UploadsEvent::Close
        });
        self.filter_library();
    }

    fn connect_uploads(self: &Rc<Self>) {
        self.uploads.connect(clone!(
            #[weak(rename_to = this)]
            self,
            move |event| this.uploads_event(event)
        ));
    }

    fn uploads_event(self: &Rc<Self>, event: UploadsEvent) {
        // Nothing to show has changed by then.
        let is_tick = matches!(event, UploadsEvent::Tick);
        let mut state = self.state.borrow_mut();
        let work = state.uploads.handle(event);
        if !is_tick {
            self.uploads.show(&state.uploads);
        }
        drop(state);
        for work in work {
            match work {
                uploads::Work::AskToRemove(id, name) => {
                    let forget = clone!(
                        #[weak(rename_to = this)]
                        self,
                        move || this.uploads_event(UploadsEvent::Remove(id.clone()))
                    );
                    self.show_dialog(&dialogs::forget_upload(&name, forget));
                }
                uploads::Work::Report(result) => {
                    self.finish(Key::Uploads, None, result.map(|()| None));
                }
                work => self.in_background(
                    || uploads::run(work).expect("all other work has a result"),
                    |this, event| this.uploads_event(event),
                ),
            }
        }
    }

    fn search(self: &Rc<Self>) {
        if self.has_dialog() {
            return;
        }
        let page = self.state.borrow().navigation.library;
        self.leave(true, move |this| {
            this.open(page);
            if this.split.is_collapsed() {
                this.split.set_show_content(false);
            }
            this.search_bar.set_search_mode(true);
            this.search_entry.grab_focus();
        });
    }

    /// Unlike a primary menu button's own shortcut, this also works while a narrow window hides the
    /// sidebar.
    fn open_main_menu(&self) {
        if self.has_dialog() {
            return;
        }
        if self.split.is_collapsed() {
            self.split.set_show_content(false);
        }
        self.main_menu.popup();
    }

    fn toggle_settings(self: &Rc<Self>) {
        if self.has_dialog() {
            return;
        }
        let page = self.state.borrow().navigation.toggled_settings();
        self.leave(true, move |this| {
            this.open(page);
            this.split.set_show_content(true);
        });
    }

    /// Acts on the clip that a card or its menu showed, even if they show another one by now.
    fn act(self: &Rc<Self>, action: ClipAction, path: PathBuf) {
        if self.has_dialog() {
            return;
        }
        match action {
            ClipAction::Open => self.open_clip(path),
            ClipAction::Reveal => self.run(Work::Reveal(path)),
            ClipAction::Copy => self.copy(path),
            ClipAction::Favorite => self.library_event(Event::Favorite(path)),
            ClipAction::Rename | ClipAction::Delete => self.ask(action, path),
            ClipAction::Move | ClipAction::Join | ClipAction::Drag => {
                unreachable!("not in the menu of a clip")
            }
        }
    }

    fn select(&self, change: Select) {
        let mut state = self.state.borrow_mut();
        let session = &mut state.session;
        match change {
            Select::Toggle(path, current) => session.toggle(&path, current.as_deref()),
            Select::Extend(path, current) => session.extend(&path, current.as_deref()),
            Select::All => session.select_all(),
            Select::Clear => session.clear_selection(),
        }
        drop(state);
        self.show_library(&[Change::Shown]);
    }

    fn favorite_selection(self: &Rc<Self>) {
        let state = self.state.borrow();
        let clips = state.session.selected_clips();
        let batch = Batch::favorite(&clips, state.session.favorites());
        drop(state);
        self.library_event(Event::Batch(batch, clips));
    }

    fn delete_selection(self: &Rc<Self>) {
        let state = self.state.borrow();
        let clips = state.session.selected_clips();
        let removal = Removal::new(clips, state.session.favorites());
        drop(state);
        let delete = clone!(
            #[weak(rename_to = this)]
            self,
            move |removal: &Removal| {
                this.library_event(Event::Batch(removal.batch(), removal.clips()));
            }
        );
        self.show_card_dialog(&dialogs::delete_selected(removal, delete));
    }

    fn move_selection(self: &Rc<Self>) {
        if self.has_dialog() || self.choosing_folder.replace(true) {
            return;
        }
        self.show_selection();
        let dialog = gtk::FileDialog::builder()
            .title("Move to Folder")
            .accept_label("Move")
            .build();
        let folder = dialog.select_folder_future(Some(&self.window));
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let folder = folder.await;
            let Some(this) = this.upgrade() else {
                return;
            };
            this.choosing_folder.set(false);
            this.show_selection();
            let folder = match folder {
                Ok(folder) => folder.path().ok_or("it has no local path".to_string()),
                Err(e) if e.matches(gtk::DialogError::Dismissed) => return,
                Err(e) => Err(e.message().to_string()),
            };
            match folder {
                Ok(folder) => {
                    let clips = this.state.borrow().session.selected_clips();
                    this.library_event(Event::Batch(Batch::Move(folder), clips));
                }
                Err(e) => {
                    let error = format!("Couldn't use the folder: {e}");
                    this.show_error(Key::Clip(ClipAction::Move), &error);
                }
            }
        });
    }

    /// Shows what can be done with the selected clips, or what is being done.
    fn show_selection(&self) {
        let state = self.state.borrow();
        let session = &state.session;
        let count = session.selection().len();
        let batch = session.batch().map(String::from);
        let clips = session.selected_clips();
        let can_join = Batch::can_join(&clips);
        let favorites = matches!(
            Batch::favorite(&clips, session.favorites()),
            Batch::Favorite(false)
        );
        let on_library = state.navigation.page.filter().is_some() && state.details.path().is_none();
        drop(state);
        let ready = count > 0 && batch.is_none() && !self.choosing_folder.get();
        for name in [FAVORITE_SELECTION, MOVE_SELECTION, DELETE_SELECTION] {
            self.set_action_enabled(name, ready);
        }
        self.set_action_enabled(JOIN_SELECTION, ready && can_join);
        let SelectionBar {
            bar,
            label,
            favorite,
            join,
        } = &self.selection;
        bar.set_revealed(on_library && (count > 0 || batch.is_some()));
        if count == 0 && batch.is_none() {
            // The text stays while the bar goes away.
            return;
        }
        label.set_label(&batch.unwrap_or_else(|| format!("{count} Selected")));
        let text = favorite_label(favorites && count > 0);
        join.set_visible(can_join);
        favorite.set_icon_name(if favorites && count > 0 {
            "starred-symbolic"
        } else {
            "star-new-symbolic"
        });
        favorite.set_tooltip_text(Some(text));
        favorite.update_property(&[accessible::Property::Label(text)]);
    }

    /// Unlike `Work::Copy`, this needs no other program.
    fn copy(self: &Rc<Self>, path: PathBuf) {
        self.in_background(
            move || (session::existing(&path), path),
            |this, (exists, path)| {
                let result = exists.and_then(|()| {
                    let files = gdk::FileList::from_array(&[gio::File::for_path(&path)]);
                    let content = gdk::ContentProvider::for_value(&files.to_value());
                    let clipboard = this.window.clipboard();
                    let set = clipboard.set_content(Some(&content));
                    set.map_err(io::Error::other)
                });
                this.library_event(Event::Finished(ClipAction::Copy, path, result));
            },
        );
    }

    /// Asks for a clip's new name, or whether to delete it.
    fn ask(self: &Rc<Self>, action: ClipAction, path: PathBuf) {
        let state = self.state.borrow();
        let clip = match state.session.contents() {
            Contents::Ready(clips) => clips.iter().find(|clip| clip.path == path).cloned(),
            _ => None,
        };
        drop(state);
        let Some(clip) = clip else {
            let name = path.file_name().unwrap_or_default().display();
            let error = action.failure(&format!("{name} no longer exists"));
            self.finish(Key::Clip(action), Some(&path), Err(error));
            return;
        };
        let dialog = if action == ClipAction::Rename {
            let rename = clone!(
                #[weak(rename_to = this)]
                self,
                move |path: &Path, name| this.library_event(Event::Rename(path.into(), name))
            );
            let rename = RenameDialog::new(path, clip.title(), rename);
            let dialog = rename.dialog().clone();
            self.rename_dialog.replace(Some(rename));
            dialog
        } else {
            let delete = clone!(
                #[weak(rename_to = this)]
                self,
                move || this.library_event(Event::Delete(path.clone()))
            );
            dialogs::delete(&clip.display_title(), delete)
        };
        self.show_card_dialog(&dialog);
    }

    /// Gives the focus to the open clip, or else to the selected card.
    fn focus_page(&self) {
        let on_library = self.state.borrow().navigation.page.filter().is_some();
        if self.has_details() {
            self.focus_details();
        } else if on_library {
            self.library.focus_selected();
        }
    }

    /// Opens a dialog about a clip that gives the focus back after that.
    fn show_card_dialog(self: &Rc<Self>, dialog: &adw::AlertDialog) {
        dialog.connect_closed(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.focus_page()
        ));
        self.show_dialog(dialog);
    }

    /// Tells the result of a rename in its dialog, or in the window once that is closed.
    fn renamed(self: &Rc<Self>, path: &Path, result: &io::Result<PathBuf>) {
        let error = result.as_ref().err().map(|e| e.to_string());
        let open = self.window.visible_dialog();
        let dialog = self.rename_dialog.borrow().clone().filter(|dialog| {
            open.as_ref() == Some(dialog.dialog().upcast_ref()) && dialog.path() == path
        });
        if let Some(dialog) = dialog
            && (error.is_none() || dialog.is_renaming())
        {
            dialog.finish(error.as_deref());
            if error.is_some() {
                return;
            }
        }
        let result = match error {
            Some(e) => Err(ClipAction::Rename.failure(&e)),
            None => Ok(None),
        };
        self.finish(Key::Clip(ClipAction::Rename), Some(path), result);
    }

    fn library_event(self: &Rc<Self>, event: Event) {
        match &event {
            Event::Renamed(path, result) => {
                self.renamed(path, result);
                let path = path.clone();
                self.details_event(match result {
                    Ok(new) => ClipEvent::Renamed(path, new.clone()),
                    Err(_) => ClipEvent::Kept(path),
                });
            }
            Event::Finished(ClipAction::Delete, path, Err(_)) => {
                self.details_event(ClipEvent::Kept(path.clone()));
            }
            _ => {}
        }
        let work = self.state.borrow_mut().session.handle(event);
        self.follow_library();
        for work in work {
            self.run(work);
        }
        self.follow_clip();
    }

    fn run(self: &Rc<Self>, work: Work) {
        match work {
            Work::Wait => {
                glib::timeout_add_local_once(
                    session::INTERVAL,
                    clone!(
                        #[weak(rename_to = this)]
                        self,
                        move || this.library_event(Event::Tick)
                    ),
                );
            }
            // The settings page reads all settings itself.
            Work::ShowFolder(_) => {}
            Work::Notify(action, path, result) => {
                self.finish(Key::Clip(action), Some(&path), result);
            }
            Work::NotifyBatch(action, result) => self.finish(Key::Clip(action), None, result),
            work => {
                if let Work::Rename(path, _) | Work::Delete(path) = &work {
                    self.details_event(ClipEvent::Release(path.clone()));
                }
                self.in_background(
                    || session::run(work).expect("all other work has a result"),
                    |this, event| this.library_event(event),
                );
            }
        }
    }

    /// Shows the clips of the open page that match the search.
    fn filter_library(&self) {
        let mut state = self.state.borrow_mut();
        let Some(filter) = state.navigation.page.filter() else {
            return;
        };
        state.session.show(&filter, &self.search_entry.text());
        drop(state);
        self.follow_library();
    }

    fn follow_library(&self) {
        let mut state = self.state.borrow_mut();
        let changes = state.session.take_changes();
        drop(state);
        self.show_library(&changes);
    }

    fn show_library(&self, changes: &[Change]) {
        let state = self.state.borrow();
        let update = self
            .library
            .follow(&state.session, changes, state.screenshots_only());
        drop(state);
        if let Some(update) = update {
            let lost_focus = self.library.show(update);
            if lost_focus && !self.split.is_collapsed() {
                self.sidebar.child_focus(gtk::DirectionType::TabForward);
            }
        }
        self.show_game_filter();
        self.show_selection();
    }

    fn show_game_filter(&self) {
        let state = self.state.borrow();
        let session = &state.session;
        // A single game is still a choice while its clips are the only ones shown.
        let choice = session.games().len() > 1 || session.game().is_some();
        let on_library = state.navigation.page.filter().is_some() && state.details.path().is_none();
        let shown = on_library && session.has_games() && choice;
        drop(state);
        self.library.games().widget().set_visible(shown);
        self.game_bar
            .set_visible(shown && self.split.is_collapsed());
    }

    fn place_game_filter(&self) {
        let filter = self.library.games().widget();
        if filter
            .parent()
            .is_some_and(|parent| parent == self.game_bar)
        {
            self.game_bar.remove(filter);
        } else if filter.parent().is_some() {
            self.header.remove(filter);
        }
        if self.split.is_collapsed() {
            self.game_bar.append(filter);
        } else {
            self.header.pack_end(filter);
        }
    }

    fn query_status(self: &Rc<Self>) {
        let starts = self.state.borrow().recorder.starts();
        self.in_background(query_recorder, move |this, (status, windows)| {
            this.state.borrow_mut().source.set_windows(windows);
            this.apply_status(starts, status);
            this.uploads_event(UploadsEvent::Tick);
            glib::timeout_add_local_once(
                STATUS_INTERVAL,
                clone!(
                    #[weak]
                    this,
                    move || this.query_status()
                ),
            );
        });
    }

    fn apply_status(self: &Rc<Self>, starts: u32, status: RecorderState) {
        let mut state = self.state.borrow_mut();
        let screenshots_only = state.screenshots_only();
        let new_clip = state.recorder.apply(starts, status);
        let explains_other = state.screenshots_only() != screenshots_only;
        let problem = state.recorder.problem();
        let known = problem.as_deref() == state.errors.text(Key::Recorder);
        drop(state);

        if new_clip {
            self.library_event(Event::Refresh);
        }
        if explains_other {
            self.show_library(&[Change::Shown]);
        }
        match problem {
            _ if known => {}
            Some(problem) => self.show_error(Key::Recorder, &problem),
            None => self.finish(Key::Recorder, None, Ok(None)),
        }
        self.show_commands();
        self.show_settings();
    }

    fn start_recorder(self: &Rc<Self>) {
        self.state.borrow_mut().recorder.starting();
        self.show_commands();
        self.in_background(recorder::start, |this, result| {
            this.finish(Key::StartRecorder, None, result.map(|()| None));
        });
    }

    fn save_clip(self: &Rc<Self>) {
        if !self.state.borrow_mut().recorder.save_clip() {
            return;
        }
        self.show_commands();
        self.in_background(recorder::save_clip, |this, result| {
            this.state.borrow_mut().recorder.clip_saved();
            this.show_commands();
            let saved = result.map(|path| Some(recorder::saved_label(&path)));
            this.finish(Key::SaveClip, None, saved);
        });
    }

    fn choose_source(self: &Rc<Self>, choice: SourceChoice) {
        let choice = self.state.borrow_mut().source.pick(choice);
        self.send_source(choice);
        self.show_commands();
    }

    fn send_source(self: &Rc<Self>, choice: Option<SourceChoice>) {
        let Some(choice) = choice else {
            return;
        };
        self.in_background(
            || source::send(choice),
            |this, result| {
                let mut state = this.state.borrow_mut();
                let (choice, next) = state.source.sent(result.is_ok());
                if let Some(choice) = choice {
                    state.recorder.set_choice(choice);
                }
                drop(state);
                this.finish(Key::Source, None, result.map(|()| None));
                this.send_source(next);
                this.show_commands();
            },
        );
    }

    fn take_screenshot(self: &Rc<Self>, index: u32) {
        let captures = self.state.borrow().commands.captures.clone();
        // The action can also be called over the session bus, with any number.
        let Some(capture) = captures.get(index as usize).copied() else {
            return;
        };
        self.in_background(
            move || {
                thread::sleep(recorder::MENU_CLOSE_DELAY);
                recorder::take_screenshot(capture)
            },
            |this, result| this.finish(Key::Screenshot, None, result.map(|()| None)),
        );
    }

    fn show_page(&self) {
        let page = self.state.borrow().navigation.page;
        let details = self.has_details();
        self.show_back();
        self.details.commands().set_visible(details);
        self.pages.set_visible_child(match page {
            _ if details => self.details.widget().upcast_ref(),
            Page::Uploads => self.uploads.widget().upcast_ref(),
            Page::Settings => self.settings.widget().upcast_ref(),
            _ => self.library.widget().upcast_ref::<gtk::Widget>(),
        });
        self.show_details();
        self.show_selected_row();
        self.show_title();
        self.show_commands();
        self.show_game_filter();
        self.show_selection();
    }

    fn show_back(&self) {
        let covers = self.has_details() || self.is_inside_settings();
        // The setup has its own button.
        let in_setup = self.state.borrow().settings.setup_step().is_some();
        self.back.set_visible(covers && !in_setup);
        // In a narrow window, going back would show the sidebar instead of the page it covers.
        self.content.set_can_pop(!covers);
    }

    fn show_selected_row(&self) {
        let page = self.state.borrow().navigation.page;
        if self.split.is_collapsed() {
            self.sidebar.set_selection_mode(gtk::SelectionMode::None);
            return;
        }
        self.sidebar.set_selection_mode(gtk::SelectionMode::Single);
        let index = Page::ALL.iter().position(|other| *other == page);
        let row = index.and_then(|index| self.sidebar.row_at_index(index as i32));
        self.sidebar.select_row(row.as_ref());
        // Otherwise the focus stays on the row of the last page.
        if let Some(row) = row
            && self.sidebar.focus_child().is_some()
        {
            row.grab_focus();
        }
    }

    fn show_title(&self) {
        if let Some((title, subtitle)) = self.details_title() {
            self.content.set_title(&title);
            self.title.set_title(&title);
            self.title.set_subtitle(&subtitle);
            return;
        }
        let page = self.state.borrow().navigation.page;
        let title = match page {
            Page::Settings => self.settings_title(),
            page => page.title(),
        };
        self.content.set_title(title);
        self.title.set_title(title);
        // The search entry is out of sight in a narrow window.
        let query = self.search_entry.text();
        let searched = page.filter().is_some() && self.split.is_collapsed() && !query.is_empty();
        self.title.set_subtitle(&if searched {
            format!("Results for “{query}”")
        } else {
            String::new()
        });
    }

    fn show_commands(&self) {
        let mut state = self.state.borrow_mut();
        let commands = state.commands();
        let before = std::mem::replace(&mut state.commands, commands.clone());
        let sources = state.sources();
        let sources_before = std::mem::replace(&mut state.sources, sources.clone());
        drop(state);

        // Changing the menu closes it, so an unchanged one stays as it is.
        if commands.captures != before.captures {
            self.captures.remove_all();
            for (capture, index) in commands.captures.iter().zip(0u32..) {
                let item = gio::MenuItem::new(Some(capture_label(*capture)), None);
                item.set_action_and_target_value(Some("win.screenshot"), Some(&index.to_variant()));
                self.captures.append_item(&item);
            }
        }

        if let Some(sources) = &sources {
            if sources_before.is_none_or(|before| before.entries != sources.entries)
                || self.sources.n_items() == 0
            {
                sources.fill(&self.sources);
            }
            self.pick_source.set_state(&sources.current.to_variant());
        }

        let narrow = self.split.is_collapsed();
        self.save_clip.set_enabled(commands.save == Some(true));
        let sources = sources.as_ref();
        self.header_commands.show(&commands, sources, !narrow);
        self.bottom_commands.show(&commands, sources, narrow);
        self.toolbar
            .set_reveal_bottom_bars(narrow && !commands.is_empty());
    }

    fn dismiss(self: &Rc<Self>, key: Key) {
        if let Key::Settings(action) = key {
            self.settings_event(SettingsEvent::DismissError(action));
            return;
        }
        self.state.borrow_mut().errors.dismiss(key);
        self.show_banner(key);
    }

    fn show_banner(self: &Rc<Self>, key: Key) {
        let text = self.state.borrow().errors.text(key).map(String::from);
        let mut banners = self.banner.borrow_mut();
        let Some(text) = text else {
            if let Some(banner) = banners.get(&key) {
                banner.set_revealed(false);
            }
            return;
        };
        let banner = banners
            .entry(key)
            .or_insert_with(|| self.new_banner(key))
            .clone();
        let above = banners.range(..key).next_back().map(|(_, banner)| banner);
        if banner.parent().is_none() {
            self.banners.insert_child_after(&banner, above);
        }
        banner.set_title(&text);
        // The banner cuts off a long text.
        banner.set_tooltip_text(Some(&text));
        banner.set_revealed(true);
        let widget: &gtk::Widget = banner.upcast_ref();
        widget.announce(&text, gtk::AccessibleAnnouncementPriority::Medium);
    }

    fn new_banner(self: &Rc<Self>, key: Key) -> adw::Banner {
        let banner = adw::Banner::builder().use_markup(false).build();
        if key != Key::Recorder {
            banner.set_button_label(Some("Dismiss"));
        }
        banner.connect_button_clicked(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.dismiss(key)
        ));
        banner
    }
}

/// The recorder's state, and the windows it can record.
fn query_recorder() -> (RecorderState, Vec<WindowTarget>) {
    let state = query_status();
    let windows = match &state {
        RecorderState::Running(status) if status.capabilities.replay && !capture_picker() => {
            source::windows()
        }
        _ => Vec::new(),
    };
    (state, windows)
}

fn sidebar() -> gtk::ListBox {
    let list = gtk::ListBox::builder()
        .css_classes(["navigation-sidebar"])
        .build();
    for page in Page::ALL {
        let label = gtk::Label::builder()
            .label(page.title())
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        content.append(&gtk::Image::from_icon_name(page.icon()));
        content.append(&label);
        let row = gtk::ListBoxRow::builder().child(&content).build();
        row.update_relation(&[accessible::Relation::LabelledBy(&[label.upcast_ref()])]);
        list.append(&row);
    }
    list.set_header_func(|row, _| {
        if page_of(row) == Page::Settings && row.header().is_none() {
            row.set_header(Some(&gtk::Separator::new(gtk::Orientation::Horizontal)));
        }
    });
    list
}

fn page_of(row: &gtk::ListBoxRow) -> Page {
    Page::ALL[row.index() as usize]
}

fn main_menu() -> gtk::MenuButton {
    let menu = gio::Menu::new();
    menu.append(Some("Keyboard Shortcuts"), Some("win.show-help-overlay"));
    menu.append(Some(&format!("About {APP_NAME}")), Some("win.about"));
    gtk::MenuButton::builder()
        .icon_name("open-menu-symbolic")
        .tooltip_text("Main Menu")
        .menu_model(&menu)
        .build()
}

fn shortcuts() -> gtk::ShortcutsWindow {
    let section = gtk::ShortcutsSection::builder()
        .section_name("shortcuts")
        .build();
    let general = [
        ("<Control>f", "Search"),
        ("<Control>comma", "Open or Close Settings"),
        ("F10", "Main Menu"),
        ("<Control>question", "Keyboard Shortcuts"),
        ("<Control>q", "Quit"),
    ];
    let selected = [
        ("Return", "Open"),
        ("<Control>c", "Copy"),
        ("F2", "Rename"),
        ("Delete", "Move to Trash"),
        ("<Shift>F10", "Open Menu"),
        ("Left Right Up Down", "Select Another"),
    ];
    let several = [
        ("<Control>a", "Select All"),
        (
            "<Shift>Left <Shift>Right <Shift>Up <Shift>Down",
            "Select a Range",
        ),
        (
            "<Control>Left <Control>Right <Control>Up <Control>Down",
            "Move Without Selecting",
        ),
        ("<Control>space", "Add or Remove"),
        ("Escape", "Clear Selection"),
    ];
    for (title, shortcuts) in [
        ("General", &general[..]),
        ("Selected Clip", &selected),
        ("Several Clips", &several),
    ] {
        let group = gtk::ShortcutsGroup::builder().title(title).build();
        for (accelerator, title) in shortcuts {
            let shortcut = gtk::ShortcutsShortcut::builder()
                .accelerator(*accelerator)
                .title(*title);
            group.add_shortcut(&shortcut.build());
        }
        section.add_group(&group);
    }
    let window = gtk::ShortcutsWindow::builder().modal(true).build();
    window.add_section(&section);
    window
}

fn about() -> adw::AboutDialog {
    let dialog = adw::AboutDialog::builder()
        .application_name(APP_NAME)
        .application_icon(APP_ID)
        .developer_name("bwmp")
        .version(env!("CARGO_PKG_VERSION"))
        .copyright("© 2026 bwmp")
        .license_type(gtk::License::MitX11)
        .website(REPOSITORY)
        .issue_url(format!("{REPOSITORY}/issues"))
        .build();
    let license = include_str!("lucide-license.txt");
    dialog.add_legal_section("Lucide Icons", None, gtk::License::Custom, Some(license));
    dialog
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_settings_shortcut_returns_to_the_last_library_page() {
        let mut navigation = Navigation::default();
        assert!(navigation.open(Page::Favorites));
        assert!(!navigation.open(Page::Favorites));
        assert!(navigation.open(navigation.toggled_settings()));
        assert_eq!(navigation.page, Page::Settings);
        assert!(navigation.open(navigation.toggled_settings()));
        assert_eq!(navigation.page, Page::Favorites);
        assert!(navigation.open(Page::Uploads));
        assert_eq!(navigation.library, Page::Favorites);
    }

    #[test]
    fn the_settings_offer_no_recorder_commands() {
        let mut state = State::default();
        state.recorder.apply(0, RecorderState::NotRunning);
        assert!(state.commands().start);
        state.navigation.open(Page::Settings);
        assert!(state.commands().is_empty());
    }

    #[test]
    fn a_running_recorder_decides_whether_only_screenshots_are_taken() {
        let mut state = State::default();
        let config = protocol::Config {
            screenshots_only: true,
            ..protocol::Config::default()
        };
        assert!(!state.screenshots_only());
        state
            .session
            .handle(Event::ConfigRead(Ok(Box::new(config))));
        assert!(state.screenshots_only());

        let mut status = protocol::Status::default();
        status.capabilities.replay = true;
        let running = RecorderState::Running(Box::new(status));
        state.recorder.apply(0, running);
        assert!(!state.screenshots_only());
    }
}
