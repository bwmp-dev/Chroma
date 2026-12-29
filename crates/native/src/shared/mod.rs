//! What both windows show and do. Each platform adds its views and dialogs.

use std::path::Path;

pub mod annotate;
#[cfg(target_os = "linux")]
pub mod clipboard;
#[cfg(windows)]
pub mod clipboard {
    pub use library::clips::copy_to_clipboard as copy_file;
    pub use library::platform::copy_text;
}
pub mod details;
pub mod hover;
pub mod image;
pub mod leaving;
pub mod mixer;
pub mod settings;
pub mod share;
pub mod source;
pub mod timeline;
pub mod uploads;

/// A file or folder to ask the user for.
pub enum Choose<'a> {
    ClipsFolder(&'a Path),
    /// Where to save a picture, with the suggested file.
    Picture(&'a Path),
    /// A ShareX uploader.
    Uploader,
}
