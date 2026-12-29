use super::rows::{Group, Picture, Row, button, group, label, row, spinner, switch};
use crate::shared::settings::update::{PRODUCT, UpdateEvent};
use crate::shared::settings::{Edit, Event, Form, Settings};

pub fn startup_row(settings: &Settings) -> Row {
    row("Start at Login", "Start the recorder when you log in.")
        .with(switch(settings.autostart_on(), Event::Toggle).enabled(!settings.autostart_locked()))
}

pub fn screenshots_only_row(form: &Form) -> Row {
    row(
        "Screenshots Only",
        "Keep screenshot shortcuts active without buffering video or listening to audio.",
    )
    .with(switch(form.screenshots_only, |on| {
        Event::Edit(Edit::ScreenshotsOnly(on))
    }))
}

/// The app is updated the way it was installed, so this only tells about a new version.
pub fn update_row(settings: &Settings) -> Row {
    let updates = settings.updates();
    let title = match &updates.offer {
        Some(release) => format!("{} {} Available", PRODUCT.name, release.version),
        None => format!("{} {}", PRODUCT.name, PRODUCT.current),
    };
    let subtitle = match &updates.message {
        Some(message) => message.as_str(),
        None if updates.is_available() => "Download this version from GitHub.",
        None => "",
    };
    let (label, event): (_, fn() -> UpdateEvent) = if updates.is_available() {
        ("View Release", || UpdateEvent::ViewRelease)
    } else {
        ("Check for Updates", || UpdateEvent::Check)
    };
    row(title, subtitle)
        .key("update")
        .with(spinner("Checking for Updates", updates.busy))
        .with(button(label, move || Event::Update(event())).enabled(!updates.busy))
}

pub fn check_groups(settings: &Settings) -> Vec<Group> {
    let (note, checks) = match &settings.checks {
        None => ("", &[][..]),
        Some(Ok(checks)) => ("", checks.as_slice()),
        Some(Err(e)) => (e.as_str(), &[][..]),
    };
    let again = row("Recording on This PC", note)
        .with(spinner("Checking", settings.checking))
        .with(button("Check Again", || Event::Check).enabled(!settings.checking));
    let (passed, failed): (Vec<_>, Vec<_>) = checks.iter().partition(|check| check.ok);
    let checks = failed.into_iter().chain(passed).map(|check| {
        let (icon, state) = if check.ok {
            ("object-select-symbolic", "OK")
        } else {
            ("dialog-warning-symbolic", "Needs Attention")
        };
        row(&check.name, &check.detail)
            .picture(Picture::Icon(icon))
            .with(label(state))
    });
    vec![group("", vec![again]), group("", checks.collect())]
}
