use library::platform;
use windows_reactor::*;

use super::super::shell::{Message, Shell};
use super::rows::{beside, row, switch, text};
use super::{Edit, Event, Form, Settings};

const POWER_GLYPH: &str = "\u{E7E8}";
const CAMERA_GLYPH: &str = "\u{E722}";
const CHECK_GLYPH: &str = "\u{E9D9}";
const PASSED_GLYPH: &str = "\u{E73E}";
const FAILED_GLYPH: &str = "\u{E7BA}";

pub fn startup_row(settings: &Settings, context: &ViewContext<Shell>) -> View {
    row(
        POWER_GLYPH,
        platform::STARTUP_LABEL,
        platform::STARTUP_HINT,
        None,
        switch(
            platform::STARTUP_LABEL,
            settings.autostart_on(),
            settings.autostart.is_none().then_some("Loading…"),
            !settings.autostart_locked(),
            context.callback(|on| Message::Settings(Event::Toggle(on))),
        ),
    )
}

pub fn screenshots_only_row(form: &Form, context: &ViewContext<Shell>) -> View {
    row(
        CAMERA_GLYPH,
        "Screenshots only",
        "Keep screenshot shortcuts active without buffering video or listening to audio.",
        None,
        switch(
            "Screenshots only",
            form.screenshots_only,
            None,
            true,
            context.callback(|on| Message::Settings(Event::Edit(Edit::ScreenshotsOnly(on)))),
        ),
    )
}

pub fn check_rows(settings: &Settings, context: &ViewContext<Shell>) -> Vec<View> {
    let mut controls: Vec<View> = Vec::new();
    if settings.checking {
        controls.push(
            ProgressRing::new()
                .automation_name("Checking")
                .width(20.0)
                .height(20.0)
                .vertical_alignment(VerticalAlignment::Center)
                .into(),
        );
    }
    controls.push(
        Button::new()
            .content("Check again")
            .is_enabled(!settings.checking)
            .on_click(context.callback(|()| Message::Settings(Event::Check)))
            .into(),
    );
    let (note, checks) = match &settings.checks {
        None => ("", &[][..]),
        Some(Ok(checks)) => ("", checks.as_slice()),
        Some(Err(e)) => (e.as_str(), &[][..]),
    };
    let mut rows = vec![row(
        CHECK_GLYPH,
        "Recording on this PC",
        note,
        None,
        beside(controls),
    )];
    let (passed, failed): (Vec<_>, Vec<_>) = checks.iter().partition(|check| check.ok);
    rows.extend(failed.into_iter().chain(passed).map(|check| {
        let (icon, state) = if check.ok {
            (PASSED_GLYPH, "OK")
        } else {
            (FAILED_GLYPH, "Needs attention")
        };
        row(icon, &check.name, &check.detail, None, text(state))
    }));
    rows
}
