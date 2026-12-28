use super::*;
use chroma_overlay::{
    raster::Canvas,
    selection::{COLORS, Mark, Point, Rect, Selection, Tool},
};
use gpui::{
    Bounds, ClipboardItem, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    Pixels,
};
use image::{DynamicImage, RgbaImage};
use std::{cell::Cell, io::Cursor, rc::Rc};

fn decode(path: &Path) -> anyhow::Result<RgbaImage> {
    let mut reader = image::ImageReader::open(path)?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(256 * 1024 * 1024);
    limits.max_image_width = Some(32768);
    limits.max_image_height = Some(32768);
    reader.limits(limits);
    Ok(reader.decode()?.into_rgba8())
}

pub(crate) fn thumbnail(path: &Path, width: u32) -> anyhow::Result<Arc<RenderImage>> {
    let img = DynamicImage::ImageRgba8(decode(path)?);
    Ok(render_image(img.thumbnail(width, width).into_rgba8()))
}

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

fn raster(source: &RgbaImage, marks: &[Mark], draft: Option<&Mark>) -> RgbaImage {
    if marks.is_empty() && draft.is_none() {
        return source.clone();
    }
    let mut pixels: Vec<_> = source
        .pixels()
        .map(|p| u32::from_le_bytes([p[2], p[1], p[0], 255]))
        .collect();
    let bounds = Rect::at(0, 0, source.width(), source.height());
    let font = ab_glyph::FontRef::try_from_slice(epaint_default_fonts::UBUNTU_LIGHT)
        .expect("bundled font");
    let mut canvas = Canvas {
        pixels: &mut pixels,
        bounds,
        clip: bounds,
        font: &font,
    };
    for m in marks {
        canvas.mark(m, false)
    }
    if let Some(draft) = draft {
        canvas.mark(draft, true)
    }
    let mut out = source.clone();
    for (p, pixel) in out.pixels_mut().zip(pixels) {
        // Untouched pixels retain their alpha. A painted redaction must be opaque.
        let [b, g, r, original] = pixel.to_le_bytes();
        if original == 0 {
            p.0 = [r, g, b, 255]
        }
    }
    out
}

fn translated(mark: &Mark, dx: i64, dy: i64, area: Rect) -> Mark {
    let mut next = mark.clone();
    let points = std::iter::once(&mark.start)
        .chain([&mark.end])
        .chain(&mark.path);
    let mut delta = (dx, dy);
    for p in points {
        delta.0 = delta.0.clamp(-(p.x as i64), area.right as i64 - p.x as i64);
        delta.1 = delta
            .1
            .clamp(-(p.y as i64), area.bottom as i64 - p.y as i64);
    }
    for p in std::iter::once(&mut next.start)
        .chain([&mut next.end])
        .chain(&mut next.path)
    {
        p.x = (p.x as i64 + delta.0) as u32;
        p.y = (p.y as i64 + delta.1) as u32;
    }
    next
}

fn hit(mark: &Mark, p: Point) -> bool {
    let pad = (7. * mark.scale).ceil() as u32;
    let mut a = mark.start;
    let mut b = mark.start;
    for pt in std::iter::once(&mark.end).chain(&mark.path) {
        a.x = a.x.min(pt.x);
        a.y = a.y.min(pt.y);
        b.x = b.x.max(pt.x);
        b.y = b.y.max(pt.y)
    }
    if mark.tool == Tool::Text {
        b.x += (mark.text.chars().count() as f32 * 14. * mark.scale) as u32;
        b.y += (25. * mark.scale) as u32;
    }
    (a.x.saturating_sub(pad)..=b.x + pad).contains(&p.x)
        && (a.y.saturating_sub(pad)..=b.y + pad).contains(&p.y)
}

#[derive(Default)]
pub(super) struct Photo {
    source: Option<Arc<RgbaImage>>,
    preview: Option<RgbaImage>,
    pub(super) selection: Selection,
    bounds: Rc<Cell<Bounds<Pixels>>>,
    moving: Option<(usize, Point, Mark)>,
    undo: Vec<Vec<Mark>>,
    redo: Vec<Vec<Mark>>,
    pub(super) editing: bool,
    pub(super) busy: bool,
}

impl Photo {
    fn checkpoint(&mut self) {
        if self.undo.len() == 64 {
            self.undo.remove(0);
        }
        self.undo.push(self.selection.marks.clone());
        self.redo.clear();
    }
    fn history(&mut self, redo: bool) {
        if self.selection.dragging() {
            self.selection.undo();
            self.undo.pop();
            return;
        }
        if self.moving.take().is_some() {
            if let Some(marks) = self.undo.pop() {
                self.selection.marks = marks;
            }
            return;
        }
        if self.selection.typing.take().is_some() {
            self.undo.pop();
            return;
        }
        let (from, to) = if redo {
            (&mut self.redo, &mut self.undo)
        } else {
            (&mut self.undo, &mut self.redo)
        };
        if let Some(marks) = from.pop() {
            to.push(std::mem::replace(&mut self.selection.marks, marks));
        }
    }
    fn position(&self, mouse: gpui::Point<Pixels>) -> Option<(Point, f32)> {
        let region = self.selection.region?;
        let bounds = self.bounds.get();
        let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
        let zoom = (w / region.width() as f32).min(h / region.height() as f32);
        if zoom <= 0. {
            return None;
        }
        let x =
            (f32::from(mouse.x - bounds.origin.x) - (w - region.width() as f32 * zoom) / 2.) / zoom;
        let y = (f32::from(mouse.y - bounds.origin.y) - (h - region.height() as f32 * zoom) / 2.)
            / zoom;
        if !self.selection.dragging()
            && self.moving.is_none()
            && (x < 0. || y < 0. || x >= region.width() as f32 || y >= region.height() as f32)
        {
            return None;
        }
        Some((
            region.clamp(Point {
                x: x as u32,
                y: y as u32,
            }),
            1. / zoom,
        ))
    }
    fn down(&mut self, event: &MouseDownEvent) {
        let Some((p, scale)) = self.position(event.position) else {
            return;
        };
        self.selection.commit_text();
        self.selection.cursor = p;
        if self.selection.tool == Tool::Move {
            if let Some(ix) = self.selection.marks.iter().rposition(|m| hit(m, p)) {
                self.checkpoint();
                self.moving = Some((ix, p, self.selection.marks[ix].clone()));
            }
        } else {
            self.checkpoint();
            self.selection.press(scale.max(0.5), None);
        }
    }
    fn motion(&mut self, at: gpui::Point<Pixels>) {
        let Some((p, _)) = self.position(at) else {
            return;
        };
        let Some(area) = self.selection.region else {
            return;
        };
        if let Some((ix, origin, mark)) = &self.moving {
            self.selection.marks[*ix] = translated(
                mark,
                p.x as i64 - origin.x as i64,
                p.y as i64 - origin.y as i64,
                area,
            );
        } else {
            self.selection.motion(p, area.width(), area.height())
        }
    }
    fn compose_preview(&self) -> Option<RgbaImage> {
        let full = self.source.as_ref()?;
        let draft = self.selection.draft();
        let Some(preview) = &self.preview else {
            return Some(raster(full, &self.selection.marks, draft));
        };
        // Keep all edits in source pixels. Scale only the interactive preview.
        let sx = preview.width() as f32 / full.width() as f32;
        let sy = preview.height() as f32 / full.height() as f32;
        let scale = |mark: &Mark| {
            let mut mark = mark.clone();
            for p in std::iter::once(&mut mark.start)
                .chain([&mut mark.end])
                .chain(&mut mark.path)
            {
                p.x = (p.x as f32 * sx).round() as u32;
                p.y = (p.y as f32 * sy).round() as u32;
            }
            mark.scale *= sx.min(sy);
            mark
        };
        let marks: Vec<_> = self.selection.marks.iter().map(scale).collect();
        Some(raster(preview, &marks, draft.map(scale).as_ref()))
    }
}

const TOOLS: [(Tool, IconName, &str, &str); 7] = [
    (Tool::Move, IconName::Move, "Move", "v"),
    (Tool::Pen, IconName::Pencil, "Pen", "p"),
    (Tool::Arrow, IconName::ArrowUpRight, "Arrow", "a"),
    (Tool::Box, IconName::Square, "Rectangle", "r"),
    (Tool::Highlight, IconName::Highlighter, "Highlight", "h"),
    (Tool::Text, IconName::Type, "Text", "t"),
    (Tool::Redact, IconName::EyeOff, "Redact", "b"),
];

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
                .background_spawn(async move {
                    let image = DynamicImage::ImageRgba8(decode(&path)?);
                    let preview = (image.width() > 1280 || image.height() > 900)
                        .then(|| image.thumbnail(1280, 900).into_rgba8());
                    anyhow::Ok((image.into_rgba8(), preview))
                })
                .await;
            this.update(cx, |this, cx| match result {
                Ok((image, preview)) => {
                    this.photo.selection.region =
                        Some(Rect::at(0, 0, image.width(), image.height()));
                    this.photo.preview = preview;
                    this.photo.source = Some(Arc::new(image));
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
        if let Some(image) = self.photo.compose_preview() {
            self.stale_images
                .extend(self.preview.replace(render_image(image)));
        }
        cx.notify()
    }

    pub(super) fn photo_output(
        &mut self,
        action: Output,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.photo.busy || self.photo.selection.dragging() || self.photo.moving.is_some() {
            return;
        }
        self.photo.selection.commit_text();
        let marks = self.photo.selection.marks.clone();
        if matches!(action, Output::Save) && marks.is_empty() {
            return;
        }
        let Some(original) = self.photo.source.clone() else {
            return;
        };
        self.photo.busy = true;
        cx.notify();
        let source = self.clip.path.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let image = raster(&original, &marks, None);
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
                            let url = chroma_overlay::upload::send(&image)?;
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
            source: self.photo.source.take(),
            preview: self.photo.preview.take(),
            ..Default::default()
        };
        if let Some(image) = &self.photo.source {
            self.photo.selection.region = Some(Rect::at(0, 0, image.width(), image.height()))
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
        let key = e.keystroke.key.as_str();
        let mods = e.keystroke.modifiers;
        if mods.control || mods.platform {
            match key {
                "z" => self.photo.history(mods.shift),
                "y" => self.photo.history(true),
                "s" => self.photo_output(Output::Save, window, cx),
                "c" => self.photo_output(Output::Copy, window, cx),
                _ => return false,
            }
        } else if let Some(mark) = &mut self.photo.selection.typing {
            match key {
                "escape" => {
                    self.photo.history(false);
                }
                "enter" => self.photo.selection.commit_text(),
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
        } else if let Some((tool, _, _, _)) = TOOLS.iter().find(|(_, _, _, k)| *k == key) {
            self.photo.selection.tool = *tool
        } else {
            return false;
        }
        self.redraw_photo(cx);
        true
    }

    pub(super) fn photo_surface(&self, cx: &mut Context<Self>) -> AnyElement {
        let bounds = self.photo.bounds.clone();
        let end = |this: &mut Self, e: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>| {
            if this.photo.selection.dragging() || this.photo.moving.is_some() {
                this.photo.motion(e.position);
                this.photo.moving = None;
                this.photo.selection.release(false);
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
                            if this.photo.selection.dragging() || this.photo.moving.is_some() {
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
        let ready = self.photo.source.is_some() && !self.photo.busy;
        if !self.photo.editing {
            return h_flex()
                .w_full()
                .justify_between()
                .child(
                    div().text_sm().text_color(muted).child(
                        self.photo
                            .source
                            .as_ref()
                            .map(|img| {
                                format!(
                                    "{} × {}   ·   {}",
                                    img.width(),
                                    img.height(),
                                    self.clip.size_label()
                                )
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
        }
        let s = &self.photo.selection;
        h_flex()
            .w_full()
            .gap_1()
            .children(
                TOOLS
                    .into_iter()
                    .enumerate()
                    .map(|(i, (tool, icon, label, key))| {
                        Button::new(("tool", i))
                            .ghost()
                            .icon(icon)
                            .selected(tool == s.tool)
                            .tooltip(format!("{} ({})", label, key.to_uppercase()))
                            .accessibility_label(label)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.photo.selection.commit_text();
                                this.photo.selection.tool = tool;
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
                        let s = &mut this.photo.selection;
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
                    .disabled(self.photo.undo.is_empty())
                    .tooltip("Undo (Ctrl+Z)")
                    .accessibility_label("Undo")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.photo.history(false);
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
                    .disabled(
                        !ready
                            || s.marks.is_empty()
                                && s.typing.as_ref().is_none_or(|m| m.text.is_empty()),
                    )
                    .on_click(cx.listener(|this, _, w, cx| this.photo_output(Output::Save, w, cx))),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing_keeps_original_alpha_and_redacts_at_export_resolution() {
        let image = Arc::new(RgbaImage::from_pixel(80, 60, image::Rgba([23, 44, 65, 39])));
        let mut photo = Photo {
            source: Some(image.clone()),
            preview: Some(image::imageops::thumbnail(image.as_ref(), 40, 30)),
            ..Photo::default()
        };
        let area = Rect::at(0, 0, 80, 60);
        photo.selection.region = Some(area);
        photo.selection.tool = Tool::Redact;
        photo.selection.cursor = Point { x: 8, y: 8 };
        photo.checkpoint();
        photo.selection.press(1., None);
        photo.selection.motion(Point { x: 28, y: 24 }, 80, 60);
        photo.selection.release(false);
        let black = image::Rgba([0, 0, 0, 255]);
        assert_eq!(photo.compose_preview().unwrap()[(8, 5)], black);
        let full = raster(&image, &photo.selection.marks, None);
        assert_eq!(full[(16, 10)], black);
        assert_eq!(full[(6, 5)], image[(6, 5)]);
        assert_eq!(image[(16, 10)].0, [23, 44, 65, 39]);

        photo.checkpoint();
        photo.selection.marks[0] = translated(&photo.selection.marks[0], 500, -20, area);
        assert_eq!(photo.selection.marks[0].start, Point { x: 60, y: 0 });
        photo.history(false);
        assert_eq!(photo.selection.marks[0].start, Point { x: 8, y: 8 });
        photo.history(true);
        assert_eq!(photo.selection.marks[0].end, Point { x: 80, y: 16 });
    }
}
