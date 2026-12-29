use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib::{self, Propagation, clone};
use gtk::{accessible, gdk, pango};
use library::config::Choice;

use super::shortcut;
use crate::shared::settings::Event;
use crate::shared::settings::saving::ShortcutKey;

const MARGIN: i32 = 12;
const CHOICE_CHARS: i32 = 24;
const UPLOAD_SIZE: i32 = 64;
const METER_WIDTH: i32 = 200;

/// Passes on what the user does, but not the signals of a control that shows new state.
#[derive(Default)]
pub struct Sink {
    showing: Cell<bool>,
    run: OnceCell<Box<dyn Fn(Event)>>,
}

impl Sink {
    pub fn connect(&self, run: impl Fn(Event) + 'static) {
        _ = self.run.set(Box::new(run));
    }

    pub fn send(&self, event: Event) {
        if let Some(run) = self.run.get()
            && !self.showing.get()
        {
            run(event);
        }
    }

    pub fn show(&self, show: impl FnOnce()) {
        self.showing.set(true);
        show();
        self.showing.set(false);
    }
}

/// What the user did with a control.
enum Input {
    On(bool),
    Index(usize),
    Text(String),
    Percent(u32),
    Press,
}

type Handler = Rc<dyn Fn(Input) -> Option<Event>>;

#[derive(Clone, Copy, PartialEq)]
pub enum Field {
    /// A short text, with the unit after it.
    Number(&'static str),
    Shortcut,
    Phrase,
    Secret,
    Search,
}

enum Kind {
    Switch(bool),
    Choice(Vec<String>, Option<usize>),
    Text(Field, String, &'static str),
    Button(String),
    IconButton(&'static str),
    Menu(&'static str, Vec<String>),
    Slider(u32),
    Meter(f32, &'static str),
    Record(bool),
    Spinner,
    Label(String),
}

/// A control at the end of a row. The controls of a row must stay of the same kinds, so ones that
/// come and go are only hidden.
pub struct Control {
    kind: Kind,
    /// What it is called for screen readers.
    name: String,
    visible: bool,
    enabled: bool,
    handler: Handler,
}

impl Control {
    fn new(kind: Kind, name: &str, handler: impl Fn(Input) -> Option<Event> + 'static) -> Self {
        Self {
            kind,
            name: name.into(),
            visible: true,
            enabled: true,
            handler: Rc::new(handler),
        }
    }

    pub fn visible(mut self, visible: bool) -> Self {
        self.visible = visible;
        self
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn named(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    fn is_wide(&self) -> bool {
        match &self.kind {
            Kind::Text(field, ..) => !matches!(field, Field::Number(_)),
            Kind::Choice(..) | Kind::Slider(_) | Kind::Meter(..) => true,
            _ => false,
        }
    }
}

pub fn switch(on: bool, change: impl Fn(bool) -> Event + 'static) -> Control {
    Control::new(Kind::Switch(on), "", move |input| match input {
        Input::On(on) => Some(change(on)),
        _ => None,
    })
}

pub fn choice<T: Clone + PartialEq + 'static>(
    choices: Vec<Choice<T>>,
    current: &T,
    pick: impl Fn(T) -> Event + 'static,
) -> Control {
    let selected = choices.iter().position(|choice| choice.value == *current);
    let (titles, values): (_, Vec<_>) = choices
        .into_iter()
        .map(|choice| (choice.title, choice.value))
        .unzip();
    Control::new(Kind::Choice(titles, selected), "", move |input| {
        let Input::Index(index) = input else {
            return None;
        };
        values.get(index).cloned().map(&pick)
    })
}

pub fn field(
    field: Field,
    text: &str,
    placeholder: &'static str,
    change: impl Fn(String) -> Event + 'static,
) -> Control {
    let kind = Kind::Text(field, text.into(), placeholder);
    Control::new(kind, "", move |input| match input {
        Input::Text(text) => Some(change(text)),
        _ => None,
    })
}

pub fn number(
    text: &str,
    unit: &'static str,
    change: impl Fn(String) -> Event + 'static,
) -> Control {
    field(Field::Number(unit), text, "", change)
}

fn pressed(kind: Kind, name: &str, press: impl Fn() -> Event + 'static) -> Control {
    Control::new(kind, name, move |input| match input {
        Input::Press => Some(press()),
        _ => None,
    })
}

pub fn button(label: impl Into<String>, press: impl Fn() -> Event + 'static) -> Control {
    let label = label.into();
    pressed(Kind::Button(label.clone()), &label, press)
}

pub fn icon_button(icon: &'static str, name: &str, press: impl Fn() -> Event + 'static) -> Control {
    pressed(Kind::IconButton(icon), name, press)
}

pub fn menu(
    label: &'static str,
    items: Vec<String>,
    pick: impl Fn(usize) -> Option<Event> + 'static,
) -> Control {
    Control::new(Kind::Menu(label, items), label, move |input| match input {
        Input::Index(index) => pick(index),
        _ => None,
    })
}

pub fn slider(percent: u32, change: impl Fn(u32) -> Event + 'static) -> Control {
    Control::new(Kind::Slider(percent), "", move |input| match input {
        Input::Percent(percent) => Some(change(percent)),
        _ => None,
    })
}

/// The square root makes speech visible, not just shouts.
pub fn meter(level: f32, label: &'static str) -> Control {
    let level = level.clamp(0.0, 1.0).sqrt();
    Control::new(Kind::Meter(level, label), "", |_| None)
}

pub fn record(key: ShortcutKey, recording: bool, label: &str) -> Control {
    let name = format!("Record Shortcut for {label}");
    pressed(Kind::Record(recording), &name, move || Event::Record(key))
}

pub fn spinner(name: &str, spinning: bool) -> Control {
    Control::new(Kind::Spinner, name, |_| None).visible(spinning)
}

pub fn label(text: impl Into<String>) -> Control {
    Control::new(Kind::Label(text.into()), "", |_| None)
}

#[derive(Clone, PartialEq)]
pub enum Picture {
    None,
    Icon(&'static str),
    Texture(gdk::Texture),
    /// A picture of an upload, which is larger than an icon, or an icon in its place.
    Upload(Option<gdk::Texture>),
}

pub struct Row {
    key: String,
    title: String,
    pub subtitle: String,
    pub problem: Option<String>,
    pub picture: Picture,
    pub controls: Vec<Control>,
    /// What activating the row does. Without it, that uses the row's switch.
    open: Option<Rc<dyn Fn() -> Event>>,
    pub expanded: Option<bool>,
    /// Whether it belongs to the row above.
    pub inset: bool,
}

/// Creates a row that is known by its title.
pub fn row(title: impl Into<String>, subtitle: impl Into<String>) -> Row {
    let title = title.into();
    Row {
        key: title.clone(),
        title,
        subtitle: subtitle.into(),
        problem: None,
        picture: Picture::None,
        controls: Vec::new(),
        open: None,
        expanded: None,
        inset: false,
    }
}

impl Row {
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = key.into();
        self
    }

    pub fn with(mut self, control: Control) -> Self {
        let named = !control.name.is_empty() || self.title.is_empty();
        let name = if named {
            control.name.clone()
        } else {
            self.title.clone()
        };
        self.controls.push(control.named(name));
        self
    }

    pub fn problem(mut self, problem: Option<&str>) -> Self {
        self.problem = problem.map(Into::into);
        self
    }

    pub fn picture(mut self, picture: Picture) -> Self {
        self.picture = picture;
        self
    }

    pub fn opens(mut self, open: impl Fn() -> Event + 'static) -> Self {
        self.open = Some(Rc::new(open));
        self
    }

    pub fn inset(mut self) -> Self {
        self.inset = true;
        self
    }

    fn switches(&self) -> bool {
        matches!(
            &self.controls[..],
            [Control {
                kind: Kind::Switch(_),
                enabled: true,
                ..
            }]
        )
    }
}

#[derive(Default)]
pub struct Group {
    pub title: &'static str,
    pub description: String,
    pub rows: Vec<Row>,
}

pub fn group(title: &'static str, rows: Vec<Row>) -> Group {
    Group {
        title,
        description: String::new(),
        rows,
    }
}

pub fn note(text: impl Into<String>) -> Group {
    Group {
        description: text.into(),
        ..Group::default()
    }
}

struct ShownControl {
    kind: std::mem::Discriminant<Kind>,
    root: gtk::Widget,
    /// The part of it the user works with.
    active: gtk::Widget,
    handler: Rc<RefCell<Handler>>,
    recording: Rc<Cell<bool>>,
    shown: RefCell<Vec<String>>,
}

impl ShownControl {
    fn new(control: &Control, sink: &Rc<Sink>) -> Self {
        let handler = Rc::new(RefCell::new(Rc::clone(&control.handler)));
        let recording = Rc::new(Cell::new(false));
        let send: Rc<dyn Fn(Input)> = {
            let (handler, sink) = (Rc::clone(&handler), Rc::clone(sink));
            Rc::new(move |input| {
                if sink.showing.get() {
                    return;
                }
                let handler = Rc::clone(&handler.borrow());
                if let Some(event) = handler(input) {
                    sink.send(event);
                }
            })
        };
        let (root, active): (gtk::Widget, gtk::Widget) = match &control.kind {
            Kind::Switch(_) => {
                let switch = gtk::Switch::builder().build();
                switch.connect_active_notify(move |switch| send(Input::On(switch.is_active())));
                (switch.clone().upcast(), switch.upcast())
            }
            Kind::Choice(..) => {
                let list = drop_down();
                list.connect_selected_notify(move |list| {
                    send(Input::Index(list.selected() as usize));
                });
                (list.clone().upcast(), list.upcast())
            }
            Kind::Text(field, _, placeholder) => {
                let (root, editable) = editable(*field, placeholder);
                editable.connect_changed(move |editable| send(Input::Text(editable.text().into())));
                (root, editable.upcast())
            }
            Kind::Button(_) => {
                let button = gtk::Button::new();
                button.connect_clicked(move |_| send(Input::Press));
                (button.clone().upcast(), button.upcast())
            }
            Kind::IconButton(icon) => {
                let button = gtk::Button::builder()
                    .icon_name(*icon)
                    .tooltip_text(&control.name)
                    .css_classes(["flat"])
                    .build();
                button.connect_clicked(move |_| send(Input::Press));
                (button.clone().upcast(), button.upcast())
            }
            Kind::Menu(label, _) => {
                let button = gtk::MenuButton::builder().label(*label).build();
                let actions = gtk::gio::SimpleActionGroup::new();
                let pick = gtk::gio::SimpleAction::new("pick", Some(glib::VariantTy::UINT32));
                pick.connect_activate(move |_, index| {
                    let index = index.and_then(|index| index.get::<u32>());
                    send(Input::Index(index.expect("items have an index") as usize));
                });
                actions.add_action(&pick);
                button.insert_action_group("row", Some(&actions));
                (button.clone().upcast(), button.upcast())
            }
            Kind::Slider(_) => {
                let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 200.0, 1.0);
                scale.set_width_request(METER_WIDTH);
                scale.set_hexpand(true);
                scale.set_draw_value(true);
                scale.set_value_pos(gtk::PositionType::Right);
                scale.set_format_value_func(|_, value| format!("{value:.0}%"));
                scale.connect_value_changed(move |scale| {
                    send(Input::Percent(scale.value().round() as u32));
                });
                (scale.clone().upcast(), scale.upcast())
            }
            Kind::Meter(..) => {
                let level = gtk::LevelBar::builder()
                    .width_request(METER_WIDTH)
                    .hexpand(true)
                    .build();
                for offset in ["low", "high", "full"] {
                    level.remove_offset_value(Some(offset));
                }
                let caption = gtk::Label::builder()
                    .css_classes(["caption", "dim-label"])
                    .xalign(0.0)
                    .build();
                let root = gtk::Box::builder()
                    .orientation(gtk::Orientation::Vertical)
                    .spacing(3)
                    .build();
                root.append(&level);
                root.append(&caption);
                (root.upcast(), level.upcast())
            }
            Kind::Record(_) => {
                let button = gtk::Button::new();
                button.connect_clicked(move |_| send(Input::Press));
                watch_recording(&button, &recording, sink);
                (button.clone().upcast(), button.upcast())
            }
            Kind::Spinner => {
                let spinner = gtk::Spinner::new();
                (spinner.clone().upcast(), spinner.upcast())
            }
            Kind::Label(_) => {
                let label = gtk::Label::builder()
                    .css_classes(["dim-label"])
                    .ellipsize(pango::EllipsizeMode::End)
                    .build();
                (label.clone().upcast(), label.upcast())
            }
        };
        root.set_valign(gtk::Align::Center);
        Self {
            kind: std::mem::discriminant(&control.kind),
            root,
            active,
            handler,
            recording,
            shown: RefCell::default(),
        }
    }

    fn show(&self, control: Control, invalid: bool) {
        self.handler.replace(control.handler);
        self.root.set_visible(control.visible);
        self.active.set_sensitive(control.enabled);
        if !control.name.is_empty() {
            self.active
                .update_property(&[accessible::Property::Label(&control.name)]);
        }
        let active = &self.active;
        match control.kind {
            Kind::Switch(on) => cast::<gtk::Switch>(active).set_active(on),
            Kind::Choice(titles, selected) => {
                let list = cast::<gtk::DropDown>(active);
                if *self.shown.borrow() != titles {
                    let items: Vec<_> = titles.iter().map(String::as_str).collect();
                    list.set_model(Some(&gtk::StringList::new(&items)));
                    self.shown.replace(titles);
                }
                let selected = selected.map_or(gtk::INVALID_LIST_POSITION, |index| index as u32);
                list.set_selected(selected);
            }
            Kind::Text(_, text, _) => {
                let editable = active.downcast_ref::<gtk::Editable>().expect("is a text");
                if editable.text() != text {
                    editable.set_text(&text);
                }
                let state = if invalid {
                    active.add_css_class("error");
                    gtk::AccessibleInvalidState::True
                } else {
                    active.remove_css_class("error");
                    gtk::AccessibleInvalidState::False
                };
                active.update_state(&[accessible::State::Invalid(state)]);
            }
            Kind::Button(label) => cast::<gtk::Button>(active).set_label(&label),
            Kind::Menu(_, items) => {
                // Changing the menu closes it.
                if *self.shown.borrow() != items {
                    let menu = gtk::gio::Menu::new();
                    for (item, index) in items.iter().zip(0u32..) {
                        let entry = gtk::gio::MenuItem::new(Some(item), None);
                        entry.set_action_and_target_value(
                            Some("row.pick"),
                            Some(&index.to_variant()),
                        );
                        menu.append_item(&entry);
                    }
                    cast::<gtk::MenuButton>(active).set_menu_model(Some(&menu));
                    self.shown.replace(items);
                }
            }
            Kind::Slider(percent) => {
                let scale = cast::<gtk::Scale>(active);
                if scale.value().round() as u32 != percent {
                    scale.set_value(percent.into());
                }
            }
            Kind::Meter(level, label) => {
                cast::<gtk::LevelBar>(active).set_value(level.into());
                let caption = self.root.last_child().and_downcast::<gtk::Label>();
                caption.expect("a meter has a caption").set_label(label);
            }
            Kind::Record(recording) => {
                self.recording.set(recording);
                let label = if recording { "Press Keys…" } else { "Record" };
                cast::<gtk::Button>(active).set_label(label);
            }
            Kind::Spinner => cast::<gtk::Spinner>(active).set_spinning(control.visible),
            Kind::Label(text) => cast::<gtk::Label>(active).set_label(&text),
            Kind::IconButton(_) => {}
        }
    }
}

fn cast<T: IsA<gtk::Widget>>(widget: &gtk::Widget) -> &T {
    widget.downcast_ref().expect("controls keep their kind")
}

fn editable(field: Field, placeholder: &str) -> (gtk::Widget, gtk::Editable) {
    match field {
        Field::Number(unit) => {
            let entry = gtk::Entry::builder()
                .width_chars(7)
                .max_width_chars(7)
                .placeholder_text(placeholder)
                .input_purpose(gtk::InputPurpose::Digits)
                .build();
            let unit = gtk::Label::builder()
                .label(unit)
                .css_classes(["dim-label"])
                .build();
            let root = gtk::Box::builder().spacing(6).build();
            root.append(&entry);
            root.append(&unit);
            (root.upcast(), entry.upcast())
        }
        Field::Shortcut | Field::Phrase => {
            let entry = gtk::Entry::builder()
                .width_chars(16)
                .hexpand(true)
                .placeholder_text(placeholder)
                .build();
            (entry.clone().upcast(), entry.upcast())
        }
        Field::Secret => {
            let entry = gtk::PasswordEntry::builder()
                .placeholder_text(placeholder)
                .hexpand(true)
                .show_peek_icon(true)
                .build();
            entry.set_width_chars(16);
            (entry.clone().upcast(), entry.upcast())
        }
        Field::Search => {
            let entry = gtk::SearchEntry::builder()
                .placeholder_text(placeholder)
                .hexpand(true)
                .build();
            (entry.clone().upcast(), entry.upcast())
        }
    }
}

/// A list whose button cuts off long names, unlike the default one.
fn drop_down() -> gtk::DropDown {
    let text = |item: &gtk::ListItem| {
        let text = item.item().and_downcast::<gtk::StringObject>();
        text.map(|text| text.string()).unwrap_or_default()
    };
    let item = |object: &glib::Object| {
        object
            .clone()
            .downcast::<gtk::ListItem>()
            .expect("lists have items")
    };
    let button = gtk::SignalListItemFactory::new();
    button.connect_setup(move |_, object| {
        let label = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(pango::EllipsizeMode::End)
            .max_width_chars(CHOICE_CHARS)
            .build();
        item(object).set_child(Some(&label));
    });
    button.connect_bind(move |_, object| {
        let item = item(object);
        if let Some(label) = item.child().and_downcast::<gtk::Label>() {
            label.set_label(&text(&item));
        }
    });
    let list = gtk::SignalListItemFactory::new();
    list.connect_setup(move |_, object| {
        let item = item(object);
        let label = gtk::Label::builder().xalign(0.0).hexpand(true).build();
        let check = gtk::Image::from_icon_name("object-select-symbolic");
        item.bind_property("selected", &check, "opacity")
            .transform_to(|_, selected: bool| Some(f64::from(u8::from(selected))))
            .sync_create()
            .build();
        let content = gtk::Box::builder().spacing(MARGIN).build();
        content.append(&label);
        content.append(&check);
        item.set_child(Some(&content));
    });
    list.connect_bind(move |_, object| {
        let item = item(object);
        let label = item.child().and_then(|content| content.first_child());
        if let Some(label) = label.and_downcast::<gtk::Label>() {
            label.set_label(&text(&item));
        }
    });
    gtk::DropDown::builder()
        .factory(&button)
        .list_factory(&list)
        .build()
}

fn watch_recording(button: &gtk::Button, recording: &Rc<Cell<bool>>, sink: &Rc<Sink>) {
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    keys.connect_key_pressed(clone!(
        #[strong]
        recording,
        #[strong]
        sink,
        move |keys, key, _, held| {
            // Tab still moves the focus, which stops recording.
            if !recording.get() || matches!(key, gdk::Key::Tab | gdk::Key::ISO_Left_Tab) {
                return Propagation::Proceed;
            }
            if !shortcut::is_modifier(key) {
                let base = shortcut::base_keys(keys, key);
                sink.send(shortcut::recorded(&base, held));
            }
            Propagation::Stop
        }
    ));
    button.add_controller(keys);
    let focus = gtk::EventControllerFocus::new();
    focus.connect_leave(clone!(
        #[strong]
        recording,
        #[strong]
        sink,
        move |_| {
            if recording.get() {
                sink.send(Event::StopRecording);
            }
        }
    ));
    button.add_controller(focus);
}

struct ShownRow {
    key: String,
    row: gtk::ListBoxRow,
    content: gtk::Box,
    image: gtk::Image,
    picture: RefCell<Picture>,
    title: gtk::Label,
    subtitle: gtk::Label,
    problem: gtk::Label,
    end: gtk::Box,
    arrow: gtk::Image,
    controls: Vec<ShownControl>,
    /// Whether the controls go below the text in a narrow window.
    stacks: bool,
    open: RefCell<Option<Rc<dyn Fn() -> Event>>>,
}

fn text_label<const N: usize>(classes: [&str; N]) -> gtk::Label {
    gtk::Label::builder()
        .css_classes(classes)
        .xalign(0.0)
        .wrap(true)
        .wrap_mode(pango::WrapMode::WordChar)
        .build()
}

impl ShownRow {
    fn new(row: &Row, sink: &Rc<Sink>) -> Self {
        let image = gtk::Image::new();
        let title = text_label([]);
        let subtitle = text_label(["caption", "dim-label"]);
        let problem = text_label(["caption", "error"]);
        let text = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(3)
            .valign(gtk::Align::Center)
            .hexpand(!row.title.is_empty())
            .visible(!row.title.is_empty())
            .build();
        text.append(&title);
        text.append(&subtitle);
        text.append(&problem);
        let start = gtk::Box::builder()
            .spacing(MARGIN)
            .hexpand(!row.title.is_empty())
            .visible(!row.title.is_empty())
            .build();
        start.append(&image);
        start.append(&text);
        let end = gtk::Box::builder()
            .spacing(6)
            .hexpand(row.title.is_empty())
            .build();
        let controls: Vec<_> = row
            .controls
            .iter()
            .map(|control| ShownControl::new(control, sink))
            .collect();
        for control in &controls {
            end.append(&control.root);
        }
        let arrow = gtk::Image::new();
        end.append(&arrow);
        let content = gtk::Box::builder()
            .spacing(MARGIN)
            .margin_top(9)
            .margin_bottom(9)
            .margin_start(MARGIN)
            .margin_end(MARGIN)
            .height_request(34)
            .build();
        content.append(&start);
        content.append(&end);
        let list_row = gtk::ListBoxRow::builder().child(&content).build();
        Self {
            key: row.key.clone(),
            row: list_row,
            content,
            image,
            picture: RefCell::new(Picture::None),
            title,
            subtitle,
            problem,
            end,
            arrow,
            controls,
            stacks: !row.title.is_empty()
                && (row.controls.len() > 1 || row.controls.iter().any(Control::is_wide)),
            open: RefCell::default(),
        }
    }

    fn fits(&self, row: &Row) -> bool {
        let kinds = row.controls.iter().map(|c| std::mem::discriminant(&c.kind));
        self.key == row.key && self.controls.iter().map(|c| c.kind).eq(kinds)
    }

    fn show(&self, row: Row, narrow: bool) {
        let activatable = row.open.is_some() || row.switches();
        self.row.set_activatable(activatable);
        self.row.set_focusable(row.open.is_some());
        self.row
            .update_property(&[accessible::Property::Label(&row.title)]);
        if let Some(expanded) = row.expanded {
            self.row
                .update_state(&[accessible::State::Expanded(Some(expanded))]);
        }
        self.content
            .set_margin_start(if row.inset { 3 * MARGIN } else { MARGIN });
        if *self.picture.borrow() != row.picture {
            match &row.picture {
                Picture::None => self.image.clear(),
                Picture::Icon(icon) => {
                    self.image.set_icon_name(Some(icon));
                    self.image.set_pixel_size(16);
                }
                Picture::Texture(texture) => {
                    self.image.set_paintable(Some(texture));
                    self.image.set_pixel_size(24);
                }
                Picture::Upload(texture) => {
                    self.image.set_width_request(UPLOAD_SIZE);
                    if texture.is_some() {
                        self.image.set_paintable(texture.as_ref());
                        self.image.set_pixel_size(UPLOAD_SIZE);
                    } else {
                        self.image.set_icon_name(Some("text-x-generic-symbolic"));
                        self.image.set_pixel_size(16);
                    }
                }
            }
        }
        self.image.set_visible(row.picture != Picture::None);
        self.picture.replace(row.picture);
        self.title.set_label(&row.title);
        self.subtitle.set_label(&row.subtitle);
        self.subtitle.set_visible(!row.subtitle.is_empty());
        let problem = row.problem.unwrap_or_default();
        if self.problem.label() != problem {
            self.problem.set_label(&problem);
            if !problem.is_empty() {
                let priority = gtk::AccessibleAnnouncementPriority::High;
                self.problem.announce(&problem, priority);
            }
        }
        self.problem.set_visible(!problem.is_empty());
        self.arrow.set_visible(row.open.is_some());
        self.arrow.set_icon_name(Some(match row.expanded {
            Some(true) => "pan-up-symbolic",
            Some(false) => "pan-down-symbolic",
            None => "go-next-symbolic",
        }));
        let used = row.controls.iter().any(|control| control.visible) || row.open.is_some();
        self.end.set_visible(used);
        for (shown, control) in self.controls.iter().zip(row.controls) {
            shown.show(control, !problem.is_empty());
        }
        self.open.replace(row.open);
        self.set_narrow(narrow);
    }

    fn set_narrow(&self, narrow: bool) {
        self.content.set_orientation(if narrow && self.stacks {
            gtk::Orientation::Vertical
        } else {
            gtk::Orientation::Horizontal
        });
    }

    /// The switch that activating the row uses.
    fn switch(&self) -> Option<gtk::Switch> {
        let [control] = &self.controls[..] else {
            return None;
        };
        control.active.clone().downcast().ok()
    }
}

struct ShownGroup {
    group: adw::PreferencesGroup,
    list: gtk::ListBox,
    rows: Rc<RefCell<Vec<ShownRow>>>,
}

impl ShownGroup {
    fn new(sink: &Rc<Sink>) -> Self {
        let list = gtk::ListBox::builder()
            .css_classes(["boxed-list"])
            .selection_mode(gtk::SelectionMode::None)
            .build();
        let rows = Rc::<RefCell<Vec<ShownRow>>>::default();
        list.connect_row_activated(clone!(
            #[strong]
            rows,
            #[strong]
            sink,
            move |_, activated| {
                // What it does shows the rows again, so they can't stay borrowed.
                let rows = rows.borrow();
                let row = rows.iter().find(|row| row.row == *activated);
                let open = row.and_then(|row| row.open.borrow().clone());
                if let Some(open) = open {
                    drop(rows);
                    sink.send(open());
                    return;
                }
                let switch = row.and_then(ShownRow::switch);
                drop(rows);
                if let Some(switch) = switch {
                    switch.set_active(!switch.is_active());
                }
            }
        ));
        let group = adw::PreferencesGroup::new();
        group.add(&list);
        Self { group, list, rows }
    }

    fn show(&self, group: Group, narrow: bool, sink: &Rc<Sink>) {
        self.group.set_title(&glib::markup_escape_text(group.title));
        let description = glib::markup_escape_text(&group.description);
        self.group.set_description(Some(&description));
        self.list.set_visible(!group.rows.is_empty());
        self.group
            .set_visible(!group.rows.is_empty() || !group.description.is_empty());

        let mut rows = self.rows.borrow_mut();
        rows.retain(|shown| {
            let stays = group.rows.iter().any(|row| shown.fits(row));
            if !stays {
                self.list.remove(&shown.row);
            }
            stays
        });
        for (index, row) in group.rows.into_iter().enumerate() {
            if !rows.get(index).is_some_and(|shown| shown.fits(&row)) {
                let place = rows.iter().skip(index).position(|shown| shown.fits(&row));
                let shown = match place {
                    Some(place) => {
                        let shown = rows.remove(index + place);
                        self.list.remove(&shown.row);
                        shown
                    }
                    None => ShownRow::new(&row, sink),
                };
                self.list.insert(&shown.row, index as i32);
                rows.insert(index, shown);
            }
            rows[index].show(row, narrow);
        }
    }
}

/// Shows groups of rows, and changes only what differs from what it showed before.
pub struct Page {
    page: adw::PreferencesPage,
    groups: RefCell<Vec<ShownGroup>>,
    sink: Rc<Sink>,
}

impl Page {
    pub fn new(sink: &Rc<Sink>) -> Self {
        Self {
            page: adw::PreferencesPage::new(),
            groups: RefCell::default(),
            sink: Rc::clone(sink),
        }
    }

    pub fn widget(&self) -> &adw::PreferencesPage {
        &self.page
    }

    /// Groups are told apart by their order, so ones without rows have to be passed as well.
    pub fn show(&self, groups: Vec<Group>, narrow: bool) {
        let mut shown = self.groups.borrow_mut();
        while shown.len() < groups.len() {
            let group = ShownGroup::new(&self.sink);
            self.page.add(&group.group);
            shown.push(group);
        }
        for group in shown.drain(groups.len()..) {
            self.page.remove(&group.group);
        }
        for (shown, group) in shown.iter().zip(groups) {
            shown.show(group, narrow, &self.sink);
        }
    }

    pub fn focus_first(&self) {
        self.page.child_focus(gtk::DirectionType::TabForward);
    }

    pub fn focus_row(&self, key: &str) {
        for group in &*self.groups.borrow() {
            let rows = group.rows.borrow();
            if let Some(row) = rows.iter().find(|row| row.key == key) {
                row.row.grab_focus();
            }
        }
    }
}
