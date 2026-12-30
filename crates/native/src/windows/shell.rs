use std::cell::Cell;
use std::collections::BTreeMap;
use std::num::NonZeroIsize;
use std::path::PathBuf;
use std::rc::Rc;
use std::thread;
use std::time::Duration;

use library::browse::{Direction, Filter};
use library::recorder::{self, Capture, RecorderState, query_status};
use library::session::{self, ClipAction};
use library::{platform, preview, thumbnail};
use media::player::{Player, PlayerEvent};
use protocol::{Mode, SourceChoice, WindowTarget};
use windows_reactor::*;

use super::annotate::{self, Change, Done, Output};
use super::card::CardAction;
use super::closing;
use super::details::{self, Details, Elements, Loaded};
use super::dialogs::{self, Dialog, Loss};
use super::files::{self, Owner};
use super::hover;
use super::keys::{self, Command, Focus};
use super::library::{self as grid, Library};
use super::mixer::{self, Mix};
use super::settings::{self, Buttons, Section, Settings, Step, UpdateEvent};
use super::source::{self, Source};
use super::uploads as uploads_view;
use crate::shared::share::Share;
use crate::shared::uploads::{self, Uploads};

const STATUS_INTERVAL: Duration = Duration::from_secs(1);

const APP_NAME: &str = "Chroma Native";
const TITLE_BAR_HEIGHT: f64 = 48.0;
const WINDOW_WIDTH: f64 = 1200.0;
const PANE_WIDTH: f64 = 300.0;
/// Below this window width the navigation pane hides behind a button, as in Windows Settings.
const PANE_MIN_WINDOW: f64 = 808.0;
/// Longer than the pane takes to close. Showing it in a wide window before then leaves it clipped
/// to its icons.
const PANE_CLOSE_TIME: Duration = Duration::from_millis(200);
/// The content of a new ScrollViewer can only take the focus after its first layout.
const LAYOUT_TIME: Duration = Duration::from_millis(50);
pub const PAGE_MARGIN: f64 = 28.0;
const SETTINGS_WIDTH: f64 = 1000.0;

// windows-reactor has no named text styles or secondary text brush. These are the sizes of
// WinUI's Title and Caption styles, and an opacity close to its secondary text color.
const TITLE_SIZE: f64 = 28.0;
pub const CAPTION_SIZE: f64 = 12.0;
pub const SECONDARY_OPACITY: f64 = 0.75;

#[derive(Clone, Debug, PartialEq)]
pub enum Page {
    Library(Filter),
    Uploads,
    Settings,
}

impl Page {
    fn from_key(key: &str) -> Option<Self> {
        Some(match key {
            "library" => Self::Library(Filter::All),
            "clips" => Self::Library(Filter::Clips),
            "screenshots" => Self::Library(Filter::Screenshots),
            "favorites" => Self::Library(Filter::Favorites),
            "uploads" => Self::Uploads,
            "settings" => Self::Settings,
            _ => return None,
        })
    }

    fn title(&self) -> &'static str {
        match self {
            Self::Library(Filter::Clips) => "Clips",
            Self::Library(Filter::Screenshots) => "Screenshots",
            Self::Library(Filter::Favorites) => "Favorites",
            Self::Library(_) => "Library",
            Self::Uploads => "Uploads",
            Self::Settings => "Settings",
        }
    }
}

/// What a notice is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Action {
    StartRecorder,
    SaveClip,
    Source,
    Screenshot,
    /// Saving a part of a clip or a screenshot with marks. The notice is about the new file, if it
    /// was saved.
    SaveCopy,
    SaveAs,
    /// Changing the audio of the open clip.
    Audio,
    Share,
    Uploads,
    Clip(ClipAction),
}

struct Notice {
    /// The clip it is about, if any.
    clip: Option<PathBuf>,
    severity: InfoBarSeverity,
    text: String,
}

/// The latest notice of each action, so one action never hides another's error.
#[derive(Default)]
struct Notices(BTreeMap<Action, Notice>);

impl Notices {
    /// Shows an action's error or the text it succeeded with, in place of its last notice. With
    /// nothing to show, only a notice about the same clip is removed.
    fn finish(
        &mut self,
        action: Action,
        clip: Option<PathBuf>,
        result: Result<Option<String>, String>,
    ) {
        let (severity, text) = match result {
            Ok(Some(text)) => (InfoBarSeverity::Success, text),
            Err(e) => (InfoBarSeverity::Error, e),
            Ok(None) => {
                if self.0.get(&action).is_some_and(|last| last.clip == clip) {
                    self.0.remove(&action);
                }
                return;
            }
        };
        let notice = Notice {
            clip,
            severity,
            text,
        };
        self.0.insert(action, notice);
    }
}

struct Recorder {
    state: RecorderState,
    /// Raised when the recorder is started or its source changed, so a status asked for earlier is
    /// ignored.
    starts: u32,
}

impl Default for Recorder {
    fn default() -> Self {
        Self {
            state: RecorderState::Connecting,
            starts: 0,
        }
    }
}

impl Recorder {
    fn starting(&mut self) {
        self.state = RecorderState::Connecting;
        self.starts += 1;
    }

    /// Ignores a status that was asked for before the choice changed.
    fn set_choice(&mut self, choice: SourceChoice) {
        if let RecorderState::Running(status) = &mut self.state {
            status.choice = choice;
            self.starts += 1;
        }
    }

    fn last_clip(&self) -> Option<&PathBuf> {
        match &self.state {
            RecorderState::Running(status) => status.last_clip.as_ref(),
            _ => None,
        }
    }

    /// Returns whether it saved a new clip. `starts` is the value from when the state was asked
    /// for.
    fn apply(&mut self, starts: u32, state: RecorderState) -> bool {
        if starts != self.starts {
            return false;
        }
        let last_clip = self.last_clip().cloned();
        self.state = state;
        self.last_clip().is_some() && self.last_clip() != last_clip.as_ref()
    }
}

pub struct Shell {
    page: Page,
    search: String,
    search_box: ElementRef<AutoSuggestBox>,
    /// Raised each time the search box should take the keyboard focus.
    searches: u32,
    recorder: Recorder,
    source: Source,
    notices: Notices,
    saving_clip: bool,
    /// How many copies, exports and uploads are being made.
    outputs: u32,
    update_timer: Option<ComponentTimer>,
    library: Library,
    /// Covers the library page while a clip is open.
    details: Details,
    elements: Elements,
    /// With the mix it plays, whose file can only be deleted after the player is closed.
    player: Option<(Player, Option<Mix>)>,
    /// Started again by each change of an audio level.
    mix_timer: Option<ComponentTimer>,
    /// What the user has to confirm first, because it stops sharing or discards marks.
    leaving: Option<Box<Message>>,
    /// The window that file dialogs belong to.
    owner: Option<Owner>,
    /// Whether to ask before the window closes.
    ask: Rc<Cell<bool>>,
    uploads: Uploads,
    settings: Settings,
    settings_buttons: Buttons,
    /// The width of the window.
    width: f64,
    narrow: bool,
    /// Whether the user opened the pane while it is hidden at narrow widths.
    pane_open: bool,
    /// Kept because dropping the timer cancels it.
    status_timer: Option<ComponentTimer>,
    library_timer: Option<ComponentTimer>,
    preview_timer: Option<ComponentTimer>,
    _config_timer: ComponentTimer,
    focus_timer: Option<ComponentTimer>,
    levels_timer: Option<ComponentTimer>,
    /// Set while the window is wide again but the pane may still be closing.
    widen_timer: Option<ComponentTimer>,
}

pub enum Message {
    Opened,
    Window(Option<Owner>),
    IconSet(Result<(), String>),
    Navigate(Option<Page>),
    Search(String),
    Resized(WindowSize),
    Widen,
    TogglePane,
    PaneOpen(bool),
    QueryStatus,
    /// `Recorder::starts` when the state was asked for, the state, and the open windows.
    Status(u32, RecorderState, Vec<WindowTarget>),
    StartRecorder,
    SaveClip,
    ClipSaved(Result<Option<String>, String>),
    Capture(Capture),
    HoldSources(bool),
    PickSource(SourceChoice),
    SourceSent(Result<(), String>),
    ActionDone(Action, Result<(), String>),
    DismissNotice(Action),
    Key(Command),
    Library(grid::Event),
    Details(details::Event),
    /// The page and the clip it was asked on, and the new clip with what to tell the user.
    Trimmed(u32, PathBuf, Result<(PathBuf, String), String>),
    /// The clip whose mix was copied, and what to tell the user.
    MixCopied(PathBuf, Result<String, String>),
    Shared(u32, Share, Result<String, String>),
    /// The page and the clip whose audio was changed, and its new size.
    Restored(u32, PathBuf, Result<u64, String>),
    /// What was done with a screenshot, or None if the user canceled.
    Finished(u32, Output, PathBuf, Result<Option<Done>, String>),
    /// The user closed the window while something would be lost.
    CloseRequested,
    Uploads(uploads::Event),
    Settings(settings::Event),
    /// Move the keyboard focus into the settings page that was opened.
    FocusSettings,
}

impl Message {
    /// Whether it leaves the page of the open clip.
    fn leaves(&self, editing: bool) -> bool {
        match self {
            Self::Navigate(page) => page.is_some(),
            Self::Key(Command::Cancel) => !editing,
            Self::Search(_)
            | Self::Key(Command::Back | Command::Settings)
            | Self::Library(grid::Event::Card(CardAction::Open(_)))
            | Self::CloseRequested => true,
            _ => false,
        }
    }

    /// Whether the user has to confirm it first.
    fn asks(&self, editing: bool, sharing: bool, unsaved: bool) -> bool {
        let leaves = self.leaves(editing);
        let cancels = editing && matches!(self, Self::Key(Command::Cancel));
        leaves && (sharing || unsaved) || cancels && unsaved
    }

    /// Whether it leaves an open section of the settings.
    fn leaves_settings(&self) -> bool {
        match self {
            Self::Search(_) => false,
            Self::Key(Command::Search) | Self::Settings(settings::Event::Close) => true,
            _ => self.leaves(false),
        }
    }
}

impl Component for Shell {
    type Input = ();
    type Message = Message;

    fn create(_: &(), context: &ComponentContext<Self>) -> Self {
        context.spawn_background(|_| status(0));
        let mut shell = Self {
            page: Page::Library(Filter::All),
            search: String::new(),
            search_box: ElementRef::new(),
            searches: 0,
            recorder: Recorder::default(),
            source: Source::default(),
            notices: Notices::default(),
            saving_clip: false,
            outputs: 0,
            update_timer: None,
            library: Library::new(
                context.callback(|action| Message::Library(grid::Event::Card(action))),
            ),
            details: Details::default(),
            elements: Elements::default(),
            player: None,
            mix_timer: None,
            leaving: None,
            owner: None,
            ask: Rc::default(),
            uploads: Uploads::default(),
            settings: Settings::default(),
            settings_buttons: Buttons::default(),
            width: WINDOW_WIDTH,
            narrow: false,
            pane_open: false,
            status_timer: None,
            library_timer: None,
            preview_timer: None,
            _config_timer: context.set_timeout(
                session::CONFIG_TIMEOUT,
                session_message(session::Event::ConfigLate),
            ),
            focus_timer: None,
            levels_timer: None,
            widen_timer: None,
        };
        shell.update_library(grid::Event::Session(session::Event::Tick), context);
        // Navigating after the first view would leave the library selected in the pane too.
        if settings::is_first_run(&protocol::config_path()) {
            shell.navigate(Page::Settings, context);
            shell.update_settings(settings::Event::FirstRun, context);
        }
        shell
    }

    fn update(&mut self, message: Message, context: &ComponentContext<Self>) {
        let step = self.settings.setup_step();
        if step.is_some_and(|step| step != Step::Welcome)
            && matches!(message, Message::Key(Command::Back | Command::Cancel))
        {
            self.update_settings(settings::Event::SetupBack, context);
            return;
        }
        let editing = self.details.is_editing();
        let unsaved = self.details.has_unsaved_marks();
        if message.asks(editing, self.details.is_sharing(), unsaved) {
            let message = if editing && matches!(message, Message::Key(Command::Cancel)) {
                Message::Details(details::Event::Edit(false))
            } else {
                message
            };
            if let Message::Search(text) = &message {
                self.search.clone_from(text);
                self.show_library(context);
            }
            self.leaving = Some(Box::new(message));
            self.follow_leaving();
            return;
        }
        if message.leaves_settings() && self.settings.has_pending() {
            self.leaving = Some(Box::new(message));
            self.follow_leaving();
            return;
        }
        match message {
            Message::Opened => {
                self.update_settings(settings::Event::Update(UpdateEvent::Check), context);
                let (ask, sender) = (Rc::clone(&self.ask), context.sender());
                _ = context.run_window(move |window| {
                    closing::intercept(window.as_raw(), ask, move || {
                        _ = sender.send(Message::CloseRequested);
                    });
                    let raw = window.as_raw() as isize;
                    Message::Window(NonZeroIsize::new(raw).map(Owner))
                });
                _ = context.run_window(|window| {
                    Message::IconSet(
                        platform::set_window_icon(window.as_raw()).map_err(|e| e.to_string()),
                    )
                });
            }
            Message::Window(owner) => self.owner = owner,
            Message::IconSet(Ok(())) => {}
            Message::IconSet(Err(e)) => eprintln!("Couldn't set the window icon: {e}"),
            Message::Navigate(Some(page)) => self.navigate(page, context),
            Message::Navigate(None) => {}
            Message::Search(text) => {
                self.search = text;
                self.close_details(context);
                if self.page == Page::Uploads {
                    self.show_last_library(context);
                }
                self.show_library(context);
            }
            Message::Resized(size) => {
                self.width = size.width;
                if size.width < PANE_MIN_WINDOW {
                    self.narrow = true;
                    self.widen_timer = None;
                } else if self.narrow && self.widen_timer.is_none() {
                    self.widen_timer = Some(context.set_timeout(PANE_CLOSE_TIME, Message::Widen));
                }
            }
            Message::Widen => {
                self.widen_timer = None;
                self.narrow = false;
                self.pane_open = false;
            }
            Message::TogglePane => self.pane_open = !self.pane_open,
            Message::PaneOpen(open) => self.pane_open = open && self.narrow,
            Message::QueryStatus => {
                let starts = self.recorder.starts;
                context.spawn_background(move |_| status(starts));
            }
            Message::Status(starts, state, windows) => {
                self.source.set_windows(windows);
                self.update_uploads(uploads::Event::Tick, context);
                if self.recorder.apply(starts, state) {
                    self.update_library(grid::Event::Session(session::Event::Refresh), context);
                }
                self.status_timer =
                    Some(context.set_timeout(STATUS_INTERVAL, Message::QueryStatus));
            }
            Message::StartRecorder => {
                self.recorder.starting();
                context.spawn_background(|_| {
                    Message::ActionDone(Action::StartRecorder, recorder::start())
                });
            }
            Message::SaveClip if !self.saving_clip => {
                self.saving_clip = true;
                context.spawn_background(|_| {
                    Message::ClipSaved(
                        recorder::save_clip().map(|path| Some(recorder::saved_label(&path))),
                    )
                });
            }
            Message::SaveClip => {}
            Message::ClipSaved(result) => {
                self.saving_clip = false;
                self.notices.finish(Action::SaveClip, None, result);
            }
            Message::Capture(capture) => {
                context.spawn_background(move |_| {
                    thread::sleep(recorder::MENU_CLOSE_DELAY);
                    Message::ActionDone(Action::Screenshot, recorder::take_screenshot(capture))
                });
            }
            Message::HoldSources(held) => self.source.hold(held),
            Message::PickSource(choice) => {
                let choice = self.source.pick(choice);
                send_source(choice, context);
            }
            Message::SourceSent(result) => {
                let (choice, next) = self.source.sent(result.is_ok());
                if let Some(choice) = choice {
                    self.recorder.set_choice(choice);
                }
                self.notices
                    .finish(Action::Source, None, result.map(|()| None));
                send_source(next, context);
            }
            Message::ActionDone(action, result) => {
                self.notices.finish(action, None, result.map(|()| None));
            }
            Message::DismissNotice(action) => _ = self.notices.0.remove(&action),
            Message::Key(Command::Search) => self.focus_search(context),
            Message::Key(Command::Settings) => self.toggle_settings(context),
            Message::Key(Command::Cancel) if self.details.is_editing() => {
                self.update_details(details::Event::Edit(false), context);
            }
            Message::Key(Command::Back | Command::Cancel) => {
                if self.details.path().is_some() {
                    self.close_details(context);
                    self.return_to_library(context);
                } else if self.settings.setup_step().is_some() {
                    self.update_settings(settings::Event::SetupBack, context);
                } else if self.settings.section().is_some() {
                    self.update_settings(settings::Event::Close, context);
                }
            }
            Message::Key(Command::PlayPause) => {
                self.update_details(details::Event::TogglePlay, context);
            }
            Message::Key(Command::Tool(tool)) => self.mark(Change::Tool(tool), context),
            Message::Key(Command::Undo) => self.mark(Change::Undo, context),
            Message::Key(Command::Redo) => self.mark(Change::Redo, context),
            Message::Key(Command::Save) => {
                self.update_details(details::Event::SaveCopy, context);
            }
            Message::Key(Command::Move(direction)) => {
                let step = match direction {
                    Direction::Previous | Direction::Up => -details::STEP,
                    Direction::Next | Direction::Down => details::STEP,
                };
                self.update_details(details::Event::Step(step), context);
            }
            Message::Key(Command::Copy) => self.update_details(details::Event::Copy, context),
            Message::Key(command) => {
                if let Some(action) = self.details.action(command) {
                    self.update_library(grid::Event::Card(action), context);
                }
            }
            Message::Library(event) => {
                let answer = match &event {
                    grid::Event::Dialog(dialogs::Event::Closed(result)) => {
                        self.leaving.take().zip(Some(*result))
                    }
                    _ => None,
                };
                let removal = match &event {
                    grid::Event::Dialog(dialogs::Event::Closed(ContentDialogResult::Primary)) => {
                        self.library.dialogs().removal().cloned()
                    }
                    _ => None,
                };
                let forgotten = match &event {
                    grid::Event::Dialog(dialogs::Event::Closed(ContentDialogResult::Primary)) => {
                        self.library.dialogs().forgotten().cloned()
                    }
                    _ => None,
                };
                self.update_library(event, context);
                if let Some(id) = forgotten {
                    self.update_uploads(uploads::Event::Remove(id), context);
                }
                if let Some(removal) = removal {
                    let event = settings::SharingEvent::Remove(removal);
                    self.update_settings(settings::Event::Sharing(event), context);
                }
                if let Some((message, ContentDialogResult::Primary)) = answer {
                    if message.leaves(false) {
                        self.update_details(details::Event::StopSharing, context);
                    }
                    self.update_details(details::Event::Discard, context);
                    self.update_settings(settings::Event::Discard, context);
                    self.update(*message, context);
                }
            }
            Message::Details(event) => self.update_details(event, context),
            Message::Trimmed(opened, clip, result) => {
                self.outputs -= 1;
                let saved = result.is_ok();
                let (clip, result) = details::describe_copy(clip, result);
                self.notices
                    .finish(Action::SaveCopy, Some(clip), result.map(Some));
                self.update_details(details::Event::Trimmed(opened, saved), context);
                if saved {
                    self.update_library(grid::Event::Session(session::Event::Refresh), context);
                }
            }
            Message::MixCopied(clip, result) => {
                self.outputs -= 1;
                let action = Action::Clip(ClipAction::Copy);
                self.notices.finish(action, Some(clip), result.map(Some));
                self.update_library(grid::Event::Session(session::Event::Refresh), context);
            }
            Message::Shared(opened, share, result) => {
                self.outputs -= 1;
                if !share.stop.is_stopped() {
                    let result = result.map(Some).map_err(|e| share.target.failure(&e));
                    self.notices.finish(Action::Share, Some(share.path), result);
                    self.update_details(details::Event::Shared(opened), context);
                }
                self.update_library(grid::Event::Session(session::Event::Refresh), context);
            }
            Message::Restored(opened, clip, result) => {
                self.outputs -= 1;
                let size = result.as_ref().ok().copied();
                self.notices
                    .finish(Action::Audio, Some(clip), result.map(|_| None));
                self.update_details(details::Event::Restored(opened, size), context);
                self.update_library(grid::Event::Session(session::Event::Refresh), context);
            }
            Message::Finished(opened, output, clip, result) => {
                self.outputs -= 1;
                self.finished(opened, output, clip, result, context);
            }
            Message::CloseRequested => _ = context.close_window(),
            Message::Uploads(event) => self.update_uploads(event, context),
            Message::Settings(event) => self.update_settings(event, context),
            Message::FocusSettings => {
                if self.page == Page::Settings {
                    let buttons = &self.settings_buttons;
                    _ = buttons.focus_target(&self.settings).request_focus();
                }
            }
        }
    }

    fn view(&self, _: &(), context: &mut ViewContext<Self>) -> View {
        context.window_title(APP_NAME);
        context.window_visuals(
            WindowVisuals::new()
                .backdrop(SystemBackdrop::Mica)
                .client_size(WINDOW_WIDTH, 760.0)
                .constraints(WindowConstraints {
                    min_width: Some(760.0),
                    min_height: Some(460.0),
                    ..Default::default()
                }),
        );
        context.on_window_size(context.callback(Message::Resized));
        // Effects run before the window is shown. The message is handled after that.
        let sender = context.sender();
        context.use_effect("opened", (), move || {
            _ = sender.send(Message::Opened);
            None
        });
        let (searching, search_box) = (self.searches > 0, self.search_box.clone());
        context.use_effect("search", self.searches, move || {
            if searching {
                _ = search_box.request_focus();
            }
            None
        });
        context.use_effect_guard("viewport", (), self.library.observe(context.sender()));

        let narrow = self.narrow;
        let title_bar = TitleBar::new()
            .preferred_height(WindowTitleBarHeight::Tall)
            .height(TITLE_BAR_HEIGHT)
            .title(APP_NAME)
            .is_back_button_visible(
                self.details.path().is_some()
                    || self.settings.section().is_some()
                    || self.settings.setup_step().is_some(),
            )
            .on_back_requested(context.callback(|()| Message::Key(Command::Back)))
            .is_pane_toggle_button_visible(narrow)
            .on_pane_toggle_requested(context.callback(|()| Message::TogglePane));
        let navigation = NavigationView::new()
            .grid_row(1)
            .pane_display_mode(if narrow {
                NavigationViewPaneDisplayMode::LeftMinimal
            } else {
                NavigationViewPaneDisplayMode::Left
            })
            .is_pane_open(!narrow || self.pane_open)
            .on_is_pane_open_changed(context.callback(Message::PaneOpen))
            .open_pane_length(PANE_WIDTH)
            .is_pane_toggle_button_visible(false)
            .is_back_button_visible(NavigationViewBackButtonVisible::Collapsed)
            .is_settings_visible(false)
            .always_show_header(false)
            .pane_custom_content(
                AutoSuggestBox::new()
                    .element_ref(&self.search_box)
                    .automation_name("Search clips and screenshots")
                    .placeholder_text("Search clips and screenshots")
                    .query_icon(Symbol::Find)
                    .margin(Thickness::new(16.0, 0.0, 16.0, 8.0))
                    .text(&self.search)
                    .on_text_changed(
                        context.callback(|text: Rc<str>| Message::Search(text.to_string())),
                    ),
            )
            .menu_items((
                self.navigation_item("library", Symbol::Library),
                self.navigation_item("clips", Symbol::Video),
                self.navigation_item("screenshots", Symbol::Pictures),
                self.navigation_item("favorites", Symbol::OutlineStar),
                self.navigation_item("uploads", Symbol::Upload),
            ))
            .footer_menu_items((self.navigation_item("settings", Symbol::Setting),))
            .on_selected_tag_changed(context.callback(|key: Option<Rc<str>>| {
                Message::Navigate(key.and_then(|key| Page::from_key(&key)))
            }))
            .content(
                Grid::new().children((
                    // Covers the content panel and outline that NavigationView draws, which Windows
                    // Settings doesn't have. Its theme resources can't be overridden from here.
                    SystemBackdropElement::new()
                        .system_backdrop(SystemBackdrop::Mica)
                        .margin(Thickness::new(-1.0, -1.0, 0.0, 0.0)),
                    self.page(context),
                )),
            );
        let focus = if self.library.dialogs().is_open() {
            Focus::Dialog
        } else if self.settings.recording.is_some() {
            Focus::Recording
        } else {
            Focus::Elsewhere
        };
        let run = context.callback(Message::Key);
        Border::new()
            .on_preview_key_down(keys::on_key(focus, move |command| run.call(command)))
            .content(
                Grid::new()
                    .rows([GridLength::Auto, GridLength::STAR])
                    .children((title_bar, navigation)),
            )
            .content_dialog(self.library.dialogs().view(context))
    }
}

impl Shell {
    fn navigate(&mut self, page: Page, context: &ComponentContext<Self>) {
        self.close_details(context);
        self.library.stop_preview();
        if self.page != page {
            let event = match page {
                Page::Settings => settings::Event::Open,
                Page::Library(_) | Page::Uploads => settings::Event::Close,
            };
            self.update_settings(event, context);
            self.update_uploads(
                if page == Page::Uploads {
                    uploads::Event::Open
                } else {
                    uploads::Event::Close
                },
                context,
            );
        }
        self.page = page;
        self.show_library(context);
    }

    fn focus_search(&mut self, context: &ComponentContext<Self>) {
        if !matches!(self.page, Page::Library(_)) {
            self.show_last_library(context);
        }
        self.pane_open = self.narrow;
        self.searches += 1;
    }

    fn toggle_settings(&mut self, context: &ComponentContext<Self>) {
        if self.page == Page::Settings {
            self.show_last_library(context);
            let work = self.library.focus_selected();
            self.run(work, context);
        } else {
            self.navigate(Page::Settings, context);
        }
    }

    fn show_last_library(&mut self, context: &ComponentContext<Self>) {
        self.navigate(Page::Library(self.library.filter().clone()), context);
    }

    fn update_uploads(&mut self, event: uploads::Event, context: &ComponentContext<Self>) {
        for work in self.uploads.handle(event) {
            match work {
                uploads::Work::AskToRemove(id, name) => {
                    let dialogs = self.library.dialogs_mut();
                    dialogs.show(Dialog::ForgetUpload(id, name));
                }
                uploads::Work::Report(result) => {
                    self.notices
                        .finish(Action::Uploads, None, result.map(|()| None));
                }
                work => {
                    context.spawn_background(move |_| {
                        Message::Uploads(uploads::run(work).expect("all other work has a result"))
                    });
                }
            }
        }
    }

    fn show_library(&mut self, context: &ComponentContext<Self>) {
        if let Page::Library(filter) = &self.page {
            let work = self.library.show(filter, &self.search);
            self.run(work, context);
        }
    }

    fn update_library(&mut self, event: grid::Event, context: &ComponentContext<Self>) {
        let done = match &event {
            grid::Event::Session(session::Event::Renamed(old, Ok(new))) => {
                Some(details::Event::Renamed(old.clone(), new.clone()))
            }
            grid::Event::Session(
                session::Event::Renamed(path, Err(_))
                | session::Event::Finished(ClipAction::Delete, path, Err(_)),
            ) => Some(details::Event::Kept(path.clone())),
            _ => None,
        };
        if let Some(event) = done {
            self.update_details(event, context);
        }
        let work = self.library.handle(event);
        self.run(work, context);
        if let Some(found) = self.details.path().and_then(|path| self.library.find(path)) {
            self.update_details(details::Event::Found(found), context);
        }
    }

    fn update_details(&mut self, event: details::Event, context: &ComponentContext<Self>) {
        if matches!(event, details::Event::Mark(Change::Press(..))) {
            _ = self.elements.picture.request_focus();
        }
        let work = self.details.handle(event);
        self.run_details(work, context);
    }

    fn update_settings(&mut self, event: settings::Event, context: &ComponentContext<Self>) {
        let place = |settings: &Settings| (settings.section(), settings.setup_step());
        let before = place(&self.settings);
        let work = self.settings.handle(event);
        if place(&self.settings) != before {
            self.focus_timer = Some(context.set_timeout(LAYOUT_TIME, Message::FocusSettings));
        }
        for work in work {
            if let settings::Work::AskToRemove(removal) = work {
                let dialogs = self.library.dialogs_mut();
                dialogs.show(Dialog::RemoveUpload(removal));
                continue;
            }
            if work == settings::Work::ShowLibrary {
                self.navigate(Page::Library(Filter::All), context);
                let work = self.library.focus_selected();
                self.run(work, context);
                continue;
            }
            if work == settings::Work::WaitForLevels {
                let due = Message::Settings(settings::Event::LevelsDue);
                self.levels_timer = Some(context.set_timeout(settings::LEVELS_INTERVAL, due));
                continue;
            }
            if work == settings::Work::WaitToCheckForUpdate {
                let check = settings::Event::Update(UpdateEvent::Check);
                let check = Message::Settings(check);
                self.update_timer = Some(context.set_timeout(settings::CHECK_INTERVAL, check));
                continue;
            }
            if work == settings::Work::InstallUpdate {
                let idle = self.page == Page::Settings
                    && self.details.path().is_none()
                    && self.outputs == 0
                    && !self.saving_clip;
                if self.settings.install_update(idle) {
                    _ = context.close_window();
                }
                continue;
            }
            let owner = self.owner;
            context
                .spawn_background(move |_| Message::Settings(settings::run(work, APP_NAME, owner)));
        }
        self.follow_leaving();
    }

    fn mark(&mut self, change: Change, context: &ComponentContext<Self>) {
        self.update_details(details::Event::Mark(change), context);
    }

    fn close_details(&mut self, context: &ComponentContext<Self>) {
        let work = self.details.close();
        self.run_details(work, context);
    }

    /// Asks before leaving only for as long as something would be lost.
    fn follow_leaving(&mut self) {
        let details = &self.details;
        let settings = self.settings.has_pending();
        self.ask.set(Loss::of(details, settings, true).is_some());
        let Some(message) = &self.leaving else {
            return;
        };
        let loss = Loss::of(details, settings, message.leaves(false));
        let dialogs = self.library.dialogs_mut();
        if let Some(loss) = loss {
            dialogs.interrupt(Dialog::Leave(loss));
        } else {
            self.leaving = None;
            dialogs.close();
        }
    }

    fn finished(
        &mut self,
        opened: u32,
        output: Output,
        clip: PathBuf,
        result: Result<Option<Done>, String>,
        context: &ComponentContext<Self>,
    ) {
        // The user left during the upload, and expects nothing more from it.
        if output == Output::Upload && !self.details.is_sharing_from(opened) {
            return;
        }
        let done = matches!(result, Ok(Some(_)));
        let action = match output {
            Output::Save => Action::SaveCopy,
            Output::SaveAs => Action::SaveAs,
            Output::Copy => Action::Clip(ClipAction::Copy),
            Output::Upload => Action::Share,
        };
        let (about, result) = annotate::describe(output, clip, result);
        self.notices.finish(action, Some(about), result);
        self.update_details(details::Event::Finished(opened, output, done), context);
        if done && matches!(output, Output::Save | Output::SaveAs) {
            self.update_library(grid::Event::Session(session::Event::Refresh), context);
        }
    }

    fn return_to_library(&mut self, context: &ComponentContext<Self>) {
        let work = self.library.focus_selected();
        self.run(work, context);
    }

    fn run_details(&mut self, work: Vec<details::Work>, context: &ComponentContext<Self>) {
        let load = |id, load: Box<dyn FnOnce() -> Loaded + Send>| {
            context.spawn_background(move |_| Message::Details(details::Event::Loaded(id, load())));
        };
        for work in work {
            match work {
                details::Work::Probe(id, path) => load(id, Box::new(move || details::read(&path))),
                details::Work::Frame(id, path, seconds) => {
                    load(id, Box::new(move || details::decode(&path, seconds)));
                }
                details::Work::Photo(id, path) => {
                    load(id, Box::new(move || details::decode_photo(&path)));
                }
                details::Work::Editor(id, path) => {
                    load(id, Box::new(move || details::load_editor(&path)));
                }
                details::Work::Redraw => {
                    let redraw = Message::Details(details::Event::Redraw);
                    _ = context.sender().send(redraw);
                }
                details::Work::Output(opened, output, clip, picture) => {
                    if output == Output::Upload {
                        self.notices.0.remove(&Action::Share);
                    }
                    let owner = self.owner;
                    self.outputs += 1;
                    context.spawn_background(move |_| {
                        let result = annotate::run(output, picture, &clip, |what| {
                            files::choose(what, owner)
                        });
                        let result = result.map_err(|e| format!("{e:#}"));
                        Message::Finished(opened, output, clip, result)
                    });
                }
                details::Work::OpenPlayer(id, path, mix, tracks) => {
                    let path = mix.as_ref().map_or(path, Mix::path);
                    let completion = context.completion();
                    let send = move |event: details::Delivery| {
                        completion
                            .clone()
                            .complete_with(move || Message::Details(event()))
                    };
                    match details::open_player(id, path, tracks, send) {
                        Ok(player) => self.player = Some((player, mix)),
                        Err(e) => {
                            let error = Loaded::Player(PlayerEvent::Error(e));
                            let event = details::Event::Loaded(id, error);
                            _ = context.sender().send(Message::Details(event));
                        }
                    }
                }
                details::Work::Play => self.player.iter().for_each(|(player, _)| player.play()),
                details::Work::Pause => self.player.iter().for_each(|(player, _)| player.pause()),
                details::Work::Seek(seconds) => {
                    self.player
                        .iter()
                        .for_each(|(player, _)| player.seek(seconds));
                }
                details::Work::ClosePlayer => self.player = None,
                details::Work::Strip(id, path, seconds) => {
                    load(id, Box::new(move || details::decode_strip(&path, seconds)));
                }
                details::Work::Trim(opened, path, mix, range) => {
                    self.outputs += 1;
                    let completion = context.completion();
                    context.spawn_background(move |_| {
                        let result = details::save_copy(&path, mix.as_ref(), range, |percent| {
                            _ = completion.clone().complete_with(move || {
                                Message::Details(details::Event::Trimming(opened, percent))
                            });
                        });
                        Message::Trimmed(opened, path, result)
                    });
                }
                details::Work::WaitToMix(id) => {
                    let message = Message::Details(details::Event::Mix(id));
                    self.mix_timer = Some(context.set_timeout(mixer::DELAY, message));
                }
                details::Work::Mix(id, path, gains) => {
                    context.spawn_background(move |_| {
                        let mix = details::mix_levels(&path, &gains);
                        Message::Details(details::Event::Mixed(id, mix))
                    });
                }
                details::Work::MixProblem(error) => {
                    let result = error.map_or(Ok(None), |e| Err(mixer::failure(&e)));
                    self.notices.finish(Action::Audio, None, result);
                }
                details::Work::Copy(path) => {
                    self.update_library(grid::Event::Card(CardAction::Copy(path)), context);
                }
                details::Work::CopyMix(path, mix) => {
                    self.outputs += 1;
                    context.spawn_background(move |_| {
                        let result = details::copy_mix(&path, &mix);
                        Message::MixCopied(path, result)
                    });
                }
                details::Work::Share(opened, share) => {
                    self.notices.0.remove(&Action::Share);
                    let completion = context.completion();
                    self.outputs += 1;
                    context.spawn_background(move |_| {
                        let result = share.run(|progress| {
                            _ = completion.clone().complete_with(move || {
                                Message::Details(details::Event::Sharing(opened, progress))
                            });
                        });
                        Message::Shared(opened, share, result)
                    });
                }
                details::Work::Restore(opened, path, keep) => {
                    self.outputs += 1;
                    context.spawn_background(move |_| {
                        let result = details::restore(&path, keep.as_deref());
                        Message::Restored(opened, path, result)
                    });
                }
                details::Work::Leave(notice) => {
                    if let Some((path, notice)) = notice {
                        self.notices.finish(
                            Action::Clip(ClipAction::Open),
                            Some(path),
                            Err(notice),
                        );
                    }
                    self.return_to_library(context);
                }
            }
        }
        self.follow_leaving();
    }

    fn run(
        &mut self,
        work: impl IntoIterator<Item = grid::Work>,
        context: &ComponentContext<Self>,
    ) {
        for work in work {
            match work {
                grid::Work::Session(session::Work::Wait) => {
                    self.library_timer = Some(
                        context
                            .set_timeout(session::INTERVAL, session_message(session::Event::Tick)),
                    );
                }
                // The settings page reads all settings itself.
                grid::Work::Session(session::Work::ShowFolder(_)) => {}
                grid::Work::Session(session::Work::Notify(action, path, result)) => {
                    self.notices
                        .finish(Action::Clip(action), Some(path), result);
                }
                grid::Work::Session(session::Work::NotifyBatch(action, result)) => {
                    self.notices.finish(Action::Clip(action), None, result);
                }
                grid::Work::Session(work) => {
                    if let session::Work::Rename(path, _) | session::Work::Delete(path) = &work {
                        self.update_details(details::Event::Release(path.clone()), context);
                    }
                    context.spawn_background(move |_| {
                        session_message(session::run(work).expect("all other work has a result"))
                    });
                }
                grid::Work::LoadThumbnail(clip) => {
                    context.spawn_background(move |_| {
                        let loaded = thumbnail::load(&clip, thumbnail::WIDTH);
                        // A file that can't be shown keeps its placeholder.
                        let image = loaded.frame.and_then(|frame| thumbnail::png(&frame).ok());
                        Message::Library(grid::Event::ThumbnailLoaded(
                            clip,
                            image.map(EncodedImage::new),
                            loaded.duration,
                        ))
                    });
                }
                grid::Work::Drag(files) => {
                    // Windows takes over the mouse until the drop, and handles the window's
                    // messages meanwhile. Here nothing of the window is in use.
                    _ = context.run_window(move |_| {
                        let dragged = platform::drag_files(&files)
                            .map_err(|e| ClipAction::Drag.failure(&e.to_string()));
                        Message::ActionDone(Action::Clip(ClipAction::Drag), dragged)
                    });
                }
                grid::Work::ChooseFolder => {
                    let owner = self.owner;
                    context.spawn_background(move |_| {
                        let folder = files::choose_folder("Move to folder", owner);
                        Message::Library(grid::Event::Folder(folder))
                    });
                }
                grid::Work::Open(clip) => {
                    self.notices.0.remove(&Action::Clip(ClipAction::Open));
                    let work = self.details.open(clip);
                    self.run_details(work, context);
                }
                grid::Work::WaitToPreview(number) => {
                    if hover::animations_enabled() {
                        let rested = Message::Library(grid::Event::Rested(number));
                        self.preview_timer =
                            Some(context.set_timeout(preview::HOVER_DELAY, rested));
                    }
                }
                grid::Work::Scroll(offset) => self.library.scroll_to(offset),
            }
        }
    }

    fn screenshots_only(&self) -> bool {
        match &self.recorder.state {
            RecorderState::Running(status) => !status.capabilities.replay,
            _ => self.library.screenshots_only(),
        }
    }

    fn navigation_item(&self, key: &str, icon: Symbol) -> NavigationViewItem {
        let page = Page::from_key(key).expect("navigation keys name a page");
        let updated = page == Page::Settings && self.settings.updates().is_available();
        NavigationViewItem::new()
            .tag(key)
            .icon(icon)
            .content(if updated {
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(8.0)
                    .children((
                        TextBlock::new().text(page.title()),
                        InfoBadge::new().vertical_alignment(VerticalAlignment::Center),
                    ))
                    .into()
            } else {
                View::from(page.title())
            })
            .automation_name(if updated {
                "Settings, update available"
            } else {
                page.title()
            })
            .is_selected(page == self.page && self.details.path().is_none())
    }

    fn page(&self, context: &mut ViewContext<Self>) -> View {
        let open = self.details.path();
        let favorite = open.is_some_and(|path| self.library.is_favorite(path));
        if let Some((heading, content)) = self.details.view(&self.elements, favorite, context) {
            let mut header = vec![keyed("details heading", heading)];
            header.extend(self.info_bars(context));
            return page_grid()
                .children((
                    StackPanel::new().spacing(16.0).keyed_children(header),
                    Grid::new()
                        .grid_row(1)
                        .keyed_children([keyed("details", content)]),
                ))
                .into();
        }
        let row = |heading: View, commands: View| {
            Grid::new()
                .columns([GridLength::STAR, GridLength::Auto])
                .min_height(36.0)
                .children((
                    heading,
                    Border::new()
                        .grid_column(1)
                        .vertical_alignment(VerticalAlignment::Center)
                        .content(commands),
                ))
        };
        let selection = match self.page {
            Page::Library(_) => self.library.selection_bar(context.callback(card_message)),
            Page::Uploads | Page::Settings => None,
        };
        let mut header = vec![if let Some((text, commands)) = selection {
            let text = title(&text)
                .text_trimming(TextTrimming::CharacterEllipsis)
                .automation_live_setting(AutomationLiveSetting::Polite);
            keyed("selection", row(text.into(), page_keys(context, commands)))
        } else {
            let commands = StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(8.0)
                .children(self.commands(context));
            let heading = match self.page {
                Page::Library(_) | Page::Uploads => title(self.page.title())
                    .text_trimming(TextTrimming::CharacterEllipsis)
                    .into(),
                Page::Settings => {
                    settings::heading(&self.settings, &self.settings_buttons, context)
                }
            };
            keyed("heading", row(heading, commands.into()))
        }];
        header.extend(self.info_bars(context));
        let header = StackPanel::new().spacing(16.0).keyed_children(header);

        let page = page_grid();
        match &self.page {
            Page::Library(_) => page
                .children((
                    header,
                    // The key gives each page its own scroll position.
                    Grid::new()
                        .grid_row(1)
                        .margin(Thickness::new(0.0, 8.0, 0.0, 0.0))
                        .keyed_children([keyed(
                            self.page.title(),
                            page_keys(context, self.library.page(self.screenshots_only())),
                        )]),
                ))
                .into(),
            Page::Uploads => {
                let pane = if self.narrow { 0.0 } else { PANE_WIDTH };
                let width = self.width - pane - 2.0 * PAGE_MARGIN;
                let act = context.callback(Message::Uploads);
                page.children((
                    header,
                    Grid::new()
                        .grid_row(1)
                        .margin(Thickness::new(0.0, 8.0, 0.0, 0.0))
                        .keyed_children([keyed(
                            self.page.title(),
                            uploads_view::page(&self.uploads, width, &act),
                        )]),
                ))
                .into()
            }
            Page::Settings => {
                let running = !matches!(self.recorder.state, RecorderState::NotRunning);
                let run = context.callback(Message::Key);
                let content = page.rows([GridLength::Auto, GridLength::STAR, GridLength::Auto]);
                let bar = settings::bar(&self.settings, &self.settings_buttons, running, context)
                    .map(|bar| {
                        let bar = Border::new()
                            .max_width(SETTINGS_WIDTH)
                            .margin(Thickness::new(0.0, 8.0, 0.0, 16.0))
                            .content(bar);
                        keyed("bar", bar)
                    });
                let section = self.settings.section();
                let content = content.children((
                    header.max_width(SETTINGS_WIDTH),
                    // The key gives each section its own scroll position.
                    Grid::new().grid_row(1).keyed_children([keyed(
                        match self.settings.setup_step() {
                            Some(step) => format!("{step:?}"),
                            None => section.map_or("Settings", Section::title).into(),
                        },
                        // ScrollViewer misplaces content that has a maximum width of its own.
                        ScrollViewer::new().content(
                            Grid::new().children((Border::new()
                                .max_width(SETTINGS_WIDTH)
                                .padding(Thickness::new(0.0, 20.0, 0.0, PAGE_MARGIN))
                                .content(settings::page(
                                    &self.settings,
                                    &self.settings_buttons,
                                    &self.recorder.state,
                                    context,
                                )),)),
                        ),
                    )]),
                    Grid::new().grid_row(2).keyed_children(bar),
                ));
                let focus = if self.settings.recording.is_some() {
                    Focus::Recording
                } else {
                    Focus::Settings
                };
                Border::new()
                    .on_preview_key_down(keys::on_key(focus, move |command| run.call(command)))
                    .content(content)
                    .into()
            }
        }
    }

    fn commands(&self, context: &ViewContext<Self>) -> Vec<View> {
        if !matches!(self.page, Page::Library(_)) {
            return Vec::new();
        }
        let mut commands = Vec::new();
        match &self.recorder.state {
            RecorderState::NotRunning => commands.push(
                Button::new()
                    .style(ButtonStyle::Accent)
                    .content("Start recorder")
                    .on_click(context.callback(|()| Message::StartRecorder))
                    .into(),
            ),
            RecorderState::Running(status) => {
                if !status.capabilities.screenshot_modes.is_empty() {
                    commands.push(screenshot_button(
                        status.capabilities.screenshot_modes.clone(),
                        context,
                    ));
                }
                if status.capabilities.replay {
                    let games = self.library.games();
                    commands.push(self.source.button(&status.choice, games, context));
                    commands.push(
                        Button::new()
                            .style(ButtonStyle::Accent)
                            .content("Save clip")
                            .is_enabled(status.recording && !self.saving_clip)
                            .on_click(context.callback(|()| Message::SaveClip))
                            .into(),
                    );
                }
            }
            RecorderState::Connecting | RecorderState::Unreachable(_) => {}
        }
        // The game filter has its own arrow keys.
        let filter = self.library.game_filter(context).into_iter();
        let commands = commands
            .into_iter()
            .map(|command| page_keys(context, command));
        filter.chain(commands).collect()
    }

    fn info_bars(&self, context: &ViewContext<Self>) -> Vec<KeyedView> {
        let problem = match &self.recorder.state {
            RecorderState::Unreachable(e) => Some(("Recorder unreachable", e)),
            RecorderState::Running(status) => {
                status.error.as_ref().map(|e| ("Recording stopped", e))
            }
            RecorderState::Connecting | RecorderState::NotRunning => None,
        };
        let mut bars = Vec::new();
        if let Some((title, reason)) = problem {
            bars.push(keyed(
                "problem",
                InfoBar::new()
                    .severity(InfoBarSeverity::Error)
                    .title(title)
                    .message(reason)
                    .is_closable(false)
                    .is_open(true),
            ));
        }
        for (&action, notice) in &self.notices.0 {
            let bar = InfoBar::new()
                .severity(notice.severity)
                .message(&notice.text)
                .is_open(true)
                .on_closed(context.callback(move |()| Message::DismissNotice(action)));
            let saved = notice.clip.as_ref().filter(|path| {
                let found = || matches!(self.library.find(path), Some(Some(_)));
                action == Action::SaveCopy && self.details.path() != Some(path) && found()
            });
            // InfoBar has a place for a button, but windows-reactor doesn't offer it.
            let open = saved.cloned().map(|path| {
                let button = Button::new().grid_column(1).content("Open").on_click(
                    context.callback(move |()| card_message(CardAction::Open(path.clone()))),
                );
                keyed("open", button)
            });
            bars.push(keyed(
                format!("{action:?}"),
                Grid::new()
                    .columns([GridLength::STAR, GridLength::Auto])
                    .column_spacing(8.0)
                    .keyed_children([keyed("bar", bar)].into_iter().chain(open)),
            ));
        }
        for (action, error) in self.settings.errors() {
            bars.push(keyed(
                format!("settings {action:?}"),
                InfoBar::new()
                    .severity(InfoBarSeverity::Error)
                    .message(error)
                    .is_open(true)
                    .on_closed(context.callback(move |()| {
                        Message::Settings(settings::Event::DismissError(action))
                    })),
            ));
        }
        bars
    }
}

fn status(starts: u32) -> Message {
    let state = query_status();
    let windows = match &state {
        RecorderState::Running(status) if status.capabilities.replay => source::windows(),
        _ => Vec::new(),
    };
    Message::Status(starts, state, windows)
}

fn send_source(choice: Option<SourceChoice>, context: &ComponentContext<Shell>) {
    if let Some(choice) = choice {
        context.spawn_background(move |_| Message::SourceSent(source::send(choice)));
    }
}

fn session_message(event: session::Event) -> Message {
    Message::Library(grid::Event::Session(event))
}

pub fn card_message(action: CardAction) -> Message {
    Message::Library(grid::Event::Card(action))
}

pub fn title(text: &str) -> TextBlock {
    TextBlock::new()
        .text(text)
        .font_size(TITLE_SIZE)
        .font_weight(FontWeight::SEMI_BOLD)
        .automation_heading_level(AutomationHeadingLevel::Level1)
}

fn page_grid() -> Grid {
    Grid::new()
        .rows([GridLength::Auto, GridLength::STAR])
        .margin(Thickness::new(PAGE_MARGIN, 8.0, PAGE_MARGIN, 0.0))
}

/// Lets the arrow keys reach the clips from a part of a library page.
fn page_keys(context: &ViewContext<Shell>, content: View) -> View {
    let run = context.callback(|command| card_message(CardAction::Key(command)));
    Border::new()
        .on_preview_key_down(keys::on_key(Focus::Page, move |command| run.call(command)))
        .content(content)
        .into()
}

fn screenshot_button(modes: Vec<Mode>, context: &ViewContext<Shell>) -> View {
    let items = recorder::captures(&modes)
        .map(|capture| MenuItem::item(capture.label, capture.label))
        .collect::<Vec<_>>();
    let menu = Menu::new(
        items,
        context.callback(move |key: Key| {
            let capture = recorder::captures(&modes)
                .find(|capture| key.as_str() == Some(capture.label))
                .expect("the menu only offers captures");
            Message::Capture(capture)
        }),
    );
    DropDownButton::new().content("Screenshot").menu(menu)
}

#[cfg(test)]
mod tests {
    use protocol::Status;

    use super::*;

    #[test]
    fn navigation_keys_map_to_pages() {
        for (key, page) in [
            ("library", Page::Library(Filter::All)),
            ("clips", Page::Library(Filter::Clips)),
            ("screenshots", Page::Library(Filter::Screenshots)),
            ("favorites", Page::Library(Filter::Favorites)),
            ("uploads", Page::Uploads),
            ("settings", Page::Settings),
        ] {
            assert_eq!(Page::from_key(key), Some(page), "{key}");
        }
        assert_eq!(Page::from_key("unknown"), None);
    }

    #[test]
    fn leaving_during_an_export_asks_first() {
        let open = || Message::Library(grid::Event::Card(CardAction::Open("b.mp4".into())));
        for message in [
            Message::Navigate(Some(Page::Settings)),
            Message::Search("a".into()),
            Message::Key(Command::Back),
            Message::Key(Command::Settings),
            Message::Key(Command::Cancel),
            Message::CloseRequested,
            open(),
        ] {
            assert!(message.leaves(false));
        }
        for message in [
            Message::Navigate(None),
            Message::Key(Command::Search),
            Message::Key(Command::PlayPause),
            Message::QueryStatus,
        ] {
            assert!(!message.leaves(false));
        }
        // Escape only stops editing.
        assert!(!Message::Key(Command::Cancel).leaves(true));
    }

    #[test]
    fn leaving_with_marks_asks_first() {
        let back = Message::Key(Command::Back);
        let cancel = Message::Key(Command::Cancel);
        for message in [&back, &cancel, &Message::CloseRequested] {
            assert!(message.asks(true, false, true));
            assert!(!message.asks(true, false, false));
        }
        assert!(back.asks(true, true, false));
        assert!(!cancel.asks(true, true, false));
        assert!(!Message::Key(Command::Undo).asks(true, true, true));
    }

    #[test]
    fn leaving_with_pending_changes_asks_first() {
        for message in [
            Message::Key(Command::Back),
            Message::Key(Command::Cancel),
            Message::Key(Command::Settings),
            Message::Key(Command::Search),
            Message::Settings(settings::Event::Close),
            Message::Navigate(Some(Page::Library(Filter::All))),
            Message::CloseRequested,
        ] {
            assert!(message.leaves_settings());
        }
        for message in [
            Message::Settings(settings::Event::Apply),
            Message::Navigate(None),
            // Typing a search stays on the page.
            Message::Search("a".into()),
        ] {
            assert!(!message.leaves_settings());
        }
    }

    #[test]
    fn a_status_from_before_the_recorder_started_is_ignored() {
        let mut recorder = Recorder::default();
        let before = recorder.starts;
        recorder.starting();
        recorder.apply(before, RecorderState::NotRunning);
        assert!(matches!(recorder.state, RecorderState::Connecting));
        recorder.apply(recorder.starts, RecorderState::NotRunning);
        assert!(matches!(recorder.state, RecorderState::NotRunning));
    }

    #[test]
    fn a_status_from_before_the_source_changed_is_ignored() {
        let auto = || RecorderState::Running(Box::default());
        let mut recorder = Recorder::default();
        recorder.apply(0, auto());
        recorder.set_choice(SourceChoice::Monitor);
        recorder.apply(0, auto());
        let RecorderState::Running(status) = &recorder.state else {
            panic!("the recorder runs");
        };
        assert_eq!(status.choice, SourceChoice::Monitor);
    }

    #[test]
    fn only_a_new_clip_calls_for_a_scan() {
        let running = |clip: Option<&str>| {
            RecorderState::Running(Box::new(Status {
                last_clip: clip.map(PathBuf::from),
                ..Status::default()
            }))
        };
        let mut recorder = Recorder::default();
        assert!(!recorder.apply(0, running(None)));
        assert!(recorder.apply(0, running(Some("a.mp4"))));
        assert!(!recorder.apply(0, running(Some("a.mp4"))));
        assert!(!recorder.apply(1, running(Some("b.mp4"))));
        assert!(recorder.apply(0, running(Some("b.mp4"))));
        assert!(!recorder.apply(0, RecorderState::NotRunning));
    }

    #[test]
    fn another_clip_does_not_clear_an_error() {
        let mut notices = Notices::default();
        let [a, b] = ["a.png", "b.png"].map(|name| Some(PathBuf::from(name)));
        notices.finish(
            Action::Clip(ClipAction::Favorite),
            a.clone(),
            Err("denied".into()),
        );
        notices.finish(Action::Clip(ClipAction::Favorite), b, Ok(None));
        assert_eq!(notices.0.len(), 1);
        notices.finish(Action::Clip(ClipAction::Favorite), a, Ok(None));
        assert!(notices.0.is_empty());
    }

    #[test]
    fn only_the_same_action_clears_an_error() {
        let mut notices = Notices::default();
        let texts = |notices: &Notices| {
            let texts = notices.0.values().map(|notice| notice.text.clone());
            texts.collect::<Vec<_>>()
        };
        notices.finish(Action::StartRecorder, None, Err("missing".into()));
        notices.finish(Action::Screenshot, None, Ok(None));
        notices.finish(Action::SaveClip, None, Ok(Some("Saved Match.mp4".into())));
        assert_eq!(texts(&notices), ["missing", "Saved Match.mp4"]);

        notices.finish(Action::SaveClip, None, Err("disk full".into()));
        notices.finish(Action::StartRecorder, None, Ok(None));
        assert_eq!(texts(&notices), ["disk full"]);
    }
}
