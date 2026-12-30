use super::*;
use chroma_overlay::{
    annotate::{Editor, TOOLS},
    selection::{COLORS, Point, Rect, Tool},
};
use gpui::{
    Bounds, ClipboardItem, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    Pixels,
};
use image::RgbaImage;
use library::thumbnail::decode_photo;
use std::{cell::Cell, io::Cursor, rc::Rc};

fn render_image(mut image: RgbaImage) -> Arc<RenderImage> {
    for p in image.pixels_mut() {
        p.0.swap(0, 2);
    }
    Arc::new(RenderImage::new([image::Frame::new(image)]))
}

pub(crate) fn copy_file(path: &Path, cx: &mut gpui::App) -> anyhow::Result<()> {
    anyhow::ensure!(
        std::fs::metadata(path)?.len() <= 256 * 1024 * 1024,
        "Image is too large to copy."
    );
    let bytes = std::fs::read(path)?;
    let image = gpui::Image::from_bytes(gpui::ImageFormat::Png, bytes);
    cx.write_to_clipboard(ClipboardItem::new_image(&image));
    Ok(())
}

#[derive(Default)]
pub(super) struct Photo {
    pub(super) editor: Option<Editor>,
    bounds: Rc<Cell<Bounds<Pixels>>>,
    pub(super) editing: bool,
    pub(super) busy: bool,
}

impl Photo {
    pub(super) fn dragging(&self) -> bool {
        self.editor.as_ref().is_some_and(Editor::dragging)
    }

    /// The image pixel under the mouse, and how many image pixels a screen pixel covers. Drags
    /// that leave the image stay at its edge.
    fn position(&self, mouse: gpui::Point<Pixels>) -> Option<(Point, f32)> {
        let (width, height) = self.editor.as_ref()?.size();
        let bounds = self.bounds.get();
        let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
        let zoom = (w / width as f32).min(h / height as f32);
        if zoom <= 0. {
            return None;
        }
        let x = (f32::from(mouse.x - bounds.origin.x) - (w - width as f32 * zoom) / 2.) / zoom;
        let y = (f32::from(mouse.y - bounds.origin.y) - (h - height as f32 * zoom) / 2.) / zoom;
        if !self.dragging() && (x < 0. || y < 0. || x >= width as f32 || y >= height as f32) {
            return None;
        }
        Some((
            Rect::at(0, 0, width, height).clamp(Point {
                x: x as u32,
                y: y as u32,
            }),
            1. / zoom,
        ))
    }

    fn down(&mut self, event: &MouseDownEvent) {
        if let Some((p, scale)) = self.position(event.position)
            && let Some(editor) = &mut self.editor
        {
            editor.press(p, scale);
        }
    }

    fn motion(&mut self, at: gpui::Point<Pixels>) {
        if let Some((p, _)) = self.position(at)
            && let Some(editor) = &mut self.editor
        {
            editor.motion(p);
        }
    }
}

fn icon(tool: Tool) -> IconName {
    match tool {
        Tool::Move => IconName::Move,
        Tool::Pen => IconName::Pencil,
        Tool::Line => IconName::Slash,
        Tool::Arrow => IconName::ArrowUpRight,
        Tool::Box => IconName::Square,
        Tool::Ellipse => IconName::Circle,
        Tool::Highlight => IconName::Highlighter,
        Tool::Text => IconName::Type,
        Tool::Step => IconName::ListOrdered,
        Tool::Redact => IconName::EyeOff,
        Tool::Pixelate => IconName::Grid3x3,
        Tool::Crop => IconName::Crop,
    }
}

pub(super) enum Output {
    Copy,
    Save,
    SaveAs,
    Upload,
}

impl ClipDetails {
    pub(super) fn load_photo(&mut self, cx: &mut Context<Self>) {
        let path = self.clip.path.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { anyhow::Ok(Editor::new(decode_photo(&path)?)) })
                .await;
            this.update(cx, |this, cx| match result {
                Ok(mut editor) => {
                    if this.photo.editing {
                        editor.set_tool(Tool::Pen);
                    }
                    this.photo.editor = Some(editor);
                    this.redraw_photo(cx);
                }
                Err(e) => {
                    this.preview_error = Some(format!("Couldn't read PNG: {e}").into());
                    cx.notify();
                }
            })
        })
        .detach();
    }

    pub(super) fn redraw_photo(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = &self.photo.editor {
            self.stale_images
                .extend(self.preview.replace(render_image(editor.preview())));
        }
        cx.notify()
    }

    pub(super) fn photo_output(
        &mut self,
        action: Output,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.photo.busy {
            return;
        }
        let Some(editor) = self.photo.editor.as_mut().filter(|e| !e.dragging()) else {
            return;
        };
        editor.selection.commit_text();
        if matches!(action, Output::Save) && !editor.has_marks() {
            return;
        }
        let render = editor.render();
        self.photo.busy = true;
        cx.notify();
        let source = self.clip.path.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let image = render();
                    match action {
                        Output::Copy => {
                            let mut data = Cursor::new(vec![]);
                            image.write_to(&mut data, image::ImageFormat::Png)?;
                            Ok((
                                None,
                                Some(ClipboardItem::new_image(&gpui::Image::from_bytes(
                                    gpui::ImageFormat::Png,
                                    data.into_inner(),
                                ))),
                                "Image copied",
                            ))
                        }
                        Output::Upload => {
                            let url = chroma_overlay::upload::send(
                                &image,
                                &clips::display_title(&source),
                            )?;
                            Ok((None, Some(ClipboardItem::new_string(url)), "Link copied"))
                        }
                        Output::Save | Output::SaveAs => {
                            let save_as = matches!(action, Output::SaveAs);
                            let path = if save_as {
                                let Some(dest) = rfd::FileDialog::new()
                                    .set_file_name("Screenshot.png")
                                    .add_filter("PNG image", &["png"])
                                    .save_file()
                                else {
                                    return Ok((None, None, ""));
                                };
                                dest.with_extension("png")
                            } else {
                                clips::sibling_path(&source, "annotated")
                            };
                            let mut file = std::fs::File::create_new(&path).map_err(|e| {
                                if e.kind() == std::io::ErrorKind::AlreadyExists {
                                    anyhow::anyhow!(
                                        "Choose a new filename to keep the existing file."
                                    )
                                } else {
                                    e.into()
                                }
                            })?;
                            image.write_to(&mut file, image::ImageFormat::Png)?;
                            anyhow::Ok(((!save_as).then_some(path), None, "PNG saved"))
                        }
                    }
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.photo.busy = false;
                match result {
                    Ok((path, item, note)) => {
                        if let Some(item) = item {
                            cx.write_to_clipboard(item)
                        }
                        if !note.is_empty() {
                            window.push_notification(Notification::success(note), cx)
                        }
                        if let Some(path) = path {
                            cx.emit(DetailsEvent::CopySaved(path))
                        }
                    }
                    Err(e) => window.push_notification(Notification::error(e.to_string()), cx),
                }
                cx.notify()
            })
        })
        .detach();
    }

    pub(super) fn cancel_photo(&mut self, cx: &mut Context<Self>) {
        self.photo = Photo {
            editor: self.photo.editor.take(),
            ..Default::default()
        };
        if let Some(editor) = &mut self.photo.editor {
            editor.reset();
        }
        self.redraw_photo(cx);
    }

    pub(crate) fn photo_key(
        &mut self,
        e: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.photo.editing || self.rename.is_some() {
            return false;
        }
        let Some(editor) = &mut self.photo.editor else {
            return false;
        };
        let key = e.keystroke.key.as_str();
        let mods = e.keystroke.modifiers;
        if mods.control || mods.platform {
            match key {
                "z" if !mods.shift => editor.undo(),
                "z" | "y" => editor.redo(),
                "s" => self.photo_output(Output::Save, window, cx),
                "c" => self.photo_output(Output::Copy, window, cx),
                _ => return false,
            }
        } else if let Some(mark) = &mut editor.selection.typing {
            match key {
                "escape" => editor.undo(),
                "enter" => editor.selection.commit_text(),
                "backspace" => {
                    mark.text.pop();
                }
                "space" => mark.text.push(' '),
                _ => {
                    if let Some(ch) = e.keystroke.key_char.as_deref() {
                        mark.text.push_str(ch)
                    } else if key.chars().count() == 1 {
                        mark.text.push_str(key)
                    }
                }
            }
        } else if let Some((tool, _, _)) = TOOLS.iter().find(|(_, _, k)| *k == key) {
            editor.set_tool(*tool)
        } else {
            return false;
        }
        self.redraw_photo(cx);
        true
    }

    pub(super) fn photo_surface(&self, cx: &mut Context<Self>) -> AnyElement {
        let bounds = self.photo.bounds.clone();
        let end = |this: &mut Self, e: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>| {
            if this.photo.dragging() {
                this.photo.motion(e.position);
                if let Some(editor) = &mut this.photo.editor {
                    editor.release();
                }
                this.redraw_photo(cx);
            }
        };
        div()
            .size_full()
            .relative()
            .child(self.render_preview(cx))
            .when(self.photo.editing, |el| {
                el.child(
                    div()
                        .id("draw")
                        .absolute()
                        .inset_0()
                        .cursor(gpui::CursorStyle::Crosshair)
                        .child(
                            gpui::canvas(move |area, _, _| bounds.set(area), |_, _, _, _| {})
                                .size_full(),
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, e: &MouseDownEvent, _, cx| {
                                this.photo.down(e);
                                this.redraw_photo(cx)
                            }),
                        )
                        .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                            if this.photo.dragging() {
                                this.photo.motion(e.position);
                                this.redraw_photo(cx)
                            }
                        }))
                        .on_mouse_up(MouseButton::Left, cx.listener(end))
                        .on_mouse_up_out(MouseButton::Left, cx.listener(end)),
                )
            })
            .into_any_element()
    }

    pub(super) fn photo_controls(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let ready = self.photo.editor.is_some() && !self.photo.busy;
        let Some(editor) = self.photo.editor.as_ref().filter(|_| self.photo.editing) else {
            return h_flex()
                .w_full()
                .justify_between()
                .child(
                    div().text_sm().text_color(muted).child(
                        self.photo
                            .editor
                            .as_ref()
                            .map(|editor| {
                                let (width, height) = editor.size();
                                format!("{width} × {height}   ·   {}", self.clip.size_label())
                            })
                            .unwrap_or_default(),
                    ),
                )
                .child(
                    Button::new("annotate")
                        .outline()
                        .label("Annotate")
                        .icon(IconName::Pencil)
                        .disabled(!ready)
                        .on_click(cx.listener(|this, _, _, cx| this.edit(cx))),
                )
                .into_any_element();
        };
        let s = &editor.selection;
        h_flex()
            .w_full()
            .gap_1()
            .children(
                TOOLS
                    .into_iter()
                    .enumerate()
                    .map(|(i, (tool, label, key))| {
                        Button::new(("tool", i))
                            .ghost()
                            .icon(icon(tool))
                            .selected(tool == s.tool)
                            .tooltip(format!("{} ({})", label, key.to_uppercase()))
                            .accessibility_label(label)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(editor) = &mut this.photo.editor {
                                    editor.set_tool(tool);
                                }
                                this.redraw_photo(cx)
                            }))
                    }),
            )
            .child(
                Button::new("ink")
                    .ghost()
                    .child(
                        div()
                            .rounded_full()
                            .size(px(16.))
                            .bg(gpui::rgb(COLORS[s.color])),
                    )
                    .tooltip("Next color")
                    .accessibility_label("Next color")
                    .on_click(cx.listener(|this, _, _, cx| {
                        let Some(editor) = &mut this.photo.editor else {
                            return;
                        };
                        let s = &mut editor.selection;
                        s.color = (s.color + 1) % COLORS.len();
                        if let Some(text) = &mut s.typing {
                            text.color = COLORS[s.color]
                        }
                        this.redraw_photo(cx)
                    })),
            )
            .child(
                Button::new("undo")
                    .ghost()
                    .icon(IconName::Undo2)
                    .disabled(!editor.can_undo())
                    .tooltip("Undo (Ctrl+Z)")
                    .accessibility_label("Undo")
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(editor) = &mut this.photo.editor {
                            editor.undo();
                        }
                        this.redraw_photo(cx)
                    })),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_right()
                    .text_xs()
                    .text_color(muted)
                    .child("Original stays unchanged"),
            )
            .child(
                Button::new("cancel")
                    .ghost()
                    .label("Cancel")
                    .disabled(self.photo.busy)
                    .on_click(cx.listener(|this, _, _, cx| this.cancel_photo(cx))),
            )
            .child(
                Button::new("save-image")
                    .primary()
                    .label("Save copy")
                    .disabled(!ready || !editor.has_marks())
                    .on_click(cx.listener(|this, _, w, cx| this.photo_output(Output::Save, w, cx))),
            )
            .into_any_element()
    }
}
