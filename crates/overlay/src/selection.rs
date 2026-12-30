pub use protocol::{Frame, Point};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}

impl Rect {
    pub fn between(a: Point, b: Point) -> Option<Self> {
        (a.x != b.x && a.y != b.y).then(|| Self {
            left: a.x.min(b.x),
            top: a.y.min(b.y),
            right: a.x.max(b.x),
            bottom: a.y.max(b.y),
        })
    }

    pub fn at(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            left: x,
            top: y,
            right: x + width,
            bottom: y + height,
        }
    }

    pub fn from_screen(origin: (i32, i32), edges: [i32; 4], clip: Self) -> Option<Self> {
        let [left, top, right, bottom] = edges;
        let offset = |value: i32, base: i32| value.saturating_sub(base).max(0) as u32;
        Self {
            left: offset(left, origin.0),
            top: offset(top, origin.1),
            right: offset(right, origin.0),
            bottom: offset(bottom, origin.1),
        }
        .intersection(clip)
    }

    pub fn width(self) -> u32 {
        self.right - self.left
    }

    pub fn height(self) -> u32 {
        self.bottom - self.top
    }

    pub fn contains(self, point: Point) -> bool {
        (self.left..self.right).contains(&point.x) && (self.top..self.bottom).contains(&point.y)
    }

    pub fn clamp(self, p: Point) -> Point {
        Point {
            x: p.x.clamp(self.left, self.right),
            y: p.y.clamp(self.top, self.bottom),
        }
    }

    pub fn intersection(self, other: Self) -> Option<Self> {
        let rect = Rect {
            left: self.left.max(other.left),
            top: self.top.max(other.top),
            right: self.right.min(other.right),
            bottom: self.bottom.min(other.bottom),
        };
        (rect.left < rect.right && rect.top < rect.bottom).then_some(rect)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tool {
    #[default]
    Move,
    Pen,
    Line,
    Arrow,
    Box,
    Ellipse,
    Highlight,
    Text,
    Step,
    Redact,
    Pixelate,
    /// Only for finished screenshots.
    Crop,
}

pub const COLORS: [u32; 6] = [0xff4858, 0xffda38, 0x19d99e, 0x3889ff, 0xffffff, 0x101418];

#[derive(Clone)]
pub struct Mark {
    pub tool: Tool,
    pub start: Point,
    pub end: Point,
    pub color: u32,
    pub scale: f32,
    pub path: Vec<Point>,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Edges {
    pub x: i8,
    pub y: i8,
}

impl Rect {
    pub fn edges(self, cursor: Point, radius: u32) -> Option<Edges> {
        fn edge(p: u32, a: u32, b: u32, radius: u32) -> i8 {
            if p.abs_diff(a).min(p.abs_diff(b)) > radius {
                0
            } else if p.abs_diff(a) < p.abs_diff(b) {
                -1
            } else {
                1
            }
        }
        if cursor.x + radius < self.left
            || cursor.x > self.right + radius
            || cursor.y + radius < self.top
            || cursor.y > self.bottom + radius
        {
            return None;
        }
        Some(Edges {
            x: edge(cursor.x, self.left, self.right, radius),
            y: edge(cursor.y, self.top, self.bottom, radius),
        })
    }
}

enum Drag {
    Select {
        start: Point,
        snap: Option<Rect>,
    },
    Adjust {
        region: Rect,
        anchor: Point,
        edges: Edges,
    },
    Draw(Mark),
}

#[derive(Default)]
pub struct Selection {
    pub cursor: Point,
    pub region: Option<Rect>,
    pub tool: Tool,
    pub color: usize,
    pub marks: Vec<Mark>,
    pub typing: Option<Mark>,
    drag: Option<Drag>,
}

impl Selection {
    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    /// Whether the pointer is choosing where the area starts or ends.
    pub fn aiming(&self) -> bool {
        match &self.drag {
            None => self.region.is_none(),
            Some(Drag::Select { .. }) => true,
            Some(Drag::Adjust { edges, .. }) => (edges.x, edges.y) != (0, 0),
            Some(Drag::Draw(_)) => false,
        }
    }

    pub fn draft(&self) -> Option<&Mark> {
        match &self.drag {
            Some(Drag::Draw(mark)) => Some(mark),
            _ => self.typing.as_ref(),
        }
    }

    pub fn commit_text(&mut self) {
        if let Some(mark) = self.typing.take()
            && !mark.text.trim().is_empty()
        {
            self.marks.push(mark);
        }
    }

    pub fn press(&mut self, scale: f32, preview: Option<Rect>) {
        self.commit_text();
        let Some(region) = self.region else {
            self.region = preview;
            self.drag = Some(Drag::Select {
                start: self.cursor,
                snap: preview,
            });
            return;
        };
        if self.tool == Tool::Move {
            if let Some(edges) = region.edges(self.cursor, (6. * scale) as u32) {
                self.drag = Some(Drag::Adjust {
                    region,
                    anchor: self.cursor,
                    edges,
                });
            } else if self.marks.is_empty() {
                self.region = None;
                self.drag = Some(Drag::Select {
                    start: self.cursor,
                    snap: None,
                });
            }
            return;
        }
        if !region.contains(self.cursor) {
            return;
        }
        let mark = Mark {
            tool: self.tool,
            start: self.cursor,
            end: self.cursor,
            scale,
            color: COLORS[self.color],
            path: Vec::new(),
            text: String::new(),
        };
        if self.tool == Tool::Text {
            self.typing = Some(mark);
        } else {
            self.drag = Some(Drag::Draw(mark));
        }
    }

    pub fn motion(&mut self, p: Point, width: u32, height: u32) {
        self.cursor = p;
        match &mut self.drag {
            None => {}
            Some(Drag::Select { start, snap }) => {
                if start.x.abs_diff(p.x) > 2 || start.y.abs_diff(p.y) > 2 {
                    *snap = None;
                }
                self.region = snap.or_else(|| Rect::between(*start, p));
            }
            Some(Drag::Adjust {
                region,
                anchor,
                edges,
            }) => {
                let mut next = *region;
                if edges.x == 0 && edges.y == 0 {
                    let left = (region.left + p.x)
                        .saturating_sub(anchor.x)
                        .min(width - region.width());
                    let top = (region.top + p.y)
                        .saturating_sub(anchor.y)
                        .min(height - region.height());
                    next = Rect::at(left, top, region.width(), region.height());
                } else {
                    if edges.x < 0 {
                        next.left = p.x.min(region.right - 1);
                    }
                    if edges.x > 0 {
                        next.right = p.x.max(region.left + 1);
                    }
                    if edges.y < 0 {
                        next.top = p.y.min(region.bottom - 1);
                    }
                    if edges.y > 0 {
                        next.bottom = p.y.max(region.top + 1);
                    }
                }
                self.region = Some(next);
            }
            Some(Drag::Draw(mark)) => {
                let end = self.region.unwrap().clamp(p);
                if end != mark.end && mark.tool == Tool::Pen {
                    mark.path.push(end);
                }
                if mark.tool == Tool::Step {
                    mark.start = end;
                }
                mark.end = end;
            }
        }
    }

    pub fn release(&mut self, shift: bool) {
        match self.drag.take() {
            Some(Drag::Select { .. }) if self.region.is_some() => {
                self.tool = if shift { Tool::Redact } else { Tool::Move };
            }
            Some(Drag::Draw(mark)) => {
                let visible = match mark.tool {
                    Tool::Pen | Tool::Step => true,
                    Tool::Line | Tool::Arrow => mark.start != mark.end,
                    _ => Rect::between(mark.start, mark.end).is_some(),
                };
                if visible {
                    self.marks.push(mark);
                }
            }
            _ => {}
        }
    }

    pub fn undo(&mut self) {
        if self.typing.take().is_some() {
            return;
        }
        match self.drag.take() {
            Some(Drag::Select { .. }) => self.region = None,
            Some(Drag::Adjust { region, .. }) => self.region = Some(region),
            Some(Drag::Draw(_)) => {}
            None if self.marks.pop().is_none() => {
                self.region = None;
                self.tool = Tool::Move;
            }
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drag(s: &mut Selection, from: (u32, u32), to: (u32, u32)) {
        s.cursor = Point {
            x: from.0,
            y: from.1,
        };
        s.press(1., None);
        s.motion(Point { x: to.0, y: to.1 }, 200, 150);
        s.release(false);
    }

    #[test]
    fn snapped_click_tolerates_jitter_but_drag_uses_the_original_anchor() {
        let mut s = Selection::default();
        let preview = Rect::at(10, 10, 140, 70);
        s.cursor = Point { x: 45, y: 62 };
        s.press(1., Some(preview));
        s.motion(Point { x: 46, y: 61 }, 200, 150);
        s.release(true);
        assert_eq!(s.region, Some(preview));
        assert_eq!(s.tool, Tool::Redact);
        s.undo();
        s.press(1., Some(preview));
        s.motion(Point { x: 0, y: 10 }, 200, 150);
        s.release(false);
        assert_eq!(s.region, Some(Rect::at(0, 10, 46, 51)));
    }

    #[test]
    fn screen_bounds_clip_to_visible_parent_on_negative_origin_monitors() {
        let parent = Rect::at(5, 10, 90, 50);
        assert_eq!(
            Rect::from_screen((-200, -60), [-230, -40, -130, 10], parent),
            Some(Rect::at(5, 20, 65, 40))
        );
        assert_eq!(
            Rect::from_screen((-200, -60), [-300, -30, -201, 15], parent),
            None
        );
    }

    #[test]
    fn drag_leaves_an_editable_region_and_ignores_empty_selections() {
        let mut s = Selection::default();
        drag(&mut s, (2, 2), (2, 2));
        drag(&mut s, (2, 2), (5, 2));
        assert_eq!(s.region, None);
        drag(&mut s, (120, 65), (20, 15));
        assert_eq!(s.region, Some(Rect::at(20, 15, 100, 50)));
        drag(&mut s, (60, 30), (200, 150));
        assert_eq!(s.region, Some(Rect::at(100, 100, 100, 50)));
        drag(&mut s, (100, 100), (80, 80));
        assert_eq!(s.region, Some(Rect::at(80, 80, 120, 70)));
    }

    #[test]
    fn aiming_ends_with_the_area_and_returns_on_its_edges() {
        let mut s = Selection::default();
        assert!(s.aiming());
        drag(&mut s, (20, 15), (120, 65));
        assert!(!s.aiming());
        for (from, aiming) in [((120, 65), true), ((70, 40), false)] {
            s.cursor = Point {
                x: from.0,
                y: from.1,
            };
            s.press(1., None);
            assert_eq!(s.aiming(), aiming);
            s.release(false);
        }
        s.tool = Tool::Pen;
        s.press(1., None);
        assert!(!s.aiming());
    }

    #[test]
    fn annotation_undo_does_not_discard_the_region() {
        let mut s = Selection::default();
        drag(&mut s, (10, 5), (80, 60));
        s.tool = Tool::Redact;
        drag(&mut s, (12, 8), (200, 150));
        assert_eq!(s.marks[0].end, Point { x: 80, y: 60 });
        s.tool = Tool::Arrow;
        drag(&mut s, (20, 20), (40, 20));
        assert_eq!(s.marks.len(), 2);
        s.undo();
        assert_eq!(s.marks.len(), 1);
        s.undo();
        assert_eq!(s.region, Some(Rect::at(10, 5, 70, 55)));
    }

    #[test]
    fn a_click_places_a_step_but_no_line_or_ellipse() {
        let mut s = Selection::default();
        drag(&mut s, (10, 5), (80, 60));
        for tool in [Tool::Line, Tool::Ellipse, Tool::Step] {
            s.tool = tool;
            drag(&mut s, (20, 20), (20, 20));
        }
        assert_eq!(s.marks.len(), 1);
        drag(&mut s, (30, 30), (200, 40));
        let step = &s.marks[1];
        assert_eq!((step.start, step.end), (step.end, Point { x: 80, y: 40 }));
    }
}
