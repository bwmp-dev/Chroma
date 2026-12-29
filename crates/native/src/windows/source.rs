use std::collections::HashMap;
use std::rc::Rc;

use protocol::{Request, Response, SourceChoice, WindowTarget};
use windows_reactor::*;

use super::shell::{Message, Shell};

const MAX_WIDTH: f64 = 220.0;

/// Choosing what is recorded, which lasts until the recorder restarts.
#[derive(Default)]
pub struct Source {
    /// The open windows in the menu.
    windows: Vec<WindowTarget>,
    latest: Vec<WindowTarget>,
    held: bool,
    sending: Option<SourceChoice>,
    /// The choice to send after `sending`.
    next: Option<SourceChoice>,
}

impl Source {
    pub fn set_windows(&mut self, windows: Vec<WindowTarget>) {
        self.latest = windows;
        self.hold(self.held);
    }

    /// Changing the items of an open menu closes it, so they stay the same while it may be open.
    pub fn hold(&mut self, held: bool) {
        self.held = held;
        if !held {
            self.windows.clone_from(&self.latest);
        }
    }

    /// Returns the choice to send now.
    pub fn pick(&mut self, choice: SourceChoice) -> Option<SourceChoice> {
        if self.sending.is_some() {
            self.next = Some(choice);
            return None;
        }
        self.sending = Some(choice.clone());
        Some(choice)
    }

    /// Returns the choice that is in effect after a reply, if it was accepted, and the next one to
    /// send.
    pub fn sent(&mut self, accepted: bool) -> (Option<SourceChoice>, Option<SourceChoice>) {
        let sent = self.sending.take().filter(|_| accepted);
        let next = self.next.take().and_then(|choice| self.pick(choice));
        (sent, next)
    }

    fn shown<'a>(&'a self, current: &'a SourceChoice) -> &'a SourceChoice {
        let picked = self.next.as_ref().or(self.sending.as_ref());
        picked.unwrap_or(current)
    }

    pub fn button(
        &self,
        current: &SourceChoice,
        games: &[WindowTarget],
        context: &ViewContext<Shell>,
    ) -> View {
        let mut items = Vec::new();
        let mut choices = HashMap::new();
        for (index, entry) in entries(games, &self.windows).into_iter().enumerate() {
            let key = index.to_string();
            match entry {
                Entry::Choice(label, choice) => {
                    choices.insert(key.clone(), choice);
                    items.push(MenuItem::item(key, label));
                }
                Entry::Heading(label) => {
                    items.push(MenuItem::separator(format!("before {key}")));
                    items.push(MenuItem::disabled(key, label));
                }
            }
        }
        let menu = Menu::new(
            items,
            context.callback(move |key: Key| {
                let choice = key.as_str().and_then(|key| choices.get(key));
                Message::PickSource(choice.expect("the menu only offers choices").clone())
            }),
        );
        let label = match self.shown(current) {
            SourceChoice::Auto => "Auto",
            SourceChoice::Monitor => "Monitor",
            SourceChoice::Window(target) => &target.title,
        };
        let button = DropDownButton::new()
            .automation_name(format!("Choose what to record: {label}"))
            .max_width(MAX_WIDTH)
            .content(
                TextBlock::new()
                    .text(label)
                    .text_trimming(TextTrimming::CharacterEllipsis),
            )
            .menu(menu);
        // DropDownButton doesn't tell when its menu opens, but the menu takes the focus from it.
        Border::new()
            .on_pointer_entered(context.callback(|_| Message::HoldSources(false)))
            .on_got_focus(context.callback(|_| Message::HoldSources(false)))
            .on_lost_focus(context.callback(|_| Message::HoldSources(true)))
            .content(button)
            .into()
    }
}

#[derive(Debug, PartialEq)]
enum Entry {
    Heading(&'static str),
    Choice(Rc<str>, SourceChoice),
}

fn entries(games: &[WindowTarget], windows: &[WindowTarget]) -> Vec<Entry> {
    let is = |game: &WindowTarget, window: &WindowTarget| {
        games::manual_match(game, &window.executable, &window.title)
    };
    let choice = |label: &str, target: &WindowTarget| {
        Entry::Choice(label.into(), SourceChoice::Window(target.clone()))
    };
    let mut entries = vec![
        Entry::Choice("Auto: your games".into(), SourceChoice::Auto),
        Entry::Choice("Entire monitor".into(), SourceChoice::Monitor),
    ];
    if !games.is_empty() {
        entries.push(Entry::Heading("Your games"));
    }
    entries.extend(games.iter().map(|game| {
        if windows.iter().any(|window| is(game, window)) {
            choice(&game.title, game)
        } else {
            choice(&format!("{} (not running)", game.title), game)
        }
    }));
    let others = windows
        .iter()
        .filter(|window| !games.iter().any(|game| is(game, window)));
    let others: Vec<_> = others.map(|window| choice(&window.title, window)).collect();
    if !others.is_empty() {
        entries.push(Entry::Heading("Open windows"));
        entries.extend(others);
    }
    entries
}

/// Empty when the recorder can't list them, which leaves the other choices.
pub fn windows() -> Vec<WindowTarget> {
    match protocol::send(&Request::ListWindows) {
        Ok(Response::Windows(windows)) => windows.into_iter().map(|window| window.target).collect(),
        _ => Vec::new(),
    }
}

pub fn send(choice: SourceChoice) -> Result<(), String> {
    let error = match protocol::send(&Request::SetSource(choice)) {
        Ok(Response::Ok) => return Ok(()),
        Ok(Response::Error(e)) => e,
        Ok(other) => format!("unexpected response {other:?}"),
        Err(e) => e.to_string(),
    };
    Err(format!("Couldn't change what's recorded: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(executable: &str, title: &str) -> WindowTarget {
        WindowTarget {
            executable: executable.into(),
            title: title.into(),
            quality: None,
        }
    }

    #[test]
    fn a_refused_source_returns_to_the_previous_one() {
        let mut source = Source::default();
        let current = SourceChoice::Auto;
        assert_eq!(
            source.pick(SourceChoice::Monitor),
            Some(SourceChoice::Monitor)
        );
        assert_eq!(source.shown(&current), &SourceChoice::Monitor);
        assert_eq!(source.sent(false), (None, None));
        assert_eq!(source.shown(&current), &current);
    }

    #[test]
    fn choices_are_sent_in_order_and_only_the_last_waiting_one() {
        let mut source = Source::default();
        let window = |name: &str| SourceChoice::Window(target(name, name));
        source.pick(window("a"));
        assert_eq!(source.pick(window("b")), None);
        assert_eq!(source.pick(window("c")), None);
        assert_eq!(source.shown(&SourceChoice::Auto), &window("c"));
        assert_eq!(source.sent(true), (Some(window("a")), Some(window("c"))));
        assert_eq!(source.sent(true), (Some(window("c")), None));
    }

    #[test]
    fn an_open_menu_keeps_its_windows() {
        let mut source = Source::default();
        source.set_windows(vec![target("a.exe", "A")]);
        source.hold(true);
        source.set_windows(vec![target("b.exe", "B")]);
        assert_eq!(source.windows, [target("a.exe", "A")]);
        source.hold(false);
        assert_eq!(source.windows, [target("b.exe", "B")]);
    }

    #[test]
    fn open_games_are_listed_once_and_closed_ones_are_marked() {
        let games = [target("a.exe", "A"), target("b.exe", "B")];
        let windows = [target("A.EXE", "A - level 1"), target("c.exe", "C")];
        let window = |label: &str, target: &WindowTarget| {
            Entry::Choice(label.into(), SourceChoice::Window(target.clone()))
        };
        assert_eq!(
            entries(&games, &windows)[2..],
            [
                Entry::Heading("Your games"),
                window("A", &games[0]),
                window("B (not running)", &games[1]),
                Entry::Heading("Open windows"),
                window("C", &windows[1]),
            ]
        );
        assert_eq!(entries(&[], &[]).len(), 2);
    }
}
