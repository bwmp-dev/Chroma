use crate::selection::{Mark, Point, Rect, Tool};
use ab_glyph::{Font, FontRef, ScaleFont, point};

pub const ACCENT: u32 = 0x66f2cb;
pub const PANEL: u32 = 0x192021;
pub const STEP_RADIUS: f32 = 15.;

pub struct Canvas<'a> {
    pub pixels: &'a mut [u32],
    pub bounds: Rect,
    pub clip: Rect,
    pub font: &'a FontRef<'static>,
}

pub fn dim(color: u32) -> u32 {
    let channel = |shift: u32| ((((color >> shift) & 255) * 55 + 50) / 100) << shift;
    channel(0) | channel(8) | channel(16)
}

fn mix(base: u32, ink: u32, alpha: u32) -> u32 {
    let channel = |shift: u32| {
        let a = (base >> shift) & 255;
        let b = (ink >> shift) & 255;
        ((a * (255 - alpha) + b * alpha + 127) / 255) << shift
    };
    channel(16) | channel(8) | channel(0)
}

impl Canvas<'_> {
    fn index(&self, x: u32, y: u32) -> usize {
        ((y - self.bounds.top) * self.bounds.width() + x - self.bounds.left) as usize
    }

    pub fn dot(&mut self, x: i32, y: i32, color: u32, alpha: u32) {
        let p = Point {
            x: x as u32,
            y: y as u32,
        };
        if self.clip.contains(p) {
            let index = self.index(p.x, p.y);
            self.pixels[index] = mix(self.pixels[index], color, alpha);
        }
    }

    pub fn fill(&mut self, rect: Rect, color: u32) {
        if let Some(r) = self.clip.intersection(rect) {
            for y in r.top..r.bottom {
                let start = self.index(r.left, y);
                self.pixels[start..start + r.width() as usize].fill(color);
            }
        }
    }

    pub fn round(&mut self, rect: Rect, radius: u32, color: u32) {
        let radius = radius.min(rect.width() / 2).min(rect.height() / 2);
        if radius == 0 {
            return self.fill(rect, color);
        }
        for y in rect.top..rect.bottom {
            let dy = (y - rect.top).min(rect.bottom - y - 1);
            let inset = if dy >= radius {
                0
            } else {
                let d = (radius - dy) as f32 - 0.5;
                (radius as f32 - ((radius * radius) as f32 - d * d).sqrt()).round() as u32
            };
            self.fill(
                Rect::at(rect.left + inset, y, rect.width() - inset * 2, 1),
                color,
            );
        }
    }

    pub fn outline(&mut self, r: Rect, t: u32, color: u32) {
        let v = t.min(r.height());
        let h = t.min(r.width());
        self.fill(Rect::at(r.left, r.top, r.width(), v), color);
        self.fill(Rect::at(r.left, r.bottom - v, r.width(), v), color);
        self.fill(Rect::at(r.left, r.top, h, r.height()), color);
        self.fill(Rect::at(r.right - h, r.top, h, r.height()), color);
    }

    pub fn measure(&self, text: &str, size: f32) -> u32 {
        let font = self.font.as_scaled(size);
        text.chars()
            .map(|ch| font.h_advance(font.glyph_id(ch)))
            .sum::<f32>()
            .ceil() as u32
    }

    pub fn text(&mut self, text: &str, x: u32, y: u32, size: f32, color: u32) -> u32 {
        let font = self.font.as_scaled(size);
        let mut pen = point(x as f32, y as f32 + font.ascent());
        for ch in text.chars() {
            let mut glyph = font.scaled_glyph(ch);
            glyph.position = pen;
            pen.x += font.h_advance(glyph.id);
            if let Some(shape) = font.outline_glyph(glyph) {
                let origin = shape.px_bounds().min;
                shape.draw(|dx, dy, coverage| {
                    self.dot(
                        origin.x as i32 + dx as i32,
                        origin.y as i32 + dy as i32,
                        color,
                        (coverage * 255.).round() as u32,
                    );
                });
            }
        }
        pen.x.round() as u32
    }

    fn line(&mut self, from: (f32, f32), to: (f32, f32), width: f32, color: u32) {
        let dx = to.0 - from.0;
        let dy = to.1 - from.1;
        let steps = dx.abs().max(dy.abs()).ceil().max(1.) as i32;
        let radius = width * 0.5;
        let margin = radius.ceil() as i32;
        for i in 0..=steps {
            let t = i as f32 / steps as f32;
            let cx = from.0 + dx * t;
            let cy = from.1 + dy * t;
            for y in cy.round() as i32 - margin..=cy.round() as i32 + margin {
                for x in cx.round() as i32 - margin..=cx.round() as i32 + margin {
                    let distance = ((x as f32 - cx).powi(2) + (y as f32 - cy).powi(2)).sqrt();
                    let coverage = (radius + 0.5 - distance).clamp(0., 1.);
                    if coverage > 0. {
                        self.dot(x, y, color, (coverage * 255.) as u32);
                    }
                }
            }
        }
    }

    /// A line with round ends. Unlike `line`, it paints each pixel once, so its edges stay smooth.
    fn segment(&mut self, from: (f32, f32), to: (f32, f32), width: f32, color: u32) {
        let steep = (to.1 - from.1).abs() > (to.0 - from.0).abs();
        let turn = |(x, y): (f32, f32)| if steep { (y, x) } else { (x, y) };
        let (mut a, mut b) = (turn(from), turn(to));
        if a.0 > b.0 {
            std::mem::swap(&mut a, &mut b);
        }
        let (du, dv) = (b.0 - a.0, b.1 - a.1);
        let length = (du * du + dv * dv).max(f32::MIN_POSITIVE);
        let radius = width * 0.5;
        // At 45 degrees, the line is wider across than its width.
        let reach = radius * std::f32::consts::SQRT_2 + 1.;
        for u in (a.0 - reach).floor() as i32..=(b.0 + reach).ceil() as i32 {
            let along = (u as f32).clamp(a.0, b.0) - a.0;
            let center = a.1 + if du > 0. { dv / du * along } else { 0. };
            for v in (center - reach).floor() as i32..=(center + reach).ceil() as i32 {
                let (pu, pv) = (u as f32 - a.0, v as f32 - a.1);
                let t = ((pu * du + pv * dv) / length).clamp(0., 1.);
                let distance = (pu - du * t).hypot(pv - dv * t);
                let (x, y) = if steep { (v, u) } else { (u, v) };
                self.cover(x, y, color, radius + 0.5 - distance);
            }
        }
    }

    fn cover(&mut self, x: i32, y: i32, color: u32, coverage: f32) {
        let alpha = (coverage.clamp(0., 1.) * 255.).round() as u32;
        if alpha > 0 {
            self.dot(x, y, color, alpha);
        }
    }

    /// An ellipse that touches the sides of a rectangle, with its outline inside.
    fn ellipse(&mut self, area: Rect, thickness: f32, color: u32) {
        let (width, height) = (area.width() as f32, area.height() as f32);
        let center = (area.left as f32 + width / 2., area.top as f32 + height / 2.);
        // An outline this close to its other side leaves nothing open inside.
        let filled = width.min(height) <= thickness * 2.;
        let half = if filled { 0. } else { thickness / 2. };
        let (rx, ry) = (width / 2. - half, height / 2. - half);
        let hole = if filled {
            0.
        } else {
            (1. - (half + 1.) / rx.min(ry)).max(0.)
        };
        let Some(visible) = area.intersection(self.clip) else {
            return;
        };
        for y in visible.top..visible.bottom {
            let dy = y as f32 + 0.5 - center.1;
            let open = rx * (hole * hole - (dy / ry).powi(2)).max(0.).sqrt();
            let mut x = visible.left;
            while x < visible.right {
                let dx = x as f32 + 0.5 - center.0;
                if dx.abs() < open {
                    x = ((center.0 + open) as u32).max(x + 1);
                    continue;
                }
                let k = (dx / rx).hypot(dy / ry);
                let slope = (dx / (rx * rx)).hypot(dy / (ry * ry));
                let distance = if slope > 0. {
                    k * (k - 1.) / slope
                } else {
                    -rx.min(ry)
                };
                let distance = if filled { distance } else { distance.abs() };
                self.cover(x as i32, y as i32, color, half + 0.5 - distance);
                x += 1;
            }
        }
    }

    fn step(&mut self, center: (f32, f32), scale: f32, color: u32, number: usize) {
        let [_, r, g, b] = color.to_be_bytes().map(u32::from);
        let ink = if r * 299 + g * 587 + b * 114 > 117_000 {
            0x101418
        } else {
            0xffffff
        };
        let radius = STEP_RADIUS * scale;
        // The ring keeps the circle visible on a background of its own color.
        self.segment(center, center, radius * 2., ink);
        self.segment(center, center, (radius - 1.5 * scale) * 2., color);

        let text = number.to_string();
        let size = scale
            * if text.len() < 2 {
                24.
            } else {
                34. / text.len() as f32 + 3.
            };
        let font = self.font.as_scaled(size);
        let mut pen = 0.;
        let mut glyphs = Vec::new();
        for ch in text.chars() {
            let mut glyph = font.scaled_glyph(ch);
            glyph.position = point(pen, 0.);
            pen += font.h_advance(glyph.id);
            glyphs.push(glyph);
        }
        let digit = font
            .outline_glyph(font.scaled_glyph('0'))
            .expect("digits have outlines")
            .px_bounds();
        // The font is thin, so each digit is drawn twice, slightly apart.
        for shift in [-0.4, 0.4] {
            for glyph in &glyphs {
                let mut glyph = glyph.clone();
                glyph.position.x += center.0 + 0.5 - pen / 2. + shift * scale;
                glyph.position.y = center.1 + 0.5 - (digit.min.y + digit.max.y) / 2.;
                let shape = font.outline_glyph(glyph).expect("digits have outlines");
                let origin = shape.px_bounds().min;
                shape.draw(|dx, dy, coverage| {
                    let (x, y) = (origin.x as i32 + dx as i32, origin.y as i32 + dy as i32);
                    self.cover(x, y, ink, coverage);
                });
            }
        }
    }

    /// Replaces an area with squares of its average colors.
    fn pixelate(&mut self, area: Rect, side: u32) {
        let Some(visible) = area.intersection(self.clip) else {
            return;
        };
        for y in (area.top..area.bottom).step_by(side as usize) {
            for x in (area.left..area.right).step_by(side as usize) {
                let Some(square) = Rect::at(x, y, side, side).intersection(visible) else {
                    continue;
                };
                let mut sums = [0u64; 3];
                for y in square.top..square.bottom {
                    let start = self.index(square.left, y);
                    for pixel in &self.pixels[start..start + square.width() as usize] {
                        let [b, g, r, _] = pixel.to_le_bytes();
                        for (sum, channel) in sums.iter_mut().zip([b, g, r]) {
                            *sum += u64::from(channel);
                        }
                    }
                }
                let count = u64::from(square.width()) * u64::from(square.height());
                let [b, g, r] = sums.map(|sum| ((sum + count / 2) / count) as u8);
                self.fill(square, u32::from_le_bytes([b, g, r, 0]));
            }
        }
    }

    /// Squares on the corners and sides of an area that can be dragged.
    pub fn grips(&mut self, region: Rect, scale: f32) {
        let t = scale.round().max(1.) as u32;
        let radius = (4. * scale).round() as u32;
        for x in [region.left, region.left + region.width() / 2, region.right] {
            for y in [region.top, region.top + region.height() / 2, region.bottom] {
                if x != region.left && x != region.right && y != region.top && y != region.bottom {
                    continue;
                }
                let grip = Rect::at(
                    x.saturating_sub(radius),
                    y.saturating_sub(radius),
                    radius * 2,
                    radius * 2,
                );
                self.fill(grip, ACCENT);
                self.outline(grip, t, PANEL);
            }
        }
    }

    /// Darkens what a crop leaves out, and frames the rest.
    pub fn crop(&mut self, region: Rect, scale: f32) {
        let bounds = self.bounds;
        for y in bounds.top..bounds.bottom {
            for x in bounds.left..bounds.right {
                if !region.contains(Point { x, y }) {
                    let index = self.index(x, y);
                    self.pixels[index] = dim(self.pixels[index]);
                }
            }
        }
        let t = scale.round().max(1.) as u32;
        let frame = Rect {
            left: region.left.saturating_sub(t),
            top: region.top.saturating_sub(t),
            right: region.right + t,
            bottom: region.bottom + t,
        };
        self.outline(frame, t, ACCENT);
        self.grips(region, scale);
    }

    /// Draws marks in order, then the one still being made. Steps are numbered by that order.
    pub fn marks(&mut self, marks: &[Mark], draft: Option<&Mark>) {
        let mut number = 0;
        for (mark, draft) in marks
            .iter()
            .map(|mark| (mark, false))
            .chain(draft.map(|mark| (mark, true)))
        {
            number += usize::from(mark.tool == Tool::Step);
            self.mark(mark, draft, number);
        }
    }

    fn mark(&mut self, mark: &Mark, draft: bool, number: usize) {
        let start = mark.start;
        let end = mark.end;
        let color = mark.color;
        let scale = mark.scale;
        let xy = |p: Point| (p.x as f32, p.y as f32);
        match mark.tool {
            Tool::Move | Tool::Crop => unreachable!("these tools never draw a mark"),
            Tool::Pen => {
                let mut last = start;
                for &p in &mark.path {
                    self.line(xy(last), xy(p), 3.5 * scale, color);
                    last = p;
                }
                if mark.path.is_empty() {
                    self.line(xy(start), xy(start), 3.5 * scale, color);
                }
            }
            Tool::Line => self.segment(xy(start), xy(end), 3.5 * scale, color),
            Tool::Step => self.step(xy(start), scale, color, number),
            Tool::Ellipse => {
                if let Some(area) = Rect::between(start, end) {
                    self.ellipse(area, (3. * scale).round().max(1.), color);
                }
            }
            Tool::Arrow => {
                let (x, y) = xy(end);
                let dx = start.x as f32 - x;
                let dy = start.y as f32 - y;
                let length = dx.hypot(dy);
                if length < 1. {
                    return;
                }
                let head = (length * 0.45).min(17. * scale);
                let ux = dx / length * head;
                let uy = dy / length * head;
                self.line(xy(start), (x, y), 3.5 * scale, color);
                for side in [-0.55, 0.55] {
                    self.line(
                        (x, y),
                        (x + ux - uy * side, y + uy + ux * side),
                        3.5 * scale,
                        color,
                    );
                }
            }
            Tool::Text => {
                let size = 25. * scale;
                let x = self.text(&mark.text, start.x, start.y, size, color);
                if draft {
                    self.fill(Rect::at(x, start.y, 2, size.ceil() as u32), color);
                }
            }
            Tool::Box | Tool::Highlight | Tool::Redact | Tool::Pixelate => {
                let Some(area) = Rect::between(start, end) else {
                    return;
                };
                match mark.tool {
                    Tool::Redact => self.fill(area, 0),
                    Tool::Pixelate => self.pixelate(area, (12. * scale).round().max(4.) as u32),
                    Tool::Box => self.outline(area, (3. * scale).round() as u32, color),
                    Tool::Highlight => {
                        if let Some(rect) = area.intersection(self.clip) {
                            for y in rect.top..rect.bottom {
                                let start = self.index(rect.left, y);
                                for pixel in &mut self.pixels[start..start + rect.width() as usize]
                                {
                                    *pixel = mix(*pixel, color, 100);
                                }
                            }
                        }
                    }
                    _ => unreachable!(),
                }
            }
        }
    }
}
