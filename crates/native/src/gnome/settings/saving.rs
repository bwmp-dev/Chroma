use library::config::{Field, OPTIONAL_SHORTCUT_HINTS};
use library::platform;
use protocol::{OPTIONAL_SHORTCUT_LABELS, SAVE_SHORTCUT_LABEL, SHORTCUT_LABELS};

use super::rows::{
    self, Group, Row, button, field, group, icon_button, note, number, record, row, switch,
};
use crate::shared::settings::saving::*;
use crate::shared::settings::{Edit, Event, Form, Settings};

/// The titles for `SHORTCUT_LABELS`.
const SHORTCUT_TITLES: [&str; SHORTCUT_LABELS.len()] = [
    "Save Clip",
    "Capture Region",
    "Select Window or Control",
    "Capture Active Window",
];

/// The titles for `OPTIONAL_SHORTCUT_LABELS`.
const OPTIONAL_SHORTCUT_TITLES: [&str; OPTIONAL_SHORTCUT_LABELS.len()] = [
    "Record to File",
    "Capture Last Region",
    "Capture Full Screen",
];

fn shortcut_row(
    key: ShortcutKey,
    title: &str,
    hint: &str,
    text: &str,
    edit: impl Fn(String) -> Edit + 'static,
    settings: &Settings,
) -> Row {
    let recording = settings.recording == Some(key);
    let placeholder = if matches!(key, ShortcutKey::Optional(_)) {
        "Not Set"
    } else {
        ""
    };
    row(title, if recording { RECORDING_HINT } else { hint })
        .problem(settings.problem(key.field()))
        .with(field(
            rows::Field::Shortcut,
            text,
            placeholder,
            move |text| Event::Edit(edit(text)),
        ))
        .with(record(key, recording, title))
}

fn extra_rows(settings: &Settings, form: &Form) -> Vec<Row> {
    let hint = if matches!(settings.recording, Some(ShortcutKey::Extra(_))) {
        RECORDING_HINT
    } else {
        "Set a length in seconds, or leave it empty for the full replay."
    };
    let mut rows = vec![
        row("Extra Shortcuts", hint)
            .problem(settings.problem(Field::ExtraShortcuts))
            .with(button("Add", || Event::ExtraShortcut(ExtraEdit::Add)).named("Add Shortcut")),
    ];
    let edit = Event::ExtraShortcut;
    rows.extend(
        form.extra_shortcuts
            .iter()
            .enumerate()
            .map(|(index, text)| {
                let name = format!("{SAVE_SHORTCUT_LABEL} {}", index + 1);
                let key = ShortcutKey::Extra(index);
                row(format!("Shortcut {}", index + 1), "")
                    .key(&name)
                    .inset()
                    .with(
                        field(rows::Field::Shortcut, &text.hotkey, "Alt+F9", move |text| {
                            edit(ExtraEdit::Hotkey(index, text))
                        })
                        .named(&name),
                    )
                    .with(record(key, settings.recording == Some(key), &name))
                    .with(
                        field(
                            rows::Field::Number("s"),
                            &text.seconds,
                            "Full",
                            move |text| edit(ExtraEdit::Seconds(index, text)),
                        )
                        .named(format!("Length of {name} in Seconds")),
                    )
                    .with(icon_button(
                        "list-remove-symbolic",
                        &format!("Remove {name}"),
                        move || edit(ExtraEdit::Remove(index)),
                    ))
            }),
    );
    rows
}

pub fn replay_row(settings: &Settings, form: &Form) -> Row {
    row("Replay Length", "Seconds saved with each clip.")
        .problem(settings.problem(Field::ReplayLength))
        .with(number(&form.replay_length, "s", |text| {
            Event::Edit(Edit::ReplayLength(text))
        }))
}

pub fn shortcut_rows<'a>(settings: &'a Settings, form: &'a Form) -> impl Iterator<Item = Row> + 'a {
    // The first one saves a clip, which can't be done without a replay.
    let count = if platform::capture_picker() {
        2
    } else {
        SHORTCUT_LABELS.len()
    };
    let shortcuts = usize::from(form.screenshots_only)..count;
    shortcuts.map(|index| {
        let hint = match index {
            0 => "Type a shortcut or select Record.",
            1 if platform::capture_picker() => "Opens the system capture picker.",
            _ => "",
        };
        shortcut_row(
            ShortcutKey::Main(index),
            SHORTCUT_TITLES[index],
            hint,
            &form.shortcuts[index],
            move |text| Edit::Shortcut(index, text),
            settings,
        )
    })
}

/// `index` is the one in `OPTIONAL_SHORTCUT_LABELS`.
fn optional_shortcut_row(index: usize, settings: &Settings, form: &Form) -> Row {
    shortcut_row(
        ShortcutKey::Optional(index),
        OPTIONAL_SHORTCUT_TITLES[index],
        OPTIONAL_SHORTCUT_HINTS[index],
        &form.optional_shortcuts[index],
        move |text| Edit::OptionalShortcut(index, text),
        settings,
    )
}

struct Limit {
    title: &'static str,
    field: Field,
    subtitle: &'static str,
    unit: &'static str,
    /// What it is set to when turned on.
    start: u32,
    edit: fn(Option<String>) -> Edit,
}

fn limit_row(limit: Limit, value: Option<&str>, settings: &Settings) -> Row {
    let Limit { start, edit, .. } = limit;
    row(limit.title, limit.subtitle)
        .problem(settings.problem(limit.field))
        .with(
            number(value.unwrap_or_default(), limit.unit, move |text| {
                Event::Edit(edit(Some(text)))
            })
            .visible(value.is_some()),
        )
        .with(switch(value.is_some(), move |on| {
            Event::Edit(edit(on.then(|| start.to_string())))
        }))
}

pub fn storage_groups(settings: &Settings, form: &Form) -> [Group; 3] {
    let saved = settings.saved.as_ref();
    let toggle = |title: &str, subtitle: &str, on, edit: fn(bool) -> Edit| {
        row(title, subtitle).with(switch(on, move |on| Event::Edit(edit(on))))
    };
    let after = vec![
        toggle(
            "Notify When Saved",
            platform::NOTIFICATION_DESCRIPTION,
            form.notify,
            Edit::Notify,
        ),
        toggle(
            "Play a Sound When Saved",
            "Recorded desktop audio includes it, so it can be heard in a later clip.",
            form.sound,
            Edit::Sound,
        ),
        toggle(
            "Keep Screenshots",
            "Also saves copied and uploaded screenshots to your clips folder.",
            form.keep_screenshots,
            Edit::KeepScreenshots,
        ),
    ];
    let storage = vec![
        row("Clips Folder", form.clips_folder.display().to_string())
            .problem(settings.problem(Field::ClipsFolder))
            .with(
                icon_button("folder-open-symbolic", "Open Folder", || Event::OpenFolder)
                    // It opens the saved folder, which may not be the one chosen during setup.
                    .visible(settings.setup.is_none()),
            )
            .with(
                button("Choose…", || Event::Browse)
                    .named("Choose the Clips Folder")
                    .enabled(!settings.browsing),
            ),
        limit_row(
            Limit {
                title: "Folder Size Limit",
                field: Field::FolderSizeLimit,
                subtitle: "Deletes the oldest clips and screenshots once the folder is bigger than this.",
                unit: "GB",
                start: saved
                    .and_then(|config| config.cleanup_max_gb)
                    .unwrap_or(DEFAULT_SIZE_LIMIT),
                edit: Edit::SizeLimit,
            },
            form.size_limit.as_deref(),
            settings,
        ),
        limit_row(
            Limit {
                title: "Age Limit",
                field: Field::AgeLimit,
                subtitle: "Deletes clips and screenshots older than this many days.",
                unit: "days",
                start: saved
                    .and_then(|config| config.cleanup_max_days)
                    .unwrap_or(DEFAULT_AGE_LIMIT),
                edit: Edit::AgeLimit,
            },
            form.age_limit.as_deref(),
            settings,
        ),
    ];
    [
        group("After Saving", after),
        group("Storage", storage),
        note(
            "Cleanup permanently removes only unchanged clips and screenshots saved by Chroma. \
             Favorites and recordings to a file are always kept.",
        ),
    ]
}

pub fn groups(settings: &Settings, form: &Form) -> Vec<Group> {
    let mut shortcuts = shortcut_rows(settings, form);
    let mut clips = Vec::new();
    if !form.screenshots_only {
        clips.extend(shortcuts.next());
        clips.extend(extra_rows(settings, form));
        clips.push(optional_shortcut_row(0, settings, form));
    }
    let mut screenshots: Vec<_> = shortcuts.collect();
    if !platform::capture_picker() {
        screenshots.extend(
            (1..OPTIONAL_SHORTCUT_TITLES.len())
                .map(|index| optional_shortcut_row(index, settings, form)),
        );
    }
    let mut groups = vec![
        group("", vec![replay_row(settings, form)]),
        group("Clip Shortcuts", clips),
        group("Screenshot Shortcuts", screenshots),
    ];
    groups.extend(storage_groups(settings, form));
    let setup = row(
        "Setup",
        "Review recording preferences, shortcuts and storage.",
    )
    .with(
        button("Open Setup", || Event::OpenSetup)
            .enabled(!settings.has_pending() && settings.saving.is_empty()),
    );
    groups.push(group("", vec![setup]));
    groups
}
