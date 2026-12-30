use std::path::PathBuf;
use std::rc::Rc;
use std::thread;

use adw::prelude::*;
use gtk::gio;
use gtk::glib::{self, Propagation, clone};
use library::browse;
use library::browse::Library as Contents;
use library::clips::Clip;
use library::session::{self, ClipAction, Work as LibraryWork};
use media::player::PlayerEvent;

use super::super::details::{
    self as page, COPY, Command, EDIT, FAVORITE, OPEN_IN_APP, RESTORE, SAVE_AS, SHARE,
};
use super::super::notices::Key;
use super::super::{dialogs, files};
use super::{State, Window};
use crate::shared::annotate::{self, Change, Output};
use crate::shared::details::{self, Delivery, Event, Loaded, Work};
use crate::shared::leaving::Loss;
use crate::shared::mixer::{self, Mix};
use crate::shared::settings::Event as SettingsEvent;
use crate::shared::share::Target;

/// What the user has to confirm first, because something is lost by it.
pub struct Leaving {
    dialog: adw::AlertDialog,
    loss: Loss,
    /// Whether it leaves the page of the clip, or only stops editing it.
    leaves: bool,
}

impl Window {
    pub(super) fn connect_details(self: &Rc<Self>) {
        self.details.connect(clone!(
            #[weak(rename_to = this)]
            self,
            move |event| this.details_event(event)
        ));
        let events = self.player_events.clone();
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            while let Ok(event) = events.1.recv().await {
                let Some(this) = this.upgrade() else {
                    break;
                };
                this.details_event(event());
            }
        });

        self.add_action(page::BACK, None, |this, _| this.go_back());
        self.add_action(COPY, None, |this, _| this.details_event(Event::Copy));
        self.add_action(EDIT, None, |this, _| this.details_event(Event::Edit(true)));
        self.add_action(SAVE_AS, None, |this, _| this.details_event(Event::SaveAs));
        self.add_action(RESTORE, Some(glib::VariantTy::BOOLEAN), |this, game| {
            let game = game.and_then(|game| game.get::<bool>());
            this.details_event(Event::Restore(game.expect("the menu names a track")));
        });
        self.add_action(SHARE, Some(glib::VariantTy::UINT32), |this, index| {
            let index = index.and_then(|index| index.get::<u32>());
            let target = index.and_then(|index| Target::ALL.get(index as usize));
            // The action can also be called over the session bus, with any number.
            if let Some(target) = target {
                this.details_event(Event::Share(*target));
            }
        });
        let path = PathBuf::static_variant_type();
        self.add_action(FAVORITE, Some(&path), |this, path| {
            let path = path.and_then(|path| path.get::<PathBuf>());
            this.act(ClipAction::Favorite, path.expect("the button names a clip"));
        });
        self.add_action(OPEN_IN_APP, Some(&path), |this, path| {
            let path = path.and_then(|path| path.get::<PathBuf>());
            this.run(LibraryWork::Open(path.expect("the menu names a clip")));
        });

        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            Propagation::Proceed,
            move |_, key, _, held| this.details_key(key, held)
        ));
        self.toolbar.add_controller(keys);
        // A key that opened the page and is still held must not press what has the focus now.
        let repeats = gtk::EventControllerKey::new();
        repeats.set_propagation_phase(gtk::PropagationPhase::Capture);
        repeats.connect_key_pressed(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            Propagation::Proceed,
            move |_, key, _, _| {
                let presses = matches!(
                    key,
                    gtk::gdk::Key::Return
                        | gtk::gdk::Key::KP_Enter
                        | gtk::gdk::Key::ISO_Enter
                        | gtk::gdk::Key::space
                );
                if presses && this.has_details() && this.library.is_key_repeating() {
                    return Propagation::Stop;
                }
                Propagation::Proceed
            }
        ));
        self.toolbar.add_controller(repeats);
    }

    pub(super) fn has_details(&self) -> bool {
        self.state.borrow().details.path().is_some()
    }

    fn details_key(
        self: &Rc<Self>,
        key: gtk::gdk::Key,
        held: gtk::gdk::ModifierType,
    ) -> Propagation {
        let state = self.state.borrow();
        let Some(open) = &state.details.open else {
            return Propagation::Proceed;
        };
        let Some(command) = page::command(key, held, open.drawing.is_some()) else {
            return Propagation::Proceed;
        };
        let editing = state.details.is_editing();
        let path = open.clip.path.clone();
        drop(state);
        let focus = gtk::prelude::GtkWindowExt::focus(&self.window);
        let in_popover = focus.is_some_and(|focus| {
            let popover = focus.ancestor(gtk::Popover::static_type());
            popover.is_some()
        });
        if in_popover {
            return Propagation::Proceed;
        }
        if !command.repeats() && self.library.is_key_repeating() {
            return Propagation::Stop;
        }
        match command {
            Command::PlayPause => self.details_event(Event::TogglePlay),
            Command::Step(seconds) => self.details_event(Event::Step(seconds)),
            Command::Cancel if editing => {
                self.leave(false, |this| this.details_event(Event::Edit(false)));
            }
            Command::Cancel => self.go_back(),
            Command::Act(ClipAction::Copy) => self.details_event(Event::Copy),
            Command::Act(action) => self.act(action, path),
            Command::Save => self.details_event(Event::SaveCopy),
            Command::Tool(tool) => self.details_event(Event::Mark(Change::Tool(tool))),
            Command::Undo => self.details_event(Event::Mark(Change::Undo)),
            Command::Redo => self.details_event(Event::Mark(Change::Redo)),
        }
        Propagation::Stop
    }

    /// Opens the page of a clip.
    pub(super) fn open_clip(self: &Rc<Self>, path: PathBuf) {
        let state = self.state.borrow();
        let clip = match state.session.contents() {
            Contents::Ready(clips) => clips.iter().find(|clip| clip.path == path).cloned(),
            _ => None,
        };
        drop(state);
        let Some(clip) = clip else {
            let name = path.file_name().unwrap_or_default().display();
            let error = ClipAction::Open.failure(&format!("{name} no longer exists"));
            self.finish(Key::Clip(ClipAction::Open), Some(&path), Err(error));
            return;
        };
        self.leave(true, move |this| this.show_clip(clip));
    }

    fn show_clip(self: &Rc<Self>, clip: Clip) {
        let page = self.state.borrow().navigation.library;
        self.dismiss(Key::Clip(ClipAction::Open));
        self.library.select_card(&clip.path);
        self.open(page);
        self.details.clear();
        let work = self.state.borrow_mut().details.open(clip);
        self.run_details(work);
        self.show_page();
        self.focus_details();
    }

    /// Returns to the library, or to the page that a page of the settings was opened from.
    pub(super) fn go_back(self: &Rc<Self>) {
        if self.has_dialog() {
            return;
        }
        if self.is_inside_settings() {
            self.leave_section();
        } else if self.has_details() {
            self.leave(true, |this| {
                this.close_details();
                this.library.focus_selected();
            });
        }
    }

    /// Returns whether a clip was open.
    pub(super) fn close_details(self: &Rc<Self>) -> bool {
        if !self.has_details() {
            return false;
        }
        let work = self.state.borrow_mut().details.close();
        self.run_details(work);
        self.details.clear();
        self.show_page();
        true
    }

    pub(super) fn focus_details(&self) {
        let open = |state: &State| {
            let open = state.details.open.as_ref()?;
            Some(self.details.focus_target(open))
        };
        let target = open(&self.state.borrow());
        if let Some(target) = target.filter(|target| target.focus_child().is_none()) {
            target.grab_focus();
        }
    }

    pub(super) fn show_details(&self) {
        let state = self.state.borrow();
        let Some(open) = &state.details.open else {
            return;
        };
        let favorite = browse::is_favorite(state.session.favorites(), &open.clip.path);
        self.details.show(open, favorite);
        let screenshot = open.clip.screenshot();
        let can_edit = if screenshot {
            open.can_draw()
        } else {
            open.info.is_some() && open.edit.is_none()
        };
        let can_restore = open.missing_tracks().first().copied();
        for (action, enabled) in [
            (COPY, open.can_copy()),
            (EDIT, can_edit),
            (SAVE_AS, open.can_output()),
            (
                RESTORE,
                can_restore.is_some_and(|game| open.can_restore(game)),
            ),
        ] {
            self.set_action_enabled(action, enabled);
        }
    }

    pub(super) fn details_event(self: &Rc<Self>, event: Event) {
        if page::is_press(&event) {
            self.details.focus_picture();
        }
        let mode = |this: &Self| {
            let state = this.state.borrow();
            let open = state.details.open.as_ref()?;
            let drawing = open.drawing.as_ref();
            Some((
                open.clip.path.clone(),
                open.edit.is_some(),
                drawing.map(annotate::Drawing::is_typing),
            ))
        };
        let before = mode(self);
        let work = self.state.borrow_mut().details.handle(event);
        self.run_details(work);
        self.show_details();
        if self.has_details() {
            self.show_title();
        }
        let after = mode(self);
        let same_clip = |(path, ..): &(PathBuf, _, _)| {
            before.as_ref().is_some_and(|(before, ..)| before == path)
        };
        if after != before && after.as_ref().is_some_and(same_clip) && !self.has_dialog() {
            self.focus_details();
        }
    }

    fn run_details(self: &Rc<Self>, work: Vec<Work>) {
        for work in work {
            self.run_details_work(work);
        }
        self.follow_leaving();
    }

    fn load(self: &Rc<Self>, id: u32, load: impl FnOnce() -> Loaded + Send + 'static) {
        self.in_background(load, move |this, loaded| {
            this.details_event(Event::Loaded(id, loaded));
        });
    }

    fn run_details_work(self: &Rc<Self>, work: Work) {
        match work {
            Work::Probe(id, path) => self.load(id, move || details::read(&path)),
            Work::Frame(id, path, seconds) => {
                self.load(id, move || details::decode(&path, seconds));
            }
            Work::Photo(id, path) => self.load(id, move || details::decode_photo(&path)),
            Work::Editor(id, path) => self.load(id, move || details::load_editor(&path)),
            Work::Strip(id, path, seconds) => {
                self.load(id, move || details::decode_strip(&path, seconds));
            }
            Work::Redraw => {
                let this = Rc::downgrade(self);
                // Before the window is drawn again, and after the pointer's last moves.
                glib::idle_add_local_full(glib::Priority::HIGH_IDLE, move || {
                    if let Some(this) = this.upgrade() {
                        this.details_event(Event::Redraw);
                    }
                    glib::ControlFlow::Break
                });
            }
            Work::Output(opened, output, clip, picture) => {
                if output == Output::Upload {
                    self.dismiss(Key::Share);
                }
                let path = clip.clone();
                let run = move || {
                    let result = annotate::run(output, picture, &path, files::choose);
                    result.map_err(|e| format!("{e:#}"))
                };
                self.in_background(run, move |this, result| {
                    this.finished(opened, output, clip, result);
                });
            }
            Work::OpenPlayer(id, path, mix, tracks) => {
                let path = mix.as_ref().map_or(path, Mix::path);
                let sender = self.player_events.0.clone();
                let send = move |event: Delivery| sender.send_blocking(event).is_ok();
                match details::open_player(id, path, tracks, send) {
                    Ok(player) => _ = self.player.replace(Some((player, mix))),
                    Err(e) => {
                        let error = Loaded::Player(PlayerEvent::Error(e));
                        let event: Delivery = Box::new(move || Event::Loaded(id, error));
                        _ = self.player_events.0.try_send(event);
                    }
                }
            }
            Work::Play => self.with_player(|player| player.play()),
            Work::Pause => self.with_player(|player| player.pause()),
            Work::Seek(seconds) => self.with_player(|player| player.seek(seconds)),
            Work::ClosePlayer => {
                if let Some(player) = self.player.take() {
                    // It waits for the player's thread, which may still be opening the clip.
                    thread::spawn(move || drop(player));
                }
            }
            Work::Trim(opened, path, mix, range) => {
                let clip = path.clone();
                let running = self.keep_running();
                let sender = self.player_events.0.clone();
                self.in_background(
                    move || {
                        details::save_copy(&path, mix.as_ref(), range, |percent| {
                            let event: Delivery =
                                Box::new(move || Event::Trimming(opened, percent));
                            // The window may be closed by now.
                            _ = sender.try_send(event);
                        })
                    },
                    move |this, result| {
                        drop(running);
                        let saved = result.is_ok();
                        let (file, result) = details::describe_copy(clip, result);
                        this.copy_saved(file, result.map(Some));
                        this.details_event(Event::Trimmed(opened, saved));
                    },
                );
            }
            Work::WaitToMix(id) => {
                glib::timeout_add_local_once(
                    mixer::DELAY,
                    clone!(
                        #[weak(rename_to = this)]
                        self,
                        move || this.details_event(Event::Mix(id))
                    ),
                );
            }
            Work::Mix(id, path, gains) => self.in_background(
                move || details::mix_levels(&path, &gains),
                move |this, mix| this.details_event(Event::Mixed(id, mix)),
            ),
            Work::MixProblem(error) => {
                let result = error.map_or(Ok(None), |e| Err(mixer::failure(&e)));
                self.finish(Key::Audio, None, result);
            }
            Work::Copy(path) => self.copy(path),
            Work::CopyMix(path, mix) => {
                let clip = path.clone();
                self.in_background(
                    move || details::copy_mix(&path, &mix),
                    move |this, result| {
                        let key = Key::Clip(ClipAction::Copy);
                        this.finish(key, Some(&clip), result.map(Some));
                        this.library_event(session::Event::Refresh);
                    },
                );
            }
            Work::Share(opened, share) => {
                self.dismiss(Key::Share);
                let sender = self.player_events.0.clone();
                let run = move || {
                    let result = share.run(|progress| {
                        let event: Delivery = Box::new(move || Event::Sharing(opened, progress));
                        // The window may be closed by now.
                        _ = sender.try_send(event);
                    });
                    (share, result)
                };
                self.in_background(run, move |this, (share, result)| {
                    if !share.stop.is_stopped() {
                        let result = result.map(Some).map_err(|e| share.target.failure(&e));
                        this.finish(Key::Share, Some(&share.path), result);
                        this.details_event(Event::Shared(opened));
                    }
                    this.library_event(session::Event::Refresh);
                });
            }
            Work::Restore(opened, path, keep) => {
                let clip = path.clone();
                let running = self.keep_running();
                self.in_background(
                    move || details::restore(&path, keep.as_deref()),
                    move |this, result| {
                        drop(running);
                        let size = result.as_ref().ok().copied();
                        this.finish(Key::Audio, Some(&clip), result.map(|_| None));
                        this.details_event(Event::Restored(opened, size));
                        this.library_event(session::Event::Refresh);
                    },
                );
            }
            Work::Leave(notice) => {
                self.details.clear();
                self.show_page();
                self.library.focus_selected();
                if let Some((path, notice)) = notice {
                    self.finish(Key::Clip(ClipAction::Open), Some(&path), Err(notice));
                }
            }
        }
    }

    /// Lets a file be finished after the window is closed.
    fn keep_running(&self) -> Option<gio::ApplicationHoldGuard> {
        self.window.application().map(|app| app.hold())
    }

    fn with_player(&self, run: impl FnOnce(&media::player::Player)) {
        if let Some((player, _)) = &*self.player.borrow() {
            run(player);
        }
    }

    fn finished(
        self: &Rc<Self>,
        opened: u32,
        output: Output,
        clip: PathBuf,
        result: Result<Option<annotate::Done>, String>,
    ) {
        // The user left during the upload, and expects nothing more from it.
        let left = !self.state.borrow().details.is_sharing_from(opened);
        if output == Output::Upload && left {
            return;
        }
        let done = matches!(result, Ok(Some(_)));
        self.in_background(
            move || annotate::describe(output, clip, result),
            move |this, (file, result)| {
                match output {
                    Output::Save if done => this.copy_saved(file, result),
                    Output::Save => this.finish(Key::SaveCopy, Some(&file), result),
                    Output::SaveAs => {
                        this.finish(Key::SaveAs, Some(&file), result);
                        this.library_event(session::Event::Refresh);
                    }
                    Output::Copy => {
                        this.finish(Key::Clip(ClipAction::Copy), Some(&file), result);
                    }
                    Output::Upload => this.finish(Key::Share, Some(&file), result),
                }
                this.details_event(Event::Finished(opened, output, done));
            },
        );
    }

    /// Shows the result of saving a copy, with a button that opens it.
    fn copy_saved(self: &Rc<Self>, file: PathBuf, result: Result<Option<String>, String>) {
        let saved = result.is_ok();
        let mut state = self.state.borrow_mut();
        let text = state.errors.finish(Key::SaveCopy, Some(&file), result);
        drop(state);
        self.show_banner(Key::SaveCopy);
        if let Some(text) = text {
            let toast = adw::Toast::builder()
                .title(text)
                .use_markup(false)
                .button_label("Open")
                .action_name("win.clip-open")
                .action_target(&file.to_variant())
                .build();
            self.toasts.add_toast(toast);
        }
        if saved {
            self.library_event(session::Event::Refresh);
        }
    }

    pub(super) fn loss(&self, leaves: bool) -> Option<Loss> {
        let state = self.state.borrow();
        Loss::of(&state.details, state.settings.has_pending(), leaves)
    }

    /// Runs what leaves the page of the open clip, or else its editing. Asks first if something is
    /// lost by it.
    pub(super) fn leave(self: &Rc<Self>, leaves: bool, then: impl FnOnce(&Rc<Self>) + 'static) {
        let Some(loss) = self.loss(leaves) else {
            then(self);
            return;
        };
        if self.has_dialog() {
            return;
        }
        let dialog = dialogs::leave(loss);
        let then = std::cell::Cell::new(Some(then));
        dialog.connect_response(
            Some(dialogs::LEAVE),
            clone!(
                #[weak(rename_to = this)]
                self,
                move |_, _| {
                    this.leaving.take();
                    if leaves {
                        this.details_event(Event::StopSharing);
                    }
                    this.details_event(Event::Discard);
                    if this.state.borrow().settings.has_pending() {
                        this.settings_event(SettingsEvent::Discard);
                    }
                    if let Some(then) = then.take() {
                        then(&this);
                    }
                }
            ),
        );
        dialog.connect_closed(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                this.leaving.take();
                // The row of the page that wasn't opened may be selected.
                this.show_selected_row();
                this.focus_page();
            }
        ));
        self.leaving.replace(Some(Leaving {
            dialog: dialog.clone(),
            loss,
            leaves,
        }));
        self.show_dialog(&dialog);
    }

    /// Asks before leaving only for as long as something would be lost.
    pub(super) fn follow_leaving(&self) {
        let leaves = self.leaving.borrow().as_ref().map(|leaving| leaving.leaves);
        let Some(leaves) = leaves else {
            return;
        };
        let Some(loss) = self.loss(leaves) else {
            if let Some(leaving) = self.leaving.take() {
                leaving.dialog.force_close();
            }
            return;
        };
        if let Some(leaving) = &mut *self.leaving.borrow_mut()
            && leaving.loss != loss
        {
            leaving.loss = loss;
            dialogs::describe_loss(&leaving.dialog, loss);
        }
    }

    /// Follows what the library found out about the open clip.
    pub(super) fn follow_clip(self: &Rc<Self>) {
        let state = self.state.borrow();
        let found = state
            .details
            .path()
            .and_then(|path| match state.session.contents() {
                Contents::Ready(clips) => {
                    Some(clips.iter().find(|clip| clip.path == path).cloned())
                }
                Contents::MissingFolder => Some(None),
                Contents::Loading | Contents::Failed(_) => None,
            });
        drop(state);
        if let Some(found) = found {
            self.details_event(Event::Found(found));
        }
    }

    pub(super) fn details_title(&self) -> Option<(String, String)> {
        let state = self.state.borrow();
        let open = state.details.open.as_ref()?;
        Some((open.clip.display_title(), open.details()))
    }
}
