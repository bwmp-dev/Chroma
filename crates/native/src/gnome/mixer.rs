use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::accessible;
use gtk::glib::{Propagation, clone};

use super::details::Events;
use crate::shared::details::Event;
use crate::shared::mixer::{Level, Mixer};

/// The button that shows the levels of a clip's audio tracks.
pub struct MixerButton {
    button: gtk::MenuButton,
    spinner: gtk::Spinner,
    icon: gtk::Image,
    reset: gtk::Button,
    rows: gtk::Box,
    levels: RefCell<Vec<LevelRow>>,
    message: gtk::Label,
    events: Rc<Events>,
}

struct LevelRow {
    root: gtk::Box,
    mute: gtk::Button,
    label: gtk::Label,
    scale: gtk::Scale,
    percent: gtk::Label,
}

impl MixerButton {
    pub fn new(events: &Rc<Events>) -> Self {
        let title = gtk::Label::builder()
            .label("Audio Levels")
            .css_classes(["heading"])
            .xalign(0.0)
            .hexpand(true)
            .build();
        let reset = gtk::Button::builder()
            .label("Reset")
            .css_classes(["flat"])
            .build();
        reset.connect_clicked(events.callback(|_| Event::ResetLevels));
        let heading = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        heading.append(&title);
        heading.append(&reset);
        let rows = gtk::Box::new(gtk::Orientation::Vertical, 6);
        let message = gtk::Label::builder()
            .accessible_role(gtk::AccessibleRole::Status)
            .css_classes(["caption"])
            .xalign(0.0)
            .wrap(true)
            .max_width_chars(36)
            .build();
        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(6)
            .margin_end(6)
            .width_request(300)
            .build();
        content.append(&heading);
        content.append(&rows);
        content.append(&message);

        let icon = gtk::Image::from_icon_name("audio-volume-high-symbolic");
        let spinner = gtk::Spinner::new();
        let face = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        face.append(&icon);
        face.append(&spinner);
        let button = gtk::MenuButton::builder()
            .child(&face)
            .popover(&gtk::Popover::builder().child(&content).build())
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        Self {
            button,
            spinner,
            icon,
            reset,
            rows,
            levels: RefCell::default(),
            message,
            events: Rc::clone(events),
        }
    }

    pub fn widget(&self) -> &gtk::MenuButton {
        &self.button
    }

    pub fn show(&self, mixer: &Mixer) {
        let waiting = mixer.waiting.is_some();
        self.icon.set_visible(!waiting);
        self.spinner.set_visible(waiting);
        self.spinner.set_spinning(waiting);
        let label = if waiting {
            "Updating Audio Levels"
        } else {
            "Audio Levels"
        };
        self.button.set_tooltip_text(Some(label));
        self.button
            .update_property(&[accessible::Property::Label(label)]);
        self.reset
            .set_sensitive(mixer.levels.iter().any(|level| level.volume != 100));

        let mut rows = self.levels.borrow_mut();
        let kept = mixer.levels.len().min(rows.len());
        for row in rows.drain(kept..) {
            self.rows.remove(&row.root);
        }
        for index in rows.len()..mixer.levels.len() {
            let row = LevelRow::new(index, &self.events);
            self.rows.append(&row.root);
            rows.push(row);
        }
        for (row, level) in rows.iter().zip(&mixer.levels) {
            row.show(level);
        }

        self.message.set_label(mixer.message());
        let (class, other) = if mixer.error.is_some() {
            ("error", "dim-label")
        } else {
            ("dim-label", "error")
        };
        self.message.add_css_class(class);
        self.message.remove_css_class(other);
    }
}

impl LevelRow {
    fn new(index: usize, events: &Rc<Events>) -> Self {
        let mute = gtk::Button::builder().css_classes(["flat"]).build();
        mute.connect_clicked(events.callback(move |_| Event::Mute(index)));
        let label = gtk::Label::builder()
            .xalign(0.0)
            .width_chars(8)
            .max_width_chars(8)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 200.0, 1.0);
        scale.set_hexpand(true);
        scale.add_mark(100.0, gtk::PositionType::Bottom, None);
        scale.connect_change_value(clone!(
            #[strong]
            events,
            move |_, _, volume| {
                let volume = volume.clamp(0.0, 200.0).round() as u32;
                events.send(Event::Level(index, volume));
                Propagation::Stop
            }
        ));
        let percent = gtk::Label::builder()
            .css_classes(["numeric"])
            .xalign(1.0)
            .width_chars(4)
            .build();
        let root = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        root.append(&mute);
        root.append(&label);
        root.append(&scale);
        root.append(&percent);
        Self {
            root,
            mute,
            label,
            scale,
            percent,
        }
    }

    fn show(&self, level: &Level) {
        let muted = level.volume == 0;
        self.mute
            .set_icon_name(match (level.label == "Mic", muted) {
                (true, true) => "microphone-disabled-symbolic",
                (true, false) => "audio-input-microphone-symbolic",
                (false, true) => "audio-volume-muted-symbolic",
                (false, false) => "audio-volume-high-symbolic",
            });
        let mute = if muted { "Unmute" } else { "Mute" };
        self.mute.set_tooltip_text(Some(mute));
        let name = format!("{mute} {}", level.label);
        self.mute
            .update_property(&[accessible::Property::Label(&name)]);
        self.label.set_label(&level.label);
        self.scale.set_value(f64::from(level.volume));
        let percent = format!("{}%", level.volume);
        let name = format!("{} level", level.label);
        self.scale.update_property(&[
            accessible::Property::Label(&name),
            accessible::Property::ValueText(&percent),
        ]);
        self.percent.set_label(&percent);
    }
}
