use crate::{
    app::Destination,
    selection::{Point, Rect, Tool},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Tool(Tool),
    Color,
    Undo,
    Export(Destination),
    #[cfg(windows)]
    CopyText,
    Cancel,
}

use Button::{Cancel, Color, Export, Undo};
use Destination::{Copy, Save, Upload};
use Tool::{Arrow, Box, Ellipse, Highlight, Line, Move, Pen, Pixelate, Redact, Step, Text};

const BUTTONS: [Button; 17 + cfg!(windows) as usize] = [
    Button::Tool(Move),
    Button::Tool(Pen),
    Button::Tool(Line),
    Button::Tool(Arrow),
    Button::Tool(Box),
    Button::Tool(Ellipse),
    Button::Tool(Highlight),
    Button::Tool(Text),
    Button::Tool(Step),
    Button::Tool(Redact),
    Button::Tool(Pixelate),
    Color,
    Undo,
    Export(Copy),
    Export(Save),
    Export(Upload),
    #[cfg(windows)]
    Button::CopyText,
    Cancel,
];

impl Button {
    pub fn label(self) -> &'static str {
        match self {
            Self::Tool(Move) => "Move or resize    V",
            Self::Tool(Pen) => "Pen    P",
            Self::Tool(Line) => "Line    L",
            Self::Tool(Arrow) => "Arrow    A",
            Self::Tool(Box) => "Rectangle    R",
            Self::Tool(Ellipse) => "Ellipse    E",
            Self::Tool(Highlight) => "Highlight    H",
            Self::Tool(Text) => "Text    T",
            Self::Tool(Step) => "Numbered step    N",
            Self::Tool(Redact) => "Redact    B",
            Self::Tool(Pixelate) => "Pixelate    M",
            Self::Tool(Tool::Crop) => unreachable!("the selected area is the crop"),
            Color => "Next color",
            Undo => "Undo    Ctrl+Z",
            Export(Copy) => "Copy    Ctrl+C",
            Export(Save) => "Save PNG    Ctrl+S",
            Export(Upload) => "Upload and copy link    Ctrl+U",
            #[cfg(windows)]
            Self::CopyText => "Copy text    Ctrl+T",
            Cancel => "Cancel    Esc",
        }
    }

    // Order in the Lucide icon strip, excluding the live color swatch.
    pub fn icon(self) -> Option<usize> {
        #[cfg(windows)]
        match self {
            // The last icon, so the others keep their place where this button is missing.
            Self::CopyText => return Some(BUTTONS.len() - 2),
            Cancel => return Some(BUTTONS.len() - 3),
            _ => {}
        }
        BUTTONS
            .iter()
            .filter(|button| **button != Color)
            .position(|button| *button == self)
    }
}

/// The width of the button that also shows its name.
fn named_width(destination: Destination) -> u32 {
    match destination {
        Copy | Save => 78,
        Upload => 92,
    }
}

pub struct Toolbar {
    pub bounds: Rect,
    pub buttons: [(Button, Rect); BUTTONS.len()],
    pub scale: f32,
    pub above: bool,
}

impl Toolbar {
    pub fn new(
        region: Rect,
        monitor: Rect,
        scale: f32,
        destination: Destination,
        flip: bool,
    ) -> Self {
        let named = named_width(destination);
        // The buttons, the gaps between groups and the padding.
        let width = 34 * (BUTTONS.len() as u32 - 1) + named + 3 * 9 + 2 * 5;
        let scale = scale
            .min(monitor.width() as f32 / (width + 21) as f32)
            .min(monitor.height() as f32 / 64.);
        let px = |n: u32| (n as f32 * scale).round() as u32;
        let width = px(width);
        let height = px(44);
        let gap = px(12);
        let center = region.left + region.width() / 2;
        let x = center
            .saturating_sub(width / 2)
            .min(monitor.right.saturating_sub(width + px(8)))
            .max(monitor.left + px(8));
        let below_fits = region.bottom + gap + height <= monitor.bottom;
        let above_fits = region.top >= monitor.top + gap + height;
        let above = (!below_fits && above_fits) ^ flip;
        let top = if above {
            region.top.saturating_sub(gap + height)
        } else {
            region.bottom + gap
        };
        let y = top
            .min(monitor.bottom.saturating_sub(height + px(6)))
            .max(monitor.top + px(6));
        let bounds = Rect::at(x, y, width, height);
        let mut offset = 5;
        let buttons = BUTTONS.map(|button| {
            if matches!(button, Color | Export(Copy) | Cancel) {
                offset += 9;
            }
            let w = if button == Export(destination) {
                named
            } else {
                34
            };
            let rect = Rect::at(x + px(offset), y + px(5), px(w), px(34));
            offset += w;
            (button, rect)
        });
        Self {
            bounds,
            buttons,
            scale,
            above,
        }
    }

    pub fn hit(&self, cursor: Point) -> Option<Button> {
        self.buttons
            .iter()
            .find(|(_, rect)| rect.contains(cursor))
            .map(|(button, _)| *button)
    }
}

#[cfg(test)]
mod tests {
    use super::super::raster::Canvas;
    use super::*;
    #[test]
    fn toolbar_stays_inside_the_active_monitor_and_hitboxes_match() {
        for (monitor, scale) in [
            (Rect::at(640, 120, 640, 320), 1.5),
            (Rect::at(0, 0, 380, 440), 1.5),
            (Rect::at(0, 0, 1280, 720), 2.25),
            (Rect::at(0, 0, 1080, 1920), 3.),
        ] {
            for region in [
                Rect::at(monitor.left + 1, monitor.bottom - 110, 60, 100),
                monitor,
            ] {
                let bar = Toolbar::new(region, monitor, scale, Upload, false);
                assert_eq!(bar.bounds.intersection(monitor), Some(bar.bounds));
                for (button, r) in &bar.buttons {
                    assert_eq!(r.intersection(bar.bounds), Some(*r));
                    assert_eq!(
                        bar.hit(Point {
                            x: r.left + 1,
                            y: r.top + 1
                        }),
                        Some(*button)
                    );
                }
                for pair in bar.buttons.windows(2) {
                    // Rounding may leave them sharing a pixel.
                    assert!(pair[0].1.right <= pair[1].1.left + 1);
                }
                if region != monitor {
                    assert!(bar.above);
                }
            }
        }
    }

    #[test]
    fn the_names_of_destinations_fit_their_buttons() {
        let font = ab_glyph::FontRef::try_from_slice(epaint_default_fonts::UBUNTU_LIGHT).unwrap();
        let area = Rect::at(0, 0, 1, 1);
        let canvas = Canvas {
            pixels: &mut [0],
            bounds: area,
            clip: area,
            font: &font,
        };
        for destination in [Copy, Save, Upload] {
            let name = format!("{destination:?}");
            let end = 33 + canvas.measure(&name, 17.5);
            assert!(end <= named_width(destination), "{name} ends at {end}");
        }
    }

    #[test]
    fn every_button_but_the_color_has_its_icon() {
        let strip = image::load_from_memory(include_bytes!("../../assets/tools.png")).unwrap();
        let mut icons: Vec<_> = BUTTONS.into_iter().filter_map(Button::icon).collect();
        icons.sort();
        let tiles = (strip.width() / strip.height()) as usize;
        let used = tiles - cfg!(not(windows)) as usize;
        assert_eq!(icons, (0..used).collect::<Vec<_>>());
        assert_eq!(Color.icon(), None);
    }
}
