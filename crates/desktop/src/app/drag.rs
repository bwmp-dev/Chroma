//! Dragging clips from the library into other apps.

use gpui::{Div, Stateful};

use super::*;
#[cfg(windows)]
use library::session::ClipAction;

struct DraggedClip(PathBuf);

/// Follows the pointer inside the window.
struct DragLabel(String);

impl Render for DragLabel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .text_xs()
            .child(self.0.clone())
    }
}

impl ChromaApp {
    pub(super) fn drag_out(
        &self,
        card: Stateful<Div>,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        // Nothing passes files on to other apps on X11.
        #[cfg(target_os = "linux")]
        if std::env::var_os("WAYLAND_DISPLAY").is_none() {
            return card;
        }
        let app = cx.entity();
        let card = card.on_drag(DraggedClip(path), {
            let app = app.clone();
            move |dragged, _, window, cx| {
                let files = app.update(cx, |app, _| {
                    app.stop_hover();
                    app.selection.dragged(&dragged.0)
                });
                let label = match &files[..] {
                    [file] => clips::display_title(file),
                    files => format!("{} files", files.len()),
                };
                #[cfg(windows)]
                drag_files(files, window, cx);
                #[cfg(not(windows))]
                let _ = window;
                cx.new(|_| DragLabel(label))
            }
        });
        #[cfg(target_os = "linux")]
        let card = card.external_drag_payload(move |dragged: &DraggedClip, _, cx| {
            let files = app.read(cx).selection.dragged(&dragged.0);
            let files = files.into_iter().map(|file| (file, false));
            Some(gpui::ExternalDragPayload::Files(gpui::FileDragPaths::new(
                files,
            )))
        });
        card
    }
}

/// Windows takes over the mouse until the drop, and handles the window's messages meanwhile. So this
/// only starts once gpui is done with the event that began the drag.
#[cfg(windows)]
fn drag_files(files: Vec<PathBuf>, window: &mut Window, cx: &mut gpui::App) {
    let window = window.window_handle();
    cx.spawn(async move |cx| {
        let _ = window.update(cx, |_, window, cx| cx.stop_active_drag(window));
        if let Err(e) = library::platform::drag_files(&files) {
            let _ = window.update(cx, |_, window, cx| {
                window.push_notification(
                    Notification::error(ClipAction::Drag.failure(&e.to_string())),
                    cx,
                )
            });
        }
    })
    .detach();
}
