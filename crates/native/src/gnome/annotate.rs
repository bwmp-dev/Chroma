use std::cell::{Cell, RefCell};
use std::fmt::Write;
use std::rc::Rc;

use adw::prelude::*;
use chroma_overlay::annotate::TOOLS;
use chroma_overlay::selection::{COLORS, Point};
use gtk::glib::{self, Propagation, clone};
use gtk::{accessible, gdk};

use super::details::Events;
use super::icons;
use crate::shared::annotate::{
    COLOR_NAMES, Change, Drawing, Pointer, TEXT_BOX_WIDTH, text_box_position,
};
use crate::shared::details::Event;
use crate::shared::image::{Placement, fit};

pub fn style() -> String {
    let mut style = String::from(
        ".swatch { min-width: 16px; min-height: 16px; border-radius: 8px;
           box-shadow: inset 0 0 0 1px alpha(@window_fg_color, 0.5); }",
    );
    for (index, color) in COLORS.into_iter().enumerate() {
        let color = color & 0xFF_FFFF;
        writeln!(style, ".swatch-{index} {{ background: #{color:06x}; }}")
            .expect("a string takes any text");
    }
    style
}

fn swatch() -> gtk::Box {
    gtk::Box::builder()
        .css_classes(["swatch"])
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .build()
}

fn show_color(swatch: &gtk::Box, color: usize) {
    swatch.set_css_classes(&["swatch", &format!("swatch-{color}")]);
}

/// Turns what the pointer does over the screenshot into changes, and holds the text box.
pub struct Canvas {
    root: gtk::Overlay,
    area: gtk::DrawingArea,
    entry: gtk::Entry,
    /// The size of the image that is drawn on.
    size: Cell<(u32, u32)>,
    /// Where the text being typed starts.
    typing: Cell<Option<(u32, u32)>>,
    pointer: RefCell<Pointer>,
    events: Rc<Events>,
}

impl Canvas {
    pub fn new(events: &Rc<Events>) -> Rc<Self> {
        let area = gtk::DrawingArea::new();
        area.set_cursor_from_name(Some("crosshair"));
        let entry = gtk::Entry::builder()
            .placeholder_text("Type, then press Enter")
            .width_request(TEXT_BOX_WIDTH as i32)
            .halign(gtk::Align::Start)
            .valign(gtk::Align::Start)
            .visible(false)
            .build();
        entry.update_property(&[accessible::Property::Label("Text to Add")]);
        let root = gtk::Overlay::builder().child(&area).build();
        root.add_overlay(&entry);
        let this = Rc::new(Self {
            root,
            area,
            entry,
            size: Cell::default(),
            typing: Cell::default(),
            pointer: RefCell::default(),
            events: Rc::clone(events),
        });
        this.connect();
        this
    }

    fn connect(self: &Rc<Self>) {
        let drag = gtk::GestureDrag::new();
        drag.connect_drag_begin(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, x, y| {
                let placed = this.placement();
                this.report(placed.and_then(|at| this.pointer.borrow_mut().press(at, x, y)));
            }
        ));
        drag.connect_drag_update(clone!(
            #[weak(rename_to = this)]
            self,
            move |drag, dx, dy| {
                let placed = this.placement().zip(drag.start_point());
                this.report(
                    placed.and_then(|(at, (x, y))| this.pointer.borrow().drag(at, x + dx, y + dy)),
                );
            }
        ));
        drag.connect_end(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, _| {
                let change = this.pointer.borrow_mut().release();
                this.report(change);
            }
        ));
        self.area.add_controller(drag);
        // The text box can't move while the window gives everything its size.
        self.area.connect_resize(clone!(
            #[weak(rename_to = this)]
            self,
            move |_, _, _| {
                glib::idle_add_local_once(clone!(
                    #[weak]
                    this,
                    move || this.place_entry()
                ));
            }
        ));
        self.entry.connect_changed(
            self.events
                .callback(|entry: &gtk::Entry| Event::Mark(Change::Type(entry.text().into()))),
        );
        self.entry
            .connect_activate(self.events.callback(|_| Event::Mark(Change::EnterText)));
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            Propagation::Proceed,
            move |_, key, _, _| {
                if key != gdk::Key::Escape {
                    return Propagation::Proceed;
                }
                // Undoing a text that isn't finished removes it.
                this.report(Some(Change::Undo));
                Propagation::Stop
            }
        ));
        self.entry.add_controller(keys);
    }

    pub fn widget(&self) -> &gtk::Overlay {
        &self.root
    }

    fn placement(&self) -> Option<Placement> {
        let area = (self.area.width().into(), self.area.height().into());
        fit(self.size.get(), area)
    }

    fn report(&self, change: Option<Change>) {
        if let Some(change) = change {
            self.events.send(Event::Mark(change));
        }
    }

    pub fn show(&self, drawing: &Drawing, is_enabled: bool) {
        self.root.set_sensitive(is_enabled);
        self.size.set(drawing.editor.size());
        let view = drawing.editor.view();
        let typing = drawing.editor.selection.typing.as_ref();
        let start = typing.map(|mark| (mark.start.x - view.left, mark.start.y - view.top));
        self.typing.set(start);
        if let Some(mark) = typing
            && self.entry.text() != mark.text
        {
            self.entry.set_text(&mark.text);
            self.entry.set_position(-1);
        }
        self.entry.set_visible(start.is_some());
        self.place_entry();
    }

    fn place_entry(&self) {
        if let Some((x, y)) = self.typing.get()
            && let Some(placed) = self.placement()
        {
            let area = (self.area.width().into(), self.area.height().into());
            let (x, y) = text_box_position(placed, Point { x, y }, area);
            self.entry.set_margin_start(x as i32);
            self.entry.set_margin_top(y as i32);
        }
    }

    pub fn entry(&self) -> gtk::Widget {
        self.entry.clone().upcast()
    }
}

/// The tools to draw with.
pub struct Toolbar {
    root: gtk::FlowBox,
    tools: Vec<gtk::ToggleButton>,
    color: gtk::MenuButton,
    swatch: gtk::Box,
    colors: Vec<gtk::ToggleButton>,
    undo: gtk::Button,
    redo: gtk::Button,
}

impl Toolbar {
    pub fn new(events: &Rc<Events>) -> Self {
        let root = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .homogeneous(true)
            .min_children_per_line(7)
            .max_children_per_line(14)
            .hexpand(true)
            .accessible_role(gtk::AccessibleRole::Toolbar)
            .build();
        let append = |widget: &gtk::Widget| {
            let place = gtk::FlowBoxChild::builder()
                .child(widget)
                // Its button takes the focus.
                .focusable(false)
                .build();
            root.append(&place);
        };
        let toggle = |child: &gtk::Widget, name: &str, change: Change| {
            let button = gtk::ToggleButton::builder()
                .child(child)
                .css_classes(["flat"])
                .focus_on_click(false)
                .build();
            button.update_property(&[accessible::Property::Label(name)]);
            let send = events.callback(move |_: &gtk::ToggleButton| Event::Mark(change.clone()));
            button.connect_toggled(move |button| {
                if button.is_active() {
                    send(button);
                }
            });
            button
        };
        let tools: Vec<_> = TOOLS
            .into_iter()
            .map(|(tool, name, key)| {
                let button = toggle(icons::tool(tool).upcast_ref(), name, Change::Tool(tool));
                let tooltip = format!("{name} ({})", key.to_uppercase());
                button.set_tooltip_text(Some(&tooltip));
                append(button.upcast_ref());
                button
            })
            .collect();
        let choices = gtk::Box::new(gtk::Orientation::Horizontal, 3);
        let colors: Vec<_> = COLOR_NAMES
            .into_iter()
            .enumerate()
            .map(|(index, name)| {
                let swatch = swatch();
                show_color(&swatch, index);
                let button = toggle(swatch.upcast_ref(), name, Change::Color(index));
                button.set_tooltip_text(Some(name));
                choices.append(&button);
                button
            })
            .collect();
        for group in [&tools, &colors] {
            for button in &group[1..] {
                button.set_group(Some(&group[0]));
            }
        }
        let swatch = swatch();
        let color = gtk::MenuButton::builder()
            .child(&swatch)
            .popover(&gtk::Popover::builder().child(&choices).build())
            .css_classes(["flat"])
            .tooltip_text("Color")
            .build();
        append(color.upcast_ref());
        let button = |icon: &str, tooltip: &str, change: Change| {
            let button = gtk::Button::builder()
                .icon_name(icon)
                .tooltip_text(tooltip)
                .css_classes(["flat"])
                .focus_on_click(false)
                .build();
            button.connect_clicked(events.callback(move |_| Event::Mark(change.clone())));
            append(button.upcast_ref());
            button
        };
        let undo = button("edit-undo-symbolic", "Undo (Ctrl+Z)", Change::Undo);
        let redo = button("edit-redo-symbolic", "Redo (Ctrl+Shift+Z)", Change::Redo);
        Self {
            root,
            tools,
            color,
            swatch,
            colors,
            undo,
            redo,
        }
    }

    pub fn widget(&self) -> &gtk::FlowBox {
        &self.root
    }

    pub fn show(&self, drawing: &Drawing, is_enabled: bool) {
        self.root.set_sensitive(is_enabled);
        let selection = &drawing.editor.selection;
        for (button, (tool, ..)) in self.tools.iter().zip(TOOLS) {
            if tool == selection.tool {
                button.set_active(true);
            }
        }
        self.colors[selection.color].set_active(true);
        show_color(&self.swatch, selection.color);
        let name = format!("Color: {}", COLOR_NAMES[selection.color]);
        self.color
            .update_property(&[accessible::Property::Label(&name)]);
        self.undo.set_sensitive(drawing.editor.can_undo());
        self.redo.set_sensitive(drawing.editor.can_redo());
    }
}
