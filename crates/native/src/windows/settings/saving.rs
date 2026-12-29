use std::rc::Rc;

use library::config::Field;
use library::platform;
use protocol::SHORTCUT_LABELS;
use windows_reactor::*;

use super::super::shell::{Message, Shell};
use super::rows::{beside, caption, number, row, switch};
use super::{Edit, Event, Form, Settings};

const REPLAY_GLYPH: &str = "\u{E916}";
const KEYBOARD_GLYPH: &str = "\u{E765}";
const NOTIFY_GLYPH: &str = "\u{EA8F}";
const FOLDER_GLYPH: &str = "\u{E8B7}";
const SIZE_GLYPH: &str = "\u{EDA2}";
const AGE_GLYPH: &str = "\u{E787}";

const SETUP_GLYPH: &str = "\u{E90F}";

const SHORTCUT_WIDTH: f64 = 176.0;
const RECORD_WIDTH: f64 = 104.0;

const DEFAULT_SIZE_LIMIT: u32 = 100;
const DEFAULT_AGE_LIMIT: u32 = 30;

const PAUSE: u32 = 0x13;
const PRINT_SCREEN: VirtualKey = VirtualKey(0x2C);
const SCROLL_LOCK: u32 = 0x91;

/// The shortcut in the form the recorder reads, such as `Ctrl+Shift+F9`.
fn shortcut_text(key: VirtualKey, modifiers: InputModifiers) -> Option<String> {
    let name = match key {
        VirtualKey(code @ (0x30..=0x39 | 0x41..=0x5A)) => char::from_u32(code)?.to_string(),
        VirtualKey(code @ 0x70..=0x87) => format!("F{}", code - 0x6F),
        VirtualKey::SPACE => "Space".into(),
        VirtualKey::HOME => "Home".into(),
        VirtualKey::END => "End".into(),
        VirtualKey::INSERT => "Insert".into(),
        VirtualKey::DELETE => "Delete".into(),
        VirtualKey::PAGE_UP => "PageUp".into(),
        VirtualKey::PAGE_DOWN => "PageDown".into(),
        VirtualKey(PAUSE) => "Pause".into(),
        PRINT_SCREEN => "PrintScreen".into(),
        VirtualKey(SCROLL_LOCK) => "ScrollLock".into(),
        _ => return None,
    };
    let modifiers = [
        (InputModifiers::CONTROL, "Ctrl"),
        (InputModifiers::ALT, "Alt"),
        (InputModifiers::SHIFT, "Shift"),
        (InputModifiers::WINDOWS, "Win"),
    ]
    .into_iter()
    .filter(|(modifier, _)| modifiers.contains(*modifier))
    .map(|(_, name)| name);
    Some(
        modifiers
            .chain([name.as_str()])
            .collect::<Vec<_>>()
            .join("+"),
    )
}

fn is_modifier(key: VirtualKey) -> bool {
    matches!(key.0, 0x10..=0x12 | 0x5B | 0x5C | 0xA0..=0xA5)
}

fn recorded(key: VirtualKey, modifiers: InputModifiers) -> Event {
    if key == VirtualKey::ESCAPE {
        Event::StopRecording
    } else {
        Event::Recorded(shortcut_text(key, modifiers))
    }
}

fn shortcut_row(
    index: usize,
    settings: &Settings,
    form: &Form,
    context: &ViewContext<Shell>,
) -> View {
    let label = SHORTCUT_LABELS[index];
    let recording = settings.recording == Some(index);
    let hint = if recording {
        "Press a shortcut or Esc to cancel."
    } else if index == 0 {
        "Type a shortcut or select Record."
    } else {
        ""
    };
    let on_down = context.callback(Message::Settings);
    let on_up = on_down.clone();
    let record = Border::new()
        .on_preview_key_down(RoutedCallback::new(move |event: KeyEventInfo| {
            // Tab still moves the focus, which stops recording.
            if !recording || event.key == VirtualKey::TAB {
                return false;
            }
            if !event.status.was_down && !is_modifier(event.key) {
                on_down.call(recorded(event.key, event.modifiers));
            }
            true
        }))
        // Windows only reports this key when it is released.
        .on_key_up(RoutedCallback::new(move |event: KeyEventInfo| {
            let taken = recording && event.key == PRINT_SCREEN;
            if taken {
                on_up.call(recorded(event.key, event.modifiers));
            }
            taken
        }))
        .on_lost_focus(
            context.callback(|_: FocusEventInfo| Message::Settings(Event::StopRecording)),
        )
        .content(
            Button::new()
                .automation_name(format!("Record shortcut for {label}"))
                .min_width(RECORD_WIDTH)
                .content(if recording { "Press keys…" } else { "Record" })
                .on_click(context.callback(move |()| Message::Settings(Event::Record(index)))),
        );
    let typed = TextBox::new()
        .automation_name(label)
        .width(SHORTCUT_WIDTH)
        .vertical_alignment(VerticalAlignment::Center)
        .text(&form.shortcuts[index])
        .on_text_changed(context.callback(move |text: Rc<str>| {
            Message::Settings(Event::Edit(Edit::Shortcut(index, text.to_string())))
        }));
    row(
        KEYBOARD_GLYPH,
        label,
        hint,
        settings.problem(Field::Shortcut(index)),
        beside(vec![typed.into(), record.into()]),
    )
}

struct Limit {
    icon: &'static str,
    field: Field,
    description: &'static str,
    unit: &'static str,
    /// What it is set to when turned on.
    start: u32,
    edit: fn(Option<String>) -> Edit,
    typed: fn(String) -> Edit,
}

fn limit_row(
    limit: Limit,
    value: Option<&str>,
    settings: &Settings,
    context: &ViewContext<Shell>,
) -> View {
    let label = limit.field.label();
    let toggle = context.callback(move |on: bool| {
        let value = on.then(|| limit.start.to_string());
        Message::Settings(Event::Edit((limit.edit)(value)))
    });
    let number = value.map(|value| number(label, value, limit.unit, limit.typed, context).into());
    let switch = switch(label, value.is_some(), None, true, toggle);
    row(
        limit.icon,
        label,
        limit.description,
        settings.problem(limit.field),
        beside(number.into_iter().chain([switch.into()]).collect()).spacing(24.0),
    )
}

pub fn replay_row(settings: &Settings, form: &Form, context: &ViewContext<Shell>) -> View {
    row(
        REPLAY_GLYPH,
        Field::ReplayLength.label(),
        "Seconds saved with each clip.",
        settings.problem(Field::ReplayLength),
        number(
            Field::ReplayLength.label(),
            &form.replay_length,
            "s",
            Edit::ReplayLength,
            context,
        ),
    )
}

pub fn shortcut_rows<'a>(
    settings: &'a Settings,
    form: &'a Form,
    context: &'a ViewContext<Shell>,
) -> impl Iterator<Item = View> + 'a {
    // The first one saves a clip, which can't be done without a replay.
    let shortcuts = usize::from(form.screenshots_only)..SHORTCUT_LABELS.len();
    shortcuts.map(|index| shortcut_row(index, settings, form, context))
}

pub fn rows(settings: &Settings, form: &Form, context: &ViewContext<Shell>) -> Vec<View> {
    let mut rows = vec![replay_row(settings, form, context)];
    rows.extend(shortcut_rows(settings, form, context));
    rows.extend(storage_rows(settings, form, context));
    rows.push(row(
        SETUP_GLYPH,
        "Setup",
        "Review recording preferences, shortcuts and storage.",
        None,
        Button::new()
            .content("Open setup")
            .is_enabled(!settings.has_pending() && settings.saving.is_empty())
            .on_click(context.callback(|()| Message::Settings(Event::OpenSetup))),
    ));
    rows
}

pub fn storage_rows(settings: &Settings, form: &Form, context: &ViewContext<Shell>) -> Vec<View> {
    let saved = settings.saved.as_ref();
    let mut rows = vec![row(
        NOTIFY_GLYPH,
        "Notify when saved",
        platform::NOTIFICATION_DESCRIPTION,
        None,
        switch(
            "Notify when saved",
            form.notify,
            None,
            true,
            context.callback(|on| Message::Settings(Event::Edit(Edit::Notify(on)))),
        ),
    )];
    let mut folder_buttons = vec![
        Button::new()
            .content("Browse")
            .automation_name("Browse for the clips folder")
            .is_enabled(!settings.browsing)
            .on_click(context.callback(|()| Message::Settings(Event::Browse)))
            .into(),
    ];
    // It opens the saved folder, which may not be the one chosen during setup.
    if settings.setup.is_none() {
        folder_buttons.push(
            Button::new()
                .content("Open folder")
                .on_click(context.callback(|()| Message::Settings(Event::OpenFolder)))
                .into(),
        );
    }
    rows.push(row(
        FOLDER_GLYPH,
        Field::ClipsFolder.label(),
        &form.clips_folder.display().to_string(),
        settings.problem(Field::ClipsFolder),
        beside(folder_buttons),
    ));
    rows.push(limit_row(
        Limit {
            icon: SIZE_GLYPH,
            field: Field::FolderSizeLimit,
            description: "Deletes the oldest clips and screenshots once the folder is bigger than this.",
            unit: "GB",
            start: saved
                .and_then(|config| config.cleanup_max_gb)
                .unwrap_or(DEFAULT_SIZE_LIMIT),
            edit: Edit::SizeLimit,
            typed: |text| Edit::SizeLimit(Some(text)),
        },
        form.size_limit.as_deref(),
        settings,
        context,
    ));
    rows.push(limit_row(
        Limit {
            icon: AGE_GLYPH,
            field: Field::AgeLimit,
            description: "Deletes clips and screenshots older than this many days.",
            unit: "days",
            start: saved
                .and_then(|config| config.cleanup_max_days)
                .unwrap_or(DEFAULT_AGE_LIMIT),
            edit: Edit::AgeLimit,
            typed: |text| Edit::AgeLimit(Some(text)),
        },
        form.age_limit.as_deref(),
        settings,
        context,
    ));
    rows.push(
        caption(
            "Cleanup permanently removes only unchanged clips and screenshots saved by Chroma. \
             Favorites and recordings to a file are always kept.",
        )
        .margin(Thickness::new(0.0, 8.0, 0.0, 0.0))
        .into(),
    );
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recorded_shortcuts_are_ones_the_recorder_accepts() {
        let mut control_shift = InputModifiers::CONTROL;
        control_shift |= InputModifiers::SHIFT;
        for (key, modifiers, expected) in [
            (VirtualKey(0x78), control_shift, "Ctrl+Shift+F9"),
            (VirtualKey(0x87), InputModifiers::NONE, "F24"),
            (VirtualKey(0x51), InputModifiers::ALT, "Alt+Q"),
            (VirtualKey(0x30), InputModifiers::WINDOWS, "Win+0"),
            (PRINT_SCREEN, InputModifiers::CONTROL, "Ctrl+PrintScreen"),
            (VirtualKey::PAGE_DOWN, InputModifiers::NONE, "PageDown"),
        ] {
            assert_eq!(shortcut_text(key, modifiers).as_deref(), Some(expected));
        }
        let known = (0..=0xFF).filter_map(|key| shortcut_text(VirtualKey(key), control_shift));
        for text in known {
            assert!(protocol::canonical_hotkey(&text).is_ok(), "{text}");
        }
        assert_eq!(shortcut_text(VirtualKey::ENTER, InputModifiers::NONE), None);
    }
}
