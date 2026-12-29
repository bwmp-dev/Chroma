use std::num::NonZeroIsize;
use std::path::PathBuf;

use raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawWindowHandle,
    Win32WindowHandle, WindowHandle,
};
use rfd::FileDialog;

use crate::shared::Choose;

/// The window that a file dialog belongs to.
#[derive(Clone, Copy)]
pub struct Owner(pub NonZeroIsize);

impl HasWindowHandle for Owner {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let handle = RawWindowHandle::Win32(Win32WindowHandle::new(self.0));
        // The app's only window lives as long as the app.
        Ok(unsafe { WindowHandle::borrow_raw(handle) })
    }
}

impl HasDisplayHandle for Owner {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        Ok(DisplayHandle::windows())
    }
}

/// Asks for a folder.
pub fn choose_folder(title: &str, owner: Option<Owner>) -> Option<PathBuf> {
    dialog(title, owner).pick_folder()
}

pub fn choose(what: Choose, owner: Option<Owner>) -> Option<PathBuf> {
    match what {
        Choose::ClipsFolder(folder) => dialog("Clips folder", owner)
            .set_directory(folder)
            .pick_folder(),
        Choose::Picture(suggested) => dialog("Save as", owner)
            .set_file_name(suggested.file_name()?.to_string_lossy())
            .add_filter("PNG image", &["png"])
            .save_file(),
        Choose::Uploader => dialog("Import a ShareX uploader", owner)
            .add_filter("ShareX uploader", &["sxcu", "json"])
            .pick_file(),
    }
}

fn dialog(title: &str, owner: Option<Owner>) -> FileDialog {
    let dialog = FileDialog::new().set_title(title);
    match &owner {
        Some(owner) => dialog.set_parent(owner),
        None => dialog,
    }
}
