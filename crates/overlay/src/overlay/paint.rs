use super::{
    raster::{ACCENT, Canvas, PANEL, dim},
    toolbar::{Button, Toolbar},
};
use crate::{
    app::Destination,
    selection::{COLORS, Frame, Point, Rect, Selection, Tool},
};
use ab_glyph::FontRef;
use image::{GrayImage, RgbaImage};

const INK: u32 = 0xeef4f2;

pub fn output(
    frame: &Frame,
    selection: &Selection,
    region: Rect,
    font: &FontRef<'static>,
) -> RgbaImage {
    let mut pixels = Vec::with_capacity(region.width() as usize * region.height() as usize);
    for y in region.top..region.bottom {
        let start = (y * frame.width + region.left) as usize;
        pixels.extend_from_slice(&frame.pixels[start..start + region.width() as usize]);
    }
    let mut canvas = Canvas {
        pixels: &mut pixels,
        bounds: region,
        clip: region,
        font,
    };
    canvas.marks(&selection.marks, None);
    let mut image = RgbaImage::new(region.width(), region.height());
    for (dst, src) in image.pixels_mut().zip(pixels) {
        let [b, g, r, _] = src.to_le_bytes();
        dst.0 = [r, g, b, 255];
    }
    image
}

pub fn background(pixels: &mut [u32], frame: &Frame, region: Option<Rect>) {
    for (dst, src) in pixels.iter_mut().zip(&frame.pixels) {
        *dst = dim(*src);
    }
    let Some(region) = region else {
        return;
    };
    for y in region.top..region.bottom {
        let start = (y * frame.width + region.left) as usize;
        let range = start..start + region.width() as usize;
        for (dst, src) in pixels[range.clone()].iter_mut().zip(&frame.pixels[range]) {
            *dst = src & 0xffffff;
        }
    }
}

pub fn paint(
    canvas: &mut Canvas<'_>,
    selection: &Selection,
    region: Rect,
    monitor: Rect,
    scale: f32,
    bar: Option<&Toolbar>,
    controls: (&GrayImage, Destination),
) {
    canvas.clip = region;
    canvas.marks(&selection.marks, selection.draft());
    canvas.clip = canvas.bounds;
    let t = scale.round().max(1.) as u32;
    let left = region.left.saturating_sub(t);
    let top = region.top.saturating_sub(t);
    let outer = Rect {
        left,
        top,
        right: region.right + t,
        bottom: region.bottom + t,
    };
    // Around a whole monitor, the outline would be off its screen.
    let outline = if region == monitor { region } else { outer };
    canvas.outline(outline, t, ACCENT);

    if selection.tool == Tool::Move && bar.is_some() {
        canvas.grips(region, scale);
    }
    if selection.draft().is_none() && (selection.tool == Tool::Move || bar.is_none()) {
        let label = format!("{} × {}", region.width(), region.height());
        let h = (32. * scale) as u32;
        let y = if region.top >= monitor.top + h && !bar.is_some_and(|b| b.above) {
            region.top - h
        } else {
            region.bottom + (9. * scale) as u32
        };
        let center = region.left + canvas.measure(&label, 15. * scale) / 2 + (10. * scale) as u32;
        if y + (24. * scale) as u32 <= monitor.bottom
            && !bar.is_some_and(|b| y >= b.bounds.top.saturating_sub(h) && y < b.bounds.bottom)
        {
            label_box(canvas, &label, center, y, scale, monitor);
        }
    }
    if let Some(bar) = bar {
        draw_toolbar(canvas, bar, selection, controls.0, controls.1, monitor);
    }
}

/// The pixels around the pointer enlarged, with its position on screen.
pub fn magnifier(canvas: &mut Canvas<'_>, frame: &Frame, cursor: Point, monitor: Rect, scale: f32) {
    const AROUND: i32 = 7;
    let zoom = (8. * scale).round().max(1.) as u32;
    let side = (2 * AROUND as u32 + 1) * zoom;
    let gap = (20. * scale) as u32;
    let t = scale.round().max(1.) as u32;
    let label = (28. * scale) as u32;
    if side + 2 * gap > monitor.width() || side + label + 2 * gap > monitor.height() {
        return;
    }
    // Beside the pointer, on the side that has room.
    let place = |at: u32, size: u32, end: u32| {
        if at + gap + size <= end {
            at + gap
        } else {
            at.saturating_sub(gap + size)
        }
    };
    let left = place(cursor.x, side, monitor.right).max(monitor.left);
    let top = place(cursor.y, side + label, monitor.bottom).max(monitor.top);
    // The pointer reaches one past the last pixel, so an area can include it.
    let x = cursor.x.min(frame.width - 1);
    let y = cursor.y.min(frame.height - 1);
    for (row, dy) in (0..).zip(-AROUND..=AROUND) {
        for (column, dx) in (0..).zip(-AROUND..=AROUND) {
            let source = x.checked_add_signed(dx).zip(y.checked_add_signed(dy));
            let color = source
                .filter(|(x, y)| *x < frame.width && *y < frame.height)
                .map_or(PANEL, |(x, y)| {
                    frame.pixels[(y * frame.width + x) as usize] & 0xffffff
                });
            canvas.fill(
                Rect::at(left + column * zoom, top + row * zoom, zoom, zoom),
                color,
            );
        }
    }
    let center = AROUND as u32 * zoom;
    let pixel = Rect::at(left + center, top + center, zoom, zoom);
    let around = Rect::at(
        pixel.left.saturating_sub(t),
        pixel.top.saturating_sub(t),
        zoom + 2 * t,
        zoom + 2 * t,
    );
    canvas.outline(around, t, PANEL);
    canvas.outline(pixel, t, INK);
    canvas.outline(Rect::at(left, top, side, side), t, ACCENT);
    let position = format!(
        "{}, {}",
        frame.origin.0 + x as i32,
        frame.origin.1 + y as i32
    );
    let below = top + side + (4. * scale) as u32;
    label_box(canvas, &position, left + side / 2, below, scale, monitor);
}

pub fn hint(canvas: &mut Canvas<'_>, monitor: Rect, scale: f32, last_region: bool) {
    let last = if last_region {
        "L  Last region     |     "
    } else {
        ""
    };
    let text =
        format!("Drag to select an area     |     F  Full screen     |     {last}Esc  Cancel");
    let text = text.as_str();
    let size = 15. * scale;
    let width = canvas.measure(text, size) + (26. * scale) as u32;
    let height = (42. * scale) as u32;
    if width > monitor.width() || height > monitor.height() {
        return;
    }
    let x = monitor.left + (monitor.width() - width) / 2;
    let y = monitor
        .bottom
        .saturating_sub(height + (38. * scale) as u32)
        .max(monitor.top);
    canvas.round(Rect::at(x, y, width, height), (9. * scale) as u32, PANEL);
    canvas.text(
        text,
        x + (13. * scale) as u32,
        y + (height - size as u32) / 2,
        size,
        INK,
    );
}

fn label_box(
    canvas: &mut Canvas<'_>,
    text: &str,
    center: u32,
    top: u32,
    scale: f32,
    monitor: Rect,
) {
    let size = 15. * scale;
    let pad = (9. * scale) as u32;
    let width = canvas.measure(text, size) + 2 * pad;
    let height = (24. * scale) as u32;
    let x = center
        .saturating_sub(width / 2)
        .min(monitor.right.saturating_sub(width + 4))
        .max(monitor.left + 4);
    let y = top
        .min(monitor.bottom.saturating_sub(height))
        .max(monitor.top);
    canvas.round(Rect::at(x, y, width, height), (5. * scale) as u32, PANEL);
    canvas.text(
        text,
        x + pad,
        y + (height.saturating_sub(size as u32)) / 2,
        size,
        INK,
    );
}

fn draw_toolbar(
    canvas: &mut Canvas<'_>,
    bar: &Toolbar,
    s: &Selection,
    icons: &GrayImage,
    destination: Destination,
    monitor: Rect,
) {
    let scale = bar.scale;
    let px = |v: f32| (v * scale).round() as u32;
    let r = bar.bounds;
    canvas.round(
        Rect::at(
            r.left.saturating_sub(1),
            r.top.saturating_sub(1),
            r.width() + 2,
            r.height() + 2,
        ),
        px(10.),
        0x4c5658,
    );
    canvas.round(r, px(9.), PANEL);
    let mut hover = None;
    for &(button, cell) in &bar.buttons {
        if matches!(
            button,
            Button::Color | Button::Export(Destination::Copy) | Button::Cancel
        ) {
            canvas.fill(
                Rect::at(
                    cell.left.saturating_sub(px(5.)),
                    cell.top + px(6.),
                    1,
                    px(22.),
                ),
                0x424b4d,
            );
        }
        let primary = button == Button::Export(destination);
        let active = button == Button::Tool(s.tool);
        let over = cell.contains(s.cursor);
        if over {
            hover = Some((button, cell));
        }
        let bg = if primary {
            if over { 0x98ffde } else { ACCENT }
        } else if active {
            0x214b43
        } else if over {
            0x354143
        } else {
            PANEL
        };
        let color = if primary {
            0x102e28
        } else if active {
            ACCENT
        } else if button == Button::Cancel && over {
            0xff737c
        } else {
            INK
        };
        canvas.round(cell, px(6.), bg);
        let x = cell.left + px(if primary { 9. } else { 8. });
        let y = cell.top + px(8.);
        let side = px(18.);
        if let Some(index) = button.icon() {
            let tile = icons.height();
            for dy in 0..side {
                for dx in 0..side {
                    let mut alpha = 0;
                    for oy in [1, 3, 5] {
                        for ox in [1, 3, 5] {
                            let sx = (6 * dx + ox) * tile / (6 * side);
                            let sy = (6 * dy + oy) * tile / (6 * side);
                            alpha += icons.get_pixel(index as u32 * tile + sx, sy)[0] as u32;
                        }
                    }
                    canvas.dot((x + dx) as i32, (y + dy) as i32, color, alpha / 9);
                }
            }
        } else {
            canvas.round(Rect::at(x, y, side, side), side / 2, INK);
            let d = px(2.);
            canvas.round(
                Rect::at(
                    x + d,
                    y + d,
                    side.saturating_sub(2 * d),
                    side.saturating_sub(2 * d),
                ),
                side / 2,
                COLORS[s.color],
            );
        }
        if primary {
            let label = match destination {
                Destination::Copy => "Copy",
                Destination::Save => "Save",
                Destination::Upload => "Upload",
            };
            canvas.text(
                label,
                cell.left + px(33.),
                cell.top + px(8.),
                17.5 * scale,
                color,
            );
        }
    }
    if let Some((button, cell)) = hover {
        let top = if r.bottom + px(32.) <= monitor.bottom {
            r.bottom + px(6.)
        } else {
            r.top.saturating_sub(px(30.))
        };
        label_box(
            canvas,
            button.label(),
            cell.left + cell.width() / 2,
            top,
            scale,
            monitor,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame() -> Frame {
        Frame {
            origin: (-40, -10),
            pointer: Point::default(),
            width: 120,
            height: 100,
            pixels: vec![0xff123456; 120 * 100],
        }
    }

    #[test]
    fn only_the_selection_returns_to_original_brightness() {
        let mut frame = frame();
        frame.pixels[41] = 0xaaff0123;
        let mut pixels = vec![0; frame.pixels.len()];
        background(&mut pixels, &frame, None);
        assert_eq!(pixels[0], 0x0a1d2f);
        assert_ne!(pixels[41], 0xff0123);
        let dimmed = pixels.clone();
        background(&mut pixels, &frame, Some(Rect::at(41, 0, 2, 1)));
        assert_eq!(&pixels[41..43], &[0xff0123, 0x123456]);
        assert_eq!(&pixels[..41], &dimmed[..41]);
        assert_eq!(&pixels[43..], &dimmed[43..]);
        background(&mut pixels, &frame, None);
        assert_eq!(pixels, dimmed);
    }

    #[test]
    fn pixelated_areas_lose_detail_and_the_rest_stays() {
        let mut frame = frame();
        for (index, pixel) in frame.pixels.iter_mut().enumerate() {
            *pixel = if index % 2 == 0 { 0xffffff } else { 0 };
        }
        let font = FontRef::try_from_slice(epaint_default_fonts::UBUNTU_LIGHT).unwrap();
        let mut s = Selection::default();
        s.region = Some(Rect::at(10, 10, 80, 70));
        s.tool = Tool::Pixelate;
        s.cursor = Point { x: 20, y: 20 };
        s.press(1., None);
        s.motion(Point { x: 50, y: 45 }, 120, 100);
        s.release(false);
        let image = output(&frame, &s, s.region.unwrap(), &font);
        for (x, y, pixel) in image.enumerate_pixels() {
            let covered = (10..40).contains(&x) && (10..35).contains(&y);
            assert_eq!(pixel.0 == [128, 128, 128, 255], covered, "{x}, {y}");
        }
    }

    #[test]
    fn the_magnifier_centers_the_pixel_under_the_pointer_and_stays_on_the_monitor() {
        let (width, height) = (400, 300);
        let mut frame = Frame {
            origin: (-400, 0),
            pointer: Point::default(),
            width,
            height,
            pixels: vec![0x123456; (width * height) as usize],
        };
        let font = FontRef::try_from_slice(epaint_default_fonts::UBUNTU_LIGHT).unwrap();
        let monitor = Rect::at(0, 0, width, height);
        for (x, y) in [(0, 0), (200, 150), (width, height), (width, 0)] {
            let at = Point { x, y };
            let (px, py) = (x.min(width - 1), y.min(height - 1));
            let index = (py * width + px) as usize;
            frame.pixels[index] = 0xff0000;
            let mut pixels = vec![0; frame.pixels.len()];
            let mut canvas = Canvas {
                pixels: &mut pixels,
                bounds: monitor,
                clip: monitor,
                font: &font,
            };
            magnifier(&mut canvas, &frame, at, monitor, 1.);
            frame.pixels[index] = 0x123456;
            // One enlarged pixel without its outline.
            assert_eq!(pixels.iter().filter(|p| **p == 0xff0000).count(), 36);
            assert_eq!(pixels.iter().filter(|p| **p == ACCENT).count(), 4 * 119);
            assert_eq!(pixels[index], 0, "it leaves the pointer free");
        }
    }

    #[test]
    fn every_tool_produces_matching_preview_and_export_without_controls() {
        let frame = frame();
        let font = FontRef::try_from_slice(epaint_default_fonts::UBUNTU_LIGHT).unwrap();
        let region = Rect::at(10, 10, 80, 70);
        for tool in [
            Tool::Pen,
            Tool::Line,
            Tool::Box,
            Tool::Ellipse,
            Tool::Arrow,
            Tool::Step,
            Tool::Text,
            Tool::Highlight,
            Tool::Redact,
        ] {
            let mut s = Selection::default();
            s.region = Some(region);
            s.tool = tool;
            s.cursor = Point { x: 14, y: 18 };
            s.press(1., None);
            s.motion(Point { x: 70, y: 60 }, 120, 100);
            s.release(false);
            if let Some(text) = &mut s.typing {
                text.text = "Test".into();
            }
            s.commit_text();
            let mut preview = frame.pixels.clone();
            let mut canvas = Canvas {
                pixels: &mut preview,
                bounds: Rect::at(0, 0, 120, 100),
                clip: region,
                font: &font,
            };
            canvas.marks(&s.marks, None);
            let image = output(&frame, &s, region, &font);
            assert_eq!(image.dimensions(), (80, 70));
            assert!(
                image.pixels().any(|p| p.0 != [0x12, 0x34, 0x56, 255]),
                "{tool:?}"
            );
            if tool == Tool::Redact {
                assert_eq!(image.get_pixel(5, 9).0, [0, 0, 0, 255]);
                assert_eq!(image.get_pixel(60, 50).0, [0x12, 0x34, 0x56, 255]);
            }
            for (x, y, p) in image.enumerate_pixels() {
                let source = preview[((y + 10) * 120 + x + 10) as usize];
                let [b, g, r, _] = source.to_le_bytes();
                assert_eq!(p.0, [r, g, b, 255]);
            }
        }
    }
}
