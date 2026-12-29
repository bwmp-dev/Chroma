use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;

use chroma_overlay::annotate::Editor;
use library::clips::{self, Clip};
use library::editing::{MIN_TRIM, Sources, filmstrip_times, mix, saved_audio_names, set_edge};
use library::session::ClipAction;
use library::{platform, thumbnail};
use media::frame::{Frame, frame_at};
use media::player::{Player, PlayerEvent};
use media::trim::{ClipInfo, probe};
use windows_reactor::*;

use super::annotate::{Change, Drawing, Output, Picture};
use super::card::CardAction;
use super::keys::{self, Command, Focus};
use super::mixer::{Mix, Mixer};
use super::share::{self, Progress, Share, Stop, Target};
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
    /// Get a screenshot ready to draw on.
    Editor(u32, PathBuf),
    /// Send `Event::Redraw` after what was already sent.
    Redraw,
    /// Save, copy or upload a screenshot. The first number comes back in `Event::Finished`.
    Output(u32, Output, PathBuf, Picture),
    /// Open the clip, or its mix, in a player, which starts paused, with these audio tracks.
    OpenPlayer(u32, PathBuf, Option<Mix>, Vec<u32>),
    Play,
    Pause,
    Seek(f64),
    ClosePlayer,
    /// Decode the next picture of the trim strip.
    Strip(u32, PathBuf, f64),
    /// Save a copy of this part of the clip. The number comes back in `Event::Trimmed`.
    Trim(u32, PathBuf, Option<Mix>, (f64, f64)),
    /// Send `Event::Mix` with this number once the levels have stayed the same for a while.
    WaitToMix(u32),
    /// Mix the clip's audio tracks at these levels.
    Mix(u32, PathBuf, Vec<(usize, u32)>),
    /// Why the levels couldn't be applied. None once that no longer matters.
    MixProblem(Option<String>),
    /// Copy the clip's file.
    Copy(PathBuf),
    /// Save the clip with its levels, and copy that.
    CopyMix(PathBuf, Mix),
    Share(u32, Share),
    /// Rewrite the clip with only these of its original audio tracks, or with all of them.
    Restore(u32, PathBuf, Option<Vec<&'static str>>),
    /// Return to the library, because this clip is gone. With a notice unless the user deleted it.
    Leave(Option<(PathBuf, String)>),
}

pub enum Loaded {
    /// With the names of the original audio tracks, if some are left out of the file.
    Info(Result<(ClipInfo, Option<Vec<String>>), String>),
    Frame(Result<Bgra, String>),
    /// The picture and the size of its file's image.
    Photo(Result<(Bgra, (u32, u32)), String>),
    Editor(Result<Box<Editor>, String>),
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
    /// Start or stop choosing a part of the clip to save, or drawing on the screenshot.
    Edit(bool),
    Timeline(TimelineChange),
    /// The text now in the box of the start (or else the end) time.
    Type(bool, String),
    /// Use what was typed.
    EnterTime,
    SaveCopy,
    /// Whether the copy was saved.
    Trimmed(u32, bool),
    Mark(Change),
    Redraw,
    SaveAs,
    /// Drop the marks, even while a copy with them is being saved.
    Discard,
    /// Whether a screenshot was saved, copied or uploaded.
    Finished(u32, Output, bool),
    /// Change the level of an audio track to this many percent.
    Level(usize, u32),
    Mute(usize),
    ResetLevels,
    /// The levels have stayed the same for a while.
    Mix(u32),
    Mixed(u32, Result<Mix, String>),
    Copy,
    Share(Target),
    Sharing(u32, Progress),
    Shared(u32),
    StopSharing,
    /// Put the game's (or else the microphone's) track back in the file.
    Restore(bool),
    /// The size of the file with the track, if that worked.
    Restored(u32, Option<u64>),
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
    drawing: Option<Drawing>,
    drawing_loading: bool,
    /// Whether the screenshot is being saved or copied. Its marks don't change meanwhile.
    busy: bool,
    mixer: Mixer,
    /// The names of the original audio tracks, if some are left out of the file.
    saved_audio: Option<Vec<String>>,
    sharing: Option<Sharing>,
}

struct Sharing {
    target: Target,
    progress: Progress,
    stop: Stop,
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
    /// Raised for each mix, so only the latest is used.
    mixes: u32,
    play_button: ElementRef<Button>,
    picture: ElementRef<Border>,
}

impl Details {
    pub fn path(&self) -> Option<&Path> {
        Some(&self.open.as_ref()?.clip.path)
    }

    pub fn is_editing(&self) -> bool {
        let open = self.open.as_ref();
        open.is_some_and(|open| open.edit.is_some() || open.drawing.is_some())
    }

    /// Whether what is shared was started on the page with this number, which is still open.
    pub fn is_sharing_from(&self, opened: u32) -> bool {
        self.opened == opened && self.is_sharing()
    }

    /// Whether the screenshot has marks that are lost when it is closed.
    pub fn has_unsaved_marks(&self) -> bool {
        let drawing = self.open.as_ref().and_then(|open| open.drawing.as_ref());
        drawing.is_some_and(Drawing::is_unsaved)
    }

    pub fn is_sharing(&self) -> bool {
        self.open
            .as_ref()
            .is_some_and(|open| open.sharing.is_some())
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
            drawing: None,
            drawing_loading: false,
            busy: false,
            mixer: Mixer::default(),
            saved_audio: None,
            sharing: None,
        });
        work.extend(open.load(self.generation));
        work
    }

    pub fn close(&mut self) -> Vec<Work> {
        self.generation += 1;
        let Some(mut open) = self.open.take() else {
            return Vec::new();
        };
        if let Some(sharing) = &open.sharing {
            sharing.stop.stop();
        }
        let mut work = open.close_player();
        work.extend(open.clear_mix_error());
        work
    }

    /// Whether the file is being uploaded, which can't be stopped.
    pub fn is_uploading(&self) -> bool {
        let sharing = self.open.as_ref().and_then(|open| open.sharing.as_ref());
        sharing.is_some_and(|sharing| sharing.progress == Progress::Uploading)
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
                if !open.busy {
                    open.drawing = None;
                }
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
            Event::Level(index, volume) if open.mixer.set(index, volume) => {
                open.levels_changed(&mut self.mixes, self.generation)
            }
            Event::Mute(index) if open.mixer.toggle_mute(index) => {
                open.levels_changed(&mut self.mixes, self.generation)
            }
            Event::ResetLevels if open.mixer.reset() => {
                open.levels_changed(&mut self.mixes, self.generation)
            }
            Event::Level(..) | Event::Mute(_) | Event::ResetLevels => Vec::new(),
            Event::Mix(id) if open.mixer.waiting == Some(id) => {
                vec![Work::Mix(id, open.clip.path.clone(), open.mixer.gains())]
            }
            Event::Mixed(id, result) if open.mixer.waiting == Some(id) => {
                open.mixed(result, self.generation)
            }
            Event::Mix(_) | Event::Mixed(..) => Vec::new(),
            Event::Copy if open.has_marks() => {
                if !open.can_output() {
                    return Vec::new();
                }
                open.busy = true;
                vec![open.output(self.opened, Output::Copy)]
            }
            Event::Copy if open.can_copy() => {
                let path = open.clip.path.clone();
                vec![match open.mixer.mix.clone() {
                    Some(mix) => Work::CopyMix(path, mix),
                    None => Work::Copy(path),
                }]
            }
            Event::Copy => Vec::new(),
            Event::Share(Target::Upload) if open.clip.screenshot() && open.can_share() => {
                open.sharing = Some(Sharing {
                    target: Target::Upload,
                    progress: Progress::Uploading,
                    stop: Stop::default(),
                });
                vec![open.output(self.opened, Output::Upload)]
            }
            Event::Share(target) if !open.clip.screenshot() && open.can_share() => {
                vec![Work::Share(self.opened, open.share(target))]
            }
            Event::Share(_) => Vec::new(),
            Event::Sharing(opened, progress) => {
                if let Some(sharing) = open.sharing.as_mut().filter(|_| opened == self.opened) {
                    sharing.progress = progress;
                }
                Vec::new()
            }
            Event::Shared(opened) => {
                open.sharing.take_if(|_| opened == self.opened);
                Vec::new()
            }
            Event::StopSharing => {
                if let Some(sharing) = open.sharing.take() {
                    sharing.stop.stop();
                }
                Vec::new()
            }
            Event::Restore(game) => {
                let Some(sources) = open.sources().filter(|_| open.can_restore(game)) else {
                    return Vec::new();
                };
                self.generation += 1;
                let mut work = open.release();
                let keep = sources.keep_after_toggle(game);
                work.push(Work::Restore(self.opened, open.clip.path.clone(), keep));
                work
            }
            Event::Restored(opened, size) if opened == self.opened => {
                open.released = false;
                if let Some(size) = size {
                    open.clip.size = size;
                    open.info = None;
                }
                open.resume(&mut self.mixes, self.generation)
            }
            Event::Restored(..) => Vec::new(),
            Event::EnterTime => open.enter_time(self.generation),
            Event::Mark(change) if !open.busy => {
                let Some(drawing) = &mut open.drawing else {
                    return Vec::new();
                };
                if matches!(change, Change::Press(..)) {
                    _ = self.picture.request_focus();
                }
                let redraw = drawing.apply(change);
                redraw.then_some(Work::Redraw).into_iter().collect()
            }
            Event::Mark(_) => Vec::new(),
            Event::Redraw => {
                if let Some(drawing) = &mut open.drawing {
                    drawing.redraw();
                }
                Vec::new()
            }
            Event::SaveCopy if open.can_save_marks() => {
                open.busy = true;
                vec![open.output(self.opened, Output::Save)]
            }
            Event::SaveAs if open.can_output() => {
                open.busy = true;
                vec![open.output(self.opened, Output::SaveAs)]
            }
            Event::SaveAs => Vec::new(),
            Event::Discard => {
                open.drawing = None;
                Vec::new()
            }
            Event::Finished(opened, output, done) => {
                if opened == self.opened {
                    open.finished(output, done);
                }
                Vec::new()
            }
            Event::SaveCopy if open.can_save() => {
                let path = open.clip.path.clone();
                let edit = open.edit.as_mut().expect("something to save");
                edit.saving = true;
                vec![Work::Trim(
                    self.opened,
                    path,
                    open.mixer.mix.clone(),
                    edit.range,
                )]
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
                open.resume(&mut self.mixes, self.generation)
            }
            Event::Renamed(old, new) if old == open.clip.path => {
                open.clip.path = new;
                open.released = false;
                open.resume(&mut self.mixes, self.generation)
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
                work.extend(open.clear_mix_error());
                open.mixer = Mixer::default();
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
            Command::Rename => CardAction::Rename,
            Command::Delete => CardAction::Delete,
            _ => return None,
        };
        Some(action(self.path()?.into()))
    }

    /// The heading and the content below it. None if no clip is open.
    pub fn view(&self, favorite: bool, context: &mut ViewContext<Shell>) -> Option<(View, View)> {
        let open = self.open.as_ref();
        let target = open.map(|open| {
            let typing = open.drawing.as_ref().map(Drawing::is_typing);
            let takes_focus = open.edit.is_some() || typing == Some(true);
            (self.opened, open.has_player(), takes_focus, typing)
        });
        let (play_button, picture) = (self.play_button.clone(), self.picture.clone());
        context.use_effect("details focus", target, move || {
            _ = match target? {
                // The trim strip and the text box take the focus themselves.
                (_, _, true, _) => return None,
                (_, true, ..) => play_button.request_focus(),
                (_, false, ..) => picture.request_focus(),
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
    fn resume(&mut self, mixes: &mut u32, id: u32) -> Vec<Work> {
        let mut work: Vec<_> = self.load(id).into_iter().collect();
        work.extend(self.load_strip(id));
        work.extend(self.wait_to_mix(mixes));
        work
    }

    /// Stops using the last mix, and goes on playing once there is one with the new levels.
    fn levels_changed(&mut self, mixes: &mut u32, id: u32) -> Vec<Work> {
        let mut work = self.close_player();
        work.extend(self.clear_mix_error());
        self.mixer.mix = None;
        self.mixer.waiting = None;
        work.extend(self.wait_to_mix(mixes));
        if self.playing {
            work.extend(self.play(id));
        }
        work
    }

    fn wait_to_mix(&mut self, mixes: &mut u32) -> Option<Work> {
        if self.released || !self.mixer.needs_mix() {
            return None;
        }
        *mixes += 1;
        self.mixer.waiting = Some(*mixes);
        Some(Work::WaitToMix(*mixes))
    }

    fn mixed(&mut self, result: Result<Mix, String>, id: u32) -> Vec<Work> {
        self.mixer.waiting = None;
        match result {
            Ok(mix) => {
                self.mixer.mix = Some(mix);
                if self.playing {
                    self.play(id)
                } else {
                    Vec::new()
                }
            }
            Err(e) => {
                self.playing = false;
                self.mixer.error = Some(e.clone());
                vec![Work::MixProblem(Some(e))]
            }
        }
    }

    fn clear_mix_error(&mut self) -> Option<Work> {
        self.mixer.error.take().map(|_| Work::MixProblem(None))
    }

    /// The audio tracks to play, and the only one to share, which has all others in it.
    fn audio(&self) -> Vec<u32> {
        if self.mixer.mix.is_some() {
            return vec![1];
        }
        let info = self.info.as_ref();
        info.map_or_else(Vec::new, |info| info.audio_indices.clone())
    }

    fn can_copy(&self) -> bool {
        self.mixer.is_ready() && !self.released && !self.busy
    }

    fn can_share(&self) -> bool {
        (self.duration() > 0.0 || self.can_output())
            && self.can_copy()
            && self.edit.is_none()
            && self.sharing.is_none()
    }

    fn share(&mut self, target: Target) -> Share {
        let stop = Stop::default();
        self.sharing = Some(Sharing {
            target,
            progress: Progress::Encoding(0.0),
            stop: stop.clone(),
        });
        Share {
            path: self.clip.path.clone(),
            mix: self.mixer.mix.clone(),
            duration: self.duration(),
            audio: self.audio().first().copied(),
            target,
            stop,
        }
    }

    fn has_marks(&self) -> bool {
        self.drawing.as_ref().is_some_and(Drawing::has_marks)
    }

    /// Whether the screenshot can be saved, copied or uploaded, with its marks if it has any.
    fn can_output(&self) -> bool {
        let dragging = self.drawing.as_ref().is_some_and(Drawing::is_dragging);
        self.clip.screenshot() && self.can_copy() && self.image.is_some() && !dragging
    }

    fn can_save_marks(&self) -> bool {
        self.has_marks() && self.can_output()
    }

    fn output(&mut self, opened: u32, output: Output) -> Work {
        let path = self.clip.path.clone();
        let picture = match &mut self.drawing {
            Some(drawing) if drawing.has_marks() => drawing.picture(),
            _ => Picture::File(path.clone()),
        };
        Work::Output(opened, output, path, picture)
    }

    fn finished(&mut self, output: Output, done: bool) {
        if output == Output::Upload {
            self.sharing = None;
            return;
        }
        self.busy = false;
        match output {
            Output::Save if done => self.drawing = None,
            Output::SaveAs if done => {
                if let Some(drawing) = &mut self.drawing {
                    drawing.set_saved();
                }
            }
            _ => {}
        }
    }

    fn start_editing(&mut self, id: u32) -> Vec<Work> {
        if self.clip.screenshot() {
            if !self.can_draw() {
                return Vec::new();
            }
            self.drawing_loading = true;
            return vec![Work::Editor(id, self.clip.path.clone())];
        }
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

    fn can_draw(&self) -> bool {
        self.can_output() && self.drawing.is_none() && !self.drawing_loading
    }

    fn sources(&self) -> Option<Sources> {
        let info = self.info.as_ref()?;
        Some(Sources::of(&info.audio_tracks, self.saved_audio.as_deref()))
    }

    /// Which tracks can be put back: true for the game's, false for the microphone's.
    fn missing_tracks(&self) -> Vec<bool> {
        let Some(Sources { game, mic }) = self.sources() else {
            return Vec::new();
        };
        let tracks = [(true, game), (false, mic)].into_iter();
        let missing = tracks.filter(|(_, in_file)| *in_file == Some(false));
        missing.map(|(game, _)| game).collect()
    }

    /// Whether the game's (or else the microphone's) track can be put back now. The levels start
    /// over afterwards, so they must not have been changed.
    fn can_restore(&self, game: bool) -> bool {
        self.missing_tracks().contains(&game) && self.can_share() && self.mixer.mix.is_none()
    }

    fn can_save(&self) -> bool {
        self.edit.as_ref().is_some_and(|edit| {
            let (start, end) = edit.range;
            let whole = start <= END_TOLERANCE && end >= self.duration() - END_TOLERANCE;
            !whole && !edit.saving && self.can_copy() && end - start > MIN_TRIM / 2.0
        })
    }

    /// Stops using the file. What was loading can be loaded again.
    fn release(&mut self) -> Vec<Work> {
        self.wanted = self.wanted.or(self.decoding.take());
        self.playing = false;
        self.released = true;
        self.strip_loading = false;
        self.drawing_loading = false;
        self.mixer.waiting = None;
        self.close_player()
    }

    fn close_player(&mut self) -> Vec<Work> {
        let open = std::mem::take(&mut self.player);
        open.then_some(Work::ClosePlayer).into_iter().collect()
    }

    fn loaded(&mut self, loaded: Loaded, id: u32) -> Vec<Work> {
        match loaded {
            Loaded::Info(Ok((info, saved_audio))) => {
                self.mixer = Mixer::new(&info.audio_tracks);
                self.saved_audio = saved_audio;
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
            Loaded::Editor(result) => {
                self.drawing_loading = false;
                match result {
                    Ok(editor) => self.drawing = Some(Drawing::new(*editor)),
                    Err(e) => self.problem = Some(format!("Couldn't open this screenshot: {e}")),
                }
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
        if !self.has_player() || self.released || self.mixer.error.is_some() {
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
        // Otherwise it starts once the levels are mixed.
        if !self.mixer.is_ready() {
            return work;
        }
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
            let (path, mix) = (self.clip.path.clone(), self.mixer.mix.clone());
            work.push(Work::OpenPlayer(id, path, mix, self.audio()));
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
        self.playing = false;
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
            AppBarButton::new()
                .label("Copy")
                .icon(Symbol::Copy)
                .is_enabled(self.can_copy())
                .on_click(context.callback(|()| Message::Details(Event::Copy))),
        ];
        let screenshot = self.clip.screenshot();
        if self.has_player() || screenshot {
            let can_edit = if screenshot {
                self.can_draw()
            } else {
                self.info.is_some() && self.edit.is_none()
            };
            primary.push(
                AppBarButton::new()
                    .label("Edit")
                    .icon(Symbol::Edit)
                    .is_enabled(can_edit)
                    .on_click(context.callback(|()| Message::Details(Event::Edit(true)))),
            );
        }
        let mut secondary = vec![
            button("Rename", Symbol::Rename, CardAction::Rename),
            button(platform::REVEAL_LABEL, Symbol::Folder, CardAction::Reveal),
            button(
                "Open in default app",
                Symbol::OpenFile,
                CardAction::OpenInApp,
            ),
            button("Delete", Symbol::Delete, CardAction::Delete),
        ];
        if screenshot {
            secondary.push(
                AppBarButton::new()
                    .label("Save as…")
                    .icon(Symbol::Save)
                    .is_enabled(self.can_output())
                    .on_click(context.callback(|()| Message::Details(Event::SaveAs))),
            );
        }
        secondary.extend(self.missing_tracks().into_iter().map(|game| {
            let track = if game { "game" } else { "microphone" };
            AppBarButton::new()
                .label(format!("Restore {track} track"))
                .icon(Symbol::Undo)
                .is_enabled(self.can_restore(game))
                .on_click(context.callback(move |()| Message::Details(Event::Restore(game))))
        }));
        let views = |buttons: Vec<AppBarButton>| buttons.into_iter().map(View::from);
        let bar = CommandBar::new()
            .primary_commands(views(primary).collect::<Vec<_>>())
            .secondary_commands(views(secondary).collect::<Vec<_>>());
        let share =
            (self.has_player() || screenshot).then(|| keyed("share", self.share_button(context)));
        let commands = StackPanel::new()
            .vertical_alignment(VerticalAlignment::Top)
            .orientation(Orientation::Horizontal)
            .spacing(8.0)
            .keyed_children(share.into_iter().chain([keyed("bar", bar)]));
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

    fn share_button(&self, context: &ViewContext<Shell>) -> View {
        let targets = if self.clip.screenshot() {
            &Target::SCREENSHOT[..]
        } else {
            &Target::ALL
        };
        let items = targets
            .iter()
            .map(|target| MenuItem::item(target.label(), target.label()))
            .collect::<Vec<_>>();
        let menu = Menu::new(
            items,
            context.callback(|key: Key| {
                let target = Target::ALL
                    .into_iter()
                    .find(|target| key.as_str() == Some(&target.label()))
                    .expect("the menu only offers targets");
                Message::Details(Event::Share(target))
            }),
        );
        DropDownButton::new()
            .content("Share")
            .is_enabled(self.can_share())
            .vertical_alignment(VerticalAlignment::Center)
            .menu(menu)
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
        let drawn = self.drawing.as_ref().map(|drawing| &drawing.image);
        let image = drawn.or(self.image.as_ref()).cloned();
        let surface = View::component::<Surface>(SurfaceInput {
            image: image.filter(|_| self.problem.is_none()),
            fill: false,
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
        } else if let Some(drawing) = &self.drawing {
            layers.push(keyed("canvas", drawing.canvas(!self.busy, context)));
        }
        let focus = match self.drawing.as_ref().map(Drawing::is_typing) {
            None => Focus::Player,
            Some(false) => Focus::Drawing,
            Some(true) => Focus::Text,
        };
        // Without a player the picture takes the keyboard focus, so the page's keys still work.
        let mut focusable = Border::new()
            .element_ref(picture)
            .is_tab_stop(!self.has_player())
            .on_preview_key_down(on_key(focus, context))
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
        if let Some(drawing) = &self.drawing {
            parts.push(keyed("draw", self.draw(drawing, context)));
        }
        if let Some(sharing) = &self.sharing {
            parts.push(keyed("sharing", sharing.view(context)));
        }
        Grid::new()
            .rows([
                GridLength::STAR,
                GridLength::Auto,
                GridLength::Auto,
                GridLength::Auto,
            ])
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
        let levels = Border::new()
            .grid_column(3)
            .vertical_alignment(VerticalAlignment::Center)
            .on_preview_key_down(on_key(Focus::Commands, context))
            .content(self.mixer.view(context));
        Grid::new()
            .grid_row(1)
            .columns([
                GridLength::Auto,
                GridLength::STAR,
                GridLength::Auto,
                GridLength::Auto,
            ])
            .column_spacing(12.0)
            .keyed_children([
                keyed("play", play),
                position,
                keyed("time", time),
                keyed("levels", levels),
            ])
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
        edit_row(Focus::Trim, times, buttons, context)
    }

    /// The tools to draw on the screenshot, and the buttons to save the result.
    fn draw(&self, drawing: &Drawing, context: &ViewContext<Shell>) -> View {
        let buttons = StackPanel::new()
            .grid_column(1)
            .orientation(Orientation::Horizontal)
            .spacing(8.0)
            .children((
                Button::new()
                    .content("Cancel")
                    .is_enabled(!self.busy)
                    .on_click(context.callback(|()| Message::Details(Event::Edit(false)))),
                Button::new()
                    .style(ButtonStyle::Accent)
                    .content("Save copy")
                    .is_enabled(self.can_save_marks())
                    .on_click(context.callback(|()| Message::Details(Event::SaveCopy)))
                    .tooltip("Save next to the screenshot (Ctrl+S)"),
            ));
        let tools = drawing.toolbar(!self.busy, context);
        edit_row(Focus::Drawing, tools, buttons, context)
    }
}

fn edit_row(
    focus: Focus,
    left: impl Into<View>,
    buttons: StackPanel,
    context: &ViewContext<Shell>,
) -> View {
    Border::new()
        .grid_row(2)
        .on_preview_key_down(on_key(focus, context))
        .content(
            Grid::new()
                .columns([GridLength::STAR, GridLength::Auto])
                .column_spacing(12.0)
                .children((left.into(), buttons)),
        )
        .into()
}

impl Sharing {
    fn view(&self, context: &ViewContext<Shell>) -> View {
        let label = match (self.progress, self.target) {
            (Progress::Uploading, _) => "Uploading…",
            (_, Target::Discord(_)) => "Making a copy for Discord…",
            (_, Target::Upload) => "Preparing the upload…",
        };
        let bar = ProgressBar::new()
            .grid_column(1)
            .automation_name(label)
            .vertical_alignment(VerticalAlignment::Center);
        let bar = match self.progress {
            Progress::Encoding(value) => bar.value(f64::from(value) * 100.0),
            Progress::Uploading => bar.is_indeterminate(true),
        };
        let mut parts = vec![
            keyed(
                "label",
                TextBlock::new()
                    .text(label)
                    .vertical_alignment(VerticalAlignment::Center)
                    .automation_live_setting(AutomationLiveSetting::Polite),
            ),
            keyed("bar", bar),
        ];
        // An upload can't be stopped.
        if self.progress != Progress::Uploading {
            let stop = Button::new()
                .automation_name("Cancel sharing")
                .content("Cancel")
                .on_click(context.callback(|()| Message::Details(Event::StopSharing)));
            parts.push(keyed("stop", Border::new().grid_column(2).content(stop)));
        }
        Border::new()
            .grid_row(3)
            .on_preview_key_down(on_key(Focus::Trim, context))
            .content(
                Grid::new()
                    .columns([GridLength::Auto, GridLength::STAR, GridLength::Auto])
                    .column_spacing(12.0)
                    .min_height(32.0)
                    .keyed_children(parts),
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
    let info = probe(path).map(|info| (info, saved_audio_names(path)));
    Loaded::Info(info.map_err(text))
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

/// Saves a part of a clip, or of its mix, next to it. Returns the new file and its length in
/// seconds.
pub fn save_copy(
    path: &Path,
    mix: Option<&Mix>,
    (start, end): (f64, f64),
) -> Result<(PathBuf, f64), String> {
    let copy = clips::sibling_path(path, "trim");
    let source = mix.map_or_else(|| path.into(), Mix::path);
    let from = media::trim::trim(&source, &copy, start, end).map_err(text)?;
    Ok((copy, end - from))
}

pub fn mix_levels(path: &Path, gains: &[(usize, u32)]) -> Result<Mix, String> {
    mix(path, gains).map(Mix::new).map_err(text)
}

/// Saves a clip's mix next to it and copies that. Returns what to tell the user.
pub fn copy_mix(path: &Path, mix: &Mix) -> Result<String, String> {
    let copy = share::save_next_to(&mix.path(), path, "mix")
        .map_err(|e| ClipAction::Copy.failure(&text(e)))?;
    let name = copy.file_name().unwrap_or_default().to_string_lossy();
    match clips::copy_to_clipboard(&copy) {
        Ok(()) => Ok(format!("Saved and copied {name}")),
        Err(e) => Err(format!("Saved {name}, but couldn't copy it: {e}")),
    }
}

/// Rewrites a clip with only some of its original audio tracks, or with all of them. Returns its
/// new size.
pub fn restore(path: &Path, keep: Option<&[&str]>) -> Result<u64, String> {
    media::trim::set_audio(path, &protocol::muted_audio_path(path), keep)
        .and_then(|()| Ok(fs::metadata(path)?.len()))
        .map_err(|e| format!("Couldn't change the clip's audio: {e:#}"))
}

pub fn load_editor(path: &Path) -> Loaded {
    let image = thumbnail::decode_photo(path);
    let editor = image.map(|image| Box::new(Editor::new(image)));
    Loaded::Editor(editor.map_err(text))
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

    const AUDIO: [&str; 3] = [
        "Desktop + mic",
        protocol::DESKTOP_AUDIO_TRACK,
        protocol::MIC_TRACK,
    ];

    fn info() -> ClipInfo {
        ClipInfo {
            duration: 60.0,
            width: 1920,
            height: 1080,
            video_codec: "avc1".into(),
            audio_tracks: AUDIO.map(String::from).into(),
            audio_indices: vec![1, 2, 3],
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
        loaded(&mut details, Loaded::Info(Ok((info(), None))));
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
        let work = loaded(&mut details, Loaded::Info(Ok((info(), None))));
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
        let late = Event::Loaded(old, Loaded::Info(Ok((info(), None))));
        assert_eq!(details.handle(late), []);
        let late = Event::Loaded(old, Loaded::Frame(Ok(picture())));
        assert_eq!(details.handle(late), []);
        let open = details.open.as_ref().unwrap();
        assert!(open.info.is_none() && open.image.is_none());

        details.close();
        let late = Event::Loaded(old + 1, Loaded::Info(Ok((info(), None))));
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
                Work::OpenPlayer(id, "a.mp4".into(), None, vec![1, 2, 3]),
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
                Work::OpenPlayer(id, "a.mp4".into(), None, vec![1, 2, 3]),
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
        let work = loaded(&mut details, Loaded::Info(Ok((info(), None))));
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
        let saving = Work::Trim(details.opened, "a.mp4".into(), None, (10.0, 20.0));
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
            (Command::Rename, CardAction::Rename("a.mp4".into())),
            (Command::Delete, CardAction::Delete("a.mp4".into())),
        ] {
            assert_eq!(details.action(command), Some(action));
        }
        assert_eq!(details.handle(Event::Copy), [Work::Copy("a.mp4".into())]);
    }

    fn a_mix() -> Mix {
        Mix::new(tempfile::tempdir().unwrap())
    }

    /// Turns the microphone of `details` down to 40%. Returns the mix with that level.
    fn mixed(details: &mut Details) -> Mix {
        details.handle(Event::Level(1, 40));
        let mix = a_mix();
        details.handle(Event::Mixed(details.mixes, Ok(mix.clone())));
        mix
    }

    #[test]
    fn newer_level_change_replaces_an_older_mix() {
        let mut details = ready();
        let work = details.handle(Event::Level(1, 40));
        let first = details.mixes;
        assert_eq!(work, [Work::WaitToMix(first)]);
        let levels = |mic| vec![(1, 100), (2, mic)];
        let work = details.handle(Event::Mix(first));
        assert_eq!(work, [Work::Mix(first, "a.mp4".into(), levels(40))]);

        let work = details.handle(Event::Level(1, 30));
        let second = details.mixes;
        assert!(second != first);
        assert_eq!(work, [Work::WaitToMix(second)]);
        assert_eq!(details.handle(Event::Mix(first)), []);
        details.handle(Event::Mixed(first, Ok(a_mix())));
        let mixer = |details: &Details| {
            let mixer = &details.open.as_ref().unwrap().mixer;
            (mixer.waiting, mixer.mix.clone())
        };
        assert_eq!(mixer(&details), (Some(second), None));
        let mix = a_mix();
        details.handle(Event::Mixed(second, Ok(mix.clone())));
        assert_eq!(mixer(&details), (None, Some(mix)));
        assert_eq!(details.handle(Event::Level(1, 30)), []);

        details.handle(Event::Level(1, 20));
        details.open(clip("b.mp4"));
        details.handle(Event::Mixed(details.mixes, Ok(a_mix())));
        assert_eq!(mixer(&details), (None, None));
    }

    #[test]
    fn changing_a_level_while_playing_goes_on_at_the_same_time() {
        let mut details = playing(20.0);
        let work = details.handle(Event::Mute(1));
        assert_eq!(work, [Work::ClosePlayer, Work::WaitToMix(details.mixes)]);
        assert!(is_playing(&details));
        let mix = a_mix();
        let work = details.handle(Event::Mixed(details.mixes, Ok(mix.clone())));
        let id = details.generation;
        assert_eq!(
            work,
            [
                Work::OpenPlayer(id, "a.mp4".into(), Some(mix), vec![1]),
                Work::Seek(20.0),
                Work::Play
            ]
        );
    }

    #[test]
    fn playing_and_pausing_wait_for_the_mix() {
        let mut details = ready();
        details.handle(Event::Mute(0));
        assert_eq!(details.handle(Event::TogglePlay), []);
        assert!(is_playing(&details));
        assert_eq!(details.handle(Event::TogglePlay), []);
        assert_eq!(details.handle(Event::Mixed(details.mixes, Ok(a_mix()))), []);
        assert!(!is_playing(&details));

        details.handle(Event::Mute(0));
        details.handle(Event::TogglePlay);
        details.handle(Event::Seek(5.0));
        assert!(!is_playing(&details));
    }

    #[test]
    fn reset_uses_the_original_audio() {
        let mut details = ready();
        mixed(&mut details);
        assert_eq!(details.handle(Event::ResetLevels), []);
        let id = details.generation;
        let work = details.handle(Event::TogglePlay);
        let original = Work::OpenPlayer(id, "a.mp4".into(), None, vec![1, 2, 3]);
        assert_eq!(work[0], original);

        details.handle(Event::Level(0, 150));
        let late = details.mixes;
        let work = details.handle(Event::ResetLevels);
        assert_eq!(work[0], original);
        details.handle(Event::Mixed(late, Ok(a_mix())));
        assert_eq!(details.open.as_ref().unwrap().mixer.mix, None);
    }

    #[test]
    fn a_failed_mix_is_reported_and_never_replaced_by_the_original() {
        let mut details = playing(20.0);
        details.handle(Event::Level(1, 40));
        let work = details.handle(Event::Mixed(details.mixes, Err("disk full".into())));
        assert_eq!(work, [Work::MixProblem(Some("disk full".into()))]);
        assert!(!is_playing(&details));
        for event in [Event::TogglePlay, Event::Copy, Event::Share(Target::Upload)] {
            assert_eq!(details.handle(event), []);
        }
        let work = details.handle(Event::ResetLevels);
        assert_eq!(work, [Work::MixProblem(None)]);
        assert_eq!(details.handle(Event::TogglePlay).len(), 3);
    }

    #[test]
    fn a_mix_interrupted_by_a_rename_starts_over() {
        let mut details = ready();
        details.handle(Event::Level(1, 40));
        let first = details.mixes;
        details.handle(Event::Release("a.mp4".into()));
        details.handle(Event::Mixed(first, Ok(a_mix())));
        let work = details.handle(Event::Renamed("a.mp4".into(), "b.mp4".into()));
        assert_eq!(work, [Work::WaitToMix(details.mixes)]);
        assert!(details.mixes != first);
        let mix = a_mix();
        details.handle(Event::Mixed(details.mixes, Ok(mix.clone())));

        details.handle(Event::Release("b.mp4".into()));
        let work = details.handle(Event::Kept("b.mp4".into()));
        assert_eq!(work, []);
        assert_eq!(details.open.as_ref().unwrap().mixer.mix, Some(mix));
    }

    #[test]
    fn copies_have_the_chosen_levels() {
        let mut details = editing();
        assert_eq!(details.handle(Event::Copy), [Work::Copy("a.mp4".into())]);
        details.handle(Event::Level(1, 40));
        assert_eq!(details.handle(Event::Copy), []);
        assert_eq!(details.handle(Event::SaveCopy), []);
        let mix = a_mix();
        details.handle(Event::Mixed(details.mixes, Ok(mix.clone())));
        let work = details.handle(Event::Copy);
        assert_eq!(work, [Work::CopyMix("a.mp4".into(), mix.clone())]);
        let work = details.handle(Event::SaveCopy);
        let range = (10.0, 20.0);
        let trim = Work::Trim(details.opened, "a.mp4".into(), Some(mix), range);
        assert_eq!(work, [trim]);
    }

    fn sharing(details: &Details) -> Option<Progress> {
        let sharing = details.open.as_ref()?.sharing.as_ref()?;
        Some(sharing.progress)
    }

    #[test]
    fn sharing_waits_for_the_mix() {
        let mut details = ready();
        details.handle(Event::Level(1, 40));
        assert_eq!(details.handle(Event::Share(Target::Discord(10))), []);
        let mix = a_mix();
        details.handle(Event::Mixed(details.mixes, Ok(mix.clone())));
        let work = details.handle(Event::Share(Target::Discord(10)));
        let [Work::Share(opened, share)] = &work[..] else {
            panic!("{work:?}");
        };
        assert_eq!((share.mix.as_ref(), share.audio), (Some(&mix), Some(1)));
        assert_eq!((share.duration, share.target), (60.0, Target::Discord(10)));
        assert_eq!(sharing(&details), Some(Progress::Encoding(0.0)));
        assert_eq!(details.handle(Event::Share(Target::Upload)), []);

        let opened = *opened;
        details.handle(Event::Sharing(opened, Progress::Uploading));
        assert_eq!(sharing(&details), Some(Progress::Uploading));
        details.handle(Event::Shared(opened + 1));
        assert!(details.is_sharing());
        details.handle(Event::Shared(opened));
        assert!(!details.is_sharing());
        let mut details = ready();
        let work = details.handle(Event::Share(Target::Upload));
        assert!(matches!(&work[..], [Work::Share(_, share)] if share.mix.is_none()));
    }

    #[test]
    fn only_a_readable_clip_can_be_shared() {
        let mut details = Details::default();
        details.open(clip("a.png"));
        assert_eq!(details.handle(Event::Share(Target::Upload)), []);
        details.open(clip("a.mp4"));
        assert_eq!(details.handle(Event::Share(Target::Upload)), []);
        let mut details = editing();
        assert_eq!(details.handle(Event::Share(Target::Upload)), []);
    }

    #[test]
    fn stopping_or_leaving_tells_the_export_to_stop() {
        for event in [Event::StopSharing, Event::Found(None)] {
            let mut details = ready();
            let work = details.handle(Event::Share(Target::Upload));
            let [Work::Share(_, share)] = &work[..] else {
                panic!("{work:?}");
            };
            assert!(!share.stop.is_stopped());
            details.handle(event);
            assert!(share.stop.is_stopped() && !details.is_sharing());
        }
    }

    #[test]
    fn a_track_left_out_of_the_file_can_be_put_back() {
        let mut details = Details::default();
        details.open(clip("a.mp4"));
        let without_mic = || {
            let mut info = info();
            info.audio_tracks = vec![protocol::DESKTOP_AUDIO_TRACK.into()];
            info.audio_indices = vec![1];
            Loaded::Info(Ok((info, Some(AUDIO.map(String::from).into()))))
        };
        loaded(&mut details, without_mic());
        loaded(&mut details, Loaded::Frame(Ok(picture())));
        let missing = |details: &Details| details.open.as_ref().unwrap().missing_tracks();
        assert_eq!(missing(&details), [false]);
        assert_eq!(details.handle(Event::Restore(true)), []);

        details.handle(Event::TogglePlay);
        let work = details.handle(Event::Restore(false));
        let restore = Work::Restore(details.opened, "a.mp4".into(), None);
        assert_eq!(work, [Work::ClosePlayer, restore]);
        assert_eq!(details.handle(Event::TogglePlay), []);
        details.handle(Event::Restored(details.opened, None));
        assert_eq!(missing(&details), [false]);

        details.handle(Event::Restore(false));
        let work = details.handle(Event::Restored(details.opened, Some(2048)));
        assert_eq!(work, [Work::Probe(details.generation, "a.mp4".into())]);
        loaded(&mut details, Loaded::Info(Ok((info(), None))));
        assert!(missing(&details).is_empty());
        let mut found = clip("a.mp4");
        found.size = 2048;
        assert_eq!(details.handle(Event::Found(Some(found))), []);
    }

    #[test]
    fn a_track_is_not_put_back_while_the_file_is_in_use() {
        let mut details = ready();
        details.open.as_mut().unwrap().saved_audio = Some(AUDIO.map(String::from).into());
        let info = &mut details.open.as_mut().unwrap().info;
        info.as_mut().unwrap().audio_tracks.pop();
        details.handle(Event::Share(Target::Upload));
        assert_eq!(details.handle(Event::Restore(false)), []);
        details.handle(Event::StopSharing);
        assert_eq!(details.handle(Event::Restore(false)).len(), 1);
    }

    /// The page of `a.png`, being drawn on.
    fn drawing() -> Details {
        let mut details = Details::default();
        details.open(clip("a.png"));
        loaded(&mut details, Loaded::Photo(Ok((picture(), (100, 80)))));
        let work = details.handle(Event::Edit(true));
        let id = details.generation;
        assert_eq!(work, [Work::Editor(id, "a.png".into())]);
        assert_eq!(details.handle(Event::Edit(true)), []);
        let editor = Editor::new(image::RgbaImage::new(100, 80));
        loaded(&mut details, Loaded::Editor(Ok(Box::new(editor))));
        assert!(details.is_editing());
        details
    }

    fn draw_mark(details: &mut Details) {
        let at = |x, y| chroma_overlay::selection::Point { x, y };
        let press = Change::Press(at(10, 10), 1.0);
        assert_eq!(details.handle(Event::Mark(press)), [Work::Redraw]);
        details.handle(Event::Mark(Change::Drag(at(40, 40))));
        details.handle(Event::Mark(Change::Release));
        details.handle(Event::Redraw);
    }

    fn output(work: Vec<Work>) -> (Output, bool) {
        let [Work::Output(_, output, path, picture)] = &work[..] else {
            panic!("{work:?}");
        };
        assert_eq!(path, Path::new("a.png"));
        (*output, matches!(picture, Picture::Marked(_)))
    }

    #[test]
    fn a_marked_copy_is_saved_once_and_ends_drawing() {
        let mut details = drawing();
        assert_eq!(details.handle(Event::SaveCopy), []);
        draw_mark(&mut details);
        let work = details.handle(Event::SaveCopy);
        assert_eq!(output(work), (Output::Save, true));
        assert_eq!(details.handle(Event::SaveCopy), []);
        assert_eq!(details.handle(Event::Mark(Change::Undo)), []);
        details.handle(Event::Edit(false));
        assert!(details.has_unsaved_marks());

        let finished = |done| Event::Finished(details.opened, Output::Save, done);
        let (failed, saved) = (finished(false), finished(true));
        details.handle(failed);
        assert!(details.has_unsaved_marks());
        details.handle(Event::SaveCopy);
        details.handle(saved);
        assert!(!details.is_editing());
    }

    #[test]
    fn copying_and_sharing_a_screenshot_use_its_marks() {
        let mut details = drawing();
        assert_eq!(details.handle(Event::Copy), [Work::Copy("a.png".into())]);
        let work = details.handle(Event::Share(Target::Upload));
        assert_eq!(output(work), (Output::Upload, false));
        assert!(details.is_sharing() && details.is_uploading());
        details.handle(Event::Finished(details.opened, Output::Upload, true));
        assert!(!details.is_sharing());
        assert_eq!(details.handle(Event::Share(Target::Discord(10))), []);

        draw_mark(&mut details);
        let work = details.handle(Event::Copy);
        assert_eq!(output(work), (Output::Copy, true));
        details.handle(Event::Finished(details.opened, Output::Copy, true));
        assert!(details.has_unsaved_marks());
        let work = details.handle(Event::Share(Target::Upload));
        assert_eq!(output(work), (Output::Upload, true));
        let work = details.handle(Event::SaveAs);
        assert_eq!(output(work), (Output::SaveAs, true));
        details.handle(Event::Finished(details.opened, Output::SaveAs, true));
        assert!(details.is_editing() && !details.has_unsaved_marks());
    }

    #[test]
    fn a_screenshot_is_saved_elsewhere_without_drawing_on_it() {
        let mut details = Details::default();
        details.open(clip("a.png"));
        assert_eq!(details.handle(Event::SaveAs), []);
        loaded(&mut details, Loaded::Photo(Ok((picture(), (100, 80)))));
        let work = details.handle(Event::SaveAs);
        assert_eq!(output(work), (Output::SaveAs, false));
    }

    #[test]
    fn marks_survive_a_rename() {
        let mut details = drawing();
        draw_mark(&mut details);
        details.handle(Event::Release("a.png".into()));
        assert_eq!(details.handle(Event::SaveCopy), []);
        details.handle(Event::Renamed("a.png".into(), "b.png".into()));
        assert!(details.has_unsaved_marks());
        let work = details.handle(Event::SaveCopy);
        assert!(matches!(&work[..], [Work::Output(_, _, path, _)] if path == Path::new("b.png")));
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
