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
use Tool::{Arrow, Box, Highlight, Move, Pen, Redact, Text};

const BUTTONS: [Button; 13 + cfg!(windows) as usize] = [
    Button::Tool(Move),
    Button::Tool(Pen),
    Button::Tool(Arrow),
    Button::Tool(Box),
    Button::Tool(Highlight),
    Button::Tool(Text),
    Button::Tool(Redact),
    Color,
    Undo,
    Export(Copy),
    Export(Save),
    Export(Upload),
    #[cfg(windows)]
    Button::CopyText,
    Cancel,
];

const BAR_WIDTH: u32 = 81 + 34 * BUTTONS.len() as u32;

impl Button {
    pub fn label(self) -> &'static str {
        match self {
            Self::Tool(Move) => "Move or resize    V",
            Self::Tool(Pen) => "Pen    P",
            Self::Tool(Arrow) => "Arrow    A",
            Self::Tool(Box) => "Rectangle    R",
            Self::Tool(Highlight) => "Highlight    H",
            Self::Tool(Text) => "Text    T",
            Self::Tool(Redact) => "Redact    B",
            Color => "Next color",
            Undo => "Undo    Ctrl+Z",
            Export(Copy) => "Copy    Ctrl+C",
            Export(Save) => "Save PNG    Ctrl+S",
            Export(Upload) => "Upload to twink.forsale    Ctrl+U",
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
            Self::CopyText => return Some(12),
            Cancel => return Some(11),
            _ => {}
        }
        let index = BUTTONS.iter().position(|b| *b == self)?;
        match index {
            7 => None,
            0..7 => Some(index),
            _ => Some(index - 1),
        }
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
        let scale = scale
            .min(monitor.width() as f32 / (BAR_WIDTH + 21) as f32)
            .min(monitor.height() as f32 / 64.);
        let px = |n: u32| (n as f32 * scale).round() as u32;
        let width = px(BAR_WIDTH);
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
                78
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
    use super::*;
    #[test]
    fn toolbar_stays_inside_the_active_monitor_and_hitboxes_match() {
        for monitor in [Rect::at(640, 120, 640, 320), Rect::at(0, 0, 380, 440)] {
            for region in [
                Rect::at(monitor.left + 1, monitor.bottom - 110, 60, 100),
                monitor,
            ] {
                let bar = Toolbar::new(region, monitor, 1.5, Copy, false);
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
                if region != monitor {
                    assert!(bar.above);
                }
            }
        }
    }
}
