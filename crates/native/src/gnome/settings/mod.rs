use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use protocol::HeardPhrase;

mod audio;
mod capture;
mod games;
mod rows;
mod saving;
mod setup;
mod sharing;
mod shortcut;
mod system;
mod voice;

use self::rows::{Group, Page, Picture, Sink, button, group, note, row};
use crate::shared::settings::{Event, Form, Section, Settings, Step};

/// What the page shows about the recorder.
#[derive(Default)]
pub struct Recorder {
    pub running: bool,
    pub stopped: bool,
    pub heard: Option<HeardPhrase>,
}

type Place = (Option<Section>, Option<Step>);

fn place(settings: &Settings) -> Place {
    (settings.section(), settings.setup_step())
}

pub fn title(settings: &Settings) -> &'static str {
    match place(settings) {
        (_, Some(step)) => setup::title(step),
        (Some(section), None) => section_title(section),
        (None, None) => "Settings",
    }
}

/// The section's title capitalized as GNOME titles are.
fn section_title(section: Section) -> &'static str {
    match section {
        Section::Startup => "Startup & Updates",
        Section::SystemCheck => "System Check",
        section => section.title(),
    }
}

fn section_icon(section: Section) -> &'static str {
    match section {
        Section::Capture => "video-display-symbolic",
        Section::Games => "input-gaming-symbolic",
        Section::Audio => "audio-volume-high-symbolic",
        Section::Saving => "drive-harddisk-symbolic",
        Section::Voice => "audio-input-microphone-symbolic",
        Section::Sharing => "send-to-symbolic",
        Section::Startup => "system-shutdown-symbolic",
        Section::SystemCheck => "object-select-symbolic",
    }
}

fn section_list(settings: &Settings) -> Vec<Group> {
    let failed = settings.checks.iter().flatten().flatten();
    let failed = failed.filter(|check| !check.ok).count();
    let rows = Section::ALL.map(|section| {
        let update = settings.updates().note();
        let subtitle = match section {
            Section::SystemCheck if failed == 1 => "1 problem found.".into(),
            Section::SystemCheck if failed > 1 => format!("{failed} problems found."),
            Section::Startup => {
                update.unwrap_or_else(|| "How Chroma starts when you log in.".into())
            }
            _ => section.description().into(),
        };
        row(section_title(section), subtitle)
            .picture(Picture::Icon(section_icon(section)))
            .opens(move || Event::Show(section))
    });
    vec![group("", rows.into())]
}

fn unread(settings: &Settings) -> Vec<Group> {
    let Some(e) = &settings.unreadable else {
        return vec![note("Loading settings…")];
    };
    let problem = row("Couldn't Read the Settings", e)
        .picture(Picture::Icon("dialog-warning-symbolic"))
        .with(button("Try Again", || Event::Reload));
    vec![group("", vec![problem])]
}

fn section_groups(section: Section, settings: &Settings, recorder: &Recorder) -> Vec<Group> {
    match section {
        Section::SystemCheck => return system::check_groups(settings),
        Section::Sharing => return sharing::groups(settings),
        _ => {}
    }
    let form = settings.form();
    let mut groups = Vec::new();
    if section == Section::Startup {
        let only = form.as_ref().map(system::screenshots_only_row);
        let startup = [system::startup_row(settings)].into_iter().chain(only);
        groups.push(group("", vec![system::update_row(settings)]));
        groups.push(group("", startup.collect()));
    }
    let Some(form) = form else {
        groups.extend(unread(settings));
        return groups;
    };
    match section {
        Section::Capture => groups.extend(capture::groups(settings, &form)),
        Section::Games => groups.extend(games::groups(settings, &form)),
        Section::Audio => {
            let saved = settings.saved.as_ref().map(Form::from);
            let saved = saved.as_ref().unwrap_or(&form);
            groups.extend(audio::groups(settings, &form, saved));
        }
        Section::Saving => groups.extend(saving::groups(settings, &form)),
        Section::Voice => {
            groups.extend(voice::groups(settings, &form, recorder.heard.as_ref()));
        }
        Section::Startup | Section::Sharing | Section::SystemCheck => {}
    }
    let stopped = note(if recorder.stopped {
        "The recorder isn't running. Changes to it take effect when it starts."
    } else {
        ""
    });
    // Nobody would find it below a long list.
    let end = if section == Section::Games {
        1
    } else {
        groups.len()
    };
    groups.insert(end, stopped);
    groups
}

fn groups(settings: &Settings, recorder: &Recorder) -> Vec<Group> {
    match place(settings) {
        (_, Some(step)) => match settings.form() {
            Some(form) => setup::groups(step, settings, &form),
            None => unread(settings),
        },
        (Some(section), None) => section_groups(section, settings, recorder),
        (None, None) => section_list(settings),
    }
}

/// Offers to apply or discard the changes that wait for it, or leads through the setup.
struct Bar {
    root: gtk::Revealer,
    content: gtk::Box,
    text: gtk::Label,
    problem: gtk::Label,
    consequence: gtk::Label,
    spinner: gtk::Spinner,
    back: gtk::Button,
    forward: gtk::Button,
}

impl Bar {
    fn new(sink: &Rc<Sink>, in_setup: &Rc<Cell<bool>>) -> Self {
        let label = |classes: Vec<&str>| {
            gtk::Label::builder()
                .css_classes(classes)
                .xalign(0.0)
                .wrap(true)
                .build()
        };
        let text = label(vec![]);
        text.set_accessible_role(gtk::AccessibleRole::Status);
        let problem = label(vec!["error"]);
        let consequence = label(vec!["caption", "dim-label"]);
        let texts = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(3)
            .hexpand(true)
            .valign(gtk::Align::Center)
            .build();
        texts.append(&text);
        texts.append(&problem);
        texts.append(&consequence);
        let button = |setup: fn() -> Event, otherwise: fn() -> Event| {
            let button = gtk::Button::new();
            let (sink, in_setup) = (Rc::clone(sink), Rc::clone(in_setup));
            button.connect_clicked(move |_| {
                sink.send(if in_setup.get() { setup() } else { otherwise() });
            });
            button
        };
        let back = button(|| Event::SetupBack, || Event::Discard);
        let forward = button(|| Event::SetupContinue, || Event::Apply);
        forward.add_css_class("suggested-action");
        let spinner = gtk::Spinner::new();
        let buttons = gtk::Box::builder()
            .spacing(6)
            .halign(gtk::Align::End)
            .valign(gtk::Align::Center)
            .build();
        buttons.append(&spinner);
        buttons.append(&back);
        buttons.append(&forward);
        let content = gtk::Box::builder()
            .css_classes(["toolbar"])
            .spacing(12)
            .margin_start(6)
            .margin_end(6)
            .build();
        content.append(&texts);
        content.append(&buttons);
        let whole = gtk::Box::new(gtk::Orientation::Vertical, 0);
        whole.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        whole.append(&content);
        let root = gtk::Revealer::builder()
            .transition_type(gtk::RevealerTransitionType::SlideUp)
            .child(&whole)
            .build();
        Self {
            root,
            content,
            text,
            problem,
            consequence,
            spinner,
            back,
            forward,
        }
    }

    /// Returns whether the bar had the focus and goes away.
    fn show(&self, settings: &Settings, running: bool) -> bool {
        let applying = settings.applying;
        let step = settings.setup_step();
        let pending = settings.has_pending();
        let shown = step.is_some() || pending || applying || settings.problem.is_some();
        let had_focus = self.root.reveals_child() && self.root.focus_child().is_some();
        self.root.set_reveal_child(shown);
        if !shown {
            // The text stays while the bar goes away.
            return had_focus;
        }
        let problem = settings.problem.as_ref().map(|problem| &*problem.text);
        let text = match step {
            Some(step) => format!("Step {} of 3", setup::number(step)),
            None if problem.is_some() => String::new(),
            None if applying => "Applying…".into(),
            None => "You have changes that aren't applied yet.".into(),
        };
        let consequence = match step {
            None | Some(Step::Storage) => settings.consequence(running),
            Some(_) => "",
        };
        let problem = problem.unwrap_or_default();
        if self.problem.label() != problem && !problem.is_empty() {
            let priority = gtk::AccessibleAnnouncementPriority::High;
            self.problem.announce(problem, priority);
        }
        for (label, text) in [
            (&self.text, &*text),
            (&self.problem, problem),
            (&self.consequence, consequence),
        ] {
            label.set_label(text);
            label.set_visible(!text.is_empty());
        }
        self.spinner.set_visible(applying);
        self.spinner.set_spinning(applying);
        let (back, forward) = match step {
            None => ("Discard", "Apply"),
            Some(Step::Welcome) => ("Cancel", "Continue"),
            Some(Step::Shortcuts) => ("Back", "Continue"),
            Some(Step::Storage) => ("Back", "Finish Setup"),
        };
        self.back.set_label(back);
        self.forward.set_label(forward);
        for button in [&self.back, &self.forward] {
            button.set_visible(step.is_some() || pending || applying);
        }
        // The other one stays enabled, because it may have the focus.
        self.back.set_sensitive(!applying);
        false
    }
}

pub struct SettingsPage {
    root: gtk::Box,
    holder: adw::Bin,
    /// Another one for each place, so that it opens at its top.
    page: RefCell<Option<(Place, Page)>>,
    bar: Bar,
    in_setup: Rc<Cell<bool>>,
    sink: Rc<Sink>,
    narrow: Cell<bool>,
}

impl SettingsPage {
    pub fn new() -> Self {
        let sink = Rc::<Sink>::default();
        let in_setup = Rc::<Cell<bool>>::default();
        let bar = Bar::new(&sink, &in_setup);
        let holder = adw::Bin::builder().vexpand(true).build();
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.append(&holder);
        root.append(&bar.root);
        Self {
            root,
            holder,
            page: RefCell::default(),
            bar,
            in_setup,
            sink,
            narrow: Cell::default(),
        }
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }

    pub fn connect(&self, run: impl Fn(Event) + 'static) {
        self.sink.connect(run);
    }

    /// Arranges the page for a window with little width.
    pub fn set_narrow(&self, narrow: bool) {
        self.narrow.set(narrow);
        self.bar.content.set_orientation(if narrow {
            gtk::Orientation::Vertical
        } else {
            gtk::Orientation::Horizontal
        });
    }

    /// Returns whether another place is shown than before.
    pub fn show(&self, settings: &Settings, recorder: &Recorder) -> bool {
        let place = place(settings);
        self.in_setup.set(place.1.is_some());
        let mut page = self.page.borrow_mut();
        let moved = page.as_ref().is_none_or(|(shown, _)| *shown != place);
        self.sink.show(|| {
            if moved {
                let new = Page::new(&self.sink);
                self.holder.set_child(Some(new.widget()));
                *page = Some((place, new));
            }
            if let Some((_, page)) = &*page {
                page.show(groups(settings, recorder), self.narrow.get());
            }
            let lost_focus = self.bar.show(settings, recorder.running);
            if let Some((_, page)) = page.as_ref().filter(|_| lost_focus && !moved) {
                page.focus_first();
            }
        });
        moved
    }

    /// Gives the focus to the row of the section that was open last, or into the open one.
    pub fn focus(&self, last: Section) {
        let page = self.page.borrow();
        let Some((place, page)) = &*page else {
            return;
        };
        match place {
            (_, Some(_)) => _ = self.bar.forward.grab_focus(),
            (Some(_), None) => page.focus_first(),
            (None, None) => page.focus_row(section_title(last)),
        }
    }
}
