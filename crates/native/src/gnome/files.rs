use std::path::{Path, PathBuf};
use std::sync::mpsc;

use adw::prelude::*;
use gtk::{gio, glib};

use crate::shared::Choose;

/// Asks the user for a file or folder, and waits for the answer. Must not be called on the
/// interface thread, which shows the dialog.
pub fn choose(what: Choose<'_>) -> Option<PathBuf> {
    let (title, accept, start) = match what {
        Choose::ClipsFolder(folder) => ("Clips Folder", "Select", Some(folder)),
        Choose::Picture(path) => ("Save Screenshot", "Save", Some(path)),
        Choose::Uploader => ("Import Uploader", "Import", None),
    };
    let start = start.map(Path::to_owned);
    let saves = matches!(what, Choose::Picture(_));
    let imports = matches!(what, Choose::Uploader);
    let (sender, receiver) = mpsc::channel();
    glib::MainContext::default().invoke(move || {
        let dialog = gtk::FileDialog::builder()
            .title(title)
            .accept_label(accept)
            .build();
        if imports {
            dialog.set_filters(Some(&uploader_filters()));
        }
        let answer = move |result: Result<gio::File, glib::Error>| {
            let path = match result {
                Ok(file) => file.path(),
                Err(e) => {
                    if !e.matches(gtk::DialogError::Dismissed) {
                        eprintln!("Couldn't choose a file: {e}");
                    }
                    None
                }
            };
            // The asking thread always waits for this.
            _ = sender.send(path);
        };
        let window = gio::Application::default()
            .and_downcast::<gtk::Application>()
            .and_then(|app| app.active_window());
        let window = window.as_ref();
        let cancel = gio::Cancellable::NONE;
        if saves {
            let start = start.unwrap_or_default();
            dialog.set_initial_file(Some(&gio::File::for_path(start)));
            dialog.save(window, cancel, answer);
        } else if let Some(folder) = start {
            dialog.set_initial_folder(Some(&gio::File::for_path(folder)));
            dialog.select_folder(window, cancel, answer);
        } else {
            dialog.open(window, cancel, answer);
        }
    });
    receiver.recv().ok().flatten()
}

fn uploader_filters() -> gio::ListStore {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some("ShareX Uploaders"));
    filter.add_suffix("sxcu");
    filter.add_suffix("json");
    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&filter);
    filters
}
