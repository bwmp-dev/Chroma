use super::rows::{Group, group, note, row, switch};
use super::{saving, system};
use crate::shared::settings::{Edit, Event, Form, Settings, Step};

pub fn title(step: Step) -> &'static str {
    match step {
        Step::Welcome => "Set Up Chroma",
        Step::Shortcuts => "Capture Shortcuts",
        Step::Storage => "Your Library",
    }
}

pub fn number(step: Step) -> u32 {
    match step {
        Step::Welcome => 1,
        Step::Shortcuts => 2,
        Step::Storage => 3,
    }
}

pub fn groups(step: Step, settings: &Settings, form: &Form) -> Vec<Group> {
    let mut groups = vec![note(match step {
        Step::Welcome => {
            "Choose how Chroma runs in the background. Changes apply when you finish setup."
        }
        Step::Shortcuts if form.screenshots_only => "Choose how to take screenshots.",
        Step::Shortcuts => "Choose how to save the last few moments or take a screenshot.",
        Step::Storage => {
            "Chroma uses the selected folder in place. Editing or deleting a recording changes \
             the original file."
        }
    })];
    match step {
        Step::Welcome => groups.extend(welcome_groups(settings, form)),
        Step::Shortcuts => {
            let rows = saving::shortcut_rows(settings, form);
            groups.push(group("", rows.collect()));
        }
        Step::Storage => groups.extend(saving::storage_groups(settings, form)),
    }
    groups
}

fn welcome_groups(settings: &Settings, form: &Form) -> [Group; 2] {
    let autostart = settings.setup.as_ref().and_then(|setup| setup.autostart);
    let autostart = autostart.unwrap_or_else(|| settings.autostart_on());
    let start = row(
        "Start at Login",
        if form.screenshots_only {
            "Start screenshot shortcuts when you log in."
        } else {
            "Start the replay recorder and screenshot shortcuts when you log in."
        },
    )
    .with(switch(autostart, Event::SetupAutostart));
    let mut recording = Vec::new();
    if !form.screenshots_only {
        let toggle = |title: &str, subtitle: &str, on, edit: fn(bool) -> Edit| {
            row(title, subtitle).with(switch(on, move |on| Event::Edit(edit(on))))
        };
        recording = vec![
            saving::replay_row(settings, form),
            toggle(
                "System Audio",
                "Include playback from your computer.",
                form.system_audio,
                Edit::SystemAudio,
            ),
            toggle(
                "Microphone",
                "Include your voice in saved clips.",
                form.mic,
                Edit::Mic,
            ),
        ];
    }
    [
        group("", vec![start, system::screenshots_only_row(form)]),
        group("", recording),
    ]
}
