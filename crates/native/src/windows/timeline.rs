use library::editing::{FILMSTRIP_FRAMES, MIN_TRIM};
use windows_reactor::*;

const HEIGHT: f64 = 56.0;
const HANDLE_WIDTH: f64 = 12.0;
const PLAYHEAD_WIDTH: f64 = 4.0;
/// How far the arrow keys move a handle, in seconds.
const STEP: f64 = 0.1;
/// The same with Shift held.
const BIG_STEP: f64 = 1.0;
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
enum Handle {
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
fn snap(seconds: f64, duration: f64) -> f64 {
    if seconds > duration - END_TOLERANCE {
        duration
    } else {
        (seconds * 10.0).round() / 10.0
    }
}

struct Drag {
    handle: Handle,
    /// How far from the handle's edge it was grabbed, so that alone doesn't move it.
    offset: f64,
}

impl Drag {
    fn new(x: f64, edges: (f64, f64)) -> Self {
        let handle = nearest_handle(x, edges);
        let offset = match handle {
            Handle::Start => x - edges.0,
            Handle::End => x - edges.1,
            Handle::Position => 0.0,
        };
        let offset = if offset.abs() <= GRAB { offset } else { 0.0 };
        Self { handle, offset }
    }

    fn change(&self, x: f64, width: f64, duration: f64) -> TimelineChange {
        let seconds = ((x - self.offset) / width).clamp(0.0, 1.0) * duration;
        match self.handle {
            Handle::Start => TimelineChange::Start(snap(seconds, duration)),
            Handle::End => TimelineChange::End(snap(seconds, duration)),
            Handle::Position => TimelineChange::Position(seconds),
        }
    }
}

#[derive(Clone, PartialEq)]
pub struct TimelineInput {
    pub duration: f64,
    pub range: (f64, f64),
    pub position: f64,
    /// The pictures loaded so far.
    pub frames: Vec<Option<EncodedImage>>,
    pub is_enabled: bool,
    pub on_change: Callback<TimelineChange>,
}

impl TimelineInput {
    /// Where a time is on a strip of this width.
    fn at(&self, seconds: f64, width: f64) -> f64 {
        (seconds / self.duration.max(MIN_TRIM)).clamp(0.0, 1.0) * width
    }
}

pub enum Message {
    Width(f64),
    Pressed(PointerEventInfo),
    Moved(PointerEventInfo),
    Released,
    /// A handle, the start or else the end, got or lost the keyboard focus.
    Focus(bool, bool),
    Key(bool, f64),
    /// Assistive technology set a handle's time.
    Set(bool, f64),
}

/// The clip as a strip of pictures, with handles at the start and end of the chosen part.
pub struct Timeline {
    input: TimelineInput,
    panel: ElementRef<SwapChainPanel>,
    start: ElementRef<Slider>,
    end: ElementRef<Slider>,
    width: f64,
    drag: Option<Drag>,
    /// The handle with the keyboard focus, as in `Message::Focus`.
    focused: Option<bool>,
}

impl Timeline {
    fn drag_to(&self, x: f64) {
        if let Some(drag) = &self.drag
            && self.input.is_enabled
        {
            let change = drag.change(x, self.width, self.input.duration);
            self.input.on_change.call(change);
        }
    }

    fn set(&self, start: bool, seconds: f64) {
        let seconds = snap(seconds, self.input.duration);
        self.input.on_change.call(if start {
            TimelineChange::Start(seconds)
        } else {
            TimelineChange::End(seconds)
        });
    }

    fn handle(&self, start: bool, context: &ViewContext<Self>) -> View {
        let input = &self.input;
        let (from, to) = input.range;
        let (name, element, value, limits, x) = if start {
            let limits = (0.0, (to - MIN_TRIM).max(0.0));
            let x = input.at(from, self.width);
            ("Start in seconds", &self.start, from, limits, x)
        } else {
            let limits = ((from + MIN_TRIM).min(input.duration), input.duration);
            let x = input.at(to, self.width) - HANDLE_WIDTH;
            ("End in seconds", &self.end, to, limits, x)
        };
        let key = context.callback(move |step| Message::Key(start, step));
        let on_key = RoutedCallback::new(move |event: KeyEventInfo| {
            let step = match event.modifiers {
                InputModifiers::NONE => STEP,
                InputModifiers::SHIFT => BIG_STEP,
                _ => return false,
            };
            key.call(match event.key {
                VirtualKey::LEFT | VirtualKey::DOWN => -step,
                VirtualKey::RIGHT | VirtualKey::UP => step,
                _ => return false,
            });
            true
        });
        // A standard slider can't look like this, but behind the drawn handle it still gives the
        // keyboard and assistive technology what they expect.
        let slider = Slider::new()
            .element_ref(element)
            .automation_name(name)
            .minimum(limits.0)
            .maximum(limits.1)
            .step_frequency(STEP)
            .value(value)
            .is_enabled(input.is_enabled)
            .opacity(0.0)
            .is_hit_test_visible(false)
            .on_value_changed(context.callback(move |seconds| Message::Set(start, seconds)));
        let grip = Border::new()
            .width(2.0)
            .height(18.0)
            .corner_radius(1.0)
            .background(ThemeBrush::SolidBackground)
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center);
        let focused = self.focused == Some(start);
        Border::new()
            .width(HANDLE_WIDTH)
            .margin(Thickness::new(x.max(0.0), 0.0, 0.0, 0.0))
            .horizontal_alignment(HorizontalAlignment::Left)
            .corner_radius(4.0)
            .background(ThemeBrush::Accent)
            .border_brush(ThemeBrush::PrimaryText)
            .border_thickness(if focused { 2.0 } else { 0.0 })
            .pointer_cursor(InputSystemCursorShape::SizeWestEast)
            .on_got_focus(context.callback(move |_| Message::Focus(start, true)))
            .on_lost_focus(context.callback(move |_| Message::Focus(start, false)))
            .on_preview_key_down(on_key)
            .content(Grid::new().children((slider, grip)))
            .into()
    }
}

impl Component for Timeline {
    type Input = TimelineInput;
    type Message = Message;

    fn create(input: &TimelineInput, _: &ComponentContext<Self>) -> Self {
        Self {
            input: input.clone(),
            panel: ElementRef::new(),
            start: ElementRef::new(),
            end: ElementRef::new(),
            width: 0.0,
            drag: None,
            focused: None,
        }
    }

    fn input_changed(&mut self, input: &TimelineInput, _: &ComponentContext<Self>) {
        self.input = input.clone();
    }

    fn update(&mut self, message: Message, _: &ComponentContext<Self>) {
        match message {
            Message::Width(width) => self.width = width,
            Message::Pressed(pointer) if pointer.is_left_button_pressed && self.width > 0.0 => {
                let (start, end) = self.input.range;
                let at = |seconds| self.input.at(seconds, self.width);
                let drag = Drag::new(pointer.x, (at(start), at(end)));
                _ = match drag.handle {
                    Handle::Start => self.start.request_focus(),
                    Handle::End => self.end.request_focus(),
                    Handle::Position => false,
                };
                self.drag = Some(drag);
                self.drag_to(pointer.x);
            }
            Message::Pressed(_) => {}
            Message::Moved(pointer) => self.drag_to(pointer.x),
            Message::Released => self.drag = None,
            Message::Focus(start, true) => self.focused = Some(start),
            Message::Focus(start, false) => {
                if self.focused == Some(start) {
                    self.focused = None;
                }
            }
            Message::Key(start, step) => {
                let (from, to) = self.input.range;
                self.set(start, if start { from } else { to } + step);
            }
            Message::Set(start, seconds) => self.set(start, seconds),
        }
    }

    fn view(&self, input: &TimelineInput, context: &mut ViewContext<Self>) -> View {
        let sender = context.sender();
        let panel = self.panel.clone();
        context.use_effect_guard("width", (), move || {
            panel.observe_surface_metrics(move |event| {
                if let SwapChainPanelEvent::Metrics { width, .. } = event {
                    _ = sender.send(Message::Width(width));
                }
            })
        });
        let start = self.start.clone();
        context.use_effect("focus", (), move || {
            _ = start.request_focus();
            None
        });

        let width = self.width;
        let (from, to) = input.range;
        let (left, right) = (input.at(from, width), input.at(to, width));
        let pictures = (0..FILMSTRIP_FRAMES).map(|i| {
            let picture = input.frames.get(i).cloned().flatten();
            Grid::new()
                .grid_column(i as i32)
                .keyed_children(picture.map(|image| {
                    let picture = Image::new()
                        .source_data(image)
                        .stretch(Stretch::UniformToFill)
                        .horizontal_alignment(HorizontalAlignment::Center);
                    keyed("picture", picture)
                }))
                .into()
        });
        let pictures = Grid::new()
            .columns([GridLength::STAR; FILMSTRIP_FRAMES])
            .is_hit_test_visible(false)
            .children(pictures.collect::<Vec<View>>());
        let shade = |width: f64, side| {
            Border::new()
                .width(width.max(0.0))
                .horizontal_alignment(side)
                .background(Color::rgb(0, 0, 0))
                .opacity(0.65)
                .is_hit_test_visible(false)
        };
        let chosen = Border::new()
            .width((right - left).max(0.0))
            .margin(Thickness::new(left, 0.0, 0.0, 0.0))
            .horizontal_alignment(HorizontalAlignment::Left)
            .border_brush(ThemeBrush::Accent)
            .border_thickness(2.0)
            .corner_radius(4.0)
            .is_hit_test_visible(false);
        let at = input.at(input.position, width) - PLAYHEAD_WIDTH / 2.0;
        let playhead = Border::new()
            .width(PLAYHEAD_WIDTH)
            .margin(Thickness::new(
                at.clamp(0.0, (width - PLAYHEAD_WIDTH).max(0.0)),
                0.0,
                0.0,
                0.0,
            ))
            .horizontal_alignment(HorizontalAlignment::Left)
            .background(Color::rgb(255, 255, 255))
            .border_brush(Color::rgb(0, 0, 0))
            .border_thickness(1.0)
            .is_hit_test_visible(false);
        Border::new()
            .height(HEIGHT)
            .background(ThemeBrush::CardBackground)
            .capture_pointer_on_press(true)
            .on_pointer_pressed(context.callback(Message::Pressed))
            .on_pointer_moved(context.callback(Message::Moved))
            .on_pointer_released(context.callback(|_| Message::Released))
            .on_pointer_capture_lost(context.callback(|()| Message::Released))
            .on_pointer_canceled(context.callback(|()| Message::Released))
            .content(
                Grid::new().children((
                    // Only this kind of element reports its size.
                    SwapChainPanel::new()
                        .element_ref(&self.panel)
                        .is_hit_test_visible(false),
                    pictures,
                    shade(left, HorizontalAlignment::Left),
                    shade(width - right, HorizontalAlignment::Right),
                    chosen,
                    self.handle(true, context),
                    self.handle(false, context),
                    playhead,
                )),
            )
            .into()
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
