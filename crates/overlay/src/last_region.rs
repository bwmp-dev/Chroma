use std::path::PathBuf;

use anyhow::Result;

use crate::selection::{Frame, Rect};

fn path() -> PathBuf {
    protocol::config_path().with_file_name("last-region.json")
}

/// Keeps the area in screen coordinates, as the desktop's origin changes with the monitors.
pub fn save(frame: &Frame, region: Rect) -> Result<()> {
    std::fs::write(path(), serde_json::to_vec(&on_screen(frame, region))?)?;
    Ok(())
}

/// The visible part of the last area, if there is one.
pub fn load(frame: &Frame) -> Option<Rect> {
    let edges = serde_json::from_slice(&std::fs::read(path()).ok()?).ok()?;
    in_frame(frame, edges)
}

fn on_screen(frame: &Frame, region: Rect) -> [i32; 4] {
    let (x, y) = frame.origin;
    [
        x + region.left as i32,
        y + region.top as i32,
        x + region.right as i32,
        y + region.bottom as i32,
    ]
}

fn in_frame(frame: &Frame, edges: [i32; 4]) -> Option<Rect> {
    let desktop = Rect::at(0, 0, frame.width, frame.height);
    Rect::from_screen(frame.origin, edges, desktop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::selection::Point;

    #[test]
    fn an_area_stays_in_place_when_a_monitor_is_added_or_removed() {
        let desktop = |origin, width| Frame {
            origin,
            pointer: Point::default(),
            width,
            height: 1080,
            pixels: Vec::new(),
        };
        let one = desktop((0, 0), 1920);
        let two = desktop((-1920, 0), 3840);
        let edges = on_screen(&one, Rect::at(100, 50, 640, 480));
        assert_eq!(in_frame(&two, edges), Some(Rect::at(2020, 50, 640, 480)));
        let left = on_screen(&two, Rect::at(1900, 50, 40, 40));
        assert_eq!(in_frame(&one, left), Some(Rect::at(0, 50, 20, 40)));
        assert_eq!(in_frame(&one, on_screen(&two, Rect::at(0, 0, 9, 9))), None);
    }
}
