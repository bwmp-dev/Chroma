//! Puts things on the clipboard from a background thread.

use std::io;
use std::path::Path;

use library::{clips, platform};

pub fn copy_text(text: &str) -> io::Result<()> {
    or_without_helper(platform::copy_text(text), || {
        let text = text.to_owned();
        in_window(move |clipboard| {
            clipboard.set_text(&text);
            Ok(())
        })
    })
}

pub fn copy_png(png: Vec<u8>) -> io::Result<()> {
    or_without_helper(platform::copy_png(&png), || set_content("image/png", &png))
}

pub fn copy_file(path: &Path) -> io::Result<()> {
    or_without_helper(clips::copy_to_clipboard(path), || {
        let uri = gtk::gio::prelude::FileExt::uri(&gtk::gio::File::for_path(path));
        set_content("text/uri-list", format!("{uri}\r\n").as_bytes())
    })
}

/// A helper program also works after another window got the focus, which Wayland doesn't allow this
/// app. Without one, this app does it.
fn or_without_helper(
    result: io::Result<()>,
    copy: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    match result {
        Err(e) if e.kind() == io::ErrorKind::NotFound => copy(),
        result => result,
    }
}

fn set_content(kind: &'static str, data: &[u8]) -> io::Result<()> {
    let data = gtk::glib::Bytes::from(data);
    in_window(move |clipboard| {
        let content = gtk::gdk::ContentProvider::for_bytes(kind, &data);
        let set = clipboard.set_content(Some(&content));
        set.map_err(io::Error::other)
    })
}

fn in_window(
    copy: impl FnOnce(&gtk::gdk::Clipboard) -> io::Result<()> + Send + 'static,
) -> io::Result<()> {
    use gtk::prelude::DisplayExt;

    let (sender, receiver) = std::sync::mpsc::channel();
    gtk::glib::MainContext::default().invoke(move || {
        let display = gtk::gdk::Display::default();
        let result = display.map_or_else(
            || Err(io::Error::other("there is no display")),
            |display| copy(&display.clipboard()),
        );
        // The asking thread always waits for this.
        _ = sender.send(result);
    });
    receiver.recv().map_err(io::Error::other)?
}
