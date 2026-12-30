use std::fmt;
use std::fs;
use std::io::{Cursor, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use ::image::{ImageFormat, RgbaImage};
use anyhow::{Result, anyhow};
use chroma_overlay::annotate::Editor;
use chroma_overlay::selection::{COLORS, Point, Tool};
use library::clips;
use library::recorder::saved_label;
use library::thumbnail::decode_photo;

use super::image::{self, Bgra, Placement};
use super::{Choose, share};

pub const COLOR_NAMES: [&str; COLORS.len()] = ["Red", "Yellow", "Green", "Blue", "White", "Black"];
pub const TEXT_BOX_WIDTH: f64 = 240.0;
const TEXT_BOX_HEIGHT: f64 = 32.0;

/// How far below its start a text is drawn on the screen.
const TEXT_HEIGHT: f64 = 32.0;

#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// The image pixel pressed, and how many image pixels one unit on the screen covers.
    Press(Point, f32),
    Drag(Point),
    Release,
    Tool(Tool),
    /// An index in `COLORS`.
    Color(usize),
    /// The text now in the text box.
    Type(String),
    EnterText,
    Undo,
    Redo,
}

/// The marks being drawn on a screenshot.
pub struct Drawing {
    pub editor: Editor,
    /// The screenshot with its marks, as last drawn.
    pub image: Rc<Bgra>,
    /// Whether `image` is about to be drawn again.
    stale: bool,
    /// Whether the marks are in a file since the last change.
    saved: bool,
}

impl Drawing {
    pub fn new(mut editor: Editor) -> Self {
        editor.set_tool(Tool::Pen);
        Self {
            image: Rc::new(editor.preview().into()),
            editor,
            stale: false,
            saved: false,
        }
    }

    /// Returns whether to call `redraw` soon. Changes that arrive before that share one redraw.
    pub fn apply(&mut self, change: Change) -> bool {
        let editor = &mut self.editor;
        match change {
            Change::Press(point, scale) => editor.press(point, scale),
            Change::Drag(point) if editor.dragging() => editor.motion(point),
            Change::Release if editor.dragging() => editor.release(),
            Change::Drag(_) | Change::Release => return false,
            Change::Tool(tool) => {
                let view = editor.view();
                editor.set_tool(tool);
                return editor.view() != view && !std::mem::replace(&mut self.stale, true);
            }
            Change::Color(index) => {
                editor.selection.color = index;
                let Some(text) = &mut editor.selection.typing else {
                    return false;
                };
                text.color = COLORS[index];
            }
            Change::Type(text) => match &mut editor.selection.typing {
                Some(mark) if mark.text != text => mark.text = text,
                _ => return false,
            },
            Change::EnterText => editor.selection.commit_text(),
            Change::Undo => editor.undo(),
            Change::Redo => editor.redo(),
        }
        self.saved = false;
        !std::mem::replace(&mut self.stale, true)
    }

    pub fn redraw(&mut self) {
        self.stale = false;
        self.image = Rc::new(self.editor.preview().into());
    }

    pub fn is_dragging(&self) -> bool {
        self.editor.dragging()
    }

    pub fn is_typing(&self) -> bool {
        self.editor.selection.typing.is_some()
    }

    pub fn has_marks(&self) -> bool {
        self.editor.has_marks()
    }

    pub fn is_unsaved(&self) -> bool {
        self.has_marks() && !self.saved
    }

    pub fn set_saved(&mut self) {
        self.saved = true;
    }

    /// Finishes the text being typed, and returns the marked screenshot at full size.
    pub fn picture(&mut self) -> Picture {
        self.editor.selection.commit_text();
        Picture::Marked(Box::new(self.editor.render()))
    }
}

/// What the canvas reports for the pointer.
#[derive(Default)]
pub struct Pointer {
    is_down: bool,
}

impl Pointer {
    /// Only a press on the image starts anything.
    pub fn press(&mut self, placed: Placement, x: f64, y: f64) -> Option<Change> {
        let (x, y) = placed.to_image(x, y)?;
        self.is_down = true;
        Some(Change::Press(Point { x, y }, placed.pixels() as f32))
    }

    /// A drag that leaves the image stays at its edge.
    pub fn drag(&self, placed: Placement, x: f64, y: f64) -> Option<Change> {
        let (x, y) = placed.nearest(x, y);
        self.is_down.then_some(Change::Drag(Point { x, y }))
    }

    pub fn release(&mut self) -> Option<Change> {
        std::mem::take(&mut self.is_down).then_some(Change::Release)
    }
}

/// Where the text box goes, so that it doesn't cover the text as it is drawn.
pub fn text_box_position(placed: Placement, start: Point, area: (f64, f64)) -> (f64, f64) {
    let (x, y) = placed.to_area(start.x, start.y);
    let below = y + TEXT_HEIGHT;
    let y = if below + TEXT_BOX_HEIGHT <= area.1 {
        below
    } else {
        y - TEXT_BOX_HEIGHT - 4.0
    };
    (x.min(area.0 - TEXT_BOX_WIDTH).max(0.0), y.max(0.0))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Output {
    /// Save next to the screenshot.
    Save,
    /// Save where the user chooses.
    SaveAs,
    Copy,
    Upload,
}

/// A screenshot to save, copy or upload, not yet at hand because that takes a while.
pub enum Picture {
    /// Without marks.
    File(PathBuf),
    Marked(Box<dyn FnOnce() -> RgbaImage + Send>),
}

impl Picture {
    fn image(self) -> Result<RgbaImage> {
        match self {
            Self::File(path) => decode_photo(&path),
            Self::Marked(render) => Ok(render()),
        }
    }
}

impl fmt::Debug for Picture {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::File(path) => path.fmt(formatter),
            Self::Marked(_) => formatter.write_str("Marked"),
        }
    }
}

impl PartialEq for Picture {
    /// Two marked pictures can't be compared without drawing them.
    fn eq(&self, other: &Self) -> bool {
        matches!((self, other), (Self::File(a), Self::File(b)) if a == b)
    }
}

fn as_png(path: PathBuf) -> PathBuf {
    if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("png"))
    {
        return path;
    }
    let mut path = path.into_os_string();
    path.push(".png");
    path.into()
}

fn save(image: &RgbaImage, path: &Path) -> Result<()> {
    let mut png = Cursor::new(Vec::new());
    image.write_to(&mut png, ImageFormat::Png)?;
    let mut file = fs::File::create_new(path).map_err(|e| match e.kind() {
        ErrorKind::AlreadyExists => {
            anyhow!("{} already exists. Choose another name.", path.display())
        }
        _ => e.into(),
    })?;
    let written = file.write_all(&png.into_inner());
    drop(file);
    if written.is_err() {
        _ = fs::remove_file(path);
    }
    Ok(written?)
}

/// Returns the new file, if any, or None if the user canceled.
pub fn run(
    output: Output,
    picture: Picture,
    clip: &Path,
    choose: impl FnOnce(Choose) -> Option<PathBuf>,
) -> Result<Option<Done>> {
    Ok(Some(match output {
        Output::Save => {
            let image = picture.image()?;
            let path = clips::sibling_path(clip, "annotated");
            save(&image, &path)?;
            Done::Saved(path)
        }
        Output::SaveAs => {
            let suggested = clips::sibling_path(clip, "annotated");
            let Some(path) = choose(Choose::Picture(&suggested)).map(as_png) else {
                return Ok(None);
            };
            save(&picture.image()?, &path)?;
            Done::Saved(path)
        }
        Output::Copy => {
            image::copy(picture.image()?)?;
            Done::Copied
        }
        Output::Upload => {
            let name = clips::display_title(clip);
            Done::Uploaded(chroma_overlay::upload::send(&picture.image()?, &name)?)
        }
    }))
}

/// The file that an output was about, and what to tell the user. Also copies the link to an upload.
pub fn describe(
    output: Output,
    clip: PathBuf,
    result: Result<Option<Done>, String>,
) -> (PathBuf, Result<Option<String>, String>) {
    let text = match result {
        Ok(None) => Ok(None),
        Ok(Some(Done::Saved(path))) => {
            let label = saved_label(&path);
            return (path, Ok(Some(label)));
        }
        Ok(Some(Done::Copied)) => Ok(Some("Copied the screenshot".into())),
        Ok(Some(Done::Uploaded(link))) => Ok(Some(share::copy_link("screenshot", &link))),
        Err(e) => Err(match output {
            Output::Save | Output::SaveAs => format!("Couldn't save the copy: {e}"),
            Output::Copy => format!("Couldn't copy the screenshot: {e}"),
            Output::Upload => format!("Couldn't upload the screenshot: {e}"),
        }),
    };
    (clip, text)
}

pub enum Done {
    Saved(PathBuf),
    Copied,
    /// The link to it.
    Uploaded(String),
}

#[cfg(test)]
mod tests {
    use ::image::{Rgba, imageops};
    use chroma_overlay::annotate::TOOLS;

    use super::super::image::fit;
    use super::*;

    fn at(x: u32, y: u32) -> Point {
        Point { x, y }
    }

    fn screenshot() -> RgbaImage {
        RgbaImage::from_fn(2600, 1000, |x, y| Rgba([x as u8, y as u8, 80, 200]))
    }

    #[test]
    fn press_outside_the_image_does_nothing() {
        let placed = fit((1600, 1000), (800.0, 800.0)).unwrap();
        let mut pointer = Pointer::default();
        assert_eq!(pointer.press(placed, 400.0, 100.0), None);
        assert_eq!(pointer.drag(placed, 400.0, 400.0), None);
        assert_eq!(pointer.release(), None);

        let press = Change::Press(at(800, 500), 2.0);
        assert_eq!(pointer.press(placed, 400.0, 400.0), Some(press));
        let edge = Change::Drag(at(1600, 0));
        assert_eq!(pointer.drag(placed, 900.0, -20.0), Some(edge));
        assert_eq!(pointer.release(), Some(Change::Release));
        assert_eq!(pointer.release(), None);
    }

    #[test]
    fn the_text_box_stays_beside_the_text_and_on_the_page() {
        let area = (800.0, 500.0);
        let placed = fit((1600, 1000), area).unwrap();
        assert_eq!(text_box_position(placed, at(200, 100), area), (100.0, 82.0));
        let (x, y) = text_box_position(placed, at(1590, 990), area);
        assert_eq!(x, 560.0);
        assert!(y + TEXT_BOX_HEIGHT < 495.0);
    }

    /// Every tool used once, the way the page reports it.
    fn changes() -> Vec<Change> {
        let mut changes = Vec::new();
        for (index, (tool, ..)) in TOOLS.into_iter().enumerate().skip(1) {
            let x = 40 + 200 * index as u32;
            changes.push(Change::Color(index % COLORS.len()));
            changes.push(Change::Tool(tool));
            changes.push(Change::Press(at(x, 100), 2.0));
            for step in 1..4 {
                changes.push(Change::Drag(at(x + 40 * step, 100 + 90 * step)));
            }
            changes.push(Change::Release);
            changes.push(Change::Type("Grüße".into()));
            changes.push(Change::EnterText);
        }
        changes
    }

    #[test]
    fn a_saved_copy_has_the_same_pixels_as_the_current_app() {
        let mut current = Editor::new(screenshot());
        let mut whole = RgbaImage::default();
        for (index, (tool, ..)) in TOOLS.into_iter().enumerate().skip(1) {
            let x = 40 + 200 * index as u32;
            current.selection.color = index % COLORS.len();
            current.set_tool(tool);
            if tool == Tool::Crop {
                whole = current.render()();
            }
            current.press(at(x, 100), 2.0);
            for step in 1..4 {
                current.motion(at(x + 40 * step, 100 + 90 * step));
            }
            current.release();
            if let Some(mark) = &mut current.selection.typing {
                mark.text = "Grüße".into();
            }
        }
        current.selection.commit_text();

        let mut drawing = Drawing::new(Editor::new(screenshot()));
        for change in changes() {
            drawing.apply(change);
        }
        let folder = tempfile::tempdir().unwrap();
        let clip = folder.path().join("shot.png");
        let done = run(Output::Save, drawing.picture(), &clip, |_| None).unwrap();
        let Some(Done::Saved(copy)) = done else {
            panic!("a copy is saved");
        };
        let saved = decode_photo(&copy).unwrap();
        assert!(saved == current.render()());
        assert!(saved != screenshot());
        assert_eq!(saved.dimensions(), (120, 270));
        let start = |name| {
            let index = TOOLS.iter().position(|(tool, ..)| *tool == name);
            40 + 200 * index.unwrap() as u32
        };
        assert_eq!(
            saved,
            imageops::crop_imm(&whole, start(Tool::Crop), 100, 120, 270).to_image()
        );
        let redacted = start(Tool::Redact) + 60;
        assert_eq!(whole.get_pixel(redacted, 200).0, [0, 0, 0, 255]);
    }

    #[test]
    fn a_crop_changes_the_picture_only_when_its_tool_changes() {
        let mut drawing = Drawing::new(Editor::new(screenshot()));
        assert!(!drawing.apply(Change::Tool(Tool::Crop)));
        assert!(drawing.apply(Change::Press(at(100, 100), 2.0)));
        drawing.apply(Change::Drag(at(400, 300)));
        drawing.apply(Change::Release);
        assert!(drawing.is_unsaved());
        drawing.redraw();
        assert_eq!(drawing.image.width, 1280);
        assert!(drawing.apply(Change::Tool(Tool::Pen)));
        drawing.redraw();
        assert_eq!((drawing.image.width, drawing.image.height), (300, 200));
        assert!(!drawing.apply(Change::Tool(Tool::Box)));

        let Picture::Marked(render) = drawing.picture() else {
            panic!("a crop is drawn");
        };
        let expected = imageops::crop_imm(&screenshot(), 100, 100, 300, 200).to_image();
        assert!(render() == expected);
    }

    #[test]
    fn save_never_overwrites() {
        let folder = tempfile::tempdir().unwrap();
        let clip = folder.path().join("shot.png");
        fs::write(&clip, b"original").unwrap();
        let marked = || Picture::Marked(Box::new(screenshot));
        let mut saved = Vec::new();
        for _ in 0..2 {
            let done = run(Output::Save, marked(), &clip, |_| None).unwrap();
            let Some(Done::Saved(copy)) = done else {
                panic!("a copy is saved");
            };
            saved.push(copy.file_name().unwrap().to_owned());
        }
        assert_eq!(saved, ["shot_annotated.png", "shot_annotated2.png"]);
        assert!(save(&screenshot(), &clip).is_err());
        assert_eq!(fs::read(&clip).unwrap(), b"original");
    }

    #[test]
    fn a_chosen_name_always_ends_in_png() {
        for (name, expected) in [("a.png", "a.png"), ("a.PNG", "a.PNG"), ("v1.2", "v1.2.png")] {
            assert_eq!(as_png(name.into()), PathBuf::from(expected));
        }
    }

    #[test]
    fn changes_before_a_redraw_share_it() {
        let mut drawing = Drawing::new(Editor::new(screenshot()));
        let before = Rc::clone(&drawing.image);
        assert!(!drawing.apply(Change::Drag(at(5, 5))));
        assert!(drawing.apply(Change::Press(at(5, 5), 1.0)));
        assert!(!drawing.apply(Change::Drag(at(90, 90))));
        assert!(!drawing.apply(Change::Release));
        drawing.redraw();
        assert!(before.pixels != drawing.image.pixels);
        assert!(drawing.apply(Change::Undo));
    }

    #[test]
    fn a_saved_drawing_is_unsaved_after_the_next_change() {
        let mut drawing = Drawing::new(Editor::new(screenshot()));
        assert!(!drawing.is_unsaved());
        drawing.apply(Change::Press(at(5, 5), 1.0));
        drawing.apply(Change::Drag(at(90, 90)));
        drawing.apply(Change::Release);
        assert!(drawing.is_unsaved());
        drawing.set_saved();
        drawing.apply(Change::Tool(Tool::Redact));
        assert!(!drawing.is_unsaved());
        drawing.apply(Change::Press(at(5, 5), 1.0));
        assert!(drawing.is_unsaved());
    }
}
