use std::cell::{OnceCell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use chroma_overlay::upload::Sent;
use gtk::accessible;

use super::icons;
use super::widgets::Preview;
use crate::shared::image::Thumbnail;
use crate::shared::uploads::{EMPTY_TEXT, Event, Uploads, details};

const CARD_WIDTH: i32 = 220;
const GAP: u32 = 12;
const MARGIN: i32 = 12;

type Run = Rc<OnceCell<Box<dyn Fn(Event)>>>;

struct UploadCard {
    id: String,
    root: gtk::FlowBoxChild,
    placeholder: gtk::Image,
    picture: gtk::Picture,
    details: gtk::Label,
    copy: gtk::Button,
    name: String,
}

impl UploadCard {
    fn new(sent: &Sent, run: &Run) -> Self {
        let placeholder = gtk::Image::builder()
            .icon_name(if sent.clip {
                "video-x-generic-symbolic"
            } else {
                "image-x-generic-symbolic"
            })
            .pixel_size(32)
            .css_classes(["dim-label"])
            .build();
        let picture = gtk::Picture::builder()
            .content_fit(gtk::ContentFit::Contain)
            .can_shrink(true)
            .build();
        // Nothing plays over an upload.
        let playing = gtk::Picture::builder().visible(false).build();
        let progress = gtk::ProgressBar::builder().visible(false).build();
        let preview = Preview::new(&placeholder, &picture, &playing, &progress);
        let label = |text: &str, classes: &[&str]| {
            gtk::Label::builder()
                .label(text)
                .tooltip_text(text)
                .css_classes(classes.to_vec())
                .xalign(0.0)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                // A long name must not make the cards wider.
                .max_width_chars(1)
                .build()
        };
        let details = label("", &["caption", "dim-label"]);
        let button = |button: gtk::Button, event: fn(String) -> Event| {
            let (run, id) = (Rc::clone(run), sent.id.clone());
            button.connect_clicked(move |_| {
                if let Some(run) = run.get() {
                    run(event(id.clone()));
                }
            });
            button
        };
        let icon = |icon: &gtk::Image, tooltip: &str, name: String, event| {
            let new = gtk::Button::builder()
                .child(icon)
                .tooltip_text(tooltip)
                .css_classes(["flat"])
                .build();
            new.update_property(&[accessible::Property::Label(&name)]);
            button(new, event)
        };
        let copy = button(gtk::Button::builder().hexpand(true).build(), Event::Copy);
        let name = &sent.name;
        let open = icon(
            &icons::external_link(),
            "Open in Browser",
            format!("Open {name} in the Browser"),
            Event::Visit,
        );
        let remove = icon(
            &gtk::Image::from_icon_name("list-remove-symbolic"),
            "Remove From List",
            format!("Remove {name} From the List"),
            Event::AskToRemove,
        );
        let buttons = gtk::Box::builder().spacing(6).margin_top(6).build();
        buttons.append(&copy);
        buttons.append(&open);
        buttons.append(&remove);
        let text = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(3)
            .margin_top(9)
            .margin_bottom(9)
            .margin_start(MARGIN)
            .margin_end(MARGIN)
            .build();
        text.append(&label(name, &[]));
        text.append(&details);
        text.append(&buttons);
        let face = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .css_classes(["card"])
            .overflow(gtk::Overflow::Hidden)
            .valign(gtk::Align::Start)
            .width_request(CARD_WIDTH)
            .build();
        face.append(&preview);
        face.append(&text);
        let root = gtk::FlowBoxChild::builder()
            .child(&face)
            // Only its buttons do something.
            .focusable(false)
            .build();
        root.update_property(&[accessible::Property::Label(name)]);
        Self {
            id: sent.id.clone(),
            root,
            placeholder,
            picture,
            details,
            copy,
            name: name.clone(),
        }
    }

    fn show(&self, sent: &Sent, picture: Option<&Thumbnail>, copied: bool) {
        self.placeholder.set_visible(picture.is_none());
        self.picture.set_paintable(picture);
        let details = details(sent);
        self.details.set_label(&details);
        self.details.set_tooltip_text(Some(&details));
        let label = if copied { "Copied" } else { "Copy Link" };
        self.copy.set_label(label);
        let name = format!("{label}: {}", self.name);
        self.copy
            .update_property(&[accessible::Property::Label(&name)]);
    }
}

/// The page of uploads, which shows either a message or their pictures.
pub struct UploadsPage {
    pages: gtk::Stack,
    status: adw::StatusPage,
    scroll: gtk::ScrolledWindow,
    grid: gtk::FlowBox,
    more: gtk::Button,
    cards: RefCell<Vec<UploadCard>>,
    run: Run,
}

impl UploadsPage {
    pub fn new() -> Self {
        let run = Run::default();
        let grid = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .homogeneous(true)
            .column_spacing(GAP)
            .row_spacing(GAP)
            .max_children_per_line(12)
            .valign(gtk::Align::Start)
            .build();
        let more = gtk::Button::builder()
            .label("Show More")
            .halign(gtk::Align::Center)
            .css_classes(["pill"])
            // It goes away, and the page would scroll to whatever has the focus then.
            .focus_on_click(false)
            .build();
        let act = Rc::clone(&run);
        more.connect_clicked(move |_| {
            if let Some(run) = act.get() {
                run(Event::More);
            }
        });
        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2 * MARGIN)
            .margin_top(MARGIN)
            .margin_bottom(MARGIN)
            .margin_start(MARGIN)
            .margin_end(MARGIN)
            .build();
        content.append(&grid);
        content.append(&more);
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&content)
            .build();
        let status = adw::StatusPage::new();
        let pages = gtk::Stack::new();
        pages.add_child(&status);
        pages.add_child(&scroll);
        Self {
            pages,
            status,
            scroll,
            grid,
            more,
            cards: RefCell::default(),
            run,
        }
    }

    pub fn widget(&self) -> &gtk::Stack {
        &self.pages
    }

    pub fn connect(&self, run: impl Fn(Event) + 'static) {
        _ = self.run.set(Box::new(run));
    }

    pub fn show(&self, uploads: &Uploads) {
        let shown = uploads.shown();
        if shown.is_empty() {
            let (icon, title, text) = match &uploads.problem {
                Some(e) => (
                    "dialog-warning-symbolic",
                    "Couldn't Read Your Uploads",
                    e.as_str(),
                ),
                None if uploads.is_read() => {
                    ("send-to-symbolic", "Nothing Uploaded Yet", EMPTY_TEXT)
                }
                None => ("send-to-symbolic", "Loading Uploads", ""),
            };
            self.status.set_icon_name(Some(icon));
            self.status.set_title(title);
            self.status
                .set_description(Some(&gtk::glib::markup_escape_text(text)));
            self.pages.set_visible_child(&self.status);
        } else {
            self.pages.set_visible_child(&self.scroll);
        }
        // Cards that stay are kept, so that they keep the focus.
        let mut cards = self.cards.borrow_mut();
        let focused = if self.more.has_focus() {
            Some(cards.len())
        } else {
            let focused = |card: &UploadCard| card.root.focus_child().is_some();
            let index = cards.iter().position(focused);
            index.filter(|index| shown.iter().all(|sent| sent.id != cards[*index].id))
        };
        cards.retain(|card| {
            let stays = shown.iter().any(|sent| sent.id == card.id);
            if !stays {
                self.grid.remove(&card.root);
            }
            stays
        });
        for (index, sent) in shown.iter().enumerate() {
            if cards.get(index).is_none_or(|card| card.id != sent.id) {
                let card = UploadCard::new(sent, &self.run);
                self.grid.insert(&card.root, index as i32);
                cards.insert(index, card);
            }
            let copied = uploads.copied.as_ref() == Some(&sent.id);
            cards[index].show(sent, uploads.picture(&sent.id), copied);
        }
        if let Some(index) = focused
            && let Some(last) = cards.len().checked_sub(1)
        {
            let next = cards[index.min(last)].copy.clone();
            // A new card can only be scrolled to after it has a place.
            gtk::glib::idle_add_local_once(move || _ = next.grab_focus());
        }
        self.more.set_visible(uploads.has_more());
    }
}
