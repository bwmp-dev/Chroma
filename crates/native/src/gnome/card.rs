use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib::{self, clone};
use gtk::{accessible, gdk, gio};
use library::clips::{self, Clip};
use library::session::ClipAction;
use library::thumbnail::Cached;

use super::widgets::Preview;

const CLIP_ICON: &str = "video-x-generic-symbolic";
const SCREENSHOT_ICON: &str = "image-x-generic-symbolic";

/// The sections of a card's menu: each action, its label and its key.
const MENU: [&[(ClipAction, &str, Option<&str>)]; 2] = [
    &[
        (ClipAction::Open, "Open", Some("Return")),
        (ClipAction::Copy, "Copy", Some("<Control>c")),
        (ClipAction::Reveal, "Show in Files", None),
    ],
    &[
        (ClipAction::Rename, "Rename…", Some("F2")),
        (ClipAction::Delete, "Move to Trash", Some("Delete")),
    ],
];

/// The window's actions for the menu, which take the path of the clip.
pub fn menu_actions() -> impl Iterator<Item = (ClipAction, String)> {
    let items = MENU.into_iter().flatten();
    items.map(|(action, ..)| (*action, format!("clip-{action:?}").to_lowercase()))
}

/// The menu of a clip, which acts on this path whatever its card shows by then.
pub fn menu(path: &Path) -> gio::Menu {
    let mut names = menu_actions().map(|(_, name)| name);
    let menu = gio::Menu::new();
    for items in MENU {
        let section = gio::Menu::new();
        for ((_, label, key), name) in items.iter().zip(&mut names) {
            let item = gio::MenuItem::new(Some(label), None);
            let action = format!("win.{name}");
            item.set_action_and_target_value(Some(&action), Some(&path.to_variant()));
            if let Some(key) = key {
                item.set_attribute_value("accel", Some(&key.to_variant()));
            }
            section.append_item(&item);
        }
        menu.append_section(None, &section);
    }
    menu
}

pub const FAVORITE_SELECTION: &str = "selection-favorite";
pub const MOVE_SELECTION: &str = "selection-move";
pub const JOIN_SELECTION: &str = "selection-join";
pub const DELETE_SELECTION: &str = "selection-delete";

/// The menu of all selected clips.
pub fn selection_menu(all_favorites: bool) -> gio::Menu {
    let favorite = favorite_label(all_favorites);
    let menu = gio::Menu::new();
    for items in [
        &[
            (favorite, FAVORITE_SELECTION, None),
            ("Join into One Clip", JOIN_SELECTION, None),
            ("Move to Folder…", MOVE_SELECTION, None),
        ][..],
        &[("Move to Trash", DELETE_SELECTION, Some("Delete"))],
    ] {
        let section = gio::Menu::new();
        for (label, name, key) in items {
            let item = gio::MenuItem::new(Some(label), Some(&format!("win.{name}")));
            if let Some(key) = key {
                item.set_attribute_value("accel", Some(&key.to_variant()));
            }
            section.append_item(&item);
        }
        menu.append_section(None, &section);
    }
    menu
}

pub fn favorite_label(favorite: bool) -> &'static str {
    if favorite {
        "Remove from Favorites"
    } else {
        "Add to Favorites"
    }
}

fn accessible_name(clip: &Clip) -> String {
    let kind = if clip.screenshot() {
        "screenshot"
    } else {
        "clip"
    };
    format!("{} {kind}", clip.display_title())
}

fn details(clip: &Clip, duration: Option<f64>) -> String {
    let size = clip.size_label();
    match duration {
        Some(duration) => format!("{} · {size}", clips::format_duration(duration)),
        None => size,
    }
}

/// What the user does to a card, with its clip at that time.
pub enum Event {
    Focused,
    /// A click with neither Shift nor Ctrl.
    Click,
    /// A click with Ctrl, or with Shift for a range.
    Pick {
        range: bool,
    },
    /// A click on the check box, with Shift for a range.
    Check {
        range: bool,
    },
    Favorite,
    /// The pointer moves over it.
    Hover,
    Leave,
    Open,
    /// Open the menu here, in the coordinates of `Card::widget`.
    Menu(f64, f64),
}

/// Where and when a card was pressed. GTK doesn't count a second press if the first one made the list
/// scroll, because it is at another place of the card then.
#[derive(Clone, Copy)]
struct Press {
    time: u32,
    position: (f64, f64),
}

impl Press {
    fn of(click: &gtk::GestureClick) -> Option<Self> {
        let event = click.current_event()?;
        Some(Self {
            time: event.time(),
            position: event.position()?,
        })
    }

    fn repeats(self, last: Self, settings: &gtk::Settings) -> bool {
        let distance = f64::from(settings.gtk_double_click_distance());
        self.time.wrapping_sub(last.time) <= settings.gtk_double_click_time() as u32
            && (self.position.0 - last.position.0).abs() <= distance
            && (self.position.1 - last.position.1).abs() <= distance
    }
}

/// Whether a click with these keys held picks a card, and then whether it picks a range.
fn pick(held: gdk::ModifierType) -> Option<bool> {
    let range = held.contains(gdk::ModifierType::SHIFT_MASK);
    (range || held.contains(gdk::ModifierType::CONTROL_MASK)).then_some(range)
}

/// A clip or screenshot in the grid. The list reuses cards for other clips.
pub struct Card {
    root: gtk::Overlay,
    face: gtk::Box,
    placeholder: gtk::Image,
    picture: gtk::Picture,
    playing: gtk::Picture,
    progress: gtk::ProgressBar,
    text: gtk::Box,
    title: gtk::Label,
    details: gtk::Label,
    favorite: gtk::Button,
    check: gtk::CheckButton,
    /// What the check box shows, unless the user just clicked it.
    picked: Cell<bool>,
    /// Whether the check box is there without the pointer.
    shows_check: Cell<bool>,
    pointer: gtk::EventControllerMotion,
    clip: RefCell<Option<Clip>>,
    /// Whether the button shows the clip as a favorite, once it does.
    is_favorite: Cell<Option<bool>>,
}

impl Card {
    pub fn new(on_event: impl Fn(PathBuf, Event) + 'static) -> Rc<Self> {
        let placeholder = gtk::Image::builder()
            .pixel_size(32)
            .css_classes(["dim-label"])
            .accessible_role(gtk::AccessibleRole::Presentation)
            .build();
        let [picture, playing] = [true, false].map(|visible| {
            gtk::Picture::builder()
                .content_fit(gtk::ContentFit::Cover)
                .accessible_role(gtk::AccessibleRole::Presentation)
                .visible(visible)
                // Hiding it while it is pressed would confuse GTK.
                .can_target(false)
                .build()
        });
        let progress = gtk::ProgressBar::builder()
            .css_classes(["clip-progress"])
            .valign(gtk::Align::End)
            .accessible_role(gtk::AccessibleRole::Presentation)
            .visible(false)
            .build();
        let title = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .single_line_mode(true)
            .build();
        let details = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .single_line_mode(true)
            .css_classes(["caption", "dim-label"])
            .build();
        let text = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(3)
            .margin_top(9)
            .margin_bottom(9)
            .margin_start(12)
            .margin_end(12)
            .build();
        text.append(&title);
        text.append(&details);
        // Not a button, because one click only selects it.
        let face = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .css_classes(["card", "activatable"])
            .overflow(gtk::Overflow::Hidden)
            .focusable(true)
            .accessible_role(gtk::AccessibleRole::Button)
            .build();
        let preview = Preview::new(&placeholder, &picture, &playing, &progress);
        // Cards side by side may differ by a pixel in width, and so in height.
        preview.set_vexpand(true);
        face.append(&preview);
        face.append(&text);
        let favorite = gtk::Button::builder()
            .css_classes(["osd", "circular"])
            .halign(gtk::Align::End)
            .valign(gtk::Align::Start)
            .margin_top(6)
            .margin_end(6)
            .focus_on_click(false)
            .build();
        let root = gtk::Overlay::builder().child(&face).visible(false).build();
        root.add_overlay(&favorite);
        // The keyboard has Ctrl+Space instead.
        let check = gtk::CheckButton::builder()
            .css_classes(["selection-mode", "osd"])
            .halign(gtk::Align::Start)
            .valign(gtk::Align::Start)
            .margin_top(6)
            .margin_start(6)
            .focusable(false)
            .visible(false)
            .build();
        root.add_overlay(&check);

        let card = Rc::new(Self {
            root,
            face,
            placeholder,
            picture,
            playing,
            progress,
            text,
            title,
            details,
            favorite,
            check,
            picked: Cell::default(),
            shows_check: Cell::default(),
            pointer: gtk::EventControllerMotion::new(),
            clip: RefCell::default(),
            is_favorite: Cell::default(),
        });
        card.connect(Rc::new(on_event));
        card
    }

    fn connect(self: &Rc<Self>, on_event: Rc<dyn Fn(PathBuf, Event)>) {
        let send = clone!(
            #[weak(rename_to = this)]
            self,
            move |event| {
                let path = this.clip.borrow().as_ref().map(|clip| clip.path.clone());
                if let Some(path) = path {
                    on_event(path, event);
                }
            }
        );
        let focus = gtk::EventControllerFocus::new();
        focus.connect_enter({
            let send = send.clone();
            move |_| send(Event::Focused)
        });
        self.root.add_controller(focus);
        self.favorite.connect_clicked({
            let send = send.clone();
            move |_| send(Event::Favorite)
        });

        let click = gtk::GestureClick::new();
        let last = Cell::new(None::<Press>);
        click.connect_pressed(clone!(
            #[weak(rename_to = face)]
            self.face,
            #[strong]
            send,
            move |click, _, _, _| {
                let picks = pick(click.current_event_state());
                let press = Press::of(click).filter(|_| picks.is_none());
                let double = match (last.take(), press) {
                    (Some(last), Some(press)) => press.repeats(last, &face.settings()),
                    _ => false,
                };
                last.set(press.filter(|_| !double));
                if let Some(range) = picks {
                    // Before the focus makes this card the current one.
                    send(Event::Pick { range });
                }
                face.grab_focus();
                if double {
                    send(Event::Open);
                }
            }
        ));
        // Not when it is pressed, which may also open the menu of the selection by touch.
        click.connect_released({
            let send = send.clone();
            move |click, _, _, _| {
                if pick(click.current_event_state()).is_none() {
                    send(Event::Click);
                }
            }
        });
        self.face.add_controller(click);
        self.check.connect_toggled(clone!(
            #[weak(rename_to = this)]
            self,
            #[strong]
            send,
            move |check| {
                if check.is_active() == this.picked.get() {
                    return;
                }
                let keyboard = check
                    .display()
                    .default_seat()
                    .and_then(|seat| seat.keyboard());
                let held = keyboard.map(|keyboard| keyboard.modifier_state());
                let range = held.is_some_and(|held| held.contains(gdk::ModifierType::SHIFT_MASK));
                send(Event::Check { range });
            }
        ));
        self.pointer.connect_contains_pointer_notify(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.show_check()
        ));
        self.pointer.connect_motion({
            let send = send.clone();
            move |_, _, _| send(Event::Hover)
        });
        self.pointer.connect_leave({
            let send = send.clone();
            move |_| send(Event::Leave)
        });
        self.root.add_controller(self.pointer.clone());
        let secondary = gtk::GestureClick::builder()
            .button(gdk::BUTTON_SECONDARY)
            .build();
        secondary.connect_pressed({
            let send = send.clone();
            move |gesture, _, x, y| {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                send(Event::Menu(x, y));
            }
        });
        self.root.add_controller(secondary);
        let long_press = gtk::GestureLongPress::builder().touch_only(true).build();
        long_press.connect_pressed(move |gesture, x, y| {
            gesture.set_state(gtk::EventSequenceState::Claimed);
            send(Event::Menu(x, y));
        });
        self.root.add_controller(long_press);
    }

    /// Lets the user drag these files from the card to another app.
    pub fn connect_drag(self: &Rc<Self>, files: impl Fn(&Path) -> Vec<PathBuf> + 'static) {
        let drag = gtk::DragSource::builder()
            .actions(gdk::DragAction::COPY)
            .build();
        drag.connect_prepare(clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            None,
            move |drag, x, y| {
                // Before `files` stops the preview, as a changed card draws in the wrong place.
                let picture = gtk::WidgetPaintable::new(Some(&this.face)).current_image();
                let files = files(&this.clip()?.path);
                if files.is_empty() {
                    return None;
                }
                drag.set_icon(Some(&picture), x as i32, y as i32);
                let files: Vec<_> = files.iter().map(gio::File::for_path).collect();
                let files = gdk::FileList::from_array(&files);
                Some(gdk::ContentProvider::for_value(&files.to_value()))
            }
        ));
        self.face.add_controller(drag);
    }

    pub fn widget(&self) -> &gtk::Widget {
        self.root.upcast_ref()
    }

    pub fn allow_tooltip(&self, allow: bool) {
        self.text.set_has_tooltip(allow);
    }

    pub fn shows(&self, path: &Path) -> bool {
        self.clip
            .borrow()
            .as_ref()
            .is_some_and(|clip| clip.path == path)
    }

    pub fn clip(&self) -> Option<Clip> {
        self.clip.borrow().clone()
    }

    pub fn show(&self, clip: &Clip) {
        if !self.shows(&clip.path) {
            self.reset_gestures();
            self.show_playing(None);
        }
        let icon = if clip.screenshot() {
            SCREENSHOT_ICON
        } else {
            CLIP_ICON
        };
        self.placeholder.set_icon_name(Some(icon));
        self.title.set_label(&clip.display_title());
        // Not over the picture, where a clip plays.
        self.text.set_tooltip_text(Some(&clip.name));
        self.root.set_visible(true);
        let name = accessible_name(clip);
        self.face
            .update_property(&[accessible::Property::Label(&name)]);
        let name = format!("Select {}", clip.display_title());
        self.check
            .update_property(&[accessible::Property::Label(&name)]);
        self.clip.replace(Some(clip.clone()));
        self.is_favorite.take();
    }

    /// Lets go of the clip.
    pub fn clear(&self) {
        self.reset_gestures();
        self.clip.take();
        self.show_playing(None);
        self.picture.set_paintable(gdk::Paintable::NONE);
        self.root.set_visible(false);
    }

    /// Ends a click that began on another clip, so that it can't act on the next one.
    fn reset_gestures(&self) {
        for widget in [
            self.face.upcast_ref(),
            self.favorite.upcast_ref::<gtk::Widget>(),
        ] {
            for controller in widget
                .observe_controllers()
                .iter::<glib::Object>()
                .flatten()
            {
                if let Ok(gesture) = controller.downcast::<gtk::GestureClick>() {
                    gesture.reset();
                }
            }
        }
    }

    pub fn show_favorite(&self, favorite: bool) {
        let Some(clip) = self.clip() else {
            return;
        };
        if self.is_favorite.replace(Some(favorite)) == Some(favorite) {
            return;
        }
        let title = clip.display_title();
        let (icon, name) = if favorite {
            ("starred-symbolic", format!("Remove {title} from favorites"))
        } else {
            (
                // The outlined star is too faint on a picture.
                "star-new-symbolic",
                format!("Add {title} to favorites"),
            )
        };
        self.favorite.set_icon_name(icon);
        self.favorite
            .set_tooltip_text(Some(favorite_label(favorite)));
        self.favorite
            .update_property(&[accessible::Property::Label(&name)]);
    }

    /// A clip without a picture shows its icon.
    pub fn show_thumbnail(&self, thumbnail: Option<&Cached<gdk::Texture>>) {
        let Some(clip) = self.clip() else {
            return;
        };
        let image = thumbnail.and_then(|thumbnail| thumbnail.image.as_ref());
        self.picture.set_paintable(image);
        self.placeholder.set_visible(image.is_none());
        let details = details(&clip, thumbnail.and_then(|thumbnail| thumbnail.duration));
        self.details.set_label(&details);
        self.face
            .update_property(&[accessible::Property::Description(&details)]);
    }

    /// Shows a frame of the clip, at this fraction of it, over the picture.
    pub fn show_playing(&self, frame: Option<(gdk::Texture, f32)>) {
        self.playing.set_visible(frame.is_some());
        self.progress.set_visible(frame.is_some());
        self.playing
            .set_paintable(frame.as_ref().map(|(texture, _)| texture));
        if let Some((_, progress)) = frame {
            self.progress.set_fraction(progress.into());
        }
    }

    /// A focus ring goes away after some seconds, so the selected card looks like a selected item.
    pub fn show_selected(&self, selected: bool) {
        if selected {
            self.face.set_state_flags(gtk::StateFlags::SELECTED, false);
            self.face.add_css_class("view");
        } else {
            self.face.unset_state_flags(gtk::StateFlags::SELECTED);
            self.face.remove_css_class("view");
        }
    }

    /// Shows whether the clip is among the selected ones, and the check box also if it isn't.
    pub fn show_picked(&self, picked: bool, shows_check: bool) {
        self.picked.set(picked);
        self.check.set_active(picked);
        self.shows_check.set(shows_check);
        self.show_check();
    }

    fn show_check(&self) {
        self.check
            .set_visible(self.shows_check.get() || self.pointer.contains_pointer());
    }

    pub fn grab_focus(&self) -> bool {
        self.face.grab_focus()
    }

    pub fn on_favorite(&self) -> bool {
        self.favorite.has_focus()
    }

    /// Moves the keyboard focus between the card and its favorite button. Returns false if it is
    /// already on the last of them.
    pub fn tab(&self, forward: bool) -> bool {
        match (forward, self.on_favorite()) {
            (true, false) => self.favorite.grab_focus(),
            (false, true) => self.face.grab_focus(),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::time::SystemTime;

    use super::*;

    fn clip(name: &str) -> Clip {
        Clip {
            path: Path::new("/clips").join(name),
            name: name.into(),
            modified: SystemTime::UNIX_EPOCH,
            size: 1536,
        }
    }

    #[test]
    fn a_card_names_its_clip() {
        let recorded = clip("Fortnite_2026-12-02_21-14-02.mp4");
        assert_eq!(accessible_name(&recorded), "Fortnite · 21:14 clip");
        assert_eq!(details(&recorded, Some(21.6)), "0:22 · 1.5 KB");
        assert_eq!(accessible_name(&clip("a < b.png")), "a < b screenshot");
        assert_eq!(details(&clip("a.png"), None), "1.5 KB");
    }

    #[test]
    fn every_menu_item_acts_on_the_path_it_was_opened_for() {
        let path = Path::new("/clips").join(OsStr::from_bytes(b"\xff & <b>.png"));
        let menu = menu(&path);
        let mut items = Vec::new();
        for section in 0..menu.n_items() {
            let section = menu.item_link(section, "section").unwrap();
            for index in 0..section.n_items() {
                let value = |name| section.item_attribute_value(index, name, None).unwrap();
                let text = |name| value(name).get::<String>().unwrap();
                assert_eq!(value("target").get::<PathBuf>().unwrap(), path);
                items.push((text("label"), text("action")));
            }
        }
        let items: Vec<_> = items
            .iter()
            .map(|(label, action)| (label.as_str(), action.as_str()))
            .collect();
        assert_eq!(
            items,
            [
                ("Open", "win.clip-open"),
                ("Copy", "win.clip-copy"),
                ("Show in Files", "win.clip-reveal"),
                ("Rename…", "win.clip-rename"),
                ("Move to Trash", "win.clip-delete"),
            ]
        );
    }
}
