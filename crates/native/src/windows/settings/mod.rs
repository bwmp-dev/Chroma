use library::recorder::RecorderState;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::IsIconic;
use windows_reactor::*;

use super::files::{self, Owner};
use super::shell::{CAPTION_SIZE, Message, SECONDARY_OPACITY, Shell, title};

mod audio;
mod capture;
mod games;
pub mod rows;
mod saving;
mod setup;
mod sharing;
mod system;
mod update;
mod voice;

use crate::shared::settings as shared;
pub use crate::shared::settings::*;

const CHEVRON_GLYPH: &str = "\u{E76C}";
const WARNING_GLYPH: &str = "\u{E7BA}";

/// Does work in the background and returns what came of it.
pub fn run(work: Work, app: &str, owner: Option<Owner>) -> Event {
    let minimized = |owner: Owner| unsafe { IsIconic(HWND(owner.0.get() as _)) }.as_bool();
    match work {
        // Nobody sees the levels then.
        Work::ReadLevels(probe) if owner.is_some_and(minimized) => Event::Levels(probe, None),
        work => shared::run(work, app, |what| files::choose(what, owner)),
    }
}

impl Section {
    fn icon(self) -> &'static str {
        match self {
            Self::Capture => "\u{E7F4}",
            Self::Games => "\u{E7FC}",
            Self::Audio => "\u{E767}",
            Self::Saving => "\u{EDA2}",
            Self::Voice => "\u{E720}",
            Self::Sharing => "\u{E72D}",
            Self::Startup => "\u{E7E8}",
            Self::SystemCheck => "\u{E9D9}",
        }
    }
}

/// The buttons that open and close a section.
#[derive(Default)]
pub struct Buttons {
    sections: [ElementRef<Button>; Section::ALL.len()],
    back: ElementRef<Button>,
    forward: ElementRef<Button>,
}

impl Buttons {
    /// The button to focus after a section or a step of setup opened or closed.
    pub fn focus_target(&self, settings: &Settings) -> &ElementRef<Button> {
        if settings.setup.is_some() {
            return &self.forward;
        }
        let mut buttons = Section::ALL.iter().zip(&self.sections);
        let opened =
            buttons.find(|(section, _)| settings.section.is_none() && **section == settings.last);
        opened.map_or(&self.back, |(_, button)| button)
    }
}

/// The page's title, or the way back to it from a section.
pub fn heading(settings: &Settings, buttons: &Buttons, context: &ViewContext<Shell>) -> View {
    if let Some(step) = settings.setup_step() {
        return setup::heading(step);
    }
    let Some(section) = settings.section else {
        return title("Settings").into();
    };
    StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(8.0)
        .children((
            Button::new()
                .element_ref(&buttons.back)
                .automation_name("Back to Settings")
                .style(ButtonStyle::Subtle)
                .padding(Thickness::new(8.0, 0.0, 8.0, 0.0))
                // Puts the text where the title is without a section.
                .margin(Thickness::new(-9.0, -3.0, 0.0, -3.0))
                .on_click(context.callback(|()| Message::Settings(Event::Close)))
                .content(title("Settings").opacity(SECONDARY_OPACITY)),
            FontIcon::new()
                .glyph(CHEVRON_GLYPH)
                .font_size(14.0)
                .opacity(SECONDARY_OPACITY)
                .vertical_alignment(VerticalAlignment::Center),
            title(section.title()).vertical_alignment(VerticalAlignment::Center),
        ))
        .into()
}

pub fn page(
    settings: &Settings,
    buttons: &Buttons,
    recorder: &RecorderState,
    context: &ViewContext<Shell>,
) -> View {
    if let Some(step) = settings.setup_step() {
        let rows = match settings.form() {
            Some(form) => setup::rows(step, settings, &form, context),
            None => vec![unread(settings, context)],
        };
        return StackPanel::new().spacing(4.0).children(rows).into();
    }
    let Some(section) = settings.section else {
        return section_list(settings, buttons, context);
    };
    let mut rows = Vec::new();
    if section == Section::Startup {
        rows.push(update::update_row(settings, context));
        rows.push(system::startup_row(settings, context));
    }
    if section == Section::SystemCheck {
        rows.extend(system::check_rows(settings, context));
    } else if section == Section::Sharing {
        rows.extend(sharing::rows(settings, context));
    } else if let Some(form) = settings.form() {
        match section {
            Section::Capture => rows.extend(capture::rows(settings, &form, context)),
            Section::Games => rows.extend(games::rows(settings, &form, context)),
            Section::Audio => {
                let saved = settings
                    .saved
                    .as_ref()
                    .map_or_else(|| form.clone(), Form::from);
                rows.extend(audio::rows(settings, &form, &saved, context));
            }
            Section::Saving => rows.extend(saving::rows(settings, &form, context)),
            Section::Voice => {
                let heard = match recorder {
                    RecorderState::Running(status) => status.last_heard.as_ref(),
                    _ => None,
                };
                rows.extend(voice::rows(settings, &form, heard, context));
            }
            Section::Startup => rows.push(system::screenshots_only_row(&form, context)),
            Section::Sharing | Section::SystemCheck => {}
        }
        if matches!(recorder, RecorderState::NotRunning) {
            let note = "The recorder isn't running. Changes to it take effect when it starts.";
            let note = rows::caption(note).margin(Thickness::new(0.0, 8.0, 0.0, 0.0));
            // Nobody would find it below a long list.
            let end = rows.len() - usize::from(section == Section::Games);
            rows.insert(end, note.into());
        }
    } else {
        rows.push(unread(settings, context));
    }
    StackPanel::new().spacing(4.0).children(rows).into()
}

fn unread(settings: &Settings, context: &ViewContext<Shell>) -> View {
    let Some(e) = &settings.unreadable else {
        return ProgressRing::new()
            .automation_name("Loading settings")
            .margin(24.0)
            .into();
    };
    rows::row(
        WARNING_GLYPH,
        "Couldn't read the settings",
        e,
        None,
        Button::new()
            .content("Try again")
            .on_click(context.callback(|()| Message::Settings(Event::Reload))),
    )
}

fn section_list(settings: &Settings, buttons: &Buttons, context: &ViewContext<Shell>) -> View {
    let rows = Section::ALL.iter().zip(&buttons.sections);
    let rows = rows.map(|(&section, button)| {
        let failed = settings.checks.iter().flatten().flatten();
        let failed = failed.filter(|check| !check.ok).count();
        let description = match failed {
            1 if section == Section::SystemCheck => "1 problem found.".into(),
            2.. if section == Section::SystemCheck => format!("{failed} problems found."),
            _ => {
                let update = settings.updates.note();
                let update = update.filter(|_| section == Section::Startup);
                update.unwrap_or_else(|| section.description().into())
            }
        };
        let chevron = FontIcon::new().glyph(CHEVRON_GLYPH).font_size(CAPTION_SIZE);
        let content =
            rows::row_content(section.icon(), section.title(), &description, None, chevron);
        Button::new()
            .element_ref(button)
            .automation_name(section.title())
            .background(ThemeBrush::CardBackground)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .horizontal_content_alignment(HorizontalAlignment::Stretch)
            .padding(Thickness::new(16.0, 12.0, 16.0, 12.0))
            .min_height(68.0)
            .on_click(context.callback(move |()| Message::Settings(Event::Show(section))))
            .content(content)
            .into()
    });
    StackPanel::new()
        .spacing(4.0)
        .children(rows.collect::<Vec<View>>())
        .into()
}

/// Offers to apply or discard the changes that wait for it, and shows why a save failed.
pub fn bar(
    settings: &Settings,
    buttons: &Buttons,
    running: bool,
    context: &ViewContext<Shell>,
) -> Option<View> {
    if let Some(step) = settings.setup_step() {
        return Some(setup::bar(step, settings, buttons, running, context));
    }
    let pending = settings.has_pending();
    let applying = settings.applying;
    if !pending && !applying && settings.problem.is_none() {
        return None;
    }
    let mut lines: Vec<View> = Vec::new();
    if let Some(problem) = &settings.problem {
        lines.push(
            rows::error(&problem.text)
                .automation_live_setting(AutomationLiveSetting::Assertive)
                .into(),
        );
    } else {
        let state = if applying {
            "Applying…"
        } else {
            "You have changes that aren't applied yet."
        };
        lines.push(rows::text(state).into());
    }
    let consequence = settings.consequence(running);
    if !consequence.is_empty() {
        lines.push(rows::caption(consequence).into());
    }
    let mut controls: Vec<View> = Vec::new();
    if applying {
        controls.push(ProgressRing::new().width(20.0).height(20.0).into());
    } else if pending {
        let button = |name, event: fn() -> Event| {
            Button::new()
                .content(name)
                .on_click(context.callback(move |()| Message::Settings(event())))
        };
        controls.push(button("Discard", || Event::Discard).into());
        let apply = button("Apply", || Event::Apply);
        controls.push(apply.style(ButtonStyle::Accent).into());
    }
    let bar = Grid::new()
        .columns([GridLength::STAR, GridLength::Auto])
        .column_spacing(24.0)
        .children((
            StackPanel::new()
                .vertical_alignment(VerticalAlignment::Center)
                .children(lines),
            rows::beside(controls)
                .grid_column(1)
                .vertical_alignment(VerticalAlignment::Center),
        ));
    Some(rows::card().content(bar).into())
}
