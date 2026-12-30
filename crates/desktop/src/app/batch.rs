//! Selecting several clips and changing them together.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::Action;
use gpui_component::button::ButtonVariant;
use gpui_component::checkbox::Checkbox;
use gpui_component::dialog::DialogFooter;
use gpui_component::menu::PopupMenu;
use library::batch::{self, Batch, Removal};

use super::*;

/// Moves the highlight and selects everything from where the selection started.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = chroma, no_json)]
pub struct ExtendSelection(pub Direction);

/// Moves the highlight and leaves the selection as it is.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = chroma, no_json)]
pub struct MoveHighlight(pub Direction);

actions!(chroma, [ToggleSelected, SelectAll]);

impl ChromaApp {
    fn picked_clips(&self, cx: &Context<Self>) -> Vec<Clip> {
        self.selection.clips(&self.groups(cx))
    }

    /// Selects with the pointer: a range with Shift, otherwise one more or less.
    pub(super) fn pick(
        &mut self,
        path: PathBuf,
        range: bool,
        with_current: bool,
        cx: &mut Context<Self>,
    ) {
        let groups = self.groups(cx);
        let current = self.selected.as_deref();
        if range {
            self.selection.extend(&groups, &path, current);
        } else {
            let current = current.filter(|_| with_current);
            self.selection.toggle(&groups, &path, current);
        }
        self.select(Some(path), cx);
    }

    pub(super) fn extend_selection(
        &mut self,
        action: &ExtendSelection,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.viewer {
            return cx.propagate();
        }
        if let Some(path) = self.neighbor(action.0, cx) {
            self.pick(path, true, true, cx);
        }
    }

    pub(super) fn move_highlight(
        &mut self,
        action: &MoveHighlight,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.viewer {
            return cx.propagate();
        }
        if let Some(path) = self.neighbor(action.0, cx) {
            self.select(Some(path), cx);
        }
    }

    pub(super) fn toggle_selected(
        &mut self,
        _: &ToggleSelected,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.viewer {
            return cx.propagate();
        }
        if let Some(path) = self.selected.clone() {
            self.pick(path, false, false, cx);
        }
    }

    pub(super) fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        if self.viewer {
            return cx.propagate();
        }
        self.selection.select_all(&self.groups(cx));
        cx.notify();
    }

    pub(super) fn clear_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.selection.clear();
        window.focus(&self.library_focus, cx);
        cx.notify();
    }

    pub(super) fn confirm_delete_picked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let clips = self.picked_clips(cx);
        if self.batch.is_some() || clips.is_empty() {
            return;
        }
        let removal = Rc::new(RefCell::new(Removal::new(clips, &self.favorites)));
        let app = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let state = removal.borrow();
            let mut text = format!("{} will be moved to the Recycle Bin.", state.label());
            if let Some(note) = state.note() {
                text = if state.is_ready() {
                    format!("{text} {note}")
                } else {
                    note
                };
            }
            let include = state.favorites_label().map(|label| {
                let removal = removal.clone();
                Checkbox::new("include-favorites")
                    .label(label)
                    .checked(state.include_favorites)
                    .on_click(move |include, window, _| {
                        removal.borrow_mut().include_favorites = *include;
                        window.refresh();
                    })
            });
            let app = app.clone();
            let confirmed = removal.clone();
            alert
                .title(format!("Delete {}?", state.label()))
                .description(text)
                .children(include)
                .ok_text("Delete")
                .ok_variant(ButtonVariant::Danger)
                .show_cancel(true)
                .when(!state.is_ready(), |alert| {
                    alert.footer(
                        DialogFooter::new()
                            .child(
                                Button::new("cancel")
                                    .label("Cancel")
                                    .on_click(|_, window, cx| window.close_dialog(cx)),
                            )
                            .child(Button::new("ok").danger().label("Delete").disabled(true)),
                    )
                })
                .on_ok(move |_, window, cx| {
                    let removal = confirmed.borrow();
                    if removal.is_ready() {
                        let _ = app.update(cx, |app, cx| {
                            app.run_batch(removal.batch(), removal.clips(), window, cx)
                        });
                    }
                    removal.is_ready()
                })
        });
    }

    fn toggle_picked_favorites(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let clips = self.picked_clips(cx);
        let batch = Batch::favorite(&clips, &self.favorites);
        self.run_batch(batch, clips, window, cx);
    }

    fn move_picked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.choosing_folder || self.batch.is_some() {
            return;
        }
        self.choosing_folder = true;
        cx.notify();
        let dialog = rfd::AsyncFileDialog::new()
            .set_title("Move to folder")
            .set_parent(window)
            .pick_folder();
        cx.spawn_in(window, async move |this, cx| {
            let folder = dialog.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.choosing_folder = false;
                cx.notify();
                if let Some(folder) = folder {
                    let clips = this.picked_clips(cx);
                    this.run_batch(Batch::Move(folder.path().into()), clips, window, cx);
                }
            });
        })
        .detach();
    }

    fn join_picked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let clips = self.picked_clips(cx);
        self.run_batch(Batch::Join, clips, window, cx);
    }

    fn run_batch(
        &mut self,
        batch: Batch,
        clips: Vec<Clip>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.batch.is_some() || clips.is_empty() {
            return;
        }
        self.batch = Some(batch.progress(clips.len()));
        if matches!(batch, Batch::Delete { .. } | Batch::Move(_)) {
            // A preview may hold its file open.
            self.stop_hover();
            self.select(None, cx);
        }
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let report = cx
                .background_spawn(async move { batch::run(batch, &clips) })
                .await;
            this.update_in(cx, |app, window, cx| {
                app.batch = None;
                match report.batch {
                    Batch::Favorite(favorite) => {
                        for path in &report.done {
                            app.record_favorite(path, favorite, cx);
                        }
                    }
                    Batch::Delete { .. } | Batch::Move(_) => {
                        let gone: HashSet<_> = report.done.iter().collect();
                        if let Library::Ready(clips) = &mut app.library {
                            clips.retain(|clip| !gone.contains(&clip.path));
                        }
                        app.prune_thumbnails();
                        app.sync_details(cx);
                    }
                    Batch::Join => {}
                }
                match report.result() {
                    Ok(Some(text)) => {
                        window.push_notification(Notification::success(text), cx);
                    }
                    Ok(None) => {}
                    Err(e) => {
                        window.push_notification(Notification::error(e).autohide(false), cx);
                    }
                }
                app.refresh_library(cx);
                cx.notify();
            })
        })
        .detach();
    }

    fn favorite_label(&self, clips: &[Clip]) -> &'static str {
        match Batch::favorite(clips, &self.favorites) {
            Batch::Favorite(false) => "Remove from favorites",
            _ => "Add to favorites",
        }
    }

    /// Takes the place of the top bar, so that the clips stay where they are.
    pub(super) fn render_selection_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let clips = self.picked_clips(cx);
        let busy = self.batch.is_some() || self.choosing_folder;
        let title = match &self.batch {
            Some(progress) => progress.clone(),
            None => format!("{} selected", clips.len()),
        };
        let action = |id: &'static str, label: &'static str| {
            Button::new(id)
                .outline()
                .small()
                .label(label)
                .disabled(busy || clips.is_empty())
        };
        h_flex()
            .h(px(60.))
            .flex_none()
            .px(px(GRID_PADDING))
            .gap(px(9.))
            .child(
                Button::new("clear-selection")
                    .ghost()
                    .small()
                    .icon(IconName::Close)
                    .accessibility_label("Clear selection")
                    .tooltip("Clear selection (Esc)")
                    .on_click(cx.listener(|this, _, window, cx| this.clear_selection(window, cx))),
            )
            .child(div().font_semibold().child(title))
            .child(div().flex_1())
            .child(
                Button::new("select-all")
                    .ghost()
                    .small()
                    .label("Select all")
                    .tooltip("Select all (Ctrl+A)")
                    .on_click(cx.listener(|this, _, window, cx| {
                        window.focus(&this.library_focus, cx);
                        this.select_all(&SelectAll, window, cx)
                    })),
            )
            .child(
                action("favorite-selected", self.favorite_label(&clips)).on_click(
                    cx.listener(|this, _, window, cx| this.toggle_picked_favorites(window, cx)),
                ),
            )
            .when(Batch::can_join(&clips), |el| {
                el.child(
                    action("join-selected", "Join")
                        .tooltip("Make one clip of them, oldest first")
                        .on_click(cx.listener(|this, _, window, cx| this.join_picked(window, cx))),
                )
            })
            .child(
                action("move-selected", "Move to…")
                    .on_click(cx.listener(|this, _, window, cx| this.move_picked(window, cx))),
            )
            .child(action("delete-selected", "Delete").on_click(
                cx.listener(|this, _, window, cx| this.confirm_delete_picked(window, cx)),
            ))
    }

    pub(super) fn render_pick_box(
        &self,
        id: usize,
        clip: &Clip,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let picked = self.selection.contains(&clip.path);
        let shown = !self.selection.is_empty() || self.selected.as_ref() == Some(&clip.path);
        let path = clip.path.clone();
        div()
            .absolute()
            .top_2()
            .right_2()
            .p_1()
            .rounded_md()
            .bg(gpui::black().opacity(0.6))
            .when(!shown, |el| {
                el.invisible().group_hover("card", |style| style.visible())
            })
            .child(
                Checkbox::new(("select", id))
                    .checked(picked)
                    .tab_stop(false)
                    .accessibility_label(format!("Select {}", clip.display_title()))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        window.focus(&this.library_focus, cx);
                        this.pick(path.clone(), window.modifiers().shift, false, cx);
                    })),
            )
    }

    /// The context menu of a selected clip, which acts on all of them.
    pub(super) fn selection_menu(&self, menu: PopupMenu, cx: &mut Context<Self>) -> PopupMenu {
        type Act = fn(&mut ChromaApp, &mut Window, &mut Context<ChromaApp>);
        let clips = self.picked_clips(cx);
        let busy = self.batch.is_some() || self.choosing_folder;
        let app = cx.entity().downgrade();
        let item = |label: String, act: Act| {
            let app = app.clone();
            PopupMenuItem::new(label)
                .disabled(busy)
                .on_click(move |_, window, cx| {
                    let _ = app.update(cx, |app, cx| act(app, window, cx));
                })
        };
        menu.label(batch::count_label(&clips))
            .item(item(
                self.favorite_label(&clips).into(),
                Self::toggle_picked_favorites,
            ))
            .when(Batch::can_join(&clips), |menu| {
                menu.item(item("Join into one clip".into(), Self::join_picked))
            })
            .item(item("Move to…".into(), Self::move_picked))
            .item(item("Delete".into(), Self::confirm_delete_picked))
    }
}
