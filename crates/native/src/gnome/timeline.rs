use adw::prelude::*;
use adw::subclass::prelude::ObjectSubclassIsExt;
use gtk::glib::{self, Propagation, clone};
use gtk::{accessible, gdk};
use library::clips;
use library::editing::MIN_TRIM;

use crate::shared::timeline::{BIG_STEP, Drag, Handle, STEP, TimelineChange, snap};

pub const STYLE: &str = "
.trim-range { border: 2px solid @accent_bg_color; border-radius: 6px; }
.trim-handle {
  border-radius: 6px;
  background: linear-gradient(@accent_fg_color, @accent_fg_color) center / 2px 18px no-repeat
    @accent_bg_color;
}
.trim-handle:focus { outline: 2px solid @window_fg_color; outline-offset: -1px; }
.trim-playhead { background: white; border: 1px solid black; }
";

mod imp {
    use std::cell::{OnceCell, RefCell};

    use adw::prelude::*;
    use adw::subclass::prelude::*;
    use gtk::{gdk, glib, graphene, gsk};
    use library::editing::{FILMSTRIP_FRAMES, MIN_TRIM};

    use super::{Drag, TimelineChange};

    const HEIGHT: i32 = 56;
    const HANDLE_WIDTH: i32 = 12;
    const PLAYHEAD_WIDTH: i32 = 4;

    #[derive(Clone, Default, PartialEq)]
    pub struct State {
        pub duration: f64,
        pub range: (f64, f64),
        pub position: f64,
        /// The pictures loaded so far.
        pub frames: Vec<Option<gdk::Texture>>,
    }

    pub struct Timeline {
        pub state: RefCell<State>,
        pub drag: RefCell<Option<Drag>>,
        pub on_change: OnceCell<Box<dyn Fn(TimelineChange)>>,
        pub range: gtk::Box,
        /// The start and the end.
        pub handles: [gtk::Box; 2],
        pub playhead: gtk::Box,
    }

    impl Default for Timeline {
        fn default() -> Self {
            let mark = |class: &str| {
                gtk::Box::builder()
                    .css_classes([class])
                    .can_target(false)
                    .build()
            };
            let handle = || {
                let handle = gtk::Box::builder()
                    .css_classes(["trim-handle"])
                    .focusable(true)
                    .accessible_role(gtk::AccessibleRole::Slider)
                    .build();
                handle.set_cursor_from_name(Some("ew-resize"));
                handle
            };
            Self {
                state: RefCell::default(),
                drag: RefCell::default(),
                on_change: OnceCell::new(),
                range: mark("trim-range"),
                handles: [handle(), handle()],
                playhead: mark("trim-playhead"),
            }
        }
    }

    impl Timeline {
        fn children(&self) -> [&gtk::Box; 4] {
            let [start, end] = &self.handles;
            [&self.range, start, end, &self.playhead]
        }

        /// Where a time is.
        pub fn at(&self, seconds: f64) -> f64 {
            let duration = self.state.borrow().duration.max(MIN_TRIM);
            (seconds / duration).clamp(0.0, 1.0) * f64::from(self.obj().width())
        }

        pub fn edges(&self) -> (f64, f64) {
            let (start, end) = self.state.borrow().range;
            (self.at(start), self.at(end))
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Timeline {
        const NAME: &'static str = "ChromaTimeline";
        type Type = super::Timeline;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for Timeline {
        fn constructed(&self) {
            self.parent_constructed();
            for child in self.children() {
                child.set_parent(&*self.obj());
            }
        }

        fn dispose(&self) {
            for child in self.children() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for Timeline {
        fn measure(&self, orientation: gtk::Orientation, _: i32) -> (i32, i32, i32, i32) {
            let size = match orientation {
                gtk::Orientation::Horizontal => 4 * HANDLE_WIDTH,
                _ => HEIGHT,
            };
            (size, size, -1, -1)
        }

        fn size_allocate(&self, width: i32, height: i32, _: i32) {
            let (start, end) = self.edges();
            let position = self.at(self.state.borrow().position);
            let (start, end, position) = (start as i32, end as i32, position as i32);
            let playhead = position - PLAYHEAD_WIDTH / 2;
            let places = [
                (start, end - start),
                (start, HANDLE_WIDTH),
                (end - HANDLE_WIDTH, HANDLE_WIDTH),
                (
                    playhead.clamp(0, (width - PLAYHEAD_WIDTH).max(0)),
                    PLAYHEAD_WIDTH,
                ),
            ];
            for (child, (x, width)) in self.children().into_iter().zip(places) {
                // A widget has to be measured before it is given a size.
                let (least, ..) = child.measure(gtk::Orientation::Horizontal, -1);
                let place = graphene::Point::new(x.max(0) as f32, 0.0);
                let place = gsk::Transform::new().translate(&place);
                child.allocate(width.max(least), height, -1, Some(place));
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            let (width, height) = (obj.width() as f32, obj.height() as f32);
            let all = graphene::Rect::new(0.0, 0.0, width, height);
            snapshot.push_rounded_clip(&gsk::RoundedRect::from_rect(all, 6.0));
            snapshot.append_color(&gdk::RGBA::new(0.5, 0.5, 0.5, 0.2), &all);
            let cell_width = width / FILMSTRIP_FRAMES as f32;
            let state = self.state.borrow();
            for (index, frame) in state.frames.iter().enumerate() {
                let Some(frame) = frame else {
                    continue;
                };
                let (frame_width, frame_height) = (frame.width() as f32, frame.height() as f32);
                let scale = (cell_width / frame_width).max(height / frame_height);
                let (frame_width, frame_height) = (frame_width * scale, frame_height * scale);
                let left = index as f32 * cell_width;
                snapshot.push_clip(&graphene::Rect::new(left, 0.0, cell_width, height));
                snapshot.append_texture(
                    frame,
                    &graphene::Rect::new(
                        left + (cell_width - frame_width) / 2.0,
                        (height - frame_height) / 2.0,
                        frame_width,
                        frame_height,
                    ),
                );
                snapshot.pop();
            }
            drop(state);
            let (start, end) = self.edges();
            let (start, end) = (start as f32, end as f32);
            for shade in [
                graphene::Rect::new(0.0, 0.0, start, height),
                graphene::Rect::new(end, 0.0, width - end, height),
            ] {
                snapshot.append_color(&gdk::RGBA::new(0.0, 0.0, 0.0, 0.65), &shade);
            }
            snapshot.pop();
            for child in self.children() {
                obj.snapshot_child(child, snapshot);
            }
        }
    }
}

pub use imp::State;

glib::wrapper! {
    /// The clip as a strip of pictures, with handles at the start and end of the chosen part.
    pub struct Timeline(ObjectSubclass<imp::Timeline>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Timeline {
    pub fn new(on_change: impl Fn(TimelineChange) + 'static) -> Self {
        let this: Self = glib::Object::builder()
            .property("hexpand", true)
            .property("overflow", gtk::Overflow::Hidden)
            .build();
        _ = this.imp().on_change.set(Box::new(on_change));
        this.connect();
        this
    }

    fn connect(&self) {
        let drag = gtk::GestureDrag::new();
        drag.connect_drag_begin(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, x, _| {
                let drag = Drag::new(x, this.imp().edges());
                let [start, end] = &this.imp().handles;
                match drag.handle {
                    Handle::Start => _ = start.grab_focus(),
                    Handle::End => _ = end.grab_focus(),
                    Handle::Position => {}
                }
                this.imp().drag.replace(Some(drag));
                this.drag_to(x);
            }
        ));
        drag.connect_drag_update(clone!(
            #[weak(rename_to = this)]
            self,
            move |drag, offset, _| {
                if let Some((x, _)) = drag.start_point() {
                    this.drag_to(x + offset);
                }
            }
        ));
        drag.connect_end(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, _| _ = this.imp().drag.take()
        ));
        self.add_controller(drag);

        for (handle, start) in self.imp().handles.iter().zip([true, false]) {
            let label = if start { "Start" } else { "End" };
            handle.update_property(&[accessible::Property::Label(label)]);
            let keys = gtk::EventControllerKey::new();
            keys.connect_key_pressed(clone!(
                #[weak(rename_to = this)]
                self,
                #[upgrade_or]
                Propagation::Proceed,
                move |_, key, _, held| match step(key, held) {
                    Some(step) => {
                        this.move_handle(start, step);
                        Propagation::Stop
                    }
                    None => Propagation::Proceed,
                }
            ));
            handle.add_controller(keys);
        }
    }

    pub fn start_handle(&self) -> gtk::Widget {
        self.imp().handles[0].clone().upcast()
    }

    pub fn show(&self, state: State) {
        let imp = self.imp();
        if *imp.state.borrow() == state {
            return;
        }
        let (start, end) = state.range;
        let limits = [
            (start, 0.0, (end - MIN_TRIM).max(0.0)),
            (end, (start + MIN_TRIM).min(state.duration), state.duration),
        ];
        for (handle, (value, from, to)) in imp.handles.iter().zip(limits) {
            handle.update_property(&[
                accessible::Property::ValueMin(from),
                accessible::Property::ValueMax(to),
                accessible::Property::ValueNow(value),
                accessible::Property::ValueText(&clips::format_time(value)),
            ]);
        }
        imp.state.replace(state);
        self.queue_allocate();
        self.queue_draw();
    }

    fn change(&self, change: TimelineChange) {
        if let Some(on_change) = self.imp().on_change.get() {
            on_change(change);
        }
    }

    fn drag_to(&self, x: f64) {
        let duration = self.imp().state.borrow().duration;
        let drag = self.imp().drag.borrow();
        let change = drag
            .as_ref()
            .map(|drag| drag.change(x, f64::from(self.width()), duration));
        drop(drag);
        if let Some(change) = change {
            self.change(change);
        }
    }

    fn move_handle(&self, start: bool, step: f64) {
        let state = self.imp().state.borrow();
        let ((from, to), duration) = (state.range, state.duration);
        drop(state);
        let seconds = snap(if start { from } else { to } + step, duration);
        self.change(if start {
            TimelineChange::Start(seconds)
        } else {
            TimelineChange::End(seconds)
        });
    }
}

/// How far a key moves a handle, in seconds.
fn step(key: gdk::Key, held: gdk::ModifierType) -> Option<f64> {
    let step = match held & gtk::accelerator_get_default_mod_mask() {
        gdk::ModifierType::SHIFT_MASK => BIG_STEP,
        held if held.is_empty() => STEP,
        _ => return None,
    };
    match key {
        gdk::Key::Left | gdk::Key::KP_Left | gdk::Key::Down | gdk::Key::KP_Down => Some(-step),
        gdk::Key::Right | gdk::Key::KP_Right | gdk::Key::Up | gdk::Key::KP_Up => Some(step),
        _ => None,
    }
}
