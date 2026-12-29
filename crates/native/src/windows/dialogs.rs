use std::path::PathBuf;

use library::batch::Removal;
use library::session;
use windows_reactor::*;

use super::library as grid;
use super::settings::Removal as UploadRemoval;
use super::shell::{Message, Shell};
use crate::shared::uploads::FORGET_TEXT;

/// The padding of WinUI's dialogs.
const PADDING: f64 = 24.0;

#[derive(Debug)]
pub enum Dialog {
    Rename {
        path: PathBuf,
        name: String,
        error: Option<String>,
    },
    Delete {
        path: PathBuf,
        title: String,
    },
    DeleteSelected(Removal),
    /// Asks before moving an upload to Trash. `Shell` acts on the answer.
    RemoveUpload(UploadRemoval),
    /// Asks before forgetting the upload with this ID and name. `Shell` acts on the answer.
    ForgetUpload(String, String),
    /// Asks before leaving a page. `Shell` acts on the answer.
    Leave(Loss),
}

pub use crate::shared::leaving::Loss;

#[derive(Default)]
pub struct Dialogs {
    /// Kept after closing, because it stays visible while it fades out.
    shown: Option<Dialog>,
    open: bool,
    /// The clip being renamed, which goes on when its dialog is closed.
    renaming: Option<PathBuf>,
}

pub enum Event {
    Name(String),
    /// Rename to the entered name.
    Submit,
    Cancel,
    IncludeFavorites(bool),
    /// Windows closed the dialog.
    Closed(ContentDialogResult),
}

impl Dialogs {
    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn show(&mut self, dialog: Dialog) {
        if !self.open {
            self.shown = Some(dialog);
            self.open = true;
        }
    }

    /// Shows a dialog even in place of an open one.
    pub fn interrupt(&mut self, dialog: Dialog) {
        self.shown = Some(dialog);
        self.open = true;
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    pub fn removal(&self) -> Option<&UploadRemoval> {
        match &self.shown {
            Some(Dialog::RemoveUpload(removal)) if self.open => Some(removal),
            _ => None,
        }
    }

    /// The ID of the upload that the user is asked about.
    pub fn forgotten(&self) -> Option<&String> {
        match &self.shown {
            Some(Dialog::ForgetUpload(id, _)) if self.open => Some(id),
            _ => None,
        }
    }

    pub fn handle(&mut self, event: Event) -> Option<session::Event> {
        if !self.open {
            return None;
        }
        match (event, self.shown.as_mut()?) {
            (Event::Name(text), Dialog::Rename { name, error, .. }) if *name != text => {
                *name = text;
                *error = None;
            }
            (Event::Submit, Dialog::Rename { path, name, .. }) if self.renaming.is_none() => {
                self.renaming = Some(path.clone());
                return Some(session::Event::Rename(path.clone(), name.clone()));
            }
            (Event::Closed(ContentDialogResult::Primary), Dialog::Delete { path, .. }) => {
                self.open = false;
                return Some(session::Event::Delete(path.clone()));
            }
            (Event::IncludeFavorites(include), Dialog::DeleteSelected(removal)) => {
                removal.include_favorites = include;
            }
            (Event::Closed(ContentDialogResult::Primary), Dialog::DeleteSelected(removal))
                if removal.is_ready() =>
            {
                self.open = false;
                return Some(session::Event::Batch(removal.batch(), removal.clips()));
            }
            (Event::Cancel | Event::Closed(_), _) => self.open = false,
            _ => {}
        }
        None
    }

    /// Closes the dialog of a finished rename, or shows why it failed. Returns the error if that
    /// dialog is no longer open.
    pub fn renamed(&mut self, failure: Option<String>) -> Option<String> {
        let renamed = self.renaming.take();
        match &mut self.shown {
            Some(Dialog::Rename { path, error, .. })
                if self.open && renamed.as_ref() == Some(path) =>
            {
                self.open = failure.is_some();
                *error = failure;
                None
            }
            _ => failure,
        }
    }

    pub fn view(&self, context: &ViewContext<Shell>) -> ContentDialog {
        let dialog = ContentDialog::new()
            .is_open(self.open)
            .on_closed(context.callback(|result| message(Event::Closed(result))));
        match &self.shown {
            None => dialog,
            Some(Dialog::Rename { name, error, .. }) => dialog.title("Rename").content(
                rename_content(name, error.as_deref(), self.renaming.is_some(), context),
            ),
            Some(Dialog::Delete { title, .. }) => dialog
                .title(format!("Move \"{title}\" to the Recycle Bin?"))
                .primary_button_text("Delete")
                .close_button_text("Cancel")
                .default_button(ContentDialogButton::Close),
            Some(Dialog::DeleteSelected(removal)) => dialog
                .title(format!("Move {} to the Recycle Bin?", removal.label()))
                .content(removal_content(removal, context))
                .primary_button_text("Delete")
                .is_primary_button_enabled(removal.is_ready())
                .close_button_text("Cancel")
                .default_button(ContentDialogButton::Close),
            Some(Dialog::RemoveUpload(removal)) => dialog
                .title(format!("Move \"{}\" to Trash?", removal.name))
                .primary_button_text("Move to Trash")
                .close_button_text("Cancel")
                .default_button(ContentDialogButton::Close),
            Some(Dialog::ForgetUpload(_, name)) => dialog
                .title(format!("Remove \"{name}\" from this list?"))
                .content(
                    TextBlock::new()
                        .text(FORGET_TEXT)
                        .text_wrapping(TextWrapping::Wrap),
                )
                .primary_button_text("Remove")
                .close_button_text("Cancel")
                .default_button(ContentDialogButton::Close),
            Some(Dialog::Leave(loss)) => {
                let (title, text, leave, stay) = match loss {
                    Loss::Marks => (
                        "Discard your changes?",
                        "They aren't saved yet.",
                        "Discard",
                        "Keep editing",
                    ),
                    Loss::Settings => (
                        "Discard your changes?",
                        "They aren't applied yet.",
                        "Discard",
                        "Keep editing",
                    ),
                    Loss::Export => (
                        "Stop sharing this clip?",
                        "The copy to share isn't finished yet.",
                        "Stop and leave",
                        "Keep sharing",
                    ),
                    Loss::Upload => (
                        "Leave during the upload?",
                        "The upload can't be cancelled, so the file may still be added to your \
                         uploads.",
                        "Leave",
                        "Stay",
                    ),
                    Loss::MarksAndUpload => (
                        "Leave and discard your changes?",
                        "They aren't saved yet. The upload can't be cancelled, so the file may \
                         still be added to your uploads.",
                        "Leave",
                        "Stay",
                    ),
                };
                dialog
                    .title(title)
                    .content(
                        TextBlock::new()
                            .text(text)
                            .text_wrapping(TextWrapping::Wrap),
                    )
                    .primary_button_text(leave)
                    .close_button_text(stay)
                    .default_button(ContentDialogButton::Close)
            }
        }
    }
}

fn message(event: Event) -> Message {
    Message::Library(grid::Event::Dialog(event))
}

fn removal_content(removal: &Removal, context: &ViewContext<Shell>) -> View {
    let note = removal.note().map(|note| {
        let note = TextBlock::new()
            .text(note)
            .text_wrapping(TextWrapping::Wrap);
        keyed("note", note)
    });
    let choice = removal.favorites_label().map(|label| {
        let choice = CheckBox::new()
            .is_checked(removal.include_favorites)
            .on_is_checked_changed(context.callback(|include: Option<bool>| {
                message(Event::IncludeFavorites(include == Some(true)))
            }))
            .content(label);
        keyed("favorites", choice)
    });
    StackPanel::new()
        .spacing(8.0)
        .keyed_children(note.into_iter().chain(choice))
        .into()
}

/// The dialog's own buttons always close it, so these take their place and leave it open when
/// renaming fails.
fn rename_content(
    name: &str,
    error: Option<&str>,
    saving: bool,
    context: &ViewContext<Shell>,
) -> View {
    let submit = context.callback(|()| message(Event::Submit));
    let on_enter = submit.clone();
    let mut parts: Vec<View> =
        vec![
            Border::new()
                .on_preview_key_down(RoutedCallback::new(move |event: KeyEventInfo| {
                    let enter = event.key == VirtualKey::ENTER;
                    if enter && !event.status.was_down {
                        on_enter.call(());
                    }
                    enter
                }))
                .content(
                    TextBox::new()
                        .automation_name("Name")
                        .text(name)
                        .is_read_only(saving)
                        .on_text_changed(context.callback(|text: std::rc::Rc<str>| {
                            message(Event::Name(text.to_string()))
                        })),
                )
                .into(),
        ];
    if let Some(error) = error {
        parts.push(
            TextBlock::new()
                .text(error)
                .foreground(ThemeBrush::SystemCritical)
                .text_wrapping(TextWrapping::Wrap)
                .margin(Thickness::new(0.0, 8.0, 0.0, 0.0))
                .automation_live_setting(AutomationLiveSetting::Assertive)
                .into(),
        );
    }
    let button = |label, column| {
        Button::new()
            .content(label)
            .grid_column(column)
            .horizontal_alignment(HorizontalAlignment::Stretch)
    };
    parts.push(
        Border::new()
            .margin(Thickness::new(-PADDING, PADDING, -PADDING, -PADDING))
            .padding(PADDING)
            .background(ThemeBrush::SolidBackground)
            .border_brush(ThemeBrush::CardStroke)
            .border_thickness(Thickness::new(0.0, 1.0, 0.0, 0.0))
            .content(
                Grid::new()
                    .columns([GridLength::STAR, GridLength::STAR])
                    .column_spacing(8.0)
                    .children((
                        button("Rename", 0)
                            .style(ButtonStyle::Accent)
                            .on_click(submit),
                        button("Cancel", 1).on_click(context.callback(|()| message(Event::Cancel))),
                    )),
            )
            .into(),
    );
    StackPanel::new().children(parts).into()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::time::SystemTime;

    use library::batch::Batch;
    use library::clips::Clip;

    use super::*;

    fn renaming() -> Dialogs {
        let mut dialogs = Dialogs::default();
        dialogs.show(Dialog::Rename {
            path: "a.png".into(),
            name: "a".into(),
            error: None,
        });
        dialogs
    }

    fn name_and_error(dialogs: &Dialogs) -> (&str, Option<&str>) {
        let Some(Dialog::Rename { name, error, .. }) = &dialogs.shown else {
            panic!("the rename dialog is shown");
        };
        (name, error.as_deref())
    }

    #[test]
    fn a_name_is_submitted_once() {
        let mut dialogs = renaming();
        assert!(dialogs.handle(Event::Name(" b ".into())).is_none());
        let Some(session::Event::Rename(path, name)) = dialogs.handle(Event::Submit) else {
            panic!("the name is submitted");
        };
        assert_eq!((path, name.as_str()), ("a.png".into(), " b "));
        assert!(dialogs.handle(Event::Submit).is_none());
        assert_eq!(dialogs.renamed(None), None);
        assert!(!dialogs.is_open());
        assert!(dialogs.handle(Event::Submit).is_none());
    }

    #[test]
    fn a_failed_rename_keeps_the_dialog_and_its_text() {
        let mut dialogs = renaming();
        dialogs.handle(Event::Name("a/b".into()));
        dialogs.handle(Event::Submit);
        assert_eq!(dialogs.renamed(Some("Names can't contain /".into())), None);
        assert!(dialogs.is_open());
        assert_eq!(
            name_and_error(&dialogs),
            ("a/b", Some("Names can't contain /"))
        );
        // The text box reports the text it was given.
        dialogs.handle(Event::Name("a/b".into()));
        assert!(name_and_error(&dialogs).1.is_some());
        dialogs.handle(Event::Name("ab".into()));
        assert_eq!(name_and_error(&dialogs), ("ab", None));
        assert!(dialogs.handle(Event::Submit).is_some());
    }

    #[test]
    fn a_closed_dialog_hands_its_late_error_back() {
        let mut dialogs = renaming();
        dialogs.handle(Event::Submit);
        dialogs.handle(Event::Closed(ContentDialogResult::None));
        assert!(!dialogs.is_open());
        assert_eq!(
            dialogs.renamed(Some("denied".into())),
            Some("denied".into())
        );
    }

    #[test]
    fn delete_is_confirmed_once() {
        let deleting = || {
            let mut dialogs = Dialogs::default();
            dialogs.show(Dialog::Delete {
                path: "a.png".into(),
                title: "a".into(),
            });
            dialogs
        };
        let mut dialogs = deleting();
        let confirm = || Event::Closed(ContentDialogResult::Primary);
        assert!(matches!(
            dialogs.handle(confirm()),
            Some(session::Event::Delete(path)) if path == *"a.png"
        ));
        assert!(dialogs.handle(confirm()).is_none());

        let mut dialogs = deleting();
        assert!(
            dialogs
                .handle(Event::Closed(ContentDialogResult::None))
                .is_none()
        );
        assert!(!dialogs.is_open());
    }

    #[test]
    fn favorites_are_deleted_only_when_included() {
        let clip = |name: &str| Clip {
            path: name.into(),
            name: name.into(),
            modified: SystemTime::UNIX_EPOCH,
            size: 0,
        };
        let favorites = HashSet::from(["b.png".to_string()]);
        let deleting = |names: &[&str]| {
            let mut dialogs = Dialogs::default();
            let clips = names.iter().map(|name| clip(name)).collect();
            dialogs.show(Dialog::DeleteSelected(Removal::new(clips, &favorites)));
            dialogs
        };
        let confirm = || Event::Closed(ContentDialogResult::Primary);
        let deleted = |event| match event {
            Some(session::Event::Batch(batch, clips)) => {
                let names = clips.into_iter().map(|clip| clip.name);
                Some((batch, names.collect::<Vec<_>>()))
            }
            _ => None,
        };

        let mut dialogs = deleting(&["a.png", "b.png"]);
        let kept = Batch::Delete { favorites: false };
        assert_eq!(
            deleted(dialogs.handle(confirm())),
            Some((kept, vec!["a.png".into()]))
        );
        let mut dialogs = deleting(&["a.png", "b.png"]);
        assert!(dialogs.handle(Event::IncludeFavorites(true)).is_none());
        let included = Batch::Delete { favorites: true };
        assert_eq!(
            deleted(dialogs.handle(confirm())),
            Some((included, vec!["a.png".into(), "b.png".into()]))
        );
        let mut dialogs = deleting(&["b.png"]);
        assert_eq!(deleted(dialogs.handle(confirm())), None);
    }

    #[test]
    fn an_open_dialog_is_not_replaced() {
        let mut dialogs = renaming();
        dialogs.show(Dialog::Delete {
            path: "b.png".into(),
            title: "b".into(),
        });
        assert_eq!(name_and_error(&dialogs), ("a", None));
    }
}
