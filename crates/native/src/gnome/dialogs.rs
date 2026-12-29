use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use adw::prelude::*;
use gtk::accessible;
use gtk::glib::{self, clone};
use library::batch::Removal;

use crate::shared::leaving::Loss;
use crate::shared::uploads::FORGET_TEXT;

const CANCEL: &str = "cancel";
const RENAME: &str = "rename";
const DELETE: &str = "delete";
pub const LEAVE: &str = "leave";

/// Asks for a clip's new name, and stays open until the clip has it.
pub struct RenameDialog {
    dialog: adw::AlertDialog,
    entry: gtk::Entry,
    error: gtk::Label,
    path: PathBuf,
    title: String,
    /// Whether the entered name is being given to the clip.
    renaming: Cell<bool>,
    /// Whether the last attempt to close it was the Rename button.
    submitted: Cell<bool>,
}

impl RenameDialog {
    pub fn new(path: PathBuf, title: &str, rename: impl Fn(&Path, String) + 'static) -> Rc<Self> {
        let entry = gtk::Entry::builder()
            .text(title)
            .activates_default(true)
            .build();
        entry.update_property(&[accessible::Property::Label("Name")]);
        let error = gtk::Label::builder()
            .css_classes(["error", "caption"])
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .visible(false)
            .build();
        let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
        content.append(&entry);
        content.append(&error);
        let dialog = adw::AlertDialog::builder()
            .heading("Rename")
            .extra_child(&content)
            .default_response(RENAME)
            .close_response(CANCEL)
            // Any response would close it, also one that fails.
            .can_close(false)
            .focus_widget(&entry)
            .build();
        dialog.add_responses(&[(CANCEL, "Cancel"), (RENAME, "Rename")]);
        dialog.set_response_appearance(RENAME, adw::ResponseAppearance::Suggested);

        let this = Rc::new(Self {
            dialog,
            entry,
            error,
            path,
            title: title.into(),
            renaming: Cell::new(false),
            submitted: Cell::new(false),
        });
        this.connect(rename);
        this
    }

    fn connect(self: &Rc<Self>, rename: impl Fn(&Path, String) + 'static) {
        self.entry.connect_changed(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                this.show_error(None);
                this.show_state();
            }
        ));
        self.dialog.connect_response(
            Some(RENAME),
            clone!(
                #[weak(rename_to = this)]
                self,
                move |_, _| {
                    // The title of a name that isn't valid text differs from the name itself.
                    if this.entry.text() == this.title {
                        return;
                    }
                    this.submitted.set(true);
                    this.renaming.set(true);
                    this.show_state();
                    rename(&this.path, this.entry.text().into());
                }
            ),
        );
        // Both buttons and Escape try to close it, and a button gives its response after that.
        self.dialog.connect_close_attempt(clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                this.submitted.set(false);
                glib::idle_add_local_once(clone!(
                    #[weak]
                    this,
                    move || {
                        if !this.submitted.get() {
                            this.dialog.force_close();
                        }
                    }
                ));
            }
        ));
    }

    pub fn dialog(&self) -> &adw::AlertDialog {
        &self.dialog
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether it waits for the result of a rename.
    pub fn is_renaming(&self) -> bool {
        self.renaming.get()
    }

    /// Closes the dialog, or says why the clip couldn't be renamed.
    pub fn finish(&self, error: Option<&str>) {
        self.renaming.set(false);
        self.show_state();
        if error.is_none() {
            self.dialog.force_close();
            return;
        }
        self.show_error(error);
        self.entry.grab_focus();
    }

    fn show_state(&self) {
        let renaming = self.renaming.get();
        let named = !self.entry.text().trim().is_empty();
        self.entry.set_editable(!renaming);
        self.dialog.set_response_enabled(RENAME, named && !renaming);
    }

    fn show_error(&self, error: Option<&str>) {
        self.error.set_label(error.unwrap_or_default());
        self.error.set_visible(error.is_some());
        let invalid = match error {
            Some(error) => {
                self.entry.add_css_class("error");
                self.entry
                    .announce(error, gtk::AccessibleAnnouncementPriority::High);
                gtk::AccessibleInvalidState::True
            }
            None => {
                self.entry.remove_css_class("error");
                gtk::AccessibleInvalidState::False
            }
        };
        self.entry
            .update_state(&[accessible::State::Invalid(invalid)]);
    }
}

/// Asks before something is lost. The caller handles the response `LEAVE`.
pub fn leave(loss: Loss) -> adw::AlertDialog {
    let dialog = adw::AlertDialog::builder()
        .default_response(CANCEL)
        .close_response(CANCEL)
        .build();
    dialog.add_responses(&[(CANCEL, ""), (LEAVE, "")]);
    dialog.set_response_appearance(LEAVE, adw::ResponseAppearance::Destructive);
    describe_loss(&dialog, loss);
    dialog
}

pub fn describe_loss(dialog: &adw::AlertDialog, loss: Loss) {
    const UPLOAD: &str =
        "The upload can't be canceled, so the file may still be added to your uploads.";
    let (heading, body, leave, stay) = match loss {
        Loss::Marks => (
            "Discard Changes?",
            "Your changes aren't saved yet.".into(),
            "Discard",
            "Keep Editing",
        ),
        Loss::Settings => (
            "Discard Changes?",
            "Your changes aren't applied yet.".into(),
            "Discard",
            "Keep Editing",
        ),
        Loss::Export => (
            "Stop Sharing?",
            "The copy to share isn't finished yet.".into(),
            "Stop Sharing",
            "Keep Sharing",
        ),
        Loss::Upload => ("Leave During Upload?", UPLOAD.to_string(), "Leave", "Stay"),
        Loss::MarksAndUpload => (
            "Discard Changes and Leave?",
            format!("Your changes aren't saved yet. {UPLOAD}"),
            "Leave",
            "Stay",
        ),
    };
    dialog.set_heading(Some(heading));
    dialog.set_body(&body);
    dialog.set_response_label(LEAVE, leave);
    dialog.set_response_label(CANCEL, stay);
}

pub fn delete(title: &str, delete: impl Fn() + 'static) -> adw::AlertDialog {
    confirm_delete(&format!("\"{title}\""), delete)
}

/// Asks before an upload is moved to the trash of its account.
pub fn remove_upload(name: &str, remove: impl Fn() + 'static) -> adw::AlertDialog {
    let dialog = confirm_delete("", remove);
    dialog.set_heading(Some(&format!("Move \"{name}\" to Trash?")));
    dialog
}

/// Asks before an upload is removed from the list.
pub fn forget_upload(name: &str, forget: impl Fn() + 'static) -> adw::AlertDialog {
    let dialog = confirm_delete("", forget);
    dialog.set_heading(Some(&format!("Remove \"{name}\" From This List?")));
    dialog.set_body(FORGET_TEXT);
    dialog.set_response_label(DELETE, "Remove");
    dialog
}

/// Asks about several clips, and whether to include the favorites among them.
pub fn delete_selected(removal: Removal, delete: impl Fn(&Removal) + 'static) -> adw::AlertDialog {
    let removal = Rc::new(RefCell::new(removal));
    let confirmed = Rc::clone(&removal);
    let dialog = confirm_delete("", move || delete(&confirmed.borrow()));
    let show = |dialog: &adw::AlertDialog, removal: &Removal| {
        dialog.set_heading(Some(&heading(&removal.label())));
        dialog.set_body(&removal.note().unwrap_or_default());
        dialog.set_response_enabled(DELETE, removal.is_ready());
    };
    show(&dialog, &removal.borrow());
    let label = removal.borrow().favorites_label();
    if let Some(label) = label {
        let include = gtk::CheckButton::builder()
            .label(label)
            .halign(gtk::Align::Center)
            .build();
        include.connect_toggled(clone!(
            #[weak]
            dialog,
            move |include| {
                removal.borrow_mut().include_favorites = include.is_active();
                show(&dialog, &removal.borrow());
            }
        ));
        dialog.set_extra_child(Some(&include));
    }
    dialog
}

fn heading(what: &str) -> String {
    format!("Move {what} to the Trash?")
}

fn confirm_delete(what: &str, delete: impl Fn() + 'static) -> adw::AlertDialog {
    let dialog = adw::AlertDialog::builder()
        .heading(heading(what))
        .default_response(CANCEL)
        .close_response(CANCEL)
        .build();
    dialog.add_responses(&[(CANCEL, "Cancel"), (DELETE, "Move to Trash")]);
    dialog.set_response_appearance(DELETE, adw::ResponseAppearance::Destructive);
    dialog.connect_response(Some(DELETE), move |_, _| delete());
    dialog
}
