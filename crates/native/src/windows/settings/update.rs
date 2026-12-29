use library::update::Release;
use windows_reactor::*;

use super::super::shell::{Message, Shell};
use super::rows::{beside, row};
use super::{Event, Settings};
use crate::shared::settings::update::*;

const UPDATE_GLYPH: &str = "\u{E895}";

pub fn update_row(settings: &Settings, context: &ViewContext<Shell>) -> View {
    let updates = &settings.updates;
    let install = updates.offer.as_ref().is_some_and(Release::can_install);
    let waits = install && settings.changing();
    let title = match &updates.offer {
        Some(release) => format!("{} {} available", PRODUCT.name, release.version),
        None => format!("{} {}", PRODUCT.name, PRODUCT.current),
    };
    let description = if waits {
        "Apply or discard your changes before updating.".into()
    } else if let Some(message) = &updates.message {
        message.clone()
    } else if install {
        format!(
            "Save any replay first. Updating restarts {} and clears the replay buffer.",
            PRODUCT.name
        )
    } else if updates.is_available() {
        "Open GitHub to download this version manually.".into()
    } else {
        String::new()
    };
    let (label, event): (_, fn() -> UpdateEvent) = match (updates.is_available(), install) {
        (false, _) => ("Check for updates", || UpdateEvent::Check),
        (_, true) => ("Update and restart", || UpdateEvent::Install),
        _ => ("View release", || UpdateEvent::ViewRelease),
    };
    let mut controls: Vec<View> = Vec::new();
    if updates.busy {
        controls.push(
            ProgressRing::new()
                .automation_name("Updating")
                .width(20.0)
                .height(20.0)
                .vertical_alignment(VerticalAlignment::Center)
                .into(),
        );
    }
    controls.push(
        Button::new()
            .content(label)
            .is_enabled(!updates.busy && !waits)
            .on_click(context.callback(move |()| Message::Settings(Event::Update(event()))))
            .into(),
    );
    row(UPDATE_GLYPH, &title, &description, None, beside(controls))
}
