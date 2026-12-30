use std::cell::{Cell, OnceCell, RefCell};
use std::path::Path;
use std::rc::Rc;

use adw::prelude::*;
use chroma_overlay::annotate::TOOLS;
use chroma_overlay::selection::Tool;
use gtk::glib::{self, Propagation, clone};
use gtk::{accessible, gdk, gio};
use library::clips;
use library::session::ClipAction;

use super::annotate::{Canvas, Toolbar};
use super::card::{favorite_label, menu_actions};
use super::mixer::MixerButton;
use super::timeline::{self, Timeline};
use crate::shared::annotate::{Change, Drawing};
use crate::shared::details::{Edit, Event, Open, STEP, Sharing};
use crate::shared::image::Bgra;
use crate::shared::share::{Progress, Target};

pub const BACK: &str = "back";
pub const FAVORITE: &str = "clip-favorite";
pub const COPY: &str = "details-copy";
pub const EDIT: &str = "details-edit";
pub const SAVE_AS: &str = "details-save-as";
pub const RESTORE: &str = "details-restore";
pub const SHARE: &str = "details-share";
pub const OPEN_IN_APP: &str = "clip-open-in-app";

const MARGIN: i32 = 12;

/// Passes on what the user does, but not the signals of a control that shows new state.
#[derive(Default)]
pub struct Events {
    showing: Cell<bool>,
    run: OnceCell<Box<dyn Fn(Event)>>,
}

impl Events {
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

    pub fn callback<W>(
        self: &Rc<Self>,
        event: impl Fn(&W) -> Event + 'static,
    ) -> impl Fn(&W) + 'static {
        let this = Rc::clone(self);
        move |widget| this.send(event(widget))
    }

    fn show(&self, show: impl FnOnce()) {
        self.showing.set(true);
        show();
        self.showing.set(false);
    }
}

/// What a key does on the page of a clip.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    PlayPause,
    /// Seek by this many seconds.
    Step(f64),
    /// Stop editing, or else return to the library.
    Cancel,
    Act(ClipAction),
    Save,
    Tool(Tool),
    Undo,
    Redo,
}

impl Command {
    /// Whether it runs again while its key is held.
    pub fn repeats(self) -> bool {
        matches!(self, Self::Step(_))
    }
}

/// Leaves out Caps Lock and Num Lock.
const MODIFIERS: gdk::ModifierType = gdk::ModifierType::CONTROL_MASK
    .union(gdk::ModifierType::SHIFT_MASK)
    .union(gdk::ModifierType::ALT_MASK)
    .union(gdk::ModifierType::SUPER_MASK)
    .union(gdk::ModifierType::HYPER_MASK)
    .union(gdk::ModifierType::META_MASK);

/// Controls take the keys they need before this is asked.
pub fn command(key: gdk::Key, held: gdk::ModifierType, drawing: bool) -> Option<Command> {
    let held = held & MODIFIERS;
    let control = gdk::ModifierType::CONTROL_MASK;
    let key = key.to_lower();
    if held == control {
        return match key {
            gdk::Key::c => Some(Command::Act(ClipAction::Copy)),
            gdk::Key::s => Some(Command::Save),
            gdk::Key::z if drawing => Some(Command::Undo),
            gdk::Key::y if drawing => Some(Command::Redo),
            _ => None,
        };
    }
    if held == control | gdk::ModifierType::SHIFT_MASK {
        return (drawing && key == gdk::Key::z).then_some(Command::Redo);
    }
    if !held.is_empty() {
        return None;
    }
    let tool = || {
        let typed = key.to_unicode()?;
        let mut tools = TOOLS.into_iter();
        tools.find(|(_, _, name)| name.chars().eq([typed]))
    };
    match key {
        gdk::Key::space => Some(Command::PlayPause),
        gdk::Key::Left | gdk::Key::KP_Left => Some(Command::Step(-STEP)),
        gdk::Key::Right | gdk::Key::KP_Right => Some(Command::Step(STEP)),
        gdk::Key::Escape => Some(Command::Cancel),
        gdk::Key::F2 => Some(Command::Act(ClipAction::Rename)),
        gdk::Key::Delete | gdk::Key::KP_Delete => Some(Command::Act(ClipAction::Delete)),
        _ if drawing => tool().map(|(tool, ..)| Command::Tool(tool)),
        _ => None,
    }
}

/// The times of the part of a clip to save.
struct TrimRow {
    root: gtk::Box,
    start: gtk::Entry,
    end: gtk::Entry,
    length: gtk::Label,
    cancel: gtk::Button,
    save: gtk::Button,
}

impl TrimRow {
    fn new(events: &Rc<Events>) -> Self {
        let time = |start: bool| {
            let entry = gtk::Entry::builder()
                .width_chars(8)
                .max_width_chars(8)
                .build();
            let name = if start { "Start" } else { "End" };
            entry.update_property(&[accessible::Property::Label(name)]);
            entry.connect_changed(
                events.callback(move |entry: &gtk::Entry| Event::Type(start, entry.text().into())),
            );
            entry.connect_activate(events.callback(|_| Event::EnterTime));
            let focus = gtk::EventControllerFocus::new();
            focus.connect_leave(events.callback(|_| Event::EnterTime));
            entry.add_controller(focus);
            entry
        };
        let (start, end) = (time(true), time(false));
        let length = gtk::Label::builder()
            .css_classes(["dim-label", "numeric"])
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        let times = gtk::Box::builder().spacing(6).hexpand(true).build();
        times.append(&gtk::Label::new(Some("Start")));
        times.append(&start);
        times.append(&gtk::Label::new(Some("End")));
        times.append(&end);
        times.append(&length);
        let (buttons, cancel, save) = edit_buttons(events);
        let root = gtk::Box::builder().spacing(6).build();
        root.append(&times);
        root.append(&buttons);
        Self {
            root,
            start,
            end,
            length,
            cancel,
            save,
        }
    }

    fn show(&self, edit: &Edit, can_save: bool) {
        for (entry, text) in [
            (&self.start, edit.text(true)),
            (&self.end, edit.text(false)),
        ] {
            if entry.text() != text {
                entry.set_text(&text);
            }
            entry.set_sensitive(!edit.saving);
        }
        let (start, end) = edit.range;
        self.length
            .set_label(&format!("{:.1} s selected", end - start));
        self.cancel.set_sensitive(!edit.saving);
        self.save.set_sensitive(can_save);
        self.save.set_label(&if edit.saving {
            format!("Saving… {}%", edit.saved)
        } else {
            "Save Copy".into()
        });
    }
}

struct DrawRow {
    root: gtk::Box,
    toolbar: Toolbar,
    cancel: gtk::Button,
    save: gtk::Button,
}

impl DrawRow {
    fn new(events: &Rc<Events>) -> Self {
        let toolbar = Toolbar::new(events);
        let (buttons, cancel, save) = edit_buttons(events);
        save.set_tooltip_text(Some("Save Next to the Screenshot (Ctrl+S)"));
        let root = gtk::Box::builder().spacing(6).build();
        root.append(toolbar.widget());
        root.append(&buttons);
        Self {
            root,
            toolbar,
            cancel,
            save,
        }
    }

    fn show(&self, drawing: &Drawing, busy: bool, can_save: bool) {
        self.toolbar.show(drawing, !busy);
        self.cancel.set_sensitive(!busy);
        self.save.set_sensitive(can_save);
    }
}

fn edit_buttons(events: &Rc<Events>) -> (gtk::Box, gtk::Button, gtk::Button) {
    let cancel = gtk::Button::with_label("Cancel");
    cancel.connect_clicked(events.callback(|_| Event::Edit(false)));
    let save = gtk::Button::builder()
        .label("Save Copy")
        .css_classes(["suggested-action"])
        .build();
    save.connect_clicked(events.callback(|_| Event::SaveCopy));
    let buttons = gtk::Box::builder()
        .spacing(6)
        .halign(gtk::Align::End)
        .valign(gtk::Align::Center)
        .build();
    buttons.append(&cancel);
    buttons.append(&save);
    (buttons, cancel, save)
}

struct SharingRow {
    root: gtk::Box,
    label: gtk::Label,
    progress: gtk::ProgressBar,
    spinner: gtk::Spinner,
    stop: gtk::Button,
}

impl SharingRow {
    fn new(events: &Rc<Events>) -> Self {
        let label = gtk::Label::builder()
            .accessible_role(gtk::AccessibleRole::Status)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        let progress = gtk::ProgressBar::builder()
            .hexpand(true)
            .valign(gtk::Align::Center)
            .build();
        let spinner = gtk::Spinner::new();
        let stop = gtk::Button::with_label("Cancel");
        stop.update_property(&[accessible::Property::Label("Cancel Sharing")]);
        stop.connect_clicked(events.callback(|_| Event::StopSharing));
        let root = gtk::Box::builder().spacing(12).build();
        root.append(&spinner);
        root.append(&label);
        root.append(&progress);
        root.append(&stop);
        Self {
            root,
            label,
            progress,
            spinner,
            stop,
        }
    }

    fn show(&self, sharing: &Sharing) {
        let uploading = sharing.progress == Progress::Uploading;
        self.label.set_label(match sharing.target {
            _ if uploading => "Uploading…",
            Target::Discord(_) => "Making a copy for Discord…",
            Target::Upload => "Preparing the upload…",
            Target::Gif => "Making a GIF…",
        });
        if let Progress::Encoding(value) = sharing.progress {
            self.progress.set_fraction(value.clamp(0.0, 1.0).into());
        }
        self.progress.set_visible(!uploading);
        self.spinner.set_visible(uploading);
        self.spinner.set_spinning(uploading);
        // An upload can't be stopped.
        self.stop.set_visible(!uploading);
    }
}

/// What the menu of the page offers. It is made again only when this changes, which closes it.
#[derive(Clone, Debug, PartialEq)]
struct Menu {
    path: std::path::PathBuf,
    screenshot: bool,
    missing_tracks: Vec<bool>,
    /// Whether the header has no room for the buttons to copy and to mark a favorite, and if so
    /// whether the clip is one.
    narrow: Option<bool>,
}

impl Menu {
    fn build(&self) -> gio::Menu {
        let menu = gio::Menu::new();
        let section = |items: Vec<gio::MenuItem>| {
            if items.is_empty() {
                return;
            }
            let section = gio::Menu::new();
            for item in items {
                section.append_item(&item);
            }
            menu.append_section(None, &section);
        };
        let plain =
            |label: &str, name: &str| gio::MenuItem::new(Some(label), Some(&format!("win.{name}")));
        let on_clip = |label: &str, name: &str| {
            let item = gio::MenuItem::new(Some(label), None);
            let action = format!("win.{name}");
            item.set_action_and_target_value(Some(&action), Some(&self.path.to_variant()));
            item
        };
        let card = |label: &str, action: ClipAction| {
            let mut actions = menu_actions();
            let (_, name) = actions
                .find(|(other, _)| *other == action)
                .expect("cards have this action");
            on_clip(label, &name)
        };
        if let Some(favorite) = self.narrow {
            section(vec![
                on_clip(favorite_label(favorite), FAVORITE),
                plain("Copy", COPY),
            ]);
        }
        let mut items = Vec::new();
        if self.screenshot {
            items.push(plain("Save As…", SAVE_AS));
        }
        for &game in &self.missing_tracks {
            let track = if game { "Game" } else { "Microphone" };
            let item = gio::MenuItem::new(Some(&format!("Restore {track} Track")), None);
            let action = format!("win.{RESTORE}");
            item.set_action_and_target_value(Some(&action), Some(&game.to_variant()));
            items.push(item);
        }
        section(items);
        section(vec![
            card("Rename…", ClipAction::Rename),
            card("Show in Files", ClipAction::Reveal),
            on_clip("Open With Default App", OPEN_IN_APP),
        ]);
        section(vec![card("Move to Trash", ClipAction::Delete)]);
        menu
    }
}

/// The page of one clip or screenshot.
pub struct DetailsPage {
    root: gtk::Box,
    /// Goes into the header bar.
    commands: gtk::Box,
    favorite: gtk::Button,
    copy: gtk::Button,
    edit: gtk::Button,
    share: gtk::MenuButton,
    menu: gtk::MenuButton,
    picture: gtk::Picture,
    canvas: Rc<Canvas>,
    problem: gtk::Label,
    spinner: gtk::Spinner,
    player: gtk::Box,
    play: gtk::Button,
    position: gtk::Scale,
    timeline: Timeline,
    time: gtk::Label,
    mixer: MixerButton,
    trim: TrimRow,
    draw: DrawRow,
    sharing: SharingRow,
    events: Rc<Events>,
    /// The picture as last shown.
    image: RefCell<Option<Rc<Bgra>>>,
    shown_menu: RefCell<Option<Menu>>,
    /// The targets in the menu of the share button, for a screenshot or a clip.
    shares_screenshot: Cell<Option<bool>>,
    narrow: Cell<bool>,
}

impl DetailsPage {
    pub fn new() -> Self {
        let events = Rc::<Events>::default();
        let button = |icon: &str, label: &str, action: &str| {
            gtk::Button::builder()
                .icon_name(icon)
                .tooltip_text(label)
                .action_name(format!("win.{action}"))
                .build()
        };
        let favorite = gtk::Button::builder()
            .action_name(format!("win.{FAVORITE}"))
            // An action with a parameter needs one from the start.
            .action_target(&Path::new("").to_variant())
            .build();
        let copy = button("edit-copy-symbolic", "Copy", COPY);
        let edit = button("document-edit-symbolic", "Edit", EDIT);
        let share = gtk::MenuButton::builder()
            .icon_name("send-to-symbolic")
            .tooltip_text("Share")
            .build();
        let menu = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .tooltip_text("More")
            .build();
        let commands = gtk::Box::builder().spacing(6).build();
        for command in [
            favorite.upcast_ref::<gtk::Widget>(),
            copy.upcast_ref(),
            edit.upcast_ref(),
            share.upcast_ref(),
            menu.upcast_ref(),
        ] {
            commands.append(command);
        }

        let picture = gtk::Picture::builder()
            .css_classes(["clip-picture"])
            .content_fit(gtk::ContentFit::Contain)
            .hexpand(true)
            .vexpand(true)
            .build();
        let canvas = Canvas::new(&events);
        let problem = gtk::Label::builder()
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .justify(gtk::Justification::Center)
            .max_width_chars(60)
            .accessible_role(gtk::AccessibleRole::Alert)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .margin_start(MARGIN)
            .margin_end(MARGIN)
            .build();
        let spinner = gtk::Spinner::builder()
            .width_request(32)
            .height_request(32)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .build();
        let stage = gtk::Overlay::builder().child(&picture).build();
        stage.add_overlay(canvas.widget());
        stage.add_overlay(&problem);
        stage.add_overlay(&spinner);

        let play = gtk::Button::builder()
            .css_classes(["flat"])
            .valign(gtk::Align::Center)
            .build();
        play.connect_clicked(events.callback(|_| Event::TogglePlay));
        let position = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 1.0, STEP);
        position.set_hexpand(true);
        position.set_valign(gtk::Align::Center);
        position.update_property(&[accessible::Property::Label("Position")]);
        position.connect_change_value(clone!(
            #[strong]
            events,
            move |_, _, seconds| {
                events.send(Event::Seek(seconds));
                Propagation::Stop
            }
        ));
        let timeline = Timeline::new({
            let events = Rc::clone(&events);
            move |change| events.send(Event::Timeline(change))
        });
        let time = gtk::Label::builder().css_classes(["numeric"]).build();
        let mixer = MixerButton::new(&events);
        let player = gtk::Box::builder().spacing(6).build();
        player.append(&play);
        player.append(&position);
        player.append(&timeline);
        player.append(&time);
        player.append(mixer.widget());

        let trim = TrimRow::new(&events);
        let draw = DrawRow::new(&events);
        let sharing = SharingRow::new(&events);
        let root = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(MARGIN)
            .margin_top(6)
            .margin_bottom(MARGIN)
            .margin_start(MARGIN)
            .margin_end(MARGIN)
            .build();
        root.append(&stage);
        for row in [&player, &trim.root, &draw.root, &sharing.root] {
            root.append(row);
        }
        Self {
            root,
            commands,
            favorite,
            copy,
            edit,
            share,
            menu,
            picture,
            canvas,
            problem,
            spinner,
            player,
            play,
            position,
            timeline,
            time,
            mixer,
            trim,
            draw,
            sharing,
            events,
            image: RefCell::default(),
            shown_menu: RefCell::default(),
            shares_screenshot: Cell::default(),
            narrow: Cell::default(),
        }
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }

    pub fn commands(&self) -> &gtk::Box {
        &self.commands
    }

    pub fn connect(&self, run: impl Fn(Event) + 'static) {
        self.events.connect(run);
    }

    /// Arranges the page for a window with little width.
    pub fn set_narrow(&self, narrow: bool) {
        self.narrow.set(narrow);
        for row in [&self.trim.root, &self.draw.root] {
            row.set_orientation(if narrow {
                gtk::Orientation::Vertical
            } else {
                gtk::Orientation::Horizontal
            });
        }
        self.favorite.set_visible(!narrow);
        self.copy.set_visible(!narrow);
    }

    /// Lets go of the last clip.
    pub fn clear(&self) {
        self.image.take();
        self.picture.set_paintable(gdk::Paintable::NONE);
        self.shown_menu.take();
    }

    pub fn show(&self, open: &Open, favorite: bool) {
        let has_focus = |widget: &gtk::Widget| {
            let flags = widget.state_flags();
            flags.contains(gtk::StateFlags::FOCUS_WITHIN)
        };
        // Otherwise the focus would go to the start of the window.
        let loses_focus = !open.can_share() && has_focus(self.share.upcast_ref())
            || open.sharing.is_none() && has_focus(self.sharing.root.upcast_ref());
        self.events.show(|| {
            if loses_focus {
                self.focus_target(open).grab_focus();
            }
            self.show_commands(open, favorite);
            self.show_stage(open);
            self.show_player(open);
            self.trim.root.set_visible(open.edit.is_some());
            if let Some(edit) = &open.edit {
                self.trim.show(edit, open.can_save());
            }
            self.draw.root.set_visible(open.drawing.is_some());
            if let Some(drawing) = &open.drawing {
                self.draw.show(drawing, open.busy, open.can_save_marks());
            }
            self.sharing.root.set_visible(open.sharing.is_some());
            if let Some(sharing) = &open.sharing {
                self.sharing.show(sharing);
            }
        });
    }

    fn show_commands(&self, open: &Open, favorite: bool) {
        let screenshot = open.clip.screenshot();
        self.favorite.set_icon_name(if favorite {
            "starred-symbolic"
        } else {
            "star-new-symbolic"
        });
        self.favorite
            .set_tooltip_text(Some(favorite_label(favorite)));
        self.edit.set_visible(open.has_player() || screenshot);
        self.share.set_visible(open.has_player() || screenshot);
        self.share.set_sensitive(open.can_share());
        if self.shares_screenshot.replace(Some(screenshot)) != Some(screenshot) {
            let targets = if screenshot {
                &Target::SCREENSHOT[..]
            } else {
                &Target::ALL
            };
            let menu = gio::Menu::new();
            for target in targets {
                let index = Target::ALL.iter().position(|other| other == target);
                let index = index.expect("all targets are there") as u32;
                let label = match target {
                    Target::Upload => "Upload and Copy Link".into(),
                    Target::Discord(_) | Target::Gif => target.label(),
                };
                let item = gio::MenuItem::new(Some(&label), None);
                let action = format!("win.{SHARE}");
                item.set_action_and_target_value(Some(&action), Some(&index.to_variant()));
                menu.append_item(&item);
            }
            self.share.set_menu_model(Some(&menu));
        }

        let menu = Menu {
            path: open.clip.path.clone(),
            screenshot,
            missing_tracks: open.missing_tracks(),
            narrow: self.narrow.get().then_some(favorite),
        };
        if self.shown_menu.borrow().as_ref() != Some(&menu) {
            let path = open.clip.path.to_variant();
            self.favorite.set_action_target_value(Some(&path));
            self.menu.set_menu_model(Some(&menu.build()));
            self.shown_menu.replace(Some(menu));
        }
    }

    fn show_stage(&self, open: &Open) {
        let kind = if open.clip.screenshot() {
            "Screenshot"
        } else {
            "Video"
        };
        let name = format!("{kind} {}", open.clip.display_title());
        self.picture.set_alternative_text(Some(&name));
        // Without a player the picture takes the keyboard focus, so the page's keys still work.
        self.picture.set_focusable(!open.has_player());
        self.picture
            .set_opacity(if open.problem.is_none() { 1.0 } else { 0.0 });

        let drawn = open.drawing.as_ref().map(|drawing| &drawing.image);
        let image = drawn.or(open.image.as_ref());
        let mut shown = self.image.borrow_mut();
        let same = match (image, &*shown) {
            (Some(image), Some(shown)) => Rc::ptr_eq(image, shown),
            (None, None) => true,
            _ => false,
        };
        if !same {
            let texture = image.map(|image| texture(image, open.clip.screenshot()));
            self.picture.set_paintable(texture.as_ref());
            *shown = image.cloned();
        }
        drop(shown);

        if self.problem.label() != open.problem.as_deref().unwrap_or_default() {
            self.problem
                .set_label(open.problem.as_deref().unwrap_or_default());
        }
        self.problem.set_visible(open.problem.is_some());
        let loading = open.problem.is_none() && image.is_none();
        self.spinner.set_visible(loading);
        self.spinner.set_spinning(loading);
        self.canvas.widget().set_visible(open.drawing.is_some());
        if let Some(drawing) = &open.drawing {
            self.canvas.show(drawing, !open.busy);
        }
    }

    fn show_player(&self, open: &Open) {
        self.player.set_visible(open.has_player());
        if !open.has_player() {
            return;
        }
        let (icon, label) = if open.playing {
            ("media-playback-pause-symbolic", "Pause")
        } else {
            ("media-playback-start-symbolic", "Play")
        };
        self.play.set_icon_name(icon);
        self.play.set_tooltip_text(Some(label));

        let duration = open.duration();
        let time = format!(
            "{} / {}",
            clips::format_duration(open.position),
            clips::format_duration(duration)
        );
        if self.time.label() != time {
            self.time.set_label(&time);
            self.position
                .update_property(&[accessible::Property::ValueText(&time)]);
        }
        self.position.set_visible(open.edit.is_none());
        self.timeline.set_visible(open.edit.is_some());
        if let Some(edit) = &open.edit {
            self.timeline.set_sensitive(!edit.saving);
            self.timeline.show(timeline::State {
                duration,
                range: edit.range,
                position: open.position,
                frames: open.strip.clone(),
            });
        } else {
            self.position.set_sensitive(open.info.is_some());
            self.position.set_range(0.0, duration.max(f64::EPSILON));
            self.position.set_value(open.position);
        }
        self.mixer.show(&open.mixer);
    }

    /// What the page is about now. Moving the focus there can send an event at once, so the caller
    /// must not hold the state then.
    pub fn focus_target(&self, open: &Open) -> gtk::Widget {
        if open.edit.is_some() {
            self.timeline.start_handle()
        } else if open.drawing.as_ref().is_some_and(Drawing::is_typing) {
            self.canvas.entry()
        } else if open.has_player() {
            self.play.clone().upcast()
        } else {
            self.picture.clone().upcast()
        }
    }

    pub fn focus_picture(&self) {
        self.picture.grab_focus();
    }
}

/// Whether an event starts to draw, which takes the focus from a text box.
pub fn is_press(event: &Event) -> bool {
    matches!(event, Event::Mark(Change::Press(..)))
}

pub fn texture(image: &Bgra, has_alpha: bool) -> gdk::Texture {
    let format = if has_alpha {
        gdk::MemoryFormat::B8g8r8a8
    } else {
        gdk::MemoryFormat::B8g8r8x8
    };
    gdk::MemoryTexture::new(
        image.width as i32,
        image.height as i32,
        format,
        &glib::Bytes::from(&image.pixels),
        image.width as usize * 4,
    )
    .upcast()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: gdk::ModifierType = gdk::ModifierType::empty();
    const CONTROL: gdk::ModifierType = gdk::ModifierType::CONTROL_MASK;

    #[test]
    fn letters_choose_a_tool_only_while_drawing() {
        assert_eq!(command(gdk::Key::p, NONE, false), None);
        let pen = Some(Command::Tool(Tool::Pen));
        assert_eq!(command(gdk::Key::p, NONE, true), pen);
        assert_eq!(command(gdk::Key::P, NONE, true), pen);
        assert_eq!(command(gdk::Key::p, CONTROL, true), None);
    }

    #[test]
    fn undo_works_only_while_drawing() {
        let redo = CONTROL | gdk::ModifierType::SHIFT_MASK;
        for (key, held, expected) in [
            (gdk::Key::z, CONTROL, Command::Undo),
            (gdk::Key::Z, redo, Command::Redo),
            (gdk::Key::y, CONTROL, Command::Redo),
        ] {
            assert_eq!(command(key, held, true), Some(expected));
            assert_eq!(command(key, held, false), None);
        }
    }

    #[test]
    fn only_seeking_repeats_while_a_key_is_held() {
        for (key, held) in [
            (gdk::Key::space, NONE),
            (gdk::Key::Escape, NONE),
            (gdk::Key::Delete, NONE),
            (gdk::Key::F2, NONE),
            (gdk::Key::c, CONTROL),
            (gdk::Key::s, CONTROL),
        ] {
            assert!(!command(key, held, false).unwrap().repeats());
        }
        assert!(command(gdk::Key::Left, NONE, false).unwrap().repeats());
        assert_eq!(command(gdk::Key::Left, CONTROL, false), None);
    }
}
