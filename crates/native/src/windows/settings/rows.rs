use std::rc::Rc;

use library::config::Choice;
use windows_reactor::*;

use super::super::shell::{CAPTION_SIZE, Message, SECONDARY_OPACITY, Shell};
use super::{Edit, Event};

const ICON_COLUMN: f64 = 42.0;
const NUMBER_WIDTH: f64 = 96.0;

pub fn text(text: impl AsRef<str>) -> TextBlock {
    TextBlock::new()
        .text(text)
        .text_wrapping(TextWrapping::Wrap)
}

pub fn caption(caption: impl AsRef<str>) -> TextBlock {
    text(caption)
        .font_size(CAPTION_SIZE)
        .opacity(SECONDARY_OPACITY)
}

pub fn error(message: &str) -> TextBlock {
    text(message)
        .font_size(CAPTION_SIZE)
        .foreground(ThemeBrush::SystemCritical)
}

/// A full-width row laid out like the ones in Windows Settings.
pub fn row(
    icon: &str,
    title: &str,
    description: &str,
    problem: Option<&str>,
    control: impl Into<View>,
) -> View {
    card()
        .content(row_content(icon, title, description, problem, control))
        .into()
}

pub fn card() -> Border {
    Border::new()
        .background(ThemeBrush::CardBackground)
        .border_brush(ThemeBrush::CardStroke)
        .border_thickness(1.0)
        .corner_radius(4.0)
        .padding(Thickness::new(16.0, 12.0, 16.0, 12.0))
        .min_height(68.0)
}

pub fn glyph(glyph: &str) -> FontIcon {
    FontIcon::new()
        .glyph(glyph)
        .font_size(20.0)
        .horizontal_alignment(HorizontalAlignment::Left)
        .vertical_alignment(VerticalAlignment::Center)
}

pub fn row_content(
    icon: &str,
    title: &str,
    description: &str,
    problem: Option<&str>,
    control: impl Into<View>,
) -> Grid {
    row_content_with(
        glyph(icon),
        ICON_COLUMN,
        title,
        description,
        problem,
        control,
    )
}

/// `row_content` with anything as its icon, in a column of that width.
pub fn row_content_with(
    icon: impl Into<View>,
    icon_column: f64,
    title: &str,
    description: &str,
    problem: Option<&str>,
    control: impl Into<View>,
) -> Grid {
    let mut lines: Vec<View> = vec![text(title).into()];
    if !description.is_empty() {
        lines.push(caption(description).into());
    }
    lines.extend(problem.map(|problem| error(problem).into()));
    Grid::new()
        .columns([
            GridLength::Pixel(icon_column),
            GridLength::STAR,
            GridLength::Auto,
        ])
        .vertical_alignment(VerticalAlignment::Center)
        .children((
            icon.into(),
            StackPanel::new()
                .grid_column(1)
                .vertical_alignment(VerticalAlignment::Center)
                .children(lines),
            Border::new()
                .grid_column(2)
                .margin(Thickness::new(24.0, 0.0, 0.0, 0.0))
                .vertical_alignment(VerticalAlignment::Center)
                .content(control),
        ))
}

/// Controls side by side at the end of a row.
pub fn beside(controls: Vec<View>) -> StackPanel {
    StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(8.0)
        .children(controls)
}

/// Windows Settings shows the state before the switch; ToggleSwitch puts it after.
pub fn switch(
    name: &str,
    on: bool,
    state: Option<&str>,
    enabled: bool,
    change: Callback<bool>,
) -> StackPanel {
    StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(12.0)
        .children((
            TextBlock::new()
                .text(state.unwrap_or(if on { "On" } else { "Off" }))
                .vertical_alignment(VerticalAlignment::Center),
            ToggleSwitch::new()
                .automation_name(name)
                .on_content("")
                .off_content("")
                .min_width(0.0)
                // The control keeps this gap before its own label even when that is empty.
                .margin(Thickness::new(0.0, 0.0, -12.0, 0.0))
                .is_on(on)
                .is_enabled(enabled)
                .on_toggled(change),
        ))
}

pub fn number(
    name: &str,
    value: &str,
    unit: &str,
    edit: fn(String) -> Edit,
    context: &ViewContext<Shell>,
) -> StackPanel {
    let change = context.callback(move |text| Message::Settings(Event::Edit(edit(text))));
    number_box(&format!("{name} in {unit}"), value, unit, change)
}

pub fn number_box(name: &str, value: &str, unit: &str, change: Callback<String>) -> StackPanel {
    StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(8.0)
        .children((
            TextBox::new()
                .automation_name(name)
                .width(NUMBER_WIDTH)
                .vertical_alignment(VerticalAlignment::Center)
                .text(value)
                .on_text_changed(move |text: Rc<str>| change.call(text.to_string())),
            TextBlock::new()
                .text(unit)
                .opacity(SECONDARY_OPACITY)
                .vertical_alignment(VerticalAlignment::Center),
        ))
}

/// A list to pick one of the values from.
pub fn choice<T: Clone + PartialEq + 'static>(
    name: &str,
    choices: Vec<Choice<T>>,
    current: T,
    edit: fn(T) -> Edit,
    context: &ViewContext<Shell>,
) -> ComboBox {
    let change = context.callback(move |value| Message::Settings(Event::Edit(edit(value))));
    choice_box(name, choices, current, change)
}

pub fn choice_box<T: Clone + PartialEq + 'static>(
    name: &str,
    choices: Vec<Choice<T>>,
    current: T,
    change: Callback<T>,
) -> ComboBox {
    let titles: Vec<_> = choices.iter().map(|choice| choice.title.clone()).collect();
    ComboBox::new()
        .automation_name(name)
        .items_source(titles)
        .selected_index(choices.iter().position(|choice| choice.value == current))
        .on_selection_changed(move |index: Option<usize>| {
            let picked = index.and_then(|index| choices.get(index));
            // The list also reports having no selection, which changes nothing.
            let value = picked.map_or_else(|| current.clone(), |choice| choice.value.clone());
            change.call(value);
        })
}
