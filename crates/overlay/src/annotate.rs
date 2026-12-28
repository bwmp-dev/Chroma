use std::sync::Arc;

use image::{DynamicImage, RgbaImage};

use crate::raster::Canvas;
use crate::selection::{Mark, Point, Rect, Selection, Tool};

/// Each tool with its name and key.
pub const TOOLS: [(Tool, &str, &str); 7] = [
    (Tool::Move, "Move", "v"),
    (Tool::Pen, "Pen", "p"),
    (Tool::Arrow, "Arrow", "a"),
    (Tool::Box, "Rectangle", "r"),
    (Tool::Highlight, "Highlight", "h"),
    (Tool::Text, "Text", "t"),
    (Tool::Redact, "Redact", "b"),
];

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

/// Marks drawn on a copy of a screenshot.
pub struct Editor {
    source: Arc<RgbaImage>,
    /// A smaller copy to draw on while editing a large screenshot.
    preview: Option<RgbaImage>,
    pub selection: Selection,
    moving: Option<(usize, Point, Mark)>,
    undo: Vec<Vec<Mark>>,
    redo: Vec<Vec<Mark>>,
}

fn selection(image: &RgbaImage) -> Selection {
    let mut selection = Selection::default();
    selection.region = Some(Rect::at(0, 0, image.width(), image.height()));
    selection
}

impl Editor {
    /// Scales large images, so this belongs off the interface thread.
    pub fn new(image: RgbaImage) -> Self {
        let image = DynamicImage::ImageRgba8(image);
        let preview = (image.width() > 1280 || image.height() > 900)
            .then(|| image.thumbnail(1280, 900).into_rgba8());
        let source = image.into_rgba8();
        Self {
            selection: selection(&source),
            source: Arc::new(source),
            preview,
            moving: None,
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }

    /// Drops every mark and its history.
    pub fn reset(&mut self) {
        self.selection = selection(&self.source);
        self.moving = None;
        self.undo.clear();
        self.redo.clear();
    }

    pub fn size(&self) -> (u32, u32) {
        self.source.dimensions()
    }

    /// Whether a mark is being drawn or moved.
    pub fn dragging(&self) -> bool {
        self.selection.dragging() || self.moving.is_some()
    }

    /// Whether there is anything to save, counting text still being typed.
    pub fn has_marks(&self) -> bool {
        !self.selection.marks.is_empty()
            || self
                .selection
                .typing
                .as_ref()
                .is_some_and(|mark| !mark.text.is_empty())
    }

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

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo(&mut self) {
        self.history(false);
    }

    pub fn redo(&mut self) {
        self.history(true);
    }

    /// Starts a mark, or picks one up with the Move tool. `scale` is how many image pixels one
    /// pixel on screen covers.
    pub fn press(&mut self, p: Point, scale: f32) {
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

    pub fn motion(&mut self, p: Point) {
        let (width, height) = self.size();
        if let Some((ix, origin, mark)) = &self.moving {
            self.selection.marks[*ix] = translated(
                mark,
                p.x as i64 - origin.x as i64,
                p.y as i64 - origin.y as i64,
                Rect::at(0, 0, width, height),
            );
        } else {
            self.selection.motion(p, width, height)
        }
    }

    pub fn release(&mut self) {
        self.moving = None;
        self.selection.release(false);
    }

    /// The image as it looks now, including an unfinished mark, at a size fit for the screen.
    pub fn preview(&self) -> RgbaImage {
        let full = &self.source;
        let draft = self.selection.draft();
        let Some(preview) = &self.preview else {
            return raster(full, &self.selection.marks, draft);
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
        raster(preview, &marks, draft.map(scale).as_ref())
    }

    /// Draws the finished marks at full size when called, which belongs off the interface thread.
    pub fn render(&self) -> impl FnOnce() -> RgbaImage + Send + use<> {
        let (source, marks) = (self.source.clone(), self.selection.marks.clone());
        move || raster(&source, &marks, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: u32, y: u32) -> Point {
        Point { x, y }
    }

    #[test]
    fn editing_keeps_original_alpha_and_redacts_at_export_resolution() {
        let image = RgbaImage::from_pixel(80, 60, image::Rgba([23, 44, 65, 39]));
        let mut editor = Editor::new(image.clone());
        editor.preview = Some(image::imageops::thumbnail(&image, 40, 30));
        editor.selection.tool = Tool::Redact;
        editor.press(at(8, 8), 1.);
        editor.motion(at(28, 24));
        editor.release();
        let black = image::Rgba([0, 0, 0, 255]);
        assert_eq!(editor.preview()[(8, 5)], black);
        let full = editor.render()();
        assert_eq!(full[(16, 10)], black);
        assert_eq!(full[(6, 5)], image[(6, 5)]);
        assert_eq!(editor.source[(16, 10)].0, [23, 44, 65, 39]);

        editor.selection.tool = Tool::Move;
        editor.press(at(10, 20), 1.);
        editor.motion(at(80, 0));
        editor.release();
        assert_eq!(editor.selection.marks[0].start, at(60, 0));
        editor.undo();
        assert_eq!(editor.selection.marks[0].start, at(8, 8));
        editor.redo();
        assert_eq!(editor.selection.marks[0].end, at(80, 16));
    }

    #[test]
    fn cancelled_drag_can_be_undone_without_losing_earlier_marks() {
        let mut editor = Editor::new(RgbaImage::new(100, 100));
        editor.selection.tool = Tool::Box;
        editor.press(at(10, 10), 1.);
        editor.motion(at(40, 40));
        editor.release();

        editor.press(at(50, 50), 1.);
        editor.motion(at(90, 90));
        editor.undo();
        assert!(!editor.dragging());
        assert_eq!(editor.selection.marks.len(), 1);

        editor.selection.tool = Tool::Move;
        editor.press(at(20, 20), 1.);
        editor.motion(at(60, 60));
        editor.undo();
        assert_eq!(editor.selection.marks[0].start, at(10, 10));
        assert!(editor.can_undo());
        editor.undo();
        assert!(!editor.has_marks() && editor.can_redo());
    }
}
