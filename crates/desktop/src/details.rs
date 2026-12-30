mod mixer;
pub(crate) mod photo;
use gpui_component::menu::{DropdownMenu, PopupMenuItem};
use photo::Output;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use gpui::{
    AnyElement, AppContext, Context, Entity, EventEmitter, Focusable, ImageSource,
    InteractiveElement, IntoElement, ObjectFit, ParentElement, Render, RenderImage, SharedString,
    StatefulInteractiveElement, Styled, StyledImage, Subscription, Task, Window, actions, div, img,
    prelude::FluentBuilder as _, px, relative,
};
use gpui_component::{
    ActiveTheme, Disableable, Icon, Selectable, Sizable, StyledExt, WindowExt,
    button::{Button, ButtonVariant, ButtonVariants},
    h_flex,
    input::{Input, InputEvent, InputState},
    notification::Notification,
    slider::{Slider, SliderEvent, SliderState},
    v_flex,
};
use gpui_kit_assets::IconName;
use library::editing::{
    MIN_TRIM, MIX_NAME, Sources, encode_for_sharing, filmstrip_times, saved_audio_names, set_edge,
    trim,
};
use media::trim::ClipInfo;

use crate::clips::{self, Clip, format_duration, format_time, parse_time};
use crate::preview::{FILMSTRIP_WIDTH, PREVIEW_WIDTH, to_image};
use media::player::{Player, PlayerEvent};

actions!(chroma, [CancelRename]);

const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

/// Key context around the rename field, so Escape cancels the rename instead of closing the clip.
pub const RENAME_CONTEXT: &str = "ClipRename";

pub enum DetailsEvent {
    /// Files changed on disk; select `path` once the library has been rescanned.
    LibraryChanged(Option<PathBuf>),
    CopySaved(PathBuf),
    Original(PathBuf),
    Close,
    FavoriteChanged(bool),
}

#[derive(Clone, Copy)]
enum Export {
    Discord(u64),
    Upload,
    Gif,
}

enum Exported {
    File(PathBuf, u64),
    Gif(PathBuf, u64),
    Link(String),
}

fn share_clip(source: &Path, start: f64, end: f64, audio: Option<u32>) -> anyhow::Result<Exported> {
    let account = chroma_overlay::upload::Account::current()?;
    let available = account.available()?;
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("clip.mp4");
    encode_for_sharing(source, &path, start, end, audio, available, |_| Ok(()))?;
    let picture = library::thumbnail::first_frame(&path, library::thumbnail::WIDTH).ok();
    let name = clips::display_title(source);
    account.send_clip(&path, &name, picture).map(Exported::Link)
}

enum Handle {
    Start,
    End,
    Cursor,
}

pub struct ClipDetails {
    clip: Clip,
    photo: photo::Photo,
    mixer: mixer::Mixer,
    original: Option<PathBuf>,
    editing: bool,
    position: f64,
    scrub: Option<Entity<SliderState>>,
    resync_scrub: bool,
    info: Option<Result<ClipInfo, String>>,
    preview: Option<Arc<RenderImage>>,
    preview_error: Option<SharedString>,
    filmstrip: Vec<Option<Arc<RenderImage>>>,
    /// Replaced frames, released from the GPU atlas on the next render.
    stale_images: Vec<Arc<RenderImage>>,
    preview_loading: bool,
    queued_preview: Option<f64>,
    strip: std::rc::Rc<std::cell::Cell<gpui::Bounds<gpui::Pixels>>>,
    drag: Option<Handle>,
    range: (f64, f64),
    /// How much of the trimmed copy is saved, in percent.
    trimming: Option<Arc<AtomicU32>>,
    /// Size limit in MB of the Discord copy being made.
    exporting: Option<Export>,
    /// In-app playback, started the first time Play is pressed.
    playback: Option<Playback>,
    /// Original audio track names while some are muted (left out of the file itself).
    saved_audio: Option<Vec<String>>,
    /// The file is being rewritten with different audio.
    muting: bool,
    /// The file is being moved to the Recycle Bin, which can wait on a question from Windows.
    deleting: bool,
    rename: Option<Entity<InputState>>,
    rename_error: Option<SharedString>,
    favorite: bool,
    /// Typed Start and End times, created on first render (inputs need a window).
    trim_inputs: Option<(Entity<InputState>, Entity<InputState>)>,
    /// The slider moved; the typed times are rewritten on the next render.
    resync_trim_inputs: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<DetailsEvent> for ClipDetails {}

impl ClipDetails {
    #[cfg(windows)]
    pub fn has_pending_work(&self) -> bool {
        self.editing
            || self.rename.is_some()
            || self.exporting.is_some()
            || self.photo.busy
            || self.trimming.is_some()
            || self.muting
            || self.deleting
    }

    pub fn new(clip: Clip, original: Option<PathBuf>, cx: &mut Context<Self>) -> Self {
        if !clip.screenshot() {
            let path = clip.path.clone();
            cx.spawn(async move |this, cx| {
                let (info, saved) = cx
                    .background_spawn(async move {
                        let info = media::trim::probe(&path).map_err(|e| format!("{e:#}"));
                        (info, saved_audio_names(&path))
                    })
                    .await;
                this.update(cx, |this, cx| {
                    this.saved_audio = saved;
                    this.set_info(info, cx)
                })
            })
            .detach();
        }
        let mut details = Self {
            photo: Default::default(),
            mixer: Default::default(),
            original,
            editing: false,
            position: 0.,
            scrub: None,
            resync_scrub: false,
            clip,
            info: None,
            preview: None,
            preview_error: None,
            filmstrip: Vec::new(),
            stale_images: Vec::new(),
            preview_loading: false,
            queued_preview: None,
            strip: Default::default(),
            drag: None,
            range: (0.0, 0.0),
            trimming: None,
            exporting: None,
            playback: None,
            saved_audio: None,
            muting: false,
            deleting: false,
            rename: None,
            rename_error: None,
            favorite: false,
            trim_inputs: None,
            resync_trim_inputs: false,
            _subscriptions: Vec::new(),
        };
        if details.clip.screenshot() {
            details.load_photo(cx)
        } else {
            details.request_preview(0.0, cx)
        }
        details
    }

    pub fn path(&self) -> &PathBuf {
        &self.clip.path
    }

    pub fn set_favorite(&mut self, favorite: bool, cx: &mut Context<Self>) {
        if self.favorite != favorite {
            self.favorite = favorite;
            cx.notify();
        }
    }

    fn duration(&self) -> f64 {
        match &self.info {
            Some(Ok(info)) => info.duration,
            _ => 0.0,
        }
    }

    pub fn edit(&mut self, cx: &mut Context<Self>) {
        if self.clip.screenshot() {
            self.photo.editing = true;
            if let Some(editor) = &mut self.photo.editor {
                editor.set_tool(chroma_overlay::selection::Tool::Pen);
            }
        } else {
            self.editing = true;
            self.mixer.open = false;
            if self.filmstrip.is_empty()
                && let Some(Ok(info)) = &self.info
            {
                self.load_filmstrip(filmstrip_times(info.duration, &info.keyframes), cx)
            }
        }
        cx.notify();
    }

    pub fn pause(&mut self) {
        self.mixer.resume = false;
        if let Some(playback) = &mut self.playback {
            playback.player.pause();
            playback.playing = false;
        }
    }

    pub fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.rename.is_some() {
            self.cancel_rename(&CancelRename, window, cx)
        } else if self.photo.editing {
            self.cancel_photo(cx)
        } else if self.editing {
            self.editing = false;
            self.range = (0., self.duration());
            self.drag = None;
            self.resync_trim_inputs = true;
        } else if self.mixer.open {
            self.mixer.open = false
        } else {
            return false;
        }
        cx.notify();
        true
    }

    fn audio_indices(&self) -> Vec<u32> {
        if self.mixer.preview.is_some() {
            return vec![1];
        }
        match &self.info {
            Some(Ok(info)) => info.audio_indices.clone(),
            _ => Vec::new(),
        }
    }

    fn sources(&self) -> Option<Sources> {
        match &self.info {
            Some(Ok(info)) => Some(Sources::of(&info.audio_tracks, self.saved_audio.as_deref())),
            _ => None,
        }
    }

    /// Takes the game's (or else the mic's) track out of the clip file, or puts it back.
    fn toggle_mute(&mut self, game: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sources) = self.sources() else {
            return;
        };
        if self.muting || self.deleting {
            return;
        }
        let keep = sources.keep_after_toggle(game);
        // The player holds the file open, and the file is about to be replaced.
        self.playback = None;
        self.muting = true;
        cx.notify();
        let path = self.clip.path.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let originals = protocol::muted_audio_path(&path);
                    media::trim::set_audio(&path, &originals, keep.as_deref())?;
                    let info = media::trim::probe(&path)?;
                    let size = std::fs::metadata(&path)?.len();
                    anyhow::Ok((info, saved_audio_names(&path), size))
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.muting = false;
                match result {
                    Ok((info, saved, size)) => {
                        if let Some(Ok(current)) = &mut this.info {
                            current.audio_tracks = info.audio_tracks;
                            current.audio_indices = info.audio_indices;
                            let names = current.audio_tracks.clone();
                            this.init_levels(&names, cx);
                        }
                        this.saved_audio = saved;
                        this.clip.size = size;
                        cx.emit(DetailsEvent::LibraryChanged(Some(this.clip.path.clone())));
                    }
                    Err(e) => window.push_notification(
                        Notification::error(format!("Couldn't change the clip's audio: {e:#}")),
                        cx,
                    ),
                }
                cx.notify();
            })
        })
        .detach();
    }

    fn ensure_trim_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.trim_inputs.is_some() || !self.editing || self.scrub.is_none() {
            return;
        }
        let (start, end) = self.range;
        let make = |value: f64, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).default_value(format_time(value)))
        };
        let start_input = make(start, window, cx);
        let end_input = make(end, window, cx);
        for (input, is_start) in [(&start_input, true), (&end_input, false)] {
            self._subscriptions.push(cx.subscribe_in(
                input,
                window,
                move |this, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                        this.commit_trim_input(is_start, window, cx);
                    }
                },
            ));
        }
        self.trim_inputs = Some((start_input, end_input));
    }

    /// Applies a typed Start or End time to the trim range; unreadable text snaps back.
    fn commit_trim_input(&mut self, is_start: bool, _window: &mut Window, cx: &mut Context<Self>) {
        let Some((start_input, end_input)) = &self.trim_inputs else {
            return;
        };
        let input = if is_start { start_input } else { end_input };
        let duration = self.duration();
        let range = match parse_time(&input.read(cx).value()) {
            Some(seconds) => set_edge(self.range, is_start, seconds, duration),
            None => self.range,
        };
        let changed = range != self.range;
        self.range = range;
        let (start, end) = range;
        self.resync_trim_inputs = true;
        if changed {
            self.show_time(if is_start { start } else { end }, cx);
        }
        cx.notify();
    }

    fn sync_trim_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.resync_trim_inputs) {
            return;
        }
        let Some((start_input, end_input)) = &self.trim_inputs else {
            return;
        };
        let (start, end) = self.range;
        for (input, value) in [(start_input, start), (end_input, end)] {
            // Don't overwrite a time the user is in the middle of typing.
            if !input.read(cx).focus_handle(cx).is_focused(window) {
                input.update(cx, |input, cx| {
                    input.set_value(format_time(value), window, cx)
                });
            }
        }
    }

    /// Hands over every GPU image this panel holds, for the owner to release.
    pub fn take_images(&mut self) -> Vec<Arc<RenderImage>> {
        let mut images = std::mem::take(&mut self.stale_images);
        images.extend(self.preview.take());
        images.extend(self.filmstrip.drain(..).flatten());
        images
    }

    fn set_info(&mut self, info: Result<ClipInfo, String>, cx: &mut Context<Self>) {
        if let Ok(info) = &info {
            let duration = info.duration;
            self.range = (0., duration);
            if self.editing {
                self.load_filmstrip(filmstrip_times(duration, &info.keyframes), cx);
            }
            self.init_levels(&info.audio_tracks, cx);
            let scrub = cx.new(|_| {
                SliderState::new()
                    .min(0.)
                    .max(duration.max(0.1) as f32)
                    .step(0.05)
                    .default_value(0.)
            });
            self._subscriptions
                .push(cx.subscribe(&scrub, |this, _, event: &SliderEvent, cx| {
                    if let SliderEvent::Release(value) = event {
                        this.show_time(value.start() as f64, cx);
                        cx.notify()
                    }
                }));
            self.scrub = Some(scrub);
        }
        self.info = Some(info);
        cx.notify();
    }

    /// Decodes evenly spaced frames for the trim strip, one at a time so the preview stays responsive.
    fn load_filmstrip(&mut self, times: Vec<f64>, cx: &mut Context<Self>) {
        self.filmstrip = vec![None; times.len()];
        let path = self.clip.path.clone();
        cx.spawn(async move |this, cx| {
            for (index, seconds) in times.into_iter().enumerate() {
                let path = path.clone();
                let frame = cx
                    .background_spawn(async move {
                        media::frame::frame_at(&path, seconds, FILMSTRIP_WIDTH)
                    })
                    .await;
                let Ok(frame) = frame else {
                    continue;
                };
                let alive = this.update(cx, |this, cx| {
                    if let Some(slot) = this.filmstrip.get_mut(index) {
                        *slot = Some(to_image(frame));
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn request_preview(&mut self, seconds: f64, cx: &mut Context<Self>) {
        if self.preview_loading {
            self.queued_preview = Some(seconds);
            return;
        }
        self.preview_loading = true;
        let path = self.clip.path.clone();
        cx.spawn(async move |this, cx| {
            let frame = cx
                .background_spawn(
                    async move { media::frame::frame_at(&path, seconds, PREVIEW_WIDTH) },
                )
                .await;
            this.update(cx, |this, cx| {
                this.preview_loading = false;
                if this.playback.is_some() {
                    this.queued_preview = None;
                    return;
                }
                match frame {
                    Ok(frame) => {
                        this.stale_images
                            .extend(this.preview.replace(to_image(frame)));
                        this.preview_error = None;
                    }
                    Err(e) => this.preview_error = Some(format!("{e:#}").into()),
                }
                if let Some(next) = this.queued_preview.take() {
                    this.request_preview(next, cx);
                }
                cx.notify();
            })
        })
        .detach();
    }

    fn save_trim(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (start, end) = self.range;
        if self.blocked() {
            return;
        }
        let source = self.source_path();
        let keep = self.mixer.preview.clone();
        let destination = clips::sibling_path(&self.clip.path, "trim");
        let percent = Arc::new(AtomicU32::new(0));
        self.trimming = Some(percent.clone());
        cx.notify();
        cx.spawn(async move |this, cx| {
            while this
                .update(cx, |this, cx| {
                    cx.notify();
                    this.trimming.is_some()
                })
                .unwrap_or(false)
            {
                cx.background_executor().timer(PROGRESS_INTERVAL).await;
            }
        })
        .detach();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let _keep = keep;
                    trim(&source, &destination, (start, end), |value| {
                        percent.store(value, Ordering::Relaxed)
                    })
                    .map(|saved| (destination, saved))
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.trimming = None;
                match result {
                    Ok((path, saved)) => {
                        window.push_notification(Notification::success(saved), cx);
                        cx.emit(DetailsEvent::CopySaved(path));
                    }
                    Err(e) => window.push_notification(
                        Notification::error(format!("Couldn't trim the clip: {e:#}")),
                        cx,
                    ),
                }
                cx.notify();
            })
        })
        .detach();
    }

    fn export(&mut self, target: Export, window: &mut Window, cx: &mut Context<Self>) {
        if self.blocked() {
            return;
        }
        let (start, end) = self.range;
        let source = self.source_path();
        let keep = self.mixer.preview.clone();
        let original = self.clip.path.clone();
        // The first audio track has everything left in the file, mixed.
        let audio = self.audio_indices().first().copied();
        self.exporting = Some(target);
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let _keep = keep;
                    let megabytes = match target {
                        Export::Discord(megabytes) => megabytes,
                        Export::Upload => return share_clip(&source, start, end, audio),
                        Export::Gif => {
                            let destination = clips::gif_path(&original);
                            return media::gif::export(&source, &destination, start, end, |_| {
                                Ok(())
                            })
                            .map(|bytes| Exported::Gif(destination, bytes));
                        }
                    };
                    let destination = clips::sibling_path(&original, &format!("{megabytes}MB"));
                    media::export::export(
                        &source,
                        &destination,
                        start,
                        end,
                        megabytes * 1_000_000,
                        audio,
                        |_| Ok(()),
                    )
                    .map(|bytes| Exported::File(destination, bytes))
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.exporting = None;
                match result {
                    Ok(Exported::Link(url)) => {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(url));
                        window.push_notification(Notification::success("Clip link copied"), cx);
                    }
                    Ok(Exported::File(path, bytes)) => {
                        let size = bytes as f64 / 1_000_000.0;
                        let copied = clips::copy_to_clipboard(&path).is_ok();
                        window.push_notification(
                            Notification::success(if copied {
                                format!(
                                    "Made a {size:.1} MB copy and copied it. Paste it into Discord."
                                )
                            } else {
                                format!("Made a {size:.1} MB copy next to the clip.")
                            }),
                            cx,
                        );
                        cx.emit(DetailsEvent::LibraryChanged(Some(this.clip.path.clone())));
                    }
                    Ok(Exported::Gif(path, bytes)) => {
                        let size = bytes as f64 / 1_000_000.0;
                        let name = path.file_name().unwrap_or_default().display();
                        let copied = clips::copy_to_clipboard(&path).is_ok();
                        let also = if copied { " and copied it" } else { "" };
                        window.push_notification(
                            Notification::success(format!("Saved {name} ({size:.1} MB){also}.")),
                            cx,
                        );
                    }
                    Err(e) => window.push_notification(
                        Notification::error(format!("Couldn’t export clip: {e}")),
                        cx,
                    ),
                }
                cx.notify();
            })
        })
        .detach();
    }

    /// Plays or pauses the clip in the panel, with sound.
    pub fn toggle_playback(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.clip.screenshot() || self.blocked() {
            return;
        }
        if self.playback.is_none() {
            match Playback::start(
                self.source_path(),
                self.duration(),
                self.audio_indices(),
                window,
                cx,
            ) {
                Ok(mut playback) => {
                    playback.time = self.position;
                    if self.position > 0. {
                        playback.player.seek(self.position)
                    }
                    self.playback = Some(playback)
                }
                Err(e) => {
                    window.push_notification(
                        Notification::error(format!("Couldn't play the clip: {e:#}")),
                        cx,
                    );
                    return;
                }
            }
        }
        if let Some(playback) = &mut self.playback {
            if playback.playing {
                playback.player.pause();
            } else {
                if self.editing && (playback.time < self.range.0 || playback.time >= self.range.1) {
                    playback.player.seek(self.range.0)
                }
                playback.player.play();
            }
            // Shown straight away; the player's next status report confirms it.
            playback.playing = !playback.playing;
        }
        cx.notify();
    }

    /// Shows the frame at `seconds`: through the player when it's open, else by decoding it.
    fn show_time(&mut self, seconds: f64, cx: &mut Context<Self>) {
        self.position = seconds;
        self.resync_scrub = true;
        self.mixer.resume = false;
        match &mut self.playback {
            Some(playback) => {
                playback.player.pause();
                playback.player.seek(seconds);
                playback.time = seconds;
                playback.playing = false;
            }
            None => self.request_preview(seconds, cx),
        }
    }

    fn on_player_event(&mut self, event: PlayerEvent, cx: &mut Context<Self>) {
        match event {
            PlayerEvent::Frame(frame) => {
                self.stale_images
                    .extend(self.preview.replace(to_image(frame)));
                self.preview_error = None;
            }
            PlayerEvent::Status {
                time,
                duration,
                playing,
            } => {
                if let Some(playback) = &mut self.playback {
                    if self.editing && playing && time >= self.range.1 {
                        playback.player.pause();
                        playback.player.seek(self.range.0);
                    }
                    playback.time = time;
                    playback.duration = duration;
                    playback.playing = playing;
                    playback.resync_seek = true;
                }
            }
            PlayerEvent::Error(error) => {
                self.playback = None;
                self.preview_error = Some(format!("Playback failed. {error}").into());
            }
        }
        cx.notify();
    }

    pub fn play(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(e) = clips::open_with_default_app(&self.clip.path) {
            window.push_notification(Notification::error(format!("Couldn't open clip: {e}")), cx);
        }
    }

    fn show_in_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(e) = clips::show_in_explorer(&self.clip.path) {
            window.push_notification(
                Notification::error(format!("Couldn't open file manager: {e}")),
                cx,
            );
        }
    }

    pub fn start_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.rename.is_some() || self.deleting {
            return;
        }
        let title = self.clip.title().to_string();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(title));
        // Selected, so typing replaces the generated name.
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        self._subscriptions.push(cx.subscribe_in(
            &input,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.commit_rename(window, cx);
                }
            },
        ));
        self.rename = Some(input);
        self.rename_error = None;
        cx.notify();
    }

    fn cancel_rename(&mut self, _: &CancelRename, _: &mut Window, cx: &mut Context<Self>) {
        self.rename = None;
        self.rename_error = None;
        cx.notify();
    }

    fn commit_rename(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.deleting {
            return;
        }
        let Some(input) = &self.rename else {
            return;
        };
        let name = input.read(cx).value().to_string();
        match clips::rename(&self.clip.path, &name) {
            Ok(path) => {
                self.rename = None;
                cx.emit(DetailsEvent::LibraryChanged(Some(path)));
            }
            Err(e) => self.rename_error = Some(e.to_string().into()),
        }
        cx.notify();
    }

    pub fn copy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.clip.screenshot() {
            self.photo_output(Output::Copy, window, cx);
            return;
        }
        if self.blocked() {
            return;
        }
        if let Some(temp) = self.mixer.preview.clone() {
            let dest = clips::sibling_path(&self.clip.path, "mix");
            cx.spawn_in(window, async move |this, cx| {
                let result = cx
                    .background_spawn(async move {
                        let mut source = std::fs::File::open(temp.path().join(MIX_NAME))?;
                        let mut out = std::fs::File::create_new(&dest)?;
                        std::io::copy(&mut source, &mut out)?;
                        std::io::Result::Ok(dest)
                    })
                    .await;
                this.update_in(cx, |_, window, cx| {
                    match result.and_then(|path| clips::copy_to_clipboard(&path)) {
                        Ok(()) => window.push_notification(
                            Notification::success("Saved and copied the mixed clip"),
                            cx,
                        ),
                        Err(e) => window.push_notification(Notification::error(e.to_string()), cx),
                    }
                })
            })
            .detach();
            return;
        }
        match clips::copy_to_clipboard(&self.clip.path) {
            Ok(()) => window.push_notification(
                Notification::success(format!(
                    "Copied {}. Paste it into Discord or a folder.",
                    self.clip.name
                )),
                cx,
            ),
            Err(e) => window.push_notification(
                Notification::error(format!("Couldn't copy the clip: {e}")),
                cx,
            ),
        }
    }

    pub fn confirm_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.deleting {
            return;
        }
        let details = cx.entity().downgrade();
        let path = self.clip.path.clone();
        let name = self.clip.name.clone();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let details = details.clone();
            let path = path.clone();
            alert
                .title("Delete this capture?")
                .description(format!("{name} will be moved to the Recycle Bin."))
                .ok_text("Delete")
                .ok_variant(ButtonVariant::Danger)
                .show_cancel(true)
                .on_ok(move |_, window, cx| {
                    let _ = details.update(cx, |this, cx| this.delete(path.clone(), window, cx));
                    true
                })
        });
    }

    fn delete(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.deleting {
            return;
        }
        // The player holds the file open.
        if let Some(playback) = self.playback.take() {
            self.position = playback.time;
            self.resync_scrub = true;
        }
        self.deleting = true;
        cx.notify();
        // Windows may ask about a file it can't recycle, which must not block this thread.
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move { clips::move_to_recycle_bin(&path) })
                .await;
            match result {
                Ok(()) => this.update(cx, |_, cx| cx.emit(DetailsEvent::LibraryChanged(None))),
                Err(e) => {
                    let _ = this.update(cx, |this, cx| {
                        this.deleting = false;
                        cx.notify();
                    });
                    cx.update(|window, cx| {
                        window.push_notification(
                            Notification::error(format!("Couldn't delete the capture: {e}")),
                            cx,
                        );
                    })
                }
            }
        })
        .detach();
    }

    fn render_player_controls(&self, cx: &mut Context<Self>) -> AnyElement {
        let playing = self.playback.as_ref().is_some_and(|p| p.playing);
        let time = self.playback.as_ref().map_or(self.position, |p| p.time);
        let slider = self
            .playback
            .as_ref()
            .map(|p| &p.seek)
            .or(self.scrub.as_ref());
        h_flex()
            .gap_3()
            .w_full()
            .text_sm()
            .child(
                Button::new("play")
                    .ghost()
                    .icon(if playing {
                        IconName::Pause
                    } else {
                        IconName::Play
                    })
                    .accessibility_label(if playing { "Pause" } else { "Play" })
                    .tooltip("Play or pause (Space)")
                    .disabled(self.blocked())
                    .on_click(cx.listener(|this, _, w, cx| this.toggle_playback(w, cx))),
            )
            .child(format_duration(time))
            .child(
                div().flex_1().min_w_0().children(
                    slider.map(|s| Slider::new(s).accessibility_label("Playback position")),
                ),
            )
            .child(
                div()
                    .text_color(cx.theme().muted_foreground)
                    .child(format_duration(self.duration())),
            )
            .child(
                Button::new("audio")
                    .ghost()
                    .selected(self.mixer.open)
                    .icon(IconName::Volume2)
                    .label(if self.mixer.pending {
                        "Mixing…"
                    } else {
                        "Audio"
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.mixer.open = !this.mixer.open;
                        cx.notify()
                    })),
            )
            .child(
                Button::new("trim")
                    .outline()
                    .label("Trim")
                    .icon(IconName::Scissors)
                    .disabled(self.scrub.is_none() || self.blocked())
                    .on_click(cx.listener(|this, _, _, cx| this.edit(cx))),
            )
            .into_any_element()
    }

    fn render_preview(&self, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let message = match (&self.preview, &self.preview_error) {
            (_, Some(error)) => Some(error.clone()),
            (Some(_), None) => None,
            (None, None) => Some("Loading preview…".into()),
        };
        div()
            .w_full()
            .h_full()
            .rounded_lg()
            .overflow_hidden()
            .bg(gpui::black())
            .relative()
            .flex()
            .items_center()
            .justify_center()
            .when_some(self.preview.clone(), |this, image| {
                this.child(
                    img(ImageSource::Render(image))
                        .size_full()
                        .object_fit(ObjectFit::Contain),
                )
            })
            .when_some(message, |this, message| {
                this.child(
                    div()
                        .absolute()
                        .bg(gpui::black())
                        .rounded_md()
                        .p_3()
                        .text_xs()
                        .text_center()
                        .text_color(theme.muted_foreground)
                        .child(message),
                )
            })
    }

    fn render_title(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        match &self.rename {
            Some(input) => v_flex()
                .key_context(RENAME_CONTEXT)
                .on_action(cx.listener(Self::cancel_rename))
                .gap_1()
                .child(
                    h_flex()
                        .gap_1()
                        .child(div().flex_1().child(Input::new(input).small().suffix(
                            div().text_xs().text_color(theme.muted_foreground).child(
                                if self.clip.screenshot() {
                                    ".png"
                                } else {
                                    ".mp4"
                                },
                            ),
                        )))
                        .child(
                            Button::new("rename-save")
                                .primary()
                                .small()
                                .label("Save")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.commit_rename(window, cx)
                                })),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(match self.rename_error {
                            Some(_) => theme.danger,
                            None => theme.muted_foreground,
                        })
                        .child(
                            self.rename_error
                                .clone()
                                .unwrap_or_else(|| "Enter to save, Esc to cancel".into()),
                        ),
                )
                .into_any_element(),
            None => div()
                .flex_1()
                .min_w_0()
                .font_semibold()
                .truncate()
                .child(self.clip.display_title())
                .into_any_element(),
        }
    }

    fn header(&self, cx: &mut Context<Self>) -> AnyElement {
        let photo = self.clip.screenshot();
        let editing = self.editing || self.photo.editing;
        let mut info = format!("{} · {}", self.clip.recorded_at(), self.clip.size_label());
        if let Some(Ok(clip)) = &self.info {
            info.push_str(&format!(
                " · {}×{} · {}",
                clip.width,
                clip.height,
                codec_name(&clip.video_codec)
            ))
        }
        let menu_owner = cx.entity().downgrade();
        let copy_owner = menu_owner.clone();
        let legacy = self.saved_audio.is_some() && self.mixer.preview.is_none() && !self.blocked();
        let sources = self.sources();
        let can_export = self.duration() > 0. && !self.blocked();
        let short_enough = self.duration() <= media::gif::MAX_SECONDS;
        let can_copy = !self.blocked() && (!photo || !self.photo.busy && self.preview.is_some());
        let title = self.render_title(cx).into_any_element();
        let theme = cx.theme();
        h_flex()
            .h(px(60.))
            .flex_none()
            .gap_2()
            .child(
                Button::new("back")
                    .ghost()
                    .icon(IconName::ArrowLeft)
                    .tooltip("Back (Esc)")
                    .accessibility_label("Back")
                    .on_click(cx.listener(|this, _, w, cx| {
                        if !this.back(w, cx) {
                            cx.emit(DetailsEvent::Close)
                        }
                    })),
            )
            .child(
                div()
                    .id("title")
                    .flex_1()
                    .min_w_0()
                    .tooltip(move |w, cx| {
                        gpui_component::tooltip::Tooltip::new(info.clone()).build(w, cx)
                    })
                    .child(title),
            )
            .when_some(self.original.clone(), |el, path| {
                el.child(
                    Button::new("original")
                        .ghost()
                        .label("View original")
                        .disabled(!path.is_file())
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(DetailsEvent::Original(path.clone()))
                        })),
                )
            })
            .when(!editing, |el| {
                el.child(
                    Button::new("favorite")
                        .ghost()
                        .icon(Icon::new(IconName::Star).text_color(if self.favorite {
                            theme.warning
                        } else {
                            theme.muted_foreground
                        }))
                        .selected(self.favorite)
                        .tooltip(if self.favorite {
                            "Remove from favorites"
                        } else {
                            "Add to favorites"
                        })
                        .accessibility_label("Toggle favorite")
                        .on_click(cx.listener(|this, _, window, cx| {
                            let favorite = !this.favorite;
                            match clips::set_favorite(&this.clip.path, favorite) {
                                Ok(()) => cx.emit(DetailsEvent::FavoriteChanged(favorite)),
                                Err(e) => window.push_notification(
                                    Notification::error(format!("Couldn't update favorites: {e}")),
                                    cx,
                                ),
                            }
                        })),
                )
                .child(
                    Button::new("options")
                        .ghost()
                        .icon(IconName::Ellipsis)
                        .tooltip("More actions")
                        .accessibility_label("More actions")
                        .dropdown_menu_with_anchor(
                            gpui::Anchor::TopRight,
                            move |mut menu, _, _| {
                                let owner = menu_owner.clone();
                                menu = menu.item(PopupMenuItem::new("Rename").on_click(
                                    move |_, w, cx| {
                                        let _ = owner.update(cx, |d, cx| d.start_rename(w, cx));
                                    },
                                ));
                                if legacy && let Some(src) = &sources {
                                    for (game, available, label) in [
                                        (true, src.game, "Restore game track"),
                                        (false, src.mic, "Restore microphone track"),
                                    ] {
                                        if available == Some(false) {
                                            let owner = menu_owner.clone();
                                            menu = menu.item(PopupMenuItem::new(label).on_click(
                                                move |_, w, cx| {
                                                    let _ = owner.update(cx, |d, cx| {
                                                        d.toggle_mute(game, w, cx)
                                                    });
                                                },
                                            ))
                                        }
                                    }
                                }
                                let owner = menu_owner.clone();
                                menu.separator().item(PopupMenuItem::new("Delete").on_click(
                                    move |_, w, cx| {
                                        let _ = owner.update(cx, |d, cx| d.confirm_delete(w, cx));
                                    },
                                ))
                            },
                        ),
                )
            })
            .when(!self.editing, |el| {
                el.child(
                    h_flex()
                        .child(
                            Button::new("copy")
                                .when(!editing, |b| b.primary())
                                .when(editing, |b| b.outline())
                                .icon(IconName::Copy)
                                .label(if photo { "Copy image" } else { "Copy file" })
                                .disabled(!can_copy)
                                .on_click(cx.listener(|this, _, w, cx| this.copy(w, cx))),
                        )
                        .when(!editing, |el| {
                            el.child(
                                Button::new("copy-options")
                                    .primary()
                                    .icon(IconName::ChevronDown)
                                    .accessibility_label("Export options")
                                    .tooltip("Export options")
                                    .loading(self.exporting.is_some() || self.photo.busy)
                                    .dropdown_menu_with_anchor(
                                        gpui::Anchor::TopRight,
                                        move |mut menu, _, _| {
                                            if photo {
                                                for (label, upload) in [
                                                    ("Save PNG…", false),
                                                    ("Upload and copy link", true),
                                                ] {
                                                    let owner = copy_owner.clone();
                                                    menu = menu.item(
                                                        PopupMenuItem::new(label)
                                                            .disabled(!can_copy)
                                                            .on_click(move |_, w, cx| {
                                                                let _ =
                                                                    owner.update(cx, |d, cx| {
                                                                        d.photo_output(
                                                                            if upload {
                                                                                Output::Upload
                                                                            } else {
                                                                                Output::SaveAs
                                                                            },
                                                                            w,
                                                                            cx,
                                                                        )
                                                                    });
                                                            }),
                                                    );
                                                }
                                            } else {
                                                let owner = copy_owner.clone();
                                                menu = menu.item(
                                                    PopupMenuItem::new("Upload and copy link")
                                                        .disabled(!can_export)
                                                        .on_click(move |_, w, cx| {
                                                            let _ = owner.update(cx, |d, cx| {
                                                                d.export(Export::Upload, w, cx)
                                                            });
                                                        }),
                                                );
                                                for mb in [10, 50] {
                                                    let owner = copy_owner.clone();
                                                    menu = menu.item(
                                                        PopupMenuItem::new(format!(
                                                            "Discord · {mb} MB"
                                                        ))
                                                        .disabled(!can_export)
                                                        .on_click(move |_, w, cx| {
                                                            let _ = owner.update(cx, |d, cx| {
                                                                d.export(Export::Discord(mb), w, cx)
                                                            });
                                                        }),
                                                    );
                                                }
                                                let owner = copy_owner.clone();
                                                menu = menu.item(
                                                    PopupMenuItem::new(if short_enough {
                                                        "GIF"
                                                    } else {
                                                        "GIF · trim to a minute first"
                                                    })
                                                    .disabled(!can_export || !short_enough)
                                                    .on_click(move |_, w, cx| {
                                                        let _ = owner.update(cx, |d, cx| {
                                                            d.export(Export::Gif, w, cx)
                                                        });
                                                    }),
                                                );
                                                let owner = copy_owner.clone();
                                                menu = menu.separator().item(
                                                    PopupMenuItem::new("Open in video player")
                                                        .on_click(move |_, w, cx| {
                                                            let _ = owner
                                                                .update(cx, |d, cx| d.play(w, cx));
                                                        }),
                                                );
                                            }
                                            let owner = copy_owner.clone();
                                            menu.item(
                                                PopupMenuItem::new(crate::platform::REVEAL_LABEL)
                                                    .on_click(move |_, w, cx| {
                                                        let _ = owner.update(cx, |d, cx| {
                                                            d.show_in_folder(w, cx)
                                                        });
                                                    }),
                                            )
                                        },
                                    ),
                            )
                        }),
                )
            })
            .into_any_element()
    }

    fn scrub_trim(&mut self, x: gpui::Pixels, begin: bool, cx: &mut Context<Self>) {
        let area = self.strip.get();
        let width = f32::from(area.size.width);
        if width <= 0. || self.trimming.is_some() {
            return;
        }
        let duration = self.duration();
        let seconds = (f32::from(x - area.origin.x) / width).clamp(0., 1.) as f64 * duration;
        let (start, end) = self.range;
        if begin {
            let tolerance = 14. / width as f64 * duration;
            self.drag = Some(
                if seconds < start + tolerance && seconds < (start + end) * 0.5 {
                    Handle::Start
                } else if seconds > end - tolerance {
                    Handle::End
                } else {
                    Handle::Cursor
                },
            );
        }
        let snap = (seconds * 10.).round() / 10.;
        let t = match self.drag {
            Some(Handle::Start) => {
                self.range = set_edge(self.range, true, snap, duration);
                self.range.0
            }
            Some(Handle::End) => {
                self.range = set_edge(self.range, false, snap, duration);
                self.range.1
            }
            Some(Handle::Cursor) => seconds,
            None => return,
        };
        self.resync_trim_inputs = true;
        self.show_time(t, cx);
        cx.notify()
    }

    fn render_trim(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (start, end) = self.range;
        let duration = self.duration();
        let whole = start <= 0.05 && end >= duration - 0.05;
        let fraction = |s: f64| relative((s / duration.max(0.001)).clamp(0., 1.) as f32);
        let strip = self.strip.clone();
        let time = self.playback.as_ref().map_or(self.position, |p| p.time);
        let frames = self.filmstrip.iter().map(|frame| {
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .overflow_hidden()
                .bg(theme.secondary)
                .when_some(frame.clone(), |el, image| {
                    el.child(
                        img(ImageSource::Render(image))
                            .size_full()
                            .object_fit(ObjectFit::Cover),
                    )
                })
        });
        let handle = || {
            div()
                .w(px(10.))
                .h_full()
                .bg(gpui::white())
                .flex()
                .justify_center()
                .items_center()
                .cursor(gpui::CursorStyle::ResizeLeftRight)
                .child(div().w(px(2.)).h(px(18.)).bg(gpui::black()))
        };
        let end_drag =
            |this: &mut Self, ev: &gpui::MouseUpEvent, _: &mut Window, cx: &mut Context<Self>| {
                if this.drag.is_some() {
                    this.scrub_trim(ev.position.x, false, cx);
                    this.drag = None
                }
            };
        v_flex()
            .w_full()
            .gap_5()
            .child(
                div()
                    .id("filmstrip")
                    .relative()
                    .w_full()
                    .h(px(52.))
                    .cursor_pointer()
                    .child(
                        gpui::canvas(move |b, _, _| strip.set(b), |_, _, _, _| {})
                            .absolute()
                            .inset_0(),
                    )
                    .child(
                        h_flex()
                            .size_full()
                            .rounded_md()
                            .overflow_hidden()
                            .children(frames),
                    )
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left_0()
                            .w(fraction(start))
                            .bg(gpui::black().opacity(0.65)),
                    )
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .right_0()
                            .w(fraction(duration - end))
                            .bg(gpui::black().opacity(0.65)),
                    )
                    .child(
                        h_flex()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left(fraction(start))
                            .right(fraction(duration - end))
                            .border_y_2()
                            .border_color(gpui::white())
                            .rounded_sm()
                            .justify_between()
                            .child(handle())
                            .child(handle()),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(fraction(time))
                            .top(px(-7.))
                            .bottom_0()
                            .w(px(2.))
                            .bg(theme.primary)
                            .child(
                                div()
                                    .size(px(9.))
                                    .rounded_full()
                                    .bg(theme.primary)
                                    .ml(px(-3.5)),
                            ),
                    )
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|this, e: &gpui::MouseDownEvent, _, cx| {
                            this.scrub_trim(e.position.x, true, cx)
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, e: &gpui::MouseMoveEvent, _, cx| {
                        if this.drag.is_some() {
                            this.scrub_trim(e.position.x, false, cx)
                        }
                    }))
                    .on_mouse_up(gpui::MouseButton::Left, cx.listener(end_drag))
                    .on_mouse_up_out(gpui::MouseButton::Left, cx.listener(end_drag)),
            )
            .child(
                h_flex()
                    .gap_3()
                    .text_sm()
                    .child(
                        Button::new("play-trim")
                            .ghost()
                            .icon(if self.playback.as_ref().is_some_and(|p| p.playing) {
                                IconName::Pause
                            } else {
                                IconName::Play
                            })
                            .accessibility_label("Preview trim")
                            .on_click(cx.listener(|this, _, w, cx| this.toggle_playback(w, cx))),
                    )
                    .child(format_duration(time))
                    .child(time_field(
                        "Start",
                        self.trim_inputs.as_ref().map(|(s, _)| s),
                        start,
                        theme,
                    ))
                    .child(time_field(
                        "End",
                        self.trim_inputs.as_ref().map(|(_, e)| e),
                        end,
                        theme,
                    ))
                    .child(format!("{:.1} s", end - start))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_right()
                            .truncate()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("Original stays unchanged"),
                    )
                    .child(
                        Button::new("cancel-trim")
                            .ghost()
                            .label("Cancel")
                            .disabled(self.trimming.is_some())
                            .on_click(cx.listener(|this, _, w, cx| {
                                this.back(w, cx);
                            })),
                    )
                    .child(
                        Button::new("save-trim")
                            .primary()
                            .label(match &self.trimming {
                                Some(percent) => {
                                    format!("Saving… {}%", percent.load(Ordering::Relaxed))
                                }
                                None => "Save trimmed copy".into(),
                            })
                            .loading(self.trimming.is_some())
                            .disabled(whole || self.blocked() || end - start < MIN_TRIM)
                            .on_click(cx.listener(|this, _, w, cx| this.save_trim(w, cx))),
                    ),
            )
            .into_any_element()
    }
}

/// A running player and what the panel shows about it.
struct Playback {
    player: Player,
    playing: bool,
    time: f64,
    duration: f64,
    seek: Entity<SliderState>,
    /// The user is dragging the seek bar, so position reports mustn't move it.
    dragging: bool,
    resync_seek: bool,
    _subscription: Subscription,
    _events: Task<()>,
}

impl Playback {
    fn start(
        path: PathBuf,
        duration: f64,
        audio_tracks: Vec<u32>,
        window: &mut Window,
        cx: &mut Context<ClipDetails>,
    ) -> anyhow::Result<Self> {
        let (sender, mut receiver) = std::sync::mpsc::sync_channel::<PlayerEvent>(4);
        let player = Player::open(path, PREVIEW_WIDTH, audio_tracks, sender)?;
        let seek = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(duration.max(0.1) as f32)
                .step(0.05)
                .default_value(0.0)
        });
        let subscription = cx.subscribe_in(&seek, window, |this, _, event: &SliderEvent, _, _| {
            let Some(playback) = &mut this.playback else {
                return;
            };
            match event {
                SliderEvent::Change(_) => playback.dragging = true,
                SliderEvent::Release(value) => {
                    playback.dragging = false;
                    playback.player.seek(value.start() as f64);
                }
            }
        });
        // The receiver moves into each blocking wait and back, since it can't be shared.
        let events = cx.spawn(async move |this, cx| {
            loop {
                let (back, event) = cx
                    .background_spawn(async move {
                        let event = receiver.recv();
                        (receiver, event)
                    })
                    .await;
                receiver = back;
                let Ok(event) = event else {
                    break;
                };
                if this
                    .update(cx, |this, cx| this.on_player_event(event, cx))
                    .is_err()
                {
                    break;
                }
            }
        });
        Ok(Self {
            player,
            playing: false,
            time: 0.0,
            duration,
            seek,
            dragging: false,
            resync_seek: false,
            _subscription: subscription,
            _events: events,
        })
    }
}

/// A labelled, editable time (the input exists from the first render onwards).
fn time_field(
    label: &'static str,
    input: Option<&Entity<InputState>>,
    fallback: f64,
    theme: &gpui_component::Theme,
) -> impl IntoElement {
    h_flex()
        .gap_2()
        .child(
            div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(label),
        )
        .child(match input {
            Some(input) => div().w(px(76.)).child(Input::new(input)).into_any_element(),
            None => div().child(format_time(fallback)).into_any_element(),
        })
}

impl Render for ClipDetails {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        for image in self.stale_images.drain(..) {
            let _ = window.drop_image(image);
        }
        self.ensure_trim_inputs(window, cx);
        self.sync_trim_inputs(window, cx);
        if let Some(playback) = &mut self.playback
            && std::mem::take(&mut playback.resync_seek)
            && !playback.dragging
        {
            let (time, duration) = (playback.time, playback.duration);
            playback.seek.update(cx, |slider, cx| {
                slider.set_value(time.min(duration) as f32, window, cx)
            });
        }
        if std::mem::take(&mut self.resync_scrub)
            && let Some(scrub) = &self.scrub
        {
            scrub.update(cx, |s, cx| s.set_value(self.position as f32, window, cx));
        }
        self.resume_mix(window, cx);
        let photo = self.clip.screenshot();
        let compact = window.viewport_size().width < px(970.);
        let header = self.header(cx);
        let preview = if photo {
            self.photo_surface(cx)
        } else {
            self.render_preview(cx).into_any_element()
        };
        let controls = if photo {
            self.photo_controls(cx)
        } else if self.editing && self.scrub.is_some() {
            self.render_trim(cx)
        } else {
            self.render_player_controls(cx)
        };
        v_flex()
            .size_full()
            .px(px(if compact { 18. } else { 56. }))
            .child(header)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(preview)
                    .when(self.mixer.open, |el| el.child(self.mixer_panel(cx))),
            )
            .when_some(
                self.info.as_ref().and_then(|v| v.as_ref().err()).cloned(),
                |el, err| {
                    el.child(
                        div()
                            .text_color(cx.theme().danger)
                            .text_sm()
                            .truncate()
                            .child(err),
                    )
                },
            )
            .child(
                h_flex()
                    .flex_none()
                    .w_full()
                    .h(px(if self.editing { 144. } else { 88. }))
                    .child(controls),
            )
    }
}

fn codec_name(code: &str) -> String {
    match code {
        "avc1" | "avc3" => "H.264".into(),
        "hvc1" | "hev1" => "HEVC".into(),
        "av01" => "AV1".into(),
        other => other.into(),
    }
}
