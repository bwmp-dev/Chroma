use std::rc::Rc;

use chroma_overlay::annotate::TOOLS;
use chroma_overlay::selection::{COLORS, Point, Tool};
use windows_reactor::*;

use super::details::Event;
use super::shell::{Message, Shell};

pub use crate::shared::annotate::*;
use crate::shared::image::fit;

const UNDO_GLYPH: &str = "\u{E7A7}";
const REDO_GLYPH: &str = "\u{E7A6}";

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
        Tool::Pixelate => "\u{E80A}",
        Tool::Crop => "\u{E7A8}",
    }
}

impl Drawing {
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
