use std::borrow::Cow;
use std::fmt;
use std::fs;
use std::io::{Cursor, ErrorKind, Write};
use std::num::NonZeroIsize;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use anyhow::{Result, anyhow};
use chroma_overlay::annotate::{Editor, TOOLS};
use chroma_overlay::selection::{COLORS, Point, Tool};
use image::{ImageFormat, RgbaImage};
use library::clips;
use library::thumbnail::decode_photo;
use raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawWindowHandle,
    Win32WindowHandle, WindowHandle,
};
use windows_reactor::*;

use super::details::Event;
use super::shell::{Message, Shell};
use super::surface::{Bgra, Placement, fit};

const COLOR_NAMES: [&str; COLORS.len()] = ["Red", "Yellow", "Green", "Blue", "White", "Black"];
const UNDO_GLYPH: &str = "\u{E7A7}";
const REDO_GLYPH: &str = "\u{E7A6}";

const TEXT_BOX_WIDTH: f64 = 240.0;
const TEXT_BOX_HEIGHT: f64 = 32.0;
/// How far below its start a text is drawn on the screen.
const TEXT_HEIGHT: f64 = 32.0;

fn glyph(tool: Tool) -> &'static str {
    match tool {
        Tool::Move => "\u{E7C2}",
        Tool::Pen => "\u{E76D}",
        Tool::Line => "\u{F7AF}",
        Tool::Arrow => "\u{E8AD}",
        Tool::Box => "\u{E739}",
        Tool::Ellipse => "\u{EA3A}",
        Tool::Highlight => "\u{E7E6}",
        Tool::Text => "\u{E8D2}",
        Tool::Step => "\u{F146}",
        Tool::Redact => "\u{ED1A}",
        Tool::Crop => "\u{E7A8}",
    }
}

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
    editor: Editor,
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

    /// The part of the page to draw on.
    pub fn canvas(&self, is_enabled: bool, context: &ViewContext<Shell>) -> View {
        let view = self.editor.view();
        let typing = self.editor.selection.typing.as_ref().map(|mark| {
            let start = Point {
                x: mark.start.x - view.left,
                y: mark.start.y - view.top,
            };
            (start, mark.text.clone())
        });
        View::component::<Canvas>(CanvasInput {
            size: self.editor.size(),
            is_enabled,
            typing,
            on_change: context.callback(|change| Message::Details(Event::Mark(change))),
        })
    }

    pub fn toolbar(&self, is_enabled: bool, context: &ViewContext<Shell>) -> View {
        let selection = &self.editor.selection;
        let tools = TOOLS.map(|(tool, name, key)| {
            let icon = FontIcon::new().glyph(glyph(tool)).font_size(16.0);
            toggle(name, icon, tool == selection.tool, is_enabled, context, {
                Change::Tool(tool)
            })
            .tooltip(format!("{name} ({})", key.to_uppercase()))
        });
        let colors = COLOR_NAMES.into_iter().enumerate().map(|(index, name)| {
            let chosen = index == selection.color;
            toggle(name, swatch(index), chosen, is_enabled, context, {
                Change::Color(index)
            })
            .tooltip(name)
        });
        let colors = StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(4.0)
            .children(colors.collect::<Vec<_>>());
        let color = Button::new()
            .automation_name(format!("Color: {}", COLOR_NAMES[selection.color]))
            .content(compact(swatch(selection.color)))
            .is_enabled(is_enabled)
            .tooltip("Color")
            .flyout_with(Flyout::rich(colors));
        let button = |name: &str, key, glyph, can, change: Change| {
            Button::new()
                .style(ButtonStyle::Subtle)
                .automation_name(name)
                .content(compact(FontIcon::new().glyph(glyph).font_size(16.0)))
                .is_enabled(can && is_enabled)
                .on_click(context.callback(move |()| Message::Details(Event::Mark(change.clone()))))
                .tooltip(format!("{name} ({key})"))
        };
        let can_undo = self.editor.can_undo();
        let can_redo = self.editor.can_redo();
        let mut parts = Vec::from(tools);
        parts.push(color);
        parts.push(button("Undo", "Ctrl+Z", UNDO_GLYPH, can_undo, Change::Undo));
        parts.push(button("Redo", "Ctrl+Y", REDO_GLYPH, can_redo, Change::Redo));
        StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(2.0)
            .children(parts)
            .into()
    }
}

fn toggle(
    name: &str,
    content: impl Into<View>,
    is_checked: bool,
    is_enabled: bool,
    context: &ViewContext<Shell>,
    change: Change,
) -> ToggleButton {
    ToggleButton::new()
        .automation_name(name)
        .is_checked(is_checked)
        .is_enabled(is_enabled)
        .content(compact(content))
        .on_is_checked_changed(
            context.callback(move |_: Option<bool>| Message::Details(Event::Mark(change.clone()))),
        )
}

/// Takes up part of a button's padding, so that every tool fits in the smallest window. A toggle
/// button's own padding can't be set.
fn compact(content: impl Into<View>) -> Border {
    Border::new()
        .margin(Thickness::new(-4.0, 0.0, -4.0, 0.0))
        .content(content)
}

fn swatch(color: usize) -> Border {
    let [_, r, g, b] = COLORS[color].to_be_bytes();
    Border::new()
        .width(16.0)
        .height(16.0)
        .corner_radius(8.0)
        .background(Color::rgb(r, g, b))
        .border_brush(ThemeBrush::PrimaryText)
        .border_thickness(1.0)
}

/// What the canvas reports for the pointer.
#[derive(Default)]
struct Pointer {
    is_down: bool,
}

impl Pointer {
    /// Only a press on the image starts anything.
    fn press(&mut self, placed: Placement, x: f64, y: f64) -> Option<Change> {
        let (x, y) = placed.to_image(x, y)?;
        self.is_down = true;
        Some(Change::Press(Point { x, y }, placed.pixels() as f32))
    }

    /// A drag that leaves the image stays at its edge.
    fn drag(&self, placed: Placement, x: f64, y: f64) -> Option<Change> {
        let (x, y) = placed.nearest(x, y);
        self.is_down.then_some(Change::Drag(Point { x, y }))
    }

    fn release(&mut self) -> Option<Change> {
        std::mem::take(&mut self.is_down).then_some(Change::Release)
    }
}

#[derive(Clone, PartialEq)]
struct CanvasInput {
    size: (u32, u32),
    is_enabled: bool,
    /// Where the text being typed starts, and the text so far.
    typing: Option<(Point, String)>,
    on_change: Callback<Change>,
}

enum CanvasMessage {
    Area(f64, f64),
    Pressed(PointerEventInfo),
    Moved(PointerEventInfo),
    Released,
}

/// Turns what the pointer does over the screenshot into changes, and holds the text box.
struct Canvas {
    input: CanvasInput,
    panel: ElementRef<SwapChainPanel>,
    text_box: ElementRef<TextBox>,
    area: (f64, f64),
    pointer: Pointer,
}

/// Where the text box goes, so that it doesn't cover the text as it is drawn.
fn text_box_position(placed: Placement, start: Point, area: (f64, f64)) -> (f64, f64) {
    let (x, y) = placed.to_area(start.x, start.y);
    let below = y + TEXT_HEIGHT;
    let y = if below + TEXT_BOX_HEIGHT <= area.1 {
        below
    } else {
        y - TEXT_BOX_HEIGHT - 4.0
    };
    (x.min(area.0 - TEXT_BOX_WIDTH).max(0.0), y.max(0.0))
}

impl Component for Canvas {
    type Input = CanvasInput;
    type Message = CanvasMessage;

    fn create(input: &CanvasInput, _: &ComponentContext<Self>) -> Self {
        Self {
            input: input.clone(),
            panel: ElementRef::new(),
            text_box: ElementRef::new(),
            area: (0.0, 0.0),
            pointer: Pointer::default(),
        }
    }

    fn input_changed(&mut self, input: &CanvasInput, _: &ComponentContext<Self>) {
        self.input = input.clone();
    }

    fn update(&mut self, message: CanvasMessage, _: &ComponentContext<Self>) {
        let placed = fit(self.input.size, self.area);
        let change = match message {
            CanvasMessage::Area(width, height) => {
                self.area = (width, height);
                None
            }
            CanvasMessage::Pressed(at) if self.input.is_enabled && at.is_left_button_pressed => {
                placed.and_then(|placed| self.pointer.press(placed, at.x, at.y))
            }
            CanvasMessage::Pressed(_) => None,
            CanvasMessage::Moved(at) => {
                placed.and_then(|placed| self.pointer.drag(placed, at.x, at.y))
            }
            CanvasMessage::Released => self.pointer.release(),
        };
        if let Some(change) = change {
            self.input.on_change.call(change);
        }
    }

    fn view(&self, input: &CanvasInput, context: &mut ViewContext<Self>) -> View {
        let sender = context.sender();
        let panel = self.panel.clone();
        context.use_effect_guard("area", (), move || {
            panel.observe_surface_metrics(move |event| {
                if let SwapChainPanelEvent::Metrics { width, height, .. } = event {
                    _ = sender.send(CanvasMessage::Area(width, height));
                }
            })
        });
        let start = input.typing.as_ref().map(|(start, _)| (start.x, start.y));
        let text_box = self.text_box.clone();
        context.use_effect("text focus", start, move || {
            if start.is_some() {
                _ = text_box.request_focus();
            }
            None
        });
        let released = || context.callback(|()| CanvasMessage::Released);
        let mut layers = vec![
            // Only this kind of element reports its size.
            keyed(
                "size",
                SwapChainPanel::new()
                    .element_ref(&self.panel)
                    .is_hit_test_visible(false),
            ),
            keyed(
                "pointer",
                Border::new()
                    // An element without a background doesn't get the pointer.
                    .background(Color {
                        a: 0,
                        r: 0,
                        g: 0,
                        b: 0,
                    })
                    .pointer_cursor(InputSystemCursorShape::Cross)
                    .capture_pointer_on_press(true)
                    .on_pointer_pressed(context.callback(CanvasMessage::Pressed))
                    .on_pointer_moved(context.callback(CanvasMessage::Moved))
                    .on_pointer_released(context.callback(|_| CanvasMessage::Released))
                    .on_pointer_capture_lost(released())
                    .on_pointer_canceled(released()),
            ),
        ];
        if let Some((start, text)) = &input.typing
            && let Some(placed) = fit(input.size, self.area)
        {
            let (x, y) = text_box_position(placed, *start, self.area);
            let (on_key, on_text) = (input.on_change.clone(), input.on_change.clone());
            let text_box = TextBox::new()
                .element_ref(&self.text_box)
                .automation_name("Text to add")
                .placeholder_text("Type, then press Enter")
                .text(text)
                .is_enabled(input.is_enabled)
                .on_text_changed(move |text: Rc<str>| on_text.call(Change::Type(text.to_string())));
            let text_box = Border::new()
                .width(TEXT_BOX_WIDTH)
                .margin(Thickness::new(x, y, 0.0, 0.0))
                .horizontal_alignment(HorizontalAlignment::Left)
                .vertical_alignment(VerticalAlignment::Top)
                .on_preview_key_down(RoutedCallback::new(move |event: KeyEventInfo| {
                    on_key.call(match event.key {
                        VirtualKey::ENTER => Change::EnterText,
                        // Undoing a text that isn't finished removes it.
                        VirtualKey::ESCAPE => Change::Undo,
                        _ => return false,
                    });
                    true
                }))
                .background(ThemeBrush::SolidBackground)
                .corner_radius(4.0)
                .content(text_box);
            layers.push(keyed("text", text_box));
        }
        Grid::new().keyed_children(layers).into()
    }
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

/// Asks where to save an annotated copy of a screenshot.
fn choose(clip: &Path, owner: Option<Owner>) -> Option<PathBuf> {
    let suggested = clips::sibling_path(clip, "annotated");
    let mut dialog = rfd::FileDialog::new()
        .set_title("Save as")
        .set_file_name(suggested.file_name()?.to_string_lossy())
        .add_filter("PNG image", &["png"]);
    if let Some(owner) = &owner {
        dialog = dialog.set_parent(owner);
    }
    dialog.save_file().map(as_png)
}

/// Asks for a folder.
pub fn choose_folder(title: &str, owner: Option<Owner>) -> Option<PathBuf> {
    let mut dialog = rfd::FileDialog::new().set_title(title);
    if let Some(owner) = &owner {
        dialog = dialog.set_parent(owner);
    }
    dialog.pick_folder()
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
    owner: Option<Owner>,
) -> Result<Option<Done>> {
    Ok(Some(match output {
        Output::Save => {
            let image = picture.image()?;
            let path = clips::sibling_path(clip, "annotated");
            save(&image, &path)?;
            Done::Saved(path)
        }
        Output::SaveAs => {
            let Some(path) = choose(clip, owner) else {
                return Ok(None);
            };
            save(&picture.image()?, &path)?;
            Done::Saved(path)
        }
        Output::Copy => {
            let image = picture.image()?;
            let (width, height) = (image.width() as usize, image.height() as usize);
            arboard::Clipboard::new()?.set_image(arboard::ImageData {
                width,
                height,
                bytes: Cow::Owned(image.into_raw()),
            })?;
            Done::Copied
        }
        Output::Upload => Done::Uploaded(chroma_overlay::upload::send(&picture.image()?)?),
    }))
}

pub enum Done {
    Saved(PathBuf),
    Copied,
    /// The link to it.
    Uploaded(String),
}

impl From<RgbaImage> for Bgra {
    fn from(image: RgbaImage) -> Self {
        let (width, height) = image.dimensions();
        let mut pixels = image.into_raw();
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        Self {
            width,
            height,
            pixels,
        }
    }
}

#[cfg(test)]
mod tests {
    use image::{Rgba, imageops};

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
        let done = run(Output::Save, drawing.picture(), &clip, None).unwrap();
        let Some(Done::Saved(copy)) = done else {
            panic!("a copy is saved");
        };
        let saved = decode_photo(&copy).unwrap();
        assert!(saved == current.render()());
        assert!(saved != screenshot());
        assert_eq!(saved.dimensions(), (120, 270));
        assert_eq!(
            saved,
            imageops::crop_imm(&whole, 2040, 100, 120, 270).to_image()
        );
        let redact = TOOLS.iter().position(|(tool, ..)| *tool == Tool::Redact);
        let redacted = 40 + 200 * redact.unwrap() as u32 + 60;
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
            let done = run(Output::Save, marked(), &clip, None).unwrap();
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
