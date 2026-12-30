use std::sync::Arc;

use image::{DynamicImage, RgbaImage, imageops};

use crate::raster::{Canvas, STEP_RADIUS};
use crate::selection::{Mark, Point, Rect, Selection, Tool};

/// Each tool with its name and key.
pub const TOOLS: [(Tool, &str, &str); 12] = [
    (Tool::Move, "Move", "v"),
    (Tool::Pen, "Pen", "p"),
    (Tool::Line, "Line", "l"),
    (Tool::Arrow, "Arrow", "a"),
    (Tool::Box, "Rectangle", "r"),
    (Tool::Ellipse, "Ellipse", "e"),
    (Tool::Highlight, "Highlight", "h"),
    (Tool::Text, "Text", "t"),
    (Tool::Step, "Numbered step", "n"),
    (Tool::Redact, "Redact", "b"),
    (Tool::Pixelate, "Pixelate", "m"),
    (Tool::Crop, "Crop", "x"),
];

/// Draws on a copy of `source`, whose top left pixel is at `origin` for the marks.
fn raster(
    source: &RgbaImage,
    origin: Point,
    marks: &[Mark],
    draft: Option<&Mark>,
    crop: Option<(Rect, f32)>,
) -> RgbaImage {
    if marks.is_empty() && draft.is_none() && crop.is_none() {
        return source.clone();
    }
    let mut pixels: Vec<_> = source
        .pixels()
        .map(|p| u32::from_le_bytes([p[2], p[1], p[0], 255]))
        .collect();
    let bounds = Rect::at(origin.x, origin.y, source.width(), source.height());
    let font = ab_glyph::FontRef::try_from_slice(epaint_default_fonts::UBUNTU_LIGHT)
        .expect("bundled font");
    let mut canvas = Canvas {
        pixels: &mut pixels,
        bounds,
        clip: bounds,
        font: &font,
    };
    canvas.marks(marks, draft);
    if let Some((region, scale)) = crop {
        canvas.crop(region, scale);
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
    let pad = match mark.tool {
        Tool::Step => STEP_RADIUS,
        _ => 7.,
    };
    let pad = (pad * mark.scale).ceil() as u32;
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

/// A copy of part of an image, small enough to draw on while editing.
fn reduced(image: &RgbaImage, area: Rect) -> RgbaImage {
    let part = imageops::crop_imm(image, area.left, area.top, area.width(), area.height());
    let part = DynamicImage::ImageRgba8(part.to_image());
    if part.width() > 1280 || part.height() > 900 {
        part.thumbnail(1280, 900).into_rgba8()
    } else {
        part.into_rgba8()
    }
}

#[derive(Clone, Default)]
struct State {
    marks: Vec<Mark>,
    crop: Option<Rect>,
}

/// Marks drawn on a copy of a screenshot, and the part of it to keep.
pub struct Editor {
    source: Arc<RgbaImage>,
    /// A smaller copy to draw on while editing a large screenshot.
    preview: Option<RgbaImage>,
    /// What `view` shows, if that isn't the whole screenshot.
    cropped: Option<RgbaImage>,
    /// Its region is the part of the screenshot shown.
    pub selection: Selection,
    /// Its region is the crop.
    crop: Selection,
    /// The scale of the last press.
    scale: f32,
    moving: Option<(usize, Point, Mark)>,
    undo: Vec<State>,
    redo: Vec<State>,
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
            cropped: None,
            crop: Selection::default(),
            scale: 1.,
            moving: None,
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }

    /// Drops every mark, the crop and their history.
    pub fn reset(&mut self) {
        self.selection = selection(&self.source);
        self.crop = Selection::default();
        self.cropped = None;
        self.moving = None;
        self.undo.clear();
        self.redo.clear();
    }

    fn full(&self) -> Rect {
        Rect::at(0, 0, self.source.width(), self.source.height())
    }

    /// The part of the screenshot shown. That is all of it while choosing the crop.
    pub fn view(&self) -> Rect {
        self.selection.region.unwrap_or(self.full())
    }

    /// The size of `view`.
    pub fn size(&self) -> (u32, u32) {
        (self.view().width(), self.view().height())
    }

    fn update_view(&mut self) {
        let full = self.full();
        let view = match self.selection.tool {
            Tool::Crop => full,
            _ => self.crop.region.unwrap_or(full),
        };
        if view != self.view() {
            self.selection.region = Some(view);
            self.cropped = (view != full).then(|| reduced(&self.source, view));
        }
    }

    /// Finishes the text being typed and changes the tool, except during a drag.
    pub fn set_tool(&mut self, tool: Tool) {
        if self.dragging() {
            return;
        }
        self.selection.commit_text();
        self.selection.tool = tool;
        self.update_view();
    }

    /// Whether a mark is being drawn or moved, or the crop is being changed.
    pub fn dragging(&self) -> bool {
        self.selection.dragging() || self.crop.dragging() || self.moving.is_some()
    }

    /// Whether there is anything to save, counting a crop and text still being typed.
    pub fn has_marks(&self) -> bool {
        self.crop.region.is_some()
            || !self.selection.marks.is_empty()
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
        self.undo.push(self.state());
        self.redo.clear();
    }

    fn state(&self) -> State {
        State {
            marks: self.selection.marks.clone(),
            crop: self.crop.region,
        }
    }

    fn restore(&mut self, state: State) {
        self.selection.marks = state.marks;
        self.crop = Selection::default();
        self.crop.region = state.crop;
        self.update_view();
    }

    fn history(&mut self, redo: bool) {
        if self.selection.dragging() {
            self.selection.undo();
            self.undo.pop();
            return;
        }
        if self.moving.take().is_some() || self.crop.dragging() {
            if let Some(state) = self.undo.pop() {
                self.restore(state);
            }
            return;
        }
        if self.selection.typing.take().is_some() {
            self.undo.pop();
            return;
        }
        let current = self.state();
        let (from, to) = if redo {
            (&mut self.redo, &mut self.undo)
        } else {
            (&mut self.undo, &mut self.redo)
        };
        if let Some(state) = from.pop() {
            to.push(current);
            self.restore(state);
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

    fn in_source(&self, p: Point) -> Point {
        let view = self.view();
        Point {
            x: p.x + view.left,
            y: p.y + view.top,
        }
    }

    /// Starts a mark or a crop, or picks up a mark with the Move tool. `p` is a pixel of `view`,
    /// and `scale` is how many image pixels one pixel on screen covers.
    pub fn press(&mut self, p: Point, scale: f32) {
        let p = self.in_source(p);
        self.scale = scale.max(0.5);
        self.selection.commit_text();
        self.selection.cursor = p;
        if self.selection.tool == Tool::Crop {
            self.checkpoint();
            self.crop.cursor = p;
            self.crop.press(self.scale, None);
        } else if self.selection.tool == Tool::Move {
            if let Some(ix) = self.selection.marks.iter().rposition(|m| hit(m, p)) {
                self.checkpoint();
                self.moving = Some((ix, p, self.selection.marks[ix].clone()));
            }
        } else {
            self.checkpoint();
            self.selection.press(self.scale, None);
        }
    }

    pub fn motion(&mut self, p: Point) {
        let p = self.in_source(p);
        let full = self.full();
        if self.crop.dragging() {
            self.crop.motion(p, full.width(), full.height());
        } else if let Some((ix, origin, mark)) = &self.moving {
            self.selection.marks[*ix] = translated(
                mark,
                p.x as i64 - origin.x as i64,
                p.y as i64 - origin.y as i64,
                full,
            );
        } else {
            self.selection.motion(p, full.width(), full.height())
        }
    }

    pub fn release(&mut self) {
        self.moving = None;
        self.selection.release(false);
        if !self.crop.dragging() {
            return;
        }
        self.crop.release(false);
        let before = self.undo.last().and_then(|state| state.crop);
        // A click that slips by a few pixels isn't meant as a crop.
        let least = (4. * self.scale).ceil() as u32;
        self.crop.region = match self.crop.region {
            Some(area) if area == self.full() => None,
            Some(area) if area.width() >= least && area.height() >= least => Some(area),
            _ => before,
        };
        if self.crop.region == before {
            self.undo.pop();
        }
    }

    /// The part shown as it looks now, including an unfinished mark, at a size fit for the screen.
    pub fn preview(&self) -> RgbaImage {
        let view = self.view();
        let base = self.cropped.as_ref().or(self.preview.as_ref());
        let base = base.unwrap_or(&self.source);
        // Keep all edits in source pixels. Scale only the interactive preview.
        let sx = base.width() as f32 / view.width() as f32;
        let sy = base.height() as f32 / view.height() as f32;
        let point = |p: Point| Point {
            x: (p.x as f32 * sx).round() as u32,
            y: (p.y as f32 * sy).round() as u32,
        };
        let scale = |mark: &Mark| {
            let mut mark = mark.clone();
            for p in std::iter::once(&mut mark.start)
                .chain([&mut mark.end])
                .chain(&mut mark.path)
            {
                *p = point(*p);
            }
            mark.scale *= sx.min(sy);
            mark
        };
        let marks: Vec<_> = self.selection.marks.iter().map(scale).collect();
        let draft = self.selection.draft().map(scale);
        let at = |x, y| point(Point { x, y });
        let crop = self
            .crop
            .region
            .filter(|_| self.selection.tool == Tool::Crop);
        let crop = crop.map(|area| {
            let start = at(area.left, area.top);
            let end = at(area.right, area.bottom);
            let area = Rect {
                left: start.x,
                top: start.y,
                right: end.x,
                bottom: end.y,
            };
            (area, self.scale * sx.min(sy))
        });
        raster(base, at(view.left, view.top), &marks, draft.as_ref(), crop)
    }

    /// Draws the finished marks at full size when called, which belongs off the interface thread.
    pub fn render(&self) -> impl FnOnce() -> RgbaImage + Send + use<> {
        let (source, marks) = (self.source.clone(), self.selection.marks.clone());
        let crop = self.crop.region;
        move || {
            let Some(area) = crop else {
                return raster(&source, Point::default(), &marks, None, None);
            };
            let part =
                imageops::crop_imm(&*source, area.left, area.top, area.width(), area.height());
            let origin = Point {
                x: area.left,
                y: area.top,
            };
            raster(&part.to_image(), origin, &marks, None, None)
        }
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

    fn drag(editor: &mut Editor, tool: Tool, from: Point, to: Point) {
        editor.set_tool(tool);
        editor.press(from, 1.);
        editor.motion(to);
        editor.release();
    }

    fn place_step(editor: &mut Editor, x: u32) {
        drag(editor, Tool::Step, at(x, 30), at(x, 30));
    }

    #[test]
    fn steps_are_numbered_by_the_marks_that_are_left() {
        let white = || Editor::new(RgbaImage::from_pixel(160, 60, image::Rgba([255; 4])));
        let mut editor = white();
        for x in [30, 70, 110] {
            place_step(&mut editor, x);
            drag(&mut editor, Tool::Line, at(x, 5), at(x + 20, 5));
        }
        let three = editor.render()();
        editor.undo();
        editor.undo();
        place_step(&mut editor, 110);
        drag(&mut editor, Tool::Line, at(110, 5), at(130, 5));
        assert!(editor.render()() == three);
        editor.undo();
        editor.redo();
        assert!(editor.render()() == three);

        editor.selection.marks.drain(..2);
        let mut two = white();
        for x in [70, 110] {
            place_step(&mut two, x);
            drag(&mut two, Tool::Line, at(x, 5), at(x + 20, 5));
        }
        assert!(editor.render()() == two.render()());
        assert!(editor.render()() != three);
    }

    #[test]
    fn a_step_is_readable_in_every_color_and_moves_as_a_whole() {
        let luma = |color: [u8; 4]| {
            let [r, g, b, _] = color.map(i32::from);
            (r * 299 + g * 587 + b * 114) / 1000
        };
        for index in 0..crate::selection::COLORS.len() {
            let mut editor = Editor::new(RgbaImage::from_pixel(80, 80, image::Rgba([128; 4])));
            editor.selection.color = index;
            place_step(&mut editor, 30);
            let image = editor.render()();
            let fill = luma(image[(30, 41)].0);
            let digit = (24..37).flat_map(|y| (24..37).map(move |x| (x, y)));
            let contrast = digit.map(|p| (luma(image[p].0) - fill).abs()).max();
            assert!(contrast > Some(100), "{index}: {contrast:?}");

            drag(&mut editor, Tool::Move, at(41, 30), at(51, 40));
            assert_eq!(editor.selection.marks[0].start, at(40, 40));
        }
    }

    #[test]
    fn the_edges_of_an_ellipse_are_smooth_and_touch_its_bounds() {
        let mut editor = Editor::new(RgbaImage::from_pixel(100, 80, image::Rgba([0, 0, 0, 255])));
        editor.selection.color = 4;
        drag(&mut editor, Tool::Ellipse, at(90, 70), at(10, 20));
        let image = editor.render()();
        for (x, y) in [(10, 45), (89, 45), (50, 20), (50, 69)] {
            assert!(image[(x, y)][0] > 200, "{x} {y}");
        }
        let marked = |p: &image::Rgba<u8>| p[0] > 0;
        assert!(!marked(&image[(50, 45)]) && !marked(&image[(12, 22)]));
        let inside = |x: u32, y: u32| Rect::at(10, 20, 80, 50).contains(at(x, y));
        let mut marks = image.enumerate_pixels().filter(|(.., p)| marked(p));
        assert!(marks.all(|(x, y, _)| inside(x, y)));
        assert!(image.pixels().any(|p| (30..220).contains(&p[0])));
    }

    fn photo(width: u32, height: u32) -> RgbaImage {
        RgbaImage::from_fn(width, height, |x, y| {
            image::Rgba([x as u8, y as u8, (x / 256 + y / 256 * 16) as u8, 200])
        })
    }

    #[test]
    fn a_crop_keeps_only_its_pixels_and_every_mark_in_place() {
        for (width, height) in [(400, 300), (3200, 2000)] {
            let mut editor = Editor::new(photo(width, height));
            drag(&mut editor, Tool::Line, at(20, 20), at(200, 150));
            drag(&mut editor, Tool::Redact, at(90, 90), at(130, 130));
            place_step(&mut editor, 120);
            let whole = editor.render()();
            drag(&mut editor, Tool::Crop, at(110, 28), at(210, 178));
            assert_eq!(editor.size(), (width, height));
            assert!(editor.has_marks());
            let cut = |image: &RgbaImage| imageops::crop_imm(image, 110, 28, 100, 150).to_image();
            assert!(editor.render()() == cut(&whole));

            editor.set_tool(Tool::Ellipse);
            assert_eq!(editor.size(), (100, 150));
            assert!(editor.preview() == cut(&whole));
            drag(&mut editor, Tool::Ellipse, at(10, 60), at(100, 150));
            assert_eq!(editor.selection.marks[3].start, at(120, 88));
            assert_eq!(editor.selection.marks[3].end, at(210, 178));
            assert!(editor.preview() == editor.render()());
            assert!(editor.source.as_raw() == photo(width, height).as_raw());
        }
    }

    #[test]
    fn a_large_crop_is_shown_smaller_but_saved_at_full_size() {
        let mut editor = Editor::new(photo(4000, 2400));
        drag(&mut editor, Tool::Crop, at(1000, 200), at(4000, 2400));
        drag(&mut editor, Tool::Redact, at(1500, 1100), at(3000, 2200));
        let preview = editor.preview();
        assert_eq!(preview.dimensions(), (1227, 900));
        assert_eq!(preview[(1000, 800)].0, [0, 0, 0, 255]);
        assert_ne!(preview[(500, 400)].0, [0, 0, 0, 255]);
        let saved = editor.render()();
        assert_eq!(saved.dimensions(), (3000, 2200));
        assert_eq!(saved[(1500, 1100)].0, [0, 0, 0, 255]);
        assert_eq!(saved[(1499, 1100)], editor.source[(2499, 1300)]);
    }

    #[test]
    fn a_crop_can_be_adjusted_undone_and_redone() {
        let mut editor = Editor::new(photo(400, 300));
        drag(&mut editor, Tool::Crop, at(100, 100), at(200, 200));
        drag(&mut editor, Tool::Crop, at(200, 150), at(250, 150));
        editor.set_tool(Tool::Move);
        assert_eq!(editor.view(), Rect::at(100, 100, 150, 100));
        editor.undo();
        assert_eq!(editor.view(), Rect::at(100, 100, 100, 100));
        editor.undo();
        assert_eq!(editor.size(), (400, 300));
        assert!(!editor.has_marks() && editor.render()() == photo(400, 300));
        editor.redo();
        editor.redo();
        assert_eq!(editor.size(), (150, 100));

        editor.set_tool(Tool::Crop);
        editor.press(at(10, 10), 1.);
        editor.motion(at(60, 60));
        editor.undo();
        assert!(!editor.dragging());
        editor.set_tool(Tool::Pen);
        assert_eq!(editor.size(), (150, 100));

        editor.reset();
        assert_eq!(editor.size(), (400, 300));
        assert!(!editor.has_marks() && !editor.can_undo());
    }

    #[test]
    fn a_click_or_the_whole_image_is_no_new_crop() {
        let mut editor = Editor::new(photo(400, 300));
        drag(&mut editor, Tool::Crop, at(100, 100), at(200, 200));
        drag(&mut editor, Tool::Crop, at(20, 20), at(20, 20));
        drag(&mut editor, Tool::Crop, at(20, 20), at(22, 23));
        editor.set_tool(Tool::Move);
        assert_eq!(editor.size(), (100, 100));
        drag(&mut editor, Tool::Crop, at(0, 0), at(400, 300));
        assert!(!editor.has_marks());
        editor.undo();
        assert!(editor.has_marks());
        editor.undo();
        assert!(!editor.has_marks() && !editor.can_undo());
    }
}
