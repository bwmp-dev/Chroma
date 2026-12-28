use crate::selection::{Mark, Point, Rect, Tool};
use ab_glyph::{Font, FontRef, ScaleFont, point};

pub struct Canvas<'a> {
    pub pixels: &'a mut [u32],
    pub bounds: Rect,
    pub clip: Rect,
    pub font: &'a FontRef<'static>,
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

    pub fn mark(&mut self, mark: &Mark, draft: bool) {
        let start = mark.start;
        let end = mark.end;
        let color = mark.color;
        let scale = mark.scale;
        let xy = |p: Point| (p.x as f32, p.y as f32);
        match mark.tool {
            Tool::Move => unreachable!("moving a selection never draws a mark"),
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
            Tool::Box | Tool::Highlight | Tool::Redact => {
                let Some(area) = Rect::between(start, end) else {
                    return;
                };
                match mark.tool {
                    Tool::Redact => self.fill(area, 0),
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
