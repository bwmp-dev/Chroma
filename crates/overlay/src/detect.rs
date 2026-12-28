#[cfg(windows)]
mod windows;
#[cfg(target_os = "linux")]
mod x11;

use crate::{
    app::Mode,
    selection::{Frame, Point, Rect},
};
use std::sync::Arc;
use winit::window::Window;

struct Target {
    bounds: Rect,
    active: bool,
    children: Vec<Rect>,
    #[cfg(windows)]
    handle: isize,
    document: Option<Rect>,
}

#[derive(Default)]
struct Choices {
    regions: Vec<Rect>,
    index: usize,
    cycled: bool,
}

impl Choices {
    fn update(
        &mut self,
        point: Point,
        window: &Target,
        advanced: bool,
        extra: &[Rect],
        document: Option<Rect>,
    ) {
        let previous = self.current().filter(|_| self.cycled);
        self.regions.clear();
        self.regions.push(window.bounds);
        // A Chromium renderer can be positioned at the client origin even
        // though the visible document starts below the browser toolbar.
        let document = document.or(window.document).filter(|r| r.contains(point));
        self.regions.extend(document);
        self.regions.extend(
            window
                .children
                .iter()
                .chain(extra)
                .copied()
                .filter(|r| r.contains(point)),
        );
        self.regions.sort_unstable_by_key(|r| {
            (
                u64::from(r.width()) * u64::from(r.height()),
                r.left,
                r.top,
                r.right,
            )
        });
        self.regions.dedup();
        let pinned = previous.and_then(|p| self.regions.iter().position(|r| *r == p));
        self.cycled = pinned.is_some();
        let preferred = if advanced {
            document
        } else {
            Some(window.bounds)
        };
        self.index = pinned
            .or_else(|| preferred.and_then(|p| self.regions.iter().position(|r| *r == p)))
            .unwrap_or(0);
    }

    fn current(&self) -> Option<Rect> {
        self.regions.get(self.index).copied()
    }

    fn cycle(&mut self, larger: bool) {
        let n = self.regions.len();
        if n > 1 {
            self.index = if larger {
                (self.index + 1) % n
            } else {
                (self.index + n - 1) % n
            };
            self.cycled = true;
        }
    }
}

pub struct Detector {
    windows: Vec<Target>,
    advanced: bool,
    hovered: Option<usize>,
    choices: Choices,
    #[cfg(windows)]
    automation: Option<windows::Automation>,
}

impl Detector {
    pub fn new(frame: &Frame, mode: Mode, _window: &Arc<Window>) -> Self {
        let advanced = mode == Mode::Controls;
        #[cfg(windows)]
        let windows = windows::snapshot(frame, advanced);
        #[cfg(target_os = "linux")]
        let windows = x11::snapshot(frame, advanced).unwrap_or_else(|error| {
            eprintln!("Could not read X11 window bounds. {error}");
            Vec::new()
        });
        let mut detector = Self {
            windows,
            advanced,
            hovered: None,
            choices: Choices::default(),
            #[cfg(windows)]
            automation: advanced
                .then(|| windows::Automation::start(Arc::downgrade(_window), frame.origin))
                .flatten(),
        };
        detector.hover(frame.pointer);
        detector
    }

    pub fn active(&self) -> Option<Rect> {
        self.windows.iter().find(|w| w.active).map(|w| w.bounds)
    }

    pub fn preview(&self) -> Option<Rect> {
        self.choices.current()
    }

    pub fn cycle(&mut self, larger: bool) {
        self.choices.cycle(larger);
    }

    pub fn hover(&mut self, point: Point) {
        // Only inspect the frontmost window at the pointer, never a window behind it.
        let index = self.windows.iter().position(|w| w.bounds.contains(point));
        if index != self.hovered {
            self.choices = Choices::default();
            self.hovered = index;
        }
        #[cfg(windows)]
        if let (Some(i), Some(worker)) = (index, &mut self.automation) {
            worker.request(&self.windows[i], point);
        }
        self.refresh(point);
    }

    pub fn refresh(&mut self, point: Point) {
        let Some(index) = self.hovered else { return };
        let target = &self.windows[index];
        #[cfg(windows)]
        let (extra, document) = match &mut self.automation {
            Some(worker) => worker.result(target, point),
            None => (&[][..], None),
        };
        #[cfg(target_os = "linux")]
        let (extra, document) = (&[][..], None);
        self.choices
            .update(point, target, self.advanced, extra, document);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_cycles_unique_regions_and_preserves_explicit_choice() {
        let page = Rect::at(0, 80, 640, 400);
        let button = Rect::at(10, 90, 30, 24);
        let window = Target {
            bounds: Rect::at(0, 0, 640, 480),
            active: true,
            children: vec![page, button, page, Rect::at(400, 100, 120, 20)],
            #[cfg(windows)]
            handle: 0,
            document: Some(page),
        };
        let mut choices = Choices::default();
        let p = Point { x: 12, y: 100 };
        choices.update(p, &window, false, &[], None);
        assert_eq!(choices.current(), Some(window.bounds));
        choices.update(p, &window, true, &[page], Some(page));
        assert_eq!(choices.current(), Some(page));
        choices.cycle(false);
        assert_eq!(choices.current(), Some(button));
        choices.update(Point { x: 13, y: 101 }, &window, true, &[page], Some(page));
        assert_eq!(choices.current(), Some(button));
        choices.cycle(false);
        assert_eq!(choices.current(), Some(window.bounds));
        choices.cycle(true);
        assert_eq!(choices.current(), Some(button));
        choices.update(Point { x: 100, y: 100 }, &window, true, &[], Some(page));
        assert_eq!(choices.current(), Some(page));
    }

    #[test]
    fn accessible_page_replaces_misaligned_browser_renderer() {
        let widget = Rect::at(0, 0, 900, 600);
        let page = Rect::at(4, 75, 900, 600);
        let window = Target {
            bounds: Rect::at(0, 0, 908, 679),
            active: true,
            children: vec![],
            #[cfg(windows)]
            handle: 0,
            document: Some(widget),
        };
        let mut choices = Choices::default();
        let point = Point { x: 150, y: 240 };
        choices.update(point, &window, true, &[], None);
        assert_eq!(choices.current(), Some(widget));
        choices.update(point, &window, true, &[page], Some(page));
        assert_eq!(choices.current(), Some(page));
        choices.cycle(true);
        assert_eq!(choices.current(), Some(window.bounds));
        choices.cycle(true);
        assert_eq!(choices.current(), Some(page));
    }
}
