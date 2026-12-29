/// How far the arrow keys move a handle, in seconds.
pub const STEP: f64 = 0.1;
/// The same with Shift held.
pub const BIG_STEP: f64 = 1.0;

/// An end this close to the clip's is meant to be the clip's, which is rarely a full tenth.
pub const END_TOLERANCE: f64 = 0.05;

/// How close to a handle a press grabs it.
const GRAB: f64 = 14.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TimelineChange {
    Start(f64),
    End(f64),
    Position(f64),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Handle {
    Start,
    End,
    Position,
}

/// The handle that a press takes hold of, given where the start and end are.
fn nearest_handle(x: f64, (start, end): (f64, f64)) -> Handle {
    if x < start + GRAB && x < (start + end) / 2.0 {
        Handle::Start
    } else if x > end - GRAB {
        Handle::End
    } else {
        Handle::Position
    }
}

/// Rounds to tenths, as times are shown.
pub fn snap(seconds: f64, duration: f64) -> f64 {
    if seconds > duration - END_TOLERANCE {
        duration
    } else {
        (seconds * 10.0).round() / 10.0
    }
}

pub struct Drag {
    pub handle: Handle,
    /// How far from the handle's edge it was grabbed, so that alone doesn't move it.
    offset: f64,
}

impl Drag {
    pub fn new(x: f64, edges: (f64, f64)) -> Self {
        let handle = nearest_handle(x, edges);
        let offset = match handle {
            Handle::Start => x - edges.0,
            Handle::End => x - edges.1,
            Handle::Position => 0.0,
        };
        let offset = if offset.abs() <= GRAB { offset } else { 0.0 };
        Self { handle, offset }
    }

    pub fn change(&self, x: f64, width: f64, duration: f64) -> TimelineChange {
        let seconds = ((x - self.offset) / width).clamp(0.0, 1.0) * duration;
        match self.handle {
            Handle::Start => TimelineChange::Start(snap(seconds, duration)),
            Handle::End => TimelineChange::End(snap(seconds, duration)),
            Handle::Position => TimelineChange::Position(seconds),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_press_grabs_the_handle_near_it() {
        let edges = (200.0, 600.0);
        for (x, handle) in [
            (0.0, Handle::Start),
            (195.0, Handle::Start),
            (210.0, Handle::Start),
            (220.0, Handle::Position),
            (580.0, Handle::Position),
            (590.0, Handle::End),
            (800.0, Handle::End),
        ] {
            assert_eq!(nearest_handle(x, edges), handle, "{x}");
        }
    }

    #[test]
    fn handles_that_touch_can_both_be_grabbed() {
        let edges = (300.0, 304.0);
        assert_eq!(nearest_handle(301.0, edges), Handle::Start);
        assert_eq!(nearest_handle(303.0, edges), Handle::End);
    }

    #[test]
    fn grabbing_a_handle_off_its_center_does_not_move_it() {
        let drag = Drag::new(210.0, (200.0, 600.0));
        assert_eq!(drag.change(210.0, 800.0, 80.0), TimelineChange::Start(20.0));
        assert_eq!(drag.change(260.0, 800.0, 80.0), TimelineChange::Start(25.0));
        let drag = Drag::new(700.0, (200.0, 600.0));
        assert_eq!(drag.change(700.0, 800.0, 80.0), TimelineChange::End(70.0));
    }

    #[test]
    fn dragging_past_the_strip_stays_in_the_clip() {
        let drag = Drag::new(400.0, (200.0, 600.0));
        let position = TimelineChange::Position;
        assert_eq!(drag.change(-50.0, 800.0, 80.0), position(0.0));
        assert_eq!(drag.change(900.0, 800.0, 80.0), position(80.0));
    }

    #[test]
    fn edges_land_on_tenths_or_the_end_of_the_clip() {
        assert_eq!(snap(3.12, 10.03), 3.1);
        assert_eq!(snap(10.0, 10.03), 10.03);
        assert_eq!(snap(12.0, 10.03), 10.03);
    }
}
