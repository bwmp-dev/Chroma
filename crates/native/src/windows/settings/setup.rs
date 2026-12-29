use library::platform;
use windows_reactor::*;

use super::super::shell::{Message, Shell, title};
use super::rows::{beside, caption, card, error, row, switch, text};
use super::{Buttons, Edit, Event, Form, Settings, saving, system};
use crate::shared::settings::setup::*;

const POWER_GLYPH: &str = "\u{E7E8}";
const SOUND_GLYPH: &str = "\u{E767}";
const MIC_GLYPH: &str = "\u{E720}";

pub fn heading(step: Step) -> View {
    title(match step {
        Step::Welcome => "Set up Chroma",
        Step::Shortcuts => "Capture shortcuts",
        Step::Storage => "Your library",
    })
    .into()
}

pub fn rows(
    step: Step,
    settings: &Settings,
    form: &Form,
    context: &ViewContext<Shell>,
) -> Vec<View> {
    let description = match step {
        Step::Welcome => "Choose how Chroma runs in the tray. Changes apply when you finish setup.",
        Step::Shortcuts if form.screenshots_only => "Choose how to take screenshots.",
        Step::Shortcuts => "Choose how to save the last few moments or take a screenshot.",
        Step::Storage => {
            "Chroma uses the selected folder in place. Editing or deleting a recording changes the \
             original file."
        }
    };
    let description = text(description).margin(Thickness::new(0.0, 0.0, 0.0, 12.0));
    let mut rows = vec![description.into()];
    match step {
        Step::Welcome => rows.extend(welcome_rows(settings, form, context)),
        Step::Shortcuts => rows.extend(saving::shortcut_rows(settings, form, context)),
        Step::Storage => rows.extend(saving::storage_rows(settings, form, context)),
    }
    rows
}

fn welcome_rows(settings: &Settings, form: &Form, context: &ViewContext<Shell>) -> Vec<View> {
    let toggle = |icon, name: &str, description: &str, on, event: fn(bool) -> Event| {
        let change = context.callback(move |on| Message::Settings(event(on)));
        row(
            icon,
            name,
            description,
            None,
            switch(name, on, None, true, change),
        )
    };
    let autostart = settings.setup.as_ref().and_then(|setup| setup.autostart);
    let mut rows = vec![
        toggle(
            POWER_GLYPH,
            platform::STARTUP_LABEL,
            if form.screenshots_only {
                "Start screenshot shortcuts in the tray when you sign in."
            } else {
                "Start the replay recorder and screenshot shortcuts when you sign in."
            },
            autostart.unwrap_or_else(|| settings.autostart_on()),
            Event::SetupAutostart,
        ),
        system::screenshots_only_row(form, context),
    ];
    if !form.screenshots_only {
        rows.extend([
            saving::replay_row(settings, form, context),
            toggle(
                SOUND_GLYPH,
                "System audio",
                "Include playback from your computer.",
                form.system_audio,
                |on| Event::Edit(Edit::SystemAudio(on)),
            ),
            toggle(
                MIC_GLYPH,
                "Microphone",
                "Include your voice in saved clips.",
                form.mic,
                |on| Event::Edit(Edit::Mic(on)),
            ),
        ]);
    }
    rows
}

pub fn bar(
    step: Step,
    settings: &Settings,
    buttons: &Buttons,
    running: bool,
    context: &ViewContext<Shell>,
) -> View {
    let number = match step {
        Step::Welcome => 1,
        Step::Shortcuts => 2,
        Step::Storage => 3,
    };
    let mut lines: Vec<View> = vec![text(format!("Step {number} of 3")).into()];
    if let Some(problem) = &settings.problem {
        lines.push(
            error(&problem.text)
                .automation_live_setting(AutomationLiveSetting::Assertive)
                .into(),
        );
    }
    if step == Step::Storage {
        let consequence = settings.consequence(running);
        if !consequence.is_empty() {
            lines.push(caption(consequence).into());
        }
    }
    let back = if step == Step::Welcome {
        "Cancel"
    } else {
        "Back"
    };
    let forward = match step {
        Step::Storage if settings.applying => "Finishing…",
        Step::Storage => "Finish setup",
        _ => "Continue",
    };
    let buttons = beside(vec![
        Button::new()
            .content(back)
            .on_click(context.callback(|()| Message::Settings(Event::SetupBack)))
            .into(),
        Button::new()
            .element_ref(&buttons.forward)
            .style(ButtonStyle::Accent)
            .content(forward)
            .on_click(context.callback(|()| Message::Settings(Event::SetupContinue)))
            .into(),
    ]);
    let bar = Grid::new()
        .columns([GridLength::STAR, GridLength::Auto])
        .column_spacing(24.0)
        .children((
            StackPanel::new()
                .vertical_alignment(VerticalAlignment::Center)
                .children(lines),
            buttons
                .grid_column(1)
                .vertical_alignment(VerticalAlignment::Center),
        ));
    card().content(bar).into()
}
