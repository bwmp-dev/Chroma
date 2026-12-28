use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;

use library::clips::{self, Clip};
use library::{platform, thumbnail};
use media::frame::{Frame, frame_at};
use media::player::{Player, PlayerEvent};
use media::trim::{ClipInfo, probe};
use windows_reactor::*;

use super::card::CardAction;
use super::keys::{self, Command, Focus};
use super::shell::{self, Message, PAGE_MARGIN, SECONDARY_OPACITY, Shell};
use super::surface::{Bgra, Surface, SurfaceInput};

const VIDEO_WIDTH: u32 = 1920;
/// The longest side of a screenshot on the page.
const PHOTO_SIZE: u32 = 2560;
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
    /// Return to the library, because this clip is gone. With a notice unless the user deleted it.
    Leave(Option<(PathBuf, String)>),
}

pub enum Loaded {
    Info(Result<ClipInfo, String>),
    Frame(Result<Bgra, String>),
    /// The picture and the size of its file's image.
    Photo(Result<(Bgra, (u32, u32)), String>),
    Player(PlayerEvent),
}

pub enum Event {
    Loaded(u32, Loaded),
    TogglePlay,
    Seek(f64),
    /// Seek by this many seconds.
    Step(f64),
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
            Event::Release(path) if path == open.clip.path => {
                self.generation += 1;
                open.release()
            }
            Event::Kept(path) if path == open.clip.path => {
                open.released = false;
                open.load(self.generation).into_iter().collect()
            }
            Event::Renamed(old, new) if old == open.clip.path => {
                open.clip.path = new;
                open.released = false;
                open.load(self.generation).into_iter().collect()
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
        let target = open.map(|open| (self.opened, open.has_player()));
        let (play_button, picture) = (self.play_button.clone(), self.picture.clone());
        context.use_effect("details focus", target, move || {
            _ = match target? {
                (_, true) => play_button.request_focus(),
                (_, false) => picture.request_focus(),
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

    /// Stops using the file. What was loading can be loaded again.
    fn release(&mut self) -> Vec<Work> {
        self.wanted = self.wanted.or(self.decoding.take());
        self.playing = false;
        self.released = true;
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
        if self.position >= self.duration() {
            self.position = 0.0;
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
        self.position = seconds.clamp(0.0, self.duration());
        self.sought = true;
        let mut work = Vec::new();
        if self.player {
            if self.playing {
                self.playing = false;
                self.settled = false;
                work.push(Work::Pause);
            }
            work.push(Work::Seek(self.position));
        } else {
            self.wanted = Some(self.position);
            work.extend(self.load(id));
        }
        work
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
        let commands = CommandBar::new()
            .primary_commands((
                button(favorite_label, favorite_icon, CardAction::Favorite),
                button("Copy", Symbol::Copy, CardAction::Copy),
            ))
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
            .content(Grid::new().keyed_children(layers));
        if !self.has_player() {
            focusable = focusable.automation_name(name);
        }
        let mut parts = vec![keyed("picture", focusable)];
        if self.has_player() {
            parts.push(keyed("player", self.player(play_button, context)));
        }
        let content = Grid::new()
            .rows([GridLength::STAR, GridLength::Auto])
            .margin(Thickness::new(0.0, 16.0, 0.0, PAGE_MARGIN))
            .row_spacing(12.0)
            .keyed_children(parts);
        Border::new()
            .on_preview_key_down(on_key(Focus::Player, context))
            .content(content)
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
        Grid::new()
            .grid_row(1)
            .columns([GridLength::Auto, GridLength::STAR, GridLength::Auto])
            .column_spacing(12.0)
            .children((
                Button::new()
                    .element_ref(play_button)
                    .automation_name(label)
                    .on_click(context.callback(|()| Message::Details(Event::TogglePlay)))
                    .content(FontIcon::new().glyph(glyph).font_size(16.0))
                    .tooltip(label),
                Slider::new()
                    .grid_column(1)
                    .automation_name("Position in seconds")
                    .step_frequency(0.1)
                    .maximum(duration)
                    .value(self.position)
                    .is_enabled(self.info.is_some())
                    .vertical_alignment(VerticalAlignment::Center)
                    .on_value_changed(
                        context.callback(|seconds| Message::Details(Event::Seek(seconds))),
                    ),
                TextBlock::new()
                    .grid_column(2)
                    .text(format!("{} / {}", time(self.position), time(duration)))
                    .vertical_alignment(VerticalAlignment::Center),
            ))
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
