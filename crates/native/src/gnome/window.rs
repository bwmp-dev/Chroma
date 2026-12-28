use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;
use std::{io, panic, thread};

use adw::prelude::*;
use gtk::glib::{self, clone};
use gtk::{accessible, gdk, gio};
use library::batch::{Batch, Removal};
use library::browse::{Filter, Library as Contents};
use library::recorder::{self, RecorderState, query_status};
use library::session::{self, Change, ClipAction, Event, Session, Work};
use library::{clips, platform};

use super::card::{
    DELETE_SELECTION, FAVORITE_SELECTION, MOVE_SELECTION, favorite_label, menu_actions,
};
use super::dialogs::{self, RenameDialog};
use super::library::{LibraryPage, Select};
use super::notices::{Errors, Key};
use super::recorder::{CommandButtons, Commands, Recorder, capture_label};
use super::settings::{Settings, SettingsPage};
use super::{APP_NAME, REPOSITORY};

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
    Settings,
}

impl Page {
    /// In the order of the sidebar.
    const ALL: [Self; 5] = [
        Self::Library,
        Self::Clips,
        Self::Screenshots,
        Self::Favorites,
        Self::Settings,
    ];

    fn title(self) -> &'static str {
        match self {
            Self::Library => "Library",
            Self::Clips => "Clips",
            Self::Screenshots => "Screenshots",
            Self::Favorites => "Favorites",
            Self::Settings => "Settings",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::Library => "view-grid-symbolic",
            Self::Clips => "video-x-generic-symbolic",
            Self::Screenshots => "image-x-generic-symbolic",
            Self::Favorites => "starred-symbolic",
            Self::Settings => "emblem-system-symbolic",
        }
    }

    /// The clips it shows. `None` for the settings.
    fn filter(self) -> Option<Filter> {
        Some(match self {
            Self::Library => Filter::All,
            Self::Clips => Filter::Clips,
            Self::Screenshots => Filter::Screenshots,
            Self::Favorites => Filter::Favorites,
            Self::Settings => return None,
        })
    }
}

#[derive(Default)]
struct Navigation {
    page: Page,
    /// The last page other than the settings.
    library: Page,
}

impl Navigation {
    /// Returns whether the page changed.
    fn open(&mut self, page: Page) -> bool {
        if page != Page::Settings {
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
    recorder: Recorder,
    settings: Settings,
    errors: Errors,
    /// As last shown.
    commands: Commands,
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
        if self.navigation.page == Page::Settings {
            return Commands::default();
        }
        self.recorder.commands()
    }
}

/// The bar for the selected clips. It is at the bottom, so that the clips stay where they are.
struct SelectionBar {
    bar: gtk::ActionBar,
    label: gtk::Label,
    favorite: gtk::Button,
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
    choosing_folder: Cell<bool>,
    settings: SettingsPage,
    header_commands: CommandButtons,
    /// Takes the place of `header_commands` in a narrow window.
    bottom_commands: CommandButtons,
    captures: gio::Menu,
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
        let header_commands = CommandButtons::new(&captures);
        let bottom_commands = CommandButtons::new(&captures);
        bottom_commands.label_screenshot();

        let library = LibraryPage::new();
        let title = adw::WindowTitle::new("", "");
        let header = adw::HeaderBar::builder().title_widget(&title).build();
        header.pack_start(&header_commands.start);
        header.pack_start(&header_commands.save);
        header.pack_end(&header_commands.screenshot);
        let game_bar = gtk::Box::builder().css_classes(["toolbar"]).build();
        let bottom_bar = gtk::Box::builder()
            .css_classes(["toolbar"])
            .homogeneous(true)
            .build();
        bottom_bar.append(&bottom_commands.start);
        bottom_bar.append(&bottom_commands.save);
        bottom_bar.append(&bottom_commands.screenshot);

        let settings = SettingsPage::new();
        let pages = gtk::Stack::new();
        pages.add_child(library.widget());
        pages.add_child(settings.widget());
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
            choosing_folder: Cell::new(false),
            settings,
            header_commands,
            bottom_commands,
            captures,
            save_clip: gio::SimpleAction::new("save-clip", None),
            opening_dialog: Cell::new(false),
            rename_dialog: RefCell::default(),
            state: RefCell::default(),
        });
        this.connect();
        this.place_game_filter();
        this.show_page();
        this.show_library(&[Change::Shown]);
        this.show_settings();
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
                if let Some(row) = row {
                    this.open(page_of(row));
                }
            }
        ));
        // A narrow window has no selected row, and opens the page over the sidebar.
        self.sidebar.connect_row_activated(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, row| {
                this.open(page_of(row));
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
                // The content loses the focus as it moves beside the sidebar.
                if !this.split.is_collapsed() && this.split.shows_content() {
                    glib::idle_add_local_once(move || {
                        if !this.has_dialog() {
                            this.library.focus_if_seen();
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
                    this.open(page);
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
                    this.open(page);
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
        self.settings.autostart.connect_active_notify(clone!(
            #[weak(rename_to = this)]
            self,
            move |row| this.toggle_autostart(row.is_active())
        ));
        self.settings.open_folder.connect_clicked(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.open_clips_folder()
        ));

        self.save_clip.connect_activate(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, _| this.save_clip()
        ));
        self.window.add_action(&self.save_clip);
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

    fn open(self: &Rc<Self>, page: Page) {
        if !self.state.borrow_mut().navigation.open(page) {
            return;
        }
        if page == Page::Settings {
            let read = self.state.borrow_mut().settings.open();
            self.in_background(
                || platform::autostart_enabled(APP_NAME),
                move |this, enabled| {
                    let mut state = this.state.borrow_mut();
                    state.settings.autostart_loaded(read, enabled);
                    drop(state);
                    this.show_settings();
                },
            );
        }
        self.show_page();
        self.filter_library();
    }

    fn search(self: &Rc<Self>) {
        if self.has_dialog() {
            return;
        }
        let page = self.state.borrow().navigation.library;
        self.open(page);
        if self.split.is_collapsed() {
            self.split.set_show_content(false);
        }
        self.search_bar.set_search_mode(true);
        self.search_entry.grab_focus();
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
        self.open(page);
        self.split.set_show_content(true);
    }

    /// Acts on the clip that a card or its menu showed, even if they show another one by now.
    fn act(self: &Rc<Self>, action: ClipAction, path: PathBuf) {
        if self.has_dialog() {
            return;
        }
        match action {
            ClipAction::Open => self.run(Work::Open(path)),
            ClipAction::Reveal => self.run(Work::Reveal(path)),
            ClipAction::Copy => self.copy(path),
            ClipAction::Favorite => self.library_event(Event::Favorite(path)),
            ClipAction::Rename | ClipAction::Delete => self.ask(action, path),
            ClipAction::Move => unreachable!("only the selection is moved"),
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
        let favorites = matches!(
            Batch::favorite(&session.selected_clips(), session.favorites()),
            Batch::Favorite(false)
        );
        let on_library = state.navigation.page != Page::Settings;
        drop(state);
        let ready = count > 0 && batch.is_none() && !self.choosing_folder.get();
        for name in [FAVORITE_SELECTION, MOVE_SELECTION, DELETE_SELECTION] {
            let action = self.window.lookup_action(name);
            if let Some(action) = action.and_downcast::<gio::SimpleAction>() {
                action.set_enabled(ready);
            }
        }
        let SelectionBar {
            bar,
            label,
            favorite,
        } = &self.selection;
        bar.set_revealed(on_library && (count > 0 || batch.is_some()));
        if count == 0 && batch.is_none() {
            // The text stays while the bar goes away.
            return;
        }
        label.set_label(&batch.unwrap_or_else(|| format!("{count} Selected")));
        let text = favorite_label(favorites && count > 0);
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

    /// Opens a dialog that gives the focus back to the selected card.
    fn show_card_dialog(self: &Rc<Self>, dialog: &adw::AlertDialog) {
        dialog.connect_closed(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.library.focus_selected()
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
        if let Event::Renamed(path, result) = &event {
            self.renamed(path, result);
        }
        let work = self.state.borrow_mut().session.handle(event);
        self.follow_library();
        for work in work {
            self.run(work);
        }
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
            Work::ShowFolder(folder) => {
                self.state.borrow_mut().settings.set_folder(folder);
                self.show_settings();
            }
            Work::Notify(action, path, result) => {
                self.finish(Key::Clip(action), Some(&path), result);
            }
            Work::NotifyBatch(action, result) => self.finish(Key::Clip(action), None, result),
            work => self.in_background(
                || session::run(work).expect("all other work has a result"),
                |this, event| this.library_event(event),
            ),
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
        let shown = state.navigation.page != Page::Settings && session.has_games() && choice;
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
        self.in_background(query_status, move |this, status| {
            this.apply_status(starts, status);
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

    fn toggle_autostart(self: &Rc<Self>, enabled: bool) {
        let mut state = self.state.borrow_mut();
        // The switch also reports when `show_settings` sets it.
        if enabled == state.settings.autostart_on() {
            return;
        }
        let save = state.settings.toggle_autostart(enabled);
        drop(state);
        if !save {
            self.show_settings();
            return;
        }
        self.in_background(
            move || platform::set_autostart(APP_NAME, enabled),
            |this, result| {
                let mut state = this.state.borrow_mut();
                state.settings.autostart_saved(result.is_ok());
                drop(state);
                this.show_settings();
                let result = result.map_err(|e| format!("Couldn't change startup: {e}"));
                this.finish(Key::Startup, None, result.map(|()| None));
            },
        );
    }

    fn open_clips_folder(self: &Rc<Self>) {
        let Some(folder) = self.state.borrow().settings.folder().cloned() else {
            return;
        };
        self.in_background(
            move || {
                if !folder.is_dir() {
                    return Err(format!("{} doesn't exist", folder.display()));
                }
                clips::open_with_default_app(&folder).map_err(|e| e.to_string())
            },
            |this, result| {
                let result = result.map_err(|e| format!("Couldn't open the clips folder: {e}"));
                this.finish(Key::ClipsFolder, None, result.map(|()| None));
            },
        );
    }

    fn show_page(&self) {
        let page = self.state.borrow().navigation.page;
        self.pages.set_visible_child(match page {
            Page::Settings => self.settings.widget().upcast_ref(),
            _ => self.library.widget().upcast_ref::<gtk::Widget>(),
        });
        self.show_selected_row();
        self.show_title();
        self.show_commands();
        self.show_game_filter();
        self.show_selection();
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
        let page = self.state.borrow().navigation.page;
        self.content.set_title(page.title());
        self.title.set_title(page.title());
        // The search entry is out of sight in a narrow window.
        let query = self.search_entry.text();
        let searched = page != Page::Settings && self.split.is_collapsed() && !query.is_empty();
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

        let narrow = self.split.is_collapsed();
        self.save_clip.set_enabled(commands.save == Some(true));
        self.header_commands.show(&commands, !narrow);
        self.bottom_commands.show(&commands, narrow);
        self.toolbar
            .set_reveal_bottom_bars(narrow && !commands.is_empty());
    }

    fn show_settings(&self) {
        let state = self.state.borrow();
        let settings = &state.settings;
        let (on, known) = (settings.autostart_on(), settings.autostart_known());
        let (folder, openable) = (settings.folder_text(), settings.folder().is_some());
        drop(state);
        self.settings.show(on, known, &folder, openable);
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
            move |_| {
                this.state.borrow_mut().errors.dismiss(key);
                this.show_banner(key);
            }
        ));
        banner
    }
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
    adw::AboutDialog::builder()
        .application_name(APP_NAME)
        .developer_name("bwmp")
        .version(env!("CARGO_PKG_VERSION"))
        .copyright("© 2026 bwmp")
        .license_type(gtk::License::MitX11)
        .website(REPOSITORY)
        .issue_url(format!("{REPOSITORY}/issues"))
        .build()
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
