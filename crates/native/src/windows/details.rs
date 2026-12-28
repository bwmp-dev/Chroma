use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;

use library::clips::{self, Clip};
use library::editing::{MIN_TRIM, filmstrip_times, set_edge};
use library::{platform, thumbnail};
use media::frame::{Frame, frame_at};
use media::player::{Player, PlayerEvent};
use media::trim::{ClipInfo, probe};
use windows_reactor::*;

use super::card::CardAction;
use super::keys::{self, Command, Focus};
use super::shell::{self, Message, PAGE_MARGIN, SECONDARY_OPACITY, Shell};
use super::surface::{Bgra, Surface, SurfaceInput};
use super::timeline::{END_TOLERANCE, Timeline, TimelineChange, TimelineInput};

const VIDEO_WIDTH: u32 = 1920;
/// The longest side of a screenshot on the page.
const PHOTO_SIZE: u32 = 2560;
const STRIP_WIDTH: u32 = 160;
/// How far the arrow keys seek, in seconds.
pub const STEP: f64 = 5.0;

const PLAY_GLYPH: &str = "\u{E768}";
const PAUSE_GLYPH: &str = "\u{E769}";

/// What `Shell` must do after an event. Results come back in `Event::Loaded` with the number
/// given here.
#[derive(Debug, PartialEq)]
pub enum Work {
    Probe(u32, PathBuf),
    Frame(u32, PathBuf, f64),
    Photo(u32, PathBuf),
    /// Open the clip in a player, which starts paused, with these audio tracks.
    OpenPlayer(u32, PathBuf, Vec<u32>),
    Play,
    Pause,
    Seek(f64),
    ClosePlayer,
    /// Decode the next picture of the trim strip.
    Strip(u32, PathBuf, f64),
    /// Save a copy of this part of the clip. The number comes back in `Event::Trimmed`.
    Trim(u32, PathBuf, (f64, f64)),
    /// Return to the library, because this clip is gone. With a notice unless the user deleted it.
    Leave(Option<(PathBuf, String)>),
}

pub enum Loaded {
    Info(Result<ClipInfo, String>),
    Frame(Result<Bgra, String>),
    /// The picture and the size of its file's image.
    Photo(Result<(Bgra, (u32, u32)), String>),
    /// None if the picture couldn't be decoded.
    Strip(Option<EncodedImage>),
    Player(PlayerEvent),
}

pub enum Event {
    Loaded(u32, Loaded),
    TogglePlay,
    Seek(f64),
    /// Seek by this many seconds.
    Step(f64),
    /// Start or stop choosing a part of the clip to save.
    Edit(bool),
    Timeline(TimelineChange),
    /// The text now in the box of the start (or else the end) time.
    Type(bool, String),
    /// Use what was typed.
    EnterTime,
    SaveCopy,
    /// Whether the copy was saved.
    Trimmed(u32, bool),
    /// This file is about to be renamed or deleted, so nothing may hold it open.
    Release(PathBuf),
    /// The rename or delete failed.
    Kept(PathBuf),
    /// The old and new path.
    Renamed(PathBuf, PathBuf),
    /// What the clips folder now has at the clip's path.
    Found(Option<Clip>),
}

struct Open {
    clip: Clip,
    info: Option<ClipInfo>,
    size: Option<(u32, u32)>,
    image: Option<Rc<Bgra>>,
    problem: Option<String>,
    /// In seconds.
    position: f64,
    playing: bool,
    player: bool,
    /// Whether the player has reported the state in `playing`. Its earlier reports are out of
    /// date.
    settled: bool,
    /// Whether the user chose `position`, which is then more exact than the player's.
    sought: bool,
    /// The time of the frame being decoded.
    decoding: Option<f64>,
    /// The time of the frame to decode next.
    wanted: Option<f64>,
    /// Whether the file is being renamed or deleted.
    released: bool,
    edit: Option<Edit>,
    /// The pictures of the trim strip loaded so far.
    strip: Vec<Option<EncodedImage>>,
    strip_loading: bool,
}

/// The part of a clip being chosen to save as a copy.
struct Edit {
    range: (f64, f64),
    /// What is being typed as the start (or else the end), until it is entered.
    typed: Option<(bool, String)>,
    saving: bool,
}

/// The page of one clip or screenshot.
#[derive(Default)]
pub struct Details {
    open: Option<Open>,
    /// Raised to ignore the results of work that is no longer wanted.
    generation: u32,
    opened: u32,
    play_button: ElementRef<Button>,
    picture: ElementRef<Border>,
}

impl Details {
    pub fn path(&self) -> Option<&Path> {
        Some(&self.open.as_ref()?.clip.path)
    }

    pub fn is_editing(&self) -> bool {
        self.open.as_ref().is_some_and(|open| open.edit.is_some())
    }

    pub fn open(&mut self, clip: Clip) -> Vec<Work> {
        let mut work = self.close();
        self.opened += 1;
        let open = self.open.insert(Open {
            clip,
            info: None,
            size: None,
            image: None,
            problem: None,
            position: 0.0,
            playing: false,
            player: false,
            settled: false,
            sought: false,
            decoding: None,
            wanted: None,
            released: false,
            edit: None,
            strip: Vec::new(),
            strip_loading: false,
        });
        work.extend(open.load(self.generation));
        work
    }

    pub fn close(&mut self) -> Vec<Work> {
        self.generation += 1;
        let open = self.open.take();
        let player = open.is_some_and(|open| open.player);
        player.then_some(Work::ClosePlayer).into_iter().collect()
    }

    pub fn handle(&mut self, event: Event) -> Vec<Work> {
        let Some(open) = &mut self.open else {
            return Vec::new();
        };
        match event {
            Event::Loaded(id, loaded) if id == self.generation => open.loaded(loaded, id),
            Event::Loaded(..) => Vec::new(),
            Event::TogglePlay => open.toggle_play(self.generation),
            Event::Seek(seconds) => open.seek(seconds, self.generation),
            Event::Step(seconds) => open.seek(open.position + seconds, self.generation),
            Event::Edit(true) => open.start_editing(self.generation),
            Event::Edit(false) => {
                open.edit.take_if(|edit| !edit.saving);
                Vec::new()
            }
            Event::Timeline(TimelineChange::Position(seconds)) => {
                open.seek(seconds, self.generation)
            }
            Event::Timeline(TimelineChange::Start(seconds)) => {
                open.move_edge(true, seconds, self.generation)
            }
            Event::Timeline(TimelineChange::End(seconds)) => {
                open.move_edge(false, seconds, self.generation)
            }
            Event::Type(start, text) => {
                if let Some(edit) = &mut open.edit {
                    let shown = text == clips::format_time(edit.edge(start));
                    edit.typed = (!shown).then_some((start, text));
                }
                Vec::new()
            }
            Event::EnterTime => open.enter_time(self.generation),
            Event::SaveCopy if open.can_save() => {
                let path = open.clip.path.clone();
                let edit = open.edit.as_mut().expect("something to save");
                edit.saving = true;
                vec![Work::Trim(self.opened, path, edit.range)]
            }
            Event::SaveCopy => Vec::new(),
            Event::Trimmed(opened, saved) => {
                if opened == self.opened {
                    if saved {
                        open.edit = None;
                    } else if let Some(edit) = &mut open.edit {
                        edit.saving = false;
                    }
                }
                Vec::new()
            }
            Event::Release(path) if path == open.clip.path => {
                self.generation += 1;
                open.release()
            }
            Event::Kept(path) if path == open.clip.path => {
                open.released = false;
                open.resume(self.generation)
            }
            Event::Renamed(old, new) if old == open.clip.path => {
                open.clip.path = new;
                open.released = false;
                open.resume(self.generation)
            }
            Event::Release(_) | Event::Kept(_) | Event::Renamed(..) => Vec::new(),
            Event::Found(Some(clip)) => {
                let same = |clip: &Clip| (clip.modified, clip.size);
                let changed = same(&clip) != same(&open.clip);
                open.clip = clip;
                if !changed || open.released {
                    return Vec::new();
                }
                self.generation += 1;
                let mut work = open.release();
                open.released = false;
                open.info = None;
                open.problem = None;
                open.edit = None;
                open.strip.clear();
                if open.clip.screenshot() {
                    open.image = None;
                }
                work.extend(open.load(self.generation));
                work
            }
            Event::Found(None) => {
                let notice = (!open.released).then(|| {
                    let name = &open.clip.name;
                    (
                        open.clip.path.clone(),
                        format!("{name} is no longer in the clips folder"),
                    )
                });
                let mut work = self.close();
                work.push(Work::Leave(notice));
                work
            }
        }
    }

    /// What a command does to the clip's file.
    pub fn action(&self, command: Command) -> Option<CardAction> {
        let action = match command {
            Command::Copy => CardAction::Copy,
            Command::Rename => CardAction::Rename,
            Command::Delete => CardAction::Delete,
            _ => return None,
        };
        Some(action(self.path()?.into()))
    }

    /// The heading and the content below it. None if no clip is open.
    pub fn view(&self, favorite: bool, context: &mut ViewContext<Shell>) -> Option<(View, View)> {
        let open = self.open.as_ref();
        let target = open.map(|open| (self.opened, open.has_player(), open.edit.is_some()));
        let (play_button, picture) = (self.play_button.clone(), self.picture.clone());
        context.use_effect("details focus", target, move || {
            _ = match target? {
                // The trim strip takes the focus itself.
                (_, _, true) => return None,
                (_, true, _) => play_button.request_focus(),
                (_, false, _) => picture.request_focus(),
            };
            None
        });
        let open = open?;
        Some((
            open.heading(favorite, context),
            open.content(&self.play_button, &self.picture, context),
        ))
    }
}

impl Edit {
    /// The start, or else the end.
    fn edge(&self, start: bool) -> f64 {
        if start { self.range.0 } else { self.range.1 }
    }

    /// The text in the box of the start (or else the end) time.
    fn text(&self, start: bool) -> String {
        match &self.typed {
            Some((edge, text)) if *edge == start => text.clone(),
            _ => clips::format_time(self.edge(start)),
        }
    }
}

impl Open {
    /// Whether the clip can be played, as far as is known.
    fn has_player(&self) -> bool {
        !self.clip.screenshot() && (self.info.is_some() || self.problem.is_none())
    }

    fn duration(&self) -> f64 {
        self.info.as_ref().map_or(0.0, |info| info.duration)
    }

    /// Loads the first thing that is missing.
    fn load(&mut self, id: u32) -> Option<Work> {
        let path = || self.clip.path.clone();
        if self.clip.screenshot() {
            let missing = self.image.is_none() && self.problem.is_none();
            return missing.then(|| Work::Photo(id, path()));
        }
        if self.info.is_none() {
            return self.problem.is_none().then(|| Work::Probe(id, path()));
        }
        if self.decoding.is_some() || self.released {
            return None;
        }
        let seconds = self.wanted.take()?;
        self.decoding = Some(seconds);
        Some(Work::Frame(id, path(), seconds))
    }

    fn load_strip(&mut self, id: u32) -> Option<Work> {
        if self.edit.is_none() || self.strip_loading || self.released {
            return None;
        }
        let info = self.info.as_ref()?;
        let times = filmstrip_times(info.duration, &info.keyframes);
        let &seconds = times.get(self.strip.len())?;
        self.strip_loading = true;
        Some(Work::Strip(id, self.clip.path.clone(), seconds))
    }

    /// Loads what is missing after the file was in use.
    fn resume(&mut self, id: u32) -> Vec<Work> {
        let work = self.load(id).into_iter();
        work.chain(self.load_strip(id)).collect()
    }

    fn start_editing(&mut self, id: u32) -> Vec<Work> {
        if self.info.is_none() || self.edit.is_some() {
            return Vec::new();
        }
        self.edit = Some(Edit {
            range: (0.0, self.duration()),
            typed: None,
            saving: false,
        });
        self.load_strip(id).into_iter().collect()
    }

    /// Moves the start, or else the end, and shows the picture there.
    fn move_edge(&mut self, start: bool, seconds: f64, id: u32) -> Vec<Work> {
        let duration = self.duration();
        let Some(edit) = self.edit.as_mut().filter(|edit| !edit.saving) else {
            return Vec::new();
        };
        edit.typed.take_if(|(edge, _)| *edge == start);
        let range = set_edge(edit.range, start, seconds, duration);
        if range == edit.range {
            return Vec::new();
        }
        edit.range = range;
        let seconds = edit.edge(start);
        self.seek(seconds, id)
    }

    fn enter_time(&mut self, id: u32) -> Vec<Work> {
        let typed = self.edit.as_mut().and_then(|edit| edit.typed.take());
        match typed.map(|(start, text)| (start, clips::parse_time(&text))) {
            Some((start, Some(seconds))) => self.move_edge(start, seconds, id),
            _ => Vec::new(),
        }
    }

    fn can_save(&self) -> bool {
        self.edit.as_ref().is_some_and(|edit| {
            let (start, end) = edit.range;
            let whole = start <= END_TOLERANCE && end >= self.duration() - END_TOLERANCE;
            !whole && !edit.saving && !self.released && end - start > MIN_TRIM / 2.0
        })
    }

    /// Stops using the file. What was loading can be loaded again.
    fn release(&mut self) -> Vec<Work> {
        self.wanted = self.wanted.or(self.decoding.take());
        self.playing = false;
        self.released = true;
        self.strip_loading = false;
        self.close_player()
    }

    fn close_player(&mut self) -> Vec<Work> {
        let open = std::mem::take(&mut self.player);
        open.then_some(Work::ClosePlayer).into_iter().collect()
    }

    fn loaded(&mut self, loaded: Loaded, id: u32) -> Vec<Work> {
        match loaded {
            Loaded::Info(Ok(info)) => {
                self.size = Some((info.width, info.height));
                self.position = self.position.min(info.duration);
                self.info = Some(info);
                if self.playing {
                    return self.play(id);
                }
                self.wanted = Some(self.position);
                self.load(id).into_iter().collect()
            }
            Loaded::Info(Err(e)) => {
                self.playing = false;
                self.problem = Some(format!("Couldn't read this clip: {e}"));
                Vec::new()
            }
            Loaded::Frame(result) => {
                self.decoding = None;
                // The player shows its own frames.
                if !self.player {
                    match result {
                        Ok(image) => {
                            self.image = Some(Rc::new(image));
                            self.problem = None;
                        }
                        Err(e) => self.problem = Some(format!("Couldn't show this clip: {e}")),
                    }
                }
                self.load(id).into_iter().collect()
            }
            Loaded::Photo(Ok((image, size))) => {
                self.image = Some(Rc::new(image));
                self.size = Some(size);
                Vec::new()
            }
            Loaded::Photo(Err(e)) => {
                self.problem = Some(format!("Couldn't open this screenshot: {e}"));
                Vec::new()
            }
            Loaded::Strip(picture) => {
                self.strip_loading = false;
                self.strip.push(picture);
                self.load_strip(id).into_iter().collect()
            }
            Loaded::Player(event) if self.player => self.played(event),
            Loaded::Player(_) => Vec::new(),
        }
    }

    fn played(&mut self, event: PlayerEvent) -> Vec<Work> {
        match event {
            PlayerEvent::Frame(frame) => self.image = Some(Rc::new(frame.into())),
            PlayerEvent::Status { time, playing, .. } => {
                if self.settled && self.playing && !playing {
                    self.playing = false;
                    self.position = self.duration();
                    self.sought = true;
                }
                self.settled |= self.playing == playing;
                if self.settled && !self.sought {
                    self.position = time.min(self.duration());
                    let end = self.edit.as_ref().map(|edit| edit.range.1);
                    if let Some(end) = end.filter(|&end| self.playing && time >= end) {
                        return self.pause_at(end);
                    }
                }
            }
            PlayerEvent::Error(e) => {
                self.playing = false;
                self.problem = Some(format!("Couldn't play this clip: {e}"));
                return self.close_player();
            }
        }
        Vec::new()
    }

    /// Pauses the open player and shows the picture at a time.
    fn pause_at(&mut self, seconds: f64) -> Vec<Work> {
        let mut work = Vec::new();
        self.position = seconds;
        self.sought = true;
        if self.playing {
            self.playing = false;
            self.settled = false;
            work.push(Work::Pause);
        }
        work.push(Work::Seek(seconds));
        work
    }

    fn toggle_play(&mut self, id: u32) -> Vec<Work> {
        if !self.has_player() || self.released {
            return Vec::new();
        }
        self.settled = false;
        if self.playing {
            self.playing = false;
            return if self.player {
                vec![Work::Pause]
            } else {
                Vec::new()
            };
        }
        self.playing = true;
        // Otherwise it starts once the clip is read.
        if self.info.is_some() {
            self.play(id)
        } else {
            Vec::new()
        }
    }

    fn play(&mut self, id: u32) -> Vec<Work> {
        let mut work = Vec::new();
        self.problem = None;
        self.wanted = None;
        self.settled = false;
        let whole = (0.0, self.duration());
        let (start, end) = self.edit.as_ref().map_or(whole, |edit| edit.range);
        if !(start..end).contains(&self.position) {
            self.position = start;
            self.sought = true;
        }
        if !self.player {
            self.player = true;
            self.sought = true;
            let info = self.info.as_ref();
            let tracks = info.map_or_else(Vec::new, |info| info.audio_indices.clone());
            work.push(Work::OpenPlayer(id, self.clip.path.clone(), tracks));
        }
        if self.sought {
            work.push(Work::Seek(self.position));
        }
        self.sought = false;
        work.push(Work::Play);
        work
    }

    /// Shows the picture at a time, paused.
    fn seek(&mut self, seconds: f64, id: u32) -> Vec<Work> {
        if self.info.is_none() || self.clip.screenshot() {
            return Vec::new();
        }
        let seconds = seconds.clamp(0.0, self.duration());
        if self.player {
            return self.pause_at(seconds);
        }
        self.position = seconds;
        self.sought = true;
        self.wanted = Some(seconds);
        self.load(id).into_iter().collect()
    }

    fn details(&self) -> String {
        let clip = &self.clip;
        let mut details = format!("{} · {}", clip.recorded_at(), clip.size_label());
        if let Some((width, height)) = self.size {
            details += &format!(" · {width}×{height}");
        }
        details
    }

    fn heading(&self, favorite: bool, context: &ViewContext<Shell>) -> View {
        let act = |action: fn(PathBuf) -> CardAction| {
            let path = self.clip.path.clone();
            context.callback(move |()| shell::card_message(action(path.clone())))
        };
        let button = |label: &str, icon, action| {
            AppBarButton::new()
                .label(label)
                .icon(icon)
                .on_click(act(action))
        };
        let (favorite_label, favorite_icon) = if favorite {
            ("Remove from favorites", Symbol::SolidStar)
        } else {
            ("Add to favorites", Symbol::OutlineStar)
        };
        let mut primary = vec![
            button(favorite_label, favorite_icon, CardAction::Favorite),
            button("Copy", Symbol::Copy, CardAction::Copy),
        ];
        if self.has_player() {
            primary.push(
                AppBarButton::new()
                    .label("Edit")
                    .icon(Symbol::Edit)
                    .is_enabled(self.info.is_some() && self.edit.is_none())
                    .on_click(context.callback(|()| Message::Details(Event::Edit(true)))),
            );
        }
        let commands = CommandBar::new()
            .primary_commands(primary.into_iter().map(View::from).collect::<Vec<_>>())
            .secondary_commands((
                button("Rename", Symbol::Rename, CardAction::Rename),
                button(platform::REVEAL_LABEL, Symbol::Folder, CardAction::Reveal),
                button(
                    "Open in default app",
                    Symbol::OpenFile,
                    CardAction::OpenInApp,
                ),
                button("Delete", Symbol::Delete, CardAction::Delete),
            ));
        Grid::new()
            .columns([GridLength::STAR, GridLength::Auto])
            .column_spacing(16.0)
            .children((
                StackPanel::new().children((
                    shell::title(&self.clip.display_title())
                        .text_trimming(TextTrimming::CharacterEllipsis),
                    TextBlock::new()
                        .text(self.details())
                        .opacity(SECONDARY_OPACITY)
                        .text_trimming(TextTrimming::CharacterEllipsis),
                )),
                Border::new()
                    .grid_column(1)
                    .on_preview_key_down(on_key(Focus::Commands, context))
                    .content(commands),
            ))
            .into()
    }

    fn content(
        &self,
        play_button: &ElementRef<Button>,
        picture: &ElementRef<Border>,
        context: &ViewContext<Shell>,
    ) -> View {
        let kind = if self.clip.screenshot() {
            "Screenshot"
        } else {
            "Video"
        };
        let name = format!("{kind} {}", self.clip.display_title());
        let surface = View::component::<Surface>(SurfaceInput {
            image: self.image.clone().filter(|_| self.problem.is_none()),
            name: name.clone(),
        });
        let mut layers = vec![keyed("picture", surface)];
        if let Some(problem) = &self.problem {
            let text = TextBlock::new()
                .text(problem)
                .max_width(480.0)
                .text_wrapping(TextWrapping::Wrap)
                .text_alignment(TextAlignment::Center)
                .horizontal_alignment(HorizontalAlignment::Center)
                .vertical_alignment(VerticalAlignment::Center)
                .automation_live_setting(AutomationLiveSetting::Assertive);
            layers.push(keyed("problem", text));
        } else if self.image.is_none() {
            layers.push(keyed("loading", ProgressRing::new()));
        }
        // Without a player the picture takes the keyboard focus, so the page's keys still work.
        let mut focusable = Border::new()
            .element_ref(picture)
            .is_tab_stop(!self.has_player())
            .on_preview_key_down(on_key(Focus::Player, context))
            .content(Grid::new().keyed_children(layers));
        if !self.has_player() {
            focusable = focusable.automation_name(name);
        }
        let mut parts = vec![keyed("picture", focusable)];
        if self.has_player() {
            parts.push(keyed("player", self.player(play_button, context)));
        }
        if let Some(edit) = &self.edit {
            parts.push(keyed("trim", self.trim(edit, context)));
        }
        Grid::new()
            .rows([GridLength::STAR, GridLength::Auto, GridLength::Auto])
            .margin(Thickness::new(0.0, 16.0, 0.0, PAGE_MARGIN))
            .row_spacing(12.0)
            .keyed_children(parts)
            .into()
    }

    fn player(&self, play_button: &ElementRef<Button>, context: &ViewContext<Shell>) -> View {
        let (glyph, label) = if self.playing {
            (PAUSE_GLYPH, "Pause")
        } else {
            (PLAY_GLYPH, "Play")
        };
        let duration = self.duration();
        let time = |seconds| clips::format_duration(seconds);
        let play = Border::new()
            .vertical_alignment(VerticalAlignment::Center)
            .on_preview_key_down(on_key(Focus::Player, context))
            .content(
                Button::new()
                    .element_ref(play_button)
                    .automation_name(label)
                    .on_click(context.callback(|()| Message::Details(Event::TogglePlay)))
                    .content(FontIcon::new().glyph(glyph).font_size(16.0))
                    .tooltip(label),
            );
        let position = if let Some(edit) = &self.edit {
            let strip = View::component::<Timeline>(TimelineInput {
                duration,
                range: edit.range,
                position: self.position,
                frames: self.strip.clone(),
                is_enabled: !edit.saving,
                on_change: context.callback(|change| Message::Details(Event::Timeline(change))),
            });
            keyed(
                "strip",
                Border::new()
                    .grid_column(1)
                    .on_preview_key_down(on_key(Focus::Strip, context))
                    .content(strip),
            )
        } else {
            let slider = Slider::new()
                .automation_name("Position in seconds")
                .step_frequency(0.1)
                .maximum(duration)
                .value(self.position)
                .is_enabled(self.info.is_some())
                .on_value_changed(
                    context.callback(|seconds| Message::Details(Event::Seek(seconds))),
                );
            keyed(
                "position",
                Border::new()
                    .grid_column(1)
                    .vertical_alignment(VerticalAlignment::Center)
                    .on_preview_key_down(on_key(Focus::Player, context))
                    .content(slider),
            )
        };
        let time = TextBlock::new()
            .grid_column(2)
            .text(format!("{} / {}", time(self.position), time(duration)))
            .vertical_alignment(VerticalAlignment::Center);
        Grid::new()
            .grid_row(1)
            .columns([GridLength::Auto, GridLength::STAR, GridLength::Auto])
            .column_spacing(12.0)
            .keyed_children([keyed("play", play), position, keyed("time", time)])
            .into()
    }

    /// The exact times of the part to save, and the buttons to do so.
    fn trim(&self, edit: &Edit, context: &ViewContext<Shell>) -> View {
        let label = |text: &str| {
            TextBlock::new()
                .text(text)
                .vertical_alignment(VerticalAlignment::Center)
        };
        let time_box = |start: bool, name: &str| {
            let enter = context.callback(|()| Message::Details(Event::EnterTime));
            let left = enter.clone();
            Border::new()
                .on_preview_key_down(RoutedCallback::new(move |event: KeyEventInfo| {
                    let entered = event.key == VirtualKey::ENTER;
                    if entered {
                        enter.call(());
                    }
                    entered
                }))
                .on_lost_focus(move |_| left.call(()))
                .content(
                    TextBox::new()
                        .automation_name(name)
                        .width(96.0)
                        .text(edit.text(start))
                        .is_enabled(!edit.saving)
                        .on_text_changed(context.callback(move |text: Rc<str>| {
                            Message::Details(Event::Type(start, text.to_string()))
                        })),
                )
        };
        let (start, end) = edit.range;
        let times = StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(8.0)
            .children((
                label("Start"),
                time_box(true, "Start time"),
                label("End"),
                time_box(false, "End time"),
                label(&format!("{:.1} s selected", end - start)).opacity(SECONDARY_OPACITY),
            ));
        let buttons = StackPanel::new()
            .grid_column(1)
            .orientation(Orientation::Horizontal)
            .spacing(8.0)
            .children((
                Button::new()
                    .content("Cancel")
                    .is_enabled(!edit.saving)
                    .on_click(context.callback(|()| Message::Details(Event::Edit(false)))),
                Button::new()
                    .style(ButtonStyle::Accent)
                    .content(if edit.saving {
                        "Saving…"
                    } else {
                        "Save copy"
                    })
                    .is_enabled(self.can_save())
                    .on_click(context.callback(|()| Message::Details(Event::SaveCopy)))
                    .tooltip("The copy may start slightly before the chosen time"),
            ));
        Border::new()
            .grid_row(2)
            .on_preview_key_down(on_key(Focus::Trim, context))
            .content(
                Grid::new()
                    .columns([GridLength::STAR, GridLength::Auto])
                    .column_spacing(12.0)
                    .children((times, buttons)),
            )
            .into()
    }
}

fn on_key(focus: Focus, context: &ViewContext<Shell>) -> RoutedCallback<KeyEventInfo> {
    let run = context.callback(Message::Key);
    keys::on_key(focus, move |command| run.call(command))
}

impl From<Frame> for Bgra {
    fn from(frame: Frame) -> Self {
        Self {
            width: frame.width,
            height: frame.height,
            pixels: frame.bgra,
        }
    }
}

fn text(e: anyhow::Error) -> String {
    format!("{e:#}")
}

pub fn read(path: &Path) -> Loaded {
    Loaded::Info(probe(path).map_err(text))
}

pub fn decode(path: &Path, seconds: f64) -> Loaded {
    let frame = frame_at(path, seconds, VIDEO_WIDTH);
    Loaded::Frame(frame.map(Bgra::from).map_err(text))
}

pub fn decode_strip(path: &Path, seconds: f64) -> Loaded {
    let frame = frame_at(path, seconds, STRIP_WIDTH).ok();
    let png = frame.and_then(|frame| thumbnail::png(&frame).ok());
    Loaded::Strip(png.map(EncodedImage::new))
}

/// Saves a part of a clip next to it. Returns the new file and its length in seconds.
pub fn save_copy(path: &Path, (start, end): (f64, f64)) -> Result<(PathBuf, f64), String> {
    let copy = clips::sibling_path(path, "trim");
    let from = media::trim::trim(path, &copy, start, end).map_err(text)?;
    Ok((copy, end - from))
}

pub fn decode_photo(path: &Path) -> Loaded {
    let photo = thumbnail::photo(path, PHOTO_SIZE);
    Loaded::Photo(
        photo
            .map(|(frame, size)| (frame.into(), size))
            .map_err(text),
    )
}

pub fn open_player(
    id: u32,
    path: PathBuf,
    tracks: Vec<u32>,
    completion: ComponentCompletion<Message>,
) -> Result<Player, String> {
    let (sender, receiver) = mpsc::sync_channel(4);
    let player = Player::open(path, VIDEO_WIDTH, tracks, sender).map_err(text)?;
    let forward = move || {
        // A window too busy to show every frame gets only the newest one.
        let newest = Arc::new(Mutex::new(None));
        for event in receiver {
            let message = move |event| Message::Details(Event::Loaded(id, Loaded::Player(event)));
            let completion = completion.clone();
            let sent = match event {
                PlayerEvent::Frame(frame) => {
                    if newest.lock().unwrap().replace(frame).is_some() {
                        continue;
                    }
                    let newest = Arc::clone(&newest);
                    completion.complete_with(move || {
                        let frame = newest.lock().unwrap().take();
                        message(PlayerEvent::Frame(frame.expect("a frame was sent")))
                    })
                }
                event => completion.complete_with(move || message(event)),
            };
            if !sent {
                break;
            }
        }
    };
    let thread = thread::Builder::new().name("player events".into());
    thread.spawn(forward).map_err(|e| e.to_string())?;
    Ok(player)
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use super::*;

    fn clip(name: &str) -> Clip {
        Clip {
            path: name.into(),
            name: name.into(),
            modified: SystemTime::UNIX_EPOCH,
            size: 1024,
        }
    }

    fn info() -> ClipInfo {
        ClipInfo {
            duration: 60.0,
            width: 1920,
            height: 1080,
            video_codec: "avc1".into(),
            audio_tracks: vec!["Mix".into()],
            audio_indices: vec![1],
            keyframes: vec![0.0],
        }
    }

    fn picture() -> Bgra {
        Bgra {
            width: 1,
            height: 1,
            pixels: vec![0; 4],
        }
    }

    fn loaded(details: &mut Details, loaded: Loaded) -> Vec<Work> {
        details.handle(Event::Loaded(details.generation, loaded))
    }

    fn status(details: &mut Details, time: f64, playing: bool) -> Vec<Work> {
        let status = PlayerEvent::Status {
            time,
            duration: 60.0,
            playing,
        };
        loaded(details, Loaded::Player(status))
    }

    /// The page of `a.mp4` with its first frame shown.
    fn ready() -> Details {
        let mut details = Details::default();
        details.open(clip("a.mp4"));
        loaded(&mut details, Loaded::Info(Ok(info())));
        loaded(&mut details, Loaded::Frame(Ok(picture())));
        details
    }

    /// `ready`, playing at `time`.
    fn playing(time: f64) -> Details {
        let mut details = ready();
        details.handle(Event::TogglePlay);
        status(&mut details, time, true);
        details
    }

    fn position(details: &Details) -> f64 {
        details.open.as_ref().unwrap().position
    }

    fn is_playing(details: &Details) -> bool {
        details.open.as_ref().unwrap().playing
    }

    #[test]
    fn a_clip_loads_its_details_and_then_its_first_frame() {
        let mut details = Details::default();
        let work = details.open(clip("a.mp4"));
        let id = details.generation;
        assert_eq!(work, [Work::Probe(id, "a.mp4".into())]);
        let work = loaded(&mut details, Loaded::Info(Ok(info())));
        assert_eq!(work, [Work::Frame(id, "a.mp4".into(), 0.0)]);
        assert_eq!(loaded(&mut details, Loaded::Frame(Ok(picture()))), []);
        assert!(details.open.as_ref().unwrap().image.is_some());
    }

    #[test]
    fn a_screenshot_has_no_player() {
        let mut details = Details::default();
        let work = details.open(clip("a.png"));
        assert_eq!(work, [Work::Photo(details.generation, "a.png".into())]);
        loaded(&mut details, Loaded::Photo(Ok((picture(), (3840, 2160)))));
        assert_eq!(details.open.as_ref().unwrap().size, Some((3840, 2160)));
        assert_eq!(details.handle(Event::TogglePlay), []);
        assert_eq!(details.handle(Event::Step(STEP)), []);
        assert!(!is_playing(&details));
    }

    #[test]
    fn late_result_for_another_clip_is_ignored() {
        let mut details = Details::default();
        details.open(clip("a.mp4"));
        let old = details.generation;
        details.open(clip("b.mp4"));
        let late = Event::Loaded(old, Loaded::Info(Ok(info())));
        assert_eq!(details.handle(late), []);
        let late = Event::Loaded(old, Loaded::Frame(Ok(picture())));
        assert_eq!(details.handle(late), []);
        let open = details.open.as_ref().unwrap();
        assert!(open.info.is_none() && open.image.is_none());

        details.close();
        let late = Event::Loaded(old + 1, Loaded::Info(Ok(info())));
        assert_eq!(details.handle(late), []);
    }

    #[test]
    fn missing_file_closes_the_page() {
        let mut details = playing(3.0);
        assert_eq!(details.handle(Event::Found(Some(clip("a.mp4")))), []);
        let notice = "a.mp4 is no longer in the clips folder".to_string();
        assert_eq!(
            details.handle(Event::Found(None)),
            [
                Work::ClosePlayer,
                Work::Leave(Some(("a.mp4".into(), notice)))
            ]
        );
        assert_eq!(details.path(), None);
        assert_eq!(details.handle(Event::Found(None)), []);
    }

    #[test]
    fn deleting_the_clip_closes_the_page_without_a_notice() {
        let mut details = playing(3.0);
        let release = Event::Release("a.mp4".into());
        assert_eq!(details.handle(release), [Work::ClosePlayer]);
        assert_eq!(details.handle(Event::TogglePlay), []);
        assert_eq!(details.handle(Event::Found(None)), [Work::Leave(None)]);
    }

    #[test]
    fn a_clip_that_could_not_be_deleted_can_be_played_again() {
        let mut details = playing(3.0);
        details.handle(Event::Release("a.mp4".into()));
        details.handle(Event::Kept("other.mp4".into()));
        assert_eq!(details.handle(Event::TogglePlay), []);
        details.handle(Event::Kept("a.mp4".into()));
        let id = details.generation;
        assert_eq!(
            details.handle(Event::TogglePlay),
            [
                Work::OpenPlayer(id, "a.mp4".into(), vec![1]),
                Work::Seek(3.0),
                Work::Play
            ]
        );
    }

    #[test]
    fn a_renamed_clip_keeps_its_place_and_finishes_loading() {
        let mut details = Details::default();
        details.open(clip("a.mp4"));
        details.handle(Event::Release("a.mp4".into()));
        let work = details.handle(Event::Renamed("a.mp4".into(), "b.mp4".into()));
        assert_eq!(work, [Work::Probe(details.generation, "b.mp4".into())]);
        assert_eq!(details.path(), Some(Path::new("b.mp4")));
        assert_eq!(details.handle(Event::Found(Some(clip("b.mp4")))), []);

        let mut details = ready();
        details.handle(Event::Seek(20.0));
        details.handle(Event::Release("a.mp4".into()));
        details.handle(Event::Seek(30.0));
        let work = details.handle(Event::Renamed("a.mp4".into(), "b.mp4".into()));
        let id = details.generation;
        assert_eq!(work, [Work::Frame(id, "b.mp4".into(), 30.0)]);
        assert_eq!(position(&details), 30.0);
    }

    #[test]
    fn a_file_replaced_by_another_loads_again() {
        let mut details = playing(3.0);
        let mut new = clip("a.mp4");
        new.size = 2048;
        let work = details.handle(Event::Found(Some(new)));
        let id = details.generation;
        assert_eq!(work, [Work::ClosePlayer, Work::Probe(id, "a.mp4".into())]);
        assert!(!is_playing(&details));
    }

    #[test]
    fn playing_starts_at_the_position_and_follows_the_player() {
        let mut details = ready();
        details.handle(Event::Seek(10.0));
        let id = details.generation;
        assert_eq!(
            details.handle(Event::TogglePlay),
            [
                Work::OpenPlayer(id, "a.mp4".into(), vec![1]),
                Work::Seek(10.0),
                Work::Play
            ]
        );
        // The player reports its first state before it gets to play.
        status(&mut details, 0.0, false);
        assert!(is_playing(&details));
        assert_eq!(position(&details), 10.0);
        status(&mut details, 10.5, true);
        assert_eq!(position(&details), 10.5);
        assert_eq!(details.handle(Event::TogglePlay), [Work::Pause]);
        status(&mut details, 10.75, false);
        assert_eq!(position(&details), 10.75);
        assert_eq!(details.handle(Event::TogglePlay), [Work::Play]);
        status(&mut details, 59.0, true);
        status(&mut details, 60.0, false);
        assert!(!is_playing(&details));
        assert_eq!(position(&details), 60.0);
        let work = details.handle(Event::TogglePlay);
        assert_eq!(work, [Work::Seek(0.0), Work::Play]);
    }

    #[test]
    fn play_pressed_while_loading_starts_once_loaded() {
        let mut details = Details::default();
        details.open(clip("a.mp4"));
        assert_eq!(details.handle(Event::TogglePlay), []);
        let work = loaded(&mut details, Loaded::Info(Ok(info())));
        assert!(work.contains(&Work::Play));
    }

    #[test]
    fn seeking_pauses_at_the_new_time() {
        let mut details = playing(20.0);
        let work = details.handle(Event::Seek(40.0));
        assert_eq!(work, [Work::Pause, Work::Seek(40.0)]);
        // Reports from before the seek.
        status(&mut details, 20.1, true);
        status(&mut details, 20.2, false);
        assert!(!is_playing(&details));
        assert_eq!(position(&details), 40.0);

        for (step, time) in [(STEP, 45.0), (-STEP, 40.0), (-STEP, 35.0)] {
            assert_eq!(details.handle(Event::Step(step)), [Work::Seek(time)]);
        }
        details.handle(Event::Seek(2.0));
        details.handle(Event::Step(-STEP));
        assert_eq!(position(&details), 0.0);
        details.handle(Event::Seek(58.0));
        details.handle(Event::Step(STEP));
        assert_eq!(position(&details), 60.0);
    }

    #[test]
    fn dragging_decodes_only_the_newest_frame() {
        let mut details = ready();
        let id = details.generation;
        let frame = |seconds| Work::Frame(id, "a.mp4".into(), seconds);
        assert_eq!(details.handle(Event::Seek(1.0)), [frame(1.0)]);
        assert_eq!(details.handle(Event::Seek(2.0)), []);
        assert_eq!(details.handle(Event::Seek(3.0)), []);
        let work = loaded(&mut details, Loaded::Frame(Ok(picture())));
        assert_eq!(work, [frame(3.0)]);
        assert_eq!(loaded(&mut details, Loaded::Frame(Ok(picture()))), []);
    }

    /// `ready`, with the part from 10 to 20 seconds chosen and the strip not loading.
    fn editing() -> Details {
        let mut details = ready();
        details.handle(Event::Edit(true));
        while !loaded(&mut details, Loaded::Strip(None)).is_empty() {}
        details.handle(Event::Timeline(TimelineChange::Start(10.0)));
        details.handle(Event::Timeline(TimelineChange::End(20.0)));
        loaded(&mut details, Loaded::Frame(Ok(picture())));
        loaded(&mut details, Loaded::Frame(Ok(picture())));
        details
    }

    fn range(details: &Details) -> Option<(f64, f64)> {
        let edit = details.open.as_ref()?.edit.as_ref()?;
        Some(edit.range)
    }

    #[test]
    fn editing_starts_with_the_whole_clip_and_loads_the_strip_in_turn() {
        let mut details = ready();
        let id = details.generation;
        let work = details.handle(Event::Edit(true));
        assert_eq!(range(&details), Some((0.0, 60.0)));
        assert_eq!(work, [Work::Strip(id, "a.mp4".into(), 0.1)]);
        let mut pictures = 1;
        let image = || Some(EncodedImage::new(vec![1]));
        while !loaded(&mut details, Loaded::Strip(image())).is_empty() {
            pictures += 1;
        }
        let strip = &details.open.as_ref().unwrap().strip;
        assert_eq!((pictures, strip.len()), (12, 12));
        assert!(strip.iter().all(Option::is_some));

        details.handle(Event::Edit(false));
        assert_eq!(range(&details), None);
        assert_eq!(details.handle(Event::Edit(true)), []);
    }

    #[test]
    fn a_strip_interrupted_by_a_rename_goes_on() {
        let mut details = ready();
        details.handle(Event::Edit(true));
        loaded(&mut details, Loaded::Strip(None));
        details.handle(Event::Release("a.mp4".into()));
        let work = details.handle(Event::Renamed("a.mp4".into(), "b.mp4".into()));
        let id = details.generation;
        assert_eq!(work, [Work::Strip(id, "b.mp4".into(), 0.1)]);
        assert_eq!(details.open.as_ref().unwrap().strip.len(), 1);
    }

    #[test]
    fn only_a_readable_clip_can_be_edited() {
        let mut details = Details::default();
        details.open(clip("a.png"));
        details.handle(Event::Edit(true));
        assert_eq!(range(&details), None);
        details.open(clip("a.mp4"));
        details.handle(Event::Edit(true));
        assert_eq!(range(&details), None);
        assert_eq!(details.handle(Event::SaveCopy), []);
    }

    #[test]
    fn moving_a_handle_shows_its_frame() {
        let mut details = editing();
        let id = details.generation;
        let work = details.handle(Event::Timeline(TimelineChange::End(25.0)));
        assert_eq!(work, [Work::Frame(id, "a.mp4".into(), 25.0)]);
        assert_eq!(range(&details), Some((10.0, 25.0)));
        let work = details.handle(Event::Timeline(TimelineChange::End(25.0)));
        assert_eq!(work, []);
        details.handle(Event::Timeline(TimelineChange::Start(40.0)));
        assert_eq!(range(&details), Some((24.9, 25.0)));
        assert_eq!(position(&details), 24.9);
        details.handle(Event::Timeline(TimelineChange::Position(5.0)));
        assert_eq!(range(&details), Some((24.9, 25.0)));
        assert_eq!(position(&details), 5.0);
    }

    #[test]
    fn playback_stays_inside_the_range() {
        let mut details = editing();
        details.handle(Event::Seek(5.0));
        let work = details.handle(Event::TogglePlay);
        assert!(work.ends_with(&[Work::Seek(10.0), Work::Play]));
        assert_eq!(status(&mut details, 10.5, true), []);
        let work = status(&mut details, 20.1, true);
        assert_eq!(work, [Work::Pause, Work::Seek(20.0)]);
        assert!(!is_playing(&details));
        assert_eq!(position(&details), 20.0);
        status(&mut details, 20.2, false);
        assert_eq!(position(&details), 20.0);

        let work = details.handle(Event::TogglePlay);
        assert_eq!(work, [Work::Seek(10.0), Work::Play]);
        status(&mut details, 11.0, true);
        details.handle(Event::Edit(false));
        assert_eq!(status(&mut details, 21.0, true), []);
        assert!(is_playing(&details));
    }

    #[test]
    fn typed_times_are_used_once_entered() {
        let mut details = editing();
        details.handle(Event::Type(true, "0:12.5".into()));
        assert_eq!(range(&details), Some((10.0, 20.0)));
        assert_eq!(details.handle(Event::EnterTime).len(), 1);
        assert_eq!(range(&details), Some((12.5, 20.0)));
        assert_eq!(position(&details), 12.5);
        assert_eq!(details.handle(Event::EnterTime), []);

        details.handle(Event::Type(false, "soon".into()));
        assert_eq!(details.handle(Event::EnterTime), []);
        assert_eq!(range(&details), Some((12.5, 20.0)));
        let edit = details.open.as_ref().unwrap().edit.as_ref().unwrap();
        assert_eq!(edit.typed, None);
    }

    #[test]
    fn showing_a_time_does_not_round_it() {
        let mut details = editing();
        details.handle(Event::Type(true, "12.25".into()));
        details.handle(Event::EnterTime);
        details.handle(Event::Type(true, "0:12.3".into()));
        details.handle(Event::EnterTime);
        assert_eq!(range(&details), Some((12.25, 20.0)));
    }

    #[test]
    fn a_copy_is_saved_once_and_ends_editing() {
        let mut details = editing();
        let saving = Work::Trim(details.opened, "a.mp4".into(), (10.0, 20.0));
        assert_eq!(details.handle(Event::SaveCopy), [saving]);
        assert_eq!(details.handle(Event::SaveCopy), []);
        details.handle(Event::Edit(false));
        details.handle(Event::Timeline(TimelineChange::Start(1.0)));
        assert_eq!(range(&details), Some((10.0, 20.0)));

        details.handle(Event::Trimmed(details.opened - 1, true));
        assert!(range(&details).is_some());
        details.handle(Event::Trimmed(details.opened, false));
        assert_eq!(details.handle(Event::SaveCopy).len(), 1);
        details.handle(Event::Trimmed(details.opened, true));
        assert_eq!(range(&details), None);
    }

    #[test]
    fn the_whole_clip_is_not_copied() {
        let mut details = ready();
        details.handle(Event::Edit(true));
        assert_eq!(details.handle(Event::SaveCopy), []);
        details.handle(Event::Timeline(TimelineChange::Start(0.1)));
        assert_eq!(details.handle(Event::SaveCopy).len(), 1);
    }

    #[test]
    fn a_file_replaced_by_another_ends_editing() {
        let mut details = editing();
        let mut new = clip("a.mp4");
        new.size = 2048;
        details.handle(Event::Found(Some(new)));
        let open = details.open.as_ref().unwrap();
        assert!(open.edit.is_none() && open.strip.is_empty());
    }

    #[test]
    fn unreadable_clip_keeps_file_actions() {
        let mut details = Details::default();
        details.open(clip("a.mp4"));
        let work = loaded(&mut details, Loaded::Info(Err("no video track".into())));
        assert_eq!(work, []);
        let open = details.open.as_ref().unwrap();
        assert!(open.problem.as_ref().unwrap().contains("no video track"));
        assert!(!open.has_player());
        assert_eq!(details.handle(Event::TogglePlay), []);
        for (command, action) in [
            (Command::Copy, CardAction::Copy("a.mp4".into())),
            (Command::Rename, CardAction::Rename("a.mp4".into())),
            (Command::Delete, CardAction::Delete("a.mp4".into())),
        ] {
            assert_eq!(details.action(command), Some(action));
        }
    }

    #[test]
    fn a_playback_error_is_shown_until_the_next_try() {
        let mut details = playing(3.0);
        let error = PlayerEvent::Error("no decoder".into());
        let work = loaded(&mut details, Loaded::Player(error));
        assert_eq!(work, [Work::ClosePlayer]);
        let open = details.open.as_ref().unwrap();
        assert!(open.problem.is_some() && open.has_player() && !open.playing);
        assert_eq!(details.handle(Event::TogglePlay).len(), 3);
        assert!(details.open.as_ref().unwrap().problem.is_none());
    }
}
