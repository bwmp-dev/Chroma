use adw::prelude::*;
use gtk::{accessible, gio, pango};
use protocol::{SourceChoice, WindowTarget};

pub use crate::shared::source::*;

pub const PICK: &str = "source";
/// Like `PICK`, but for a choice that is made again each time.
pub const ASK: &str = "ask-source";
/// The state of `PICK` while what is recorded isn't in the menu.
pub const OTHER: u32 = u32::MAX;
const LABEL_CHARS: i32 = 16;

/// What the button for the recording source shows.
#[derive(Clone, Debug, PartialEq)]
pub struct SourceMenu {
    pub label: String,
    pub entries: Vec<Entry>,
    /// The entry of what is recorded.
    pub current: u32,
}

impl SourceMenu {
    pub fn new(source: &Source, current: &SourceChoice, games: &[WindowTarget]) -> Self {
        let shown = source.shown(current);
        let entries = entries(games, &source.windows);
        let is_shown = |entry: &Entry| match (entry, shown) {
            (Entry::Choice(_, SourceChoice::Window(target)), SourceChoice::Window(shown)) => {
                games::manual_match(shown, &target.executable, &target.title)
            }
            (Entry::Choice(_, choice), shown) => choice == shown,
            (Entry::Heading(_), _) => false,
        };
        Self {
            label: match shown {
                SourceChoice::Auto => "Auto".into(),
                SourceChoice::Monitor => "Monitor".into(),
                SourceChoice::Window(target) => target.title.clone(),
            },
            current: entries
                .iter()
                .position(is_shown)
                .map_or(OTHER, |index| index as u32),
            entries,
        }
    }

    /// For a desktop that asks the user what to record itself.
    pub fn asking() -> Self {
        Self {
            label: "Desktop".into(),
            entries: Vec::new(),
            current: OTHER,
        }
    }

    pub fn choice(&self, index: u32) -> Option<&SourceChoice> {
        match self.entries.get(index as usize)? {
            Entry::Choice(_, choice) => Some(choice),
            Entry::Heading(_) => None,
        }
    }

    pub fn fill(&self, menu: &gio::Menu) {
        menu.remove_all();
        if self.entries.is_empty() {
            menu.append(
                Some("Choose Monitor or Window…"),
                Some(&format!("win.{ASK}")),
            );
        }
        let mut section = gio::Menu::new();
        menu.append_section(None, &section);
        for (entry, index) in self.entries.iter().zip(0u32..) {
            match entry {
                Entry::Heading(heading) => {
                    section = gio::Menu::new();
                    menu.append_section(Some(title(heading)), &section);
                }
                Entry::Choice(label, choice) => {
                    let label = match choice {
                        SourceChoice::Auto => "Auto: Your Games",
                        SourceChoice::Monitor => "Entire Monitor",
                        SourceChoice::Window(_) => label,
                    };
                    // An underline would mark the letter after it as a shortcut.
                    let item = gio::MenuItem::new(Some(&label.replace('_', "__")), None);
                    let action = format!("win.{PICK}");
                    item.set_action_and_target_value(Some(&action), Some(&index.to_variant()));
                    section.append_item(&item);
                }
            }
        }
    }
}

/// The heading capitalized as GNOME menus are.
fn title(heading: &'static str) -> &'static str {
    match heading {
        "Your games" => "Your Games",
        "Open windows" => "Open Windows",
        heading => heading,
    }
}

pub struct SourceButton {
    pub button: gtk::MenuButton,
    label: gtk::Label,
}

impl SourceButton {
    pub fn new(menu: &gio::Menu) -> Self {
        let label = gtk::Label::builder()
            .ellipsize(pango::EllipsizeMode::End)
            .max_width_chars(LABEL_CHARS)
            .build();
        let button = gtk::MenuButton::builder()
            .child(&label)
            .always_show_arrow(true)
            .menu_model(menu)
            .build();
        Self { button, label }
    }

    pub fn show(&self, menu: Option<&SourceMenu>) {
        self.button.set_visible(menu.is_some());
        let Some(SourceMenu { label, .. }) = menu else {
            return;
        };
        self.label.set_label(label);
        let name = format!("Choose What to Record: {label}");
        self.button.set_tooltip_text(Some(&name));
        self.button
            .update_property(&[accessible::Property::Label(&name)]);
    }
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
    fn the_menu_marks_what_is_recorded() {
        let mut source = Source::default();
        source.set_windows(vec![target("a", "A - level 1"), target("c", "C")]);
        let games = [target("a", "A")];
        let menu = |choice| SourceMenu::new(&source, &choice, &games);
        assert_eq!(menu(SourceChoice::Auto).current, 0);
        assert_eq!(menu(SourceChoice::Monitor).current, 1);

        let window = menu(SourceChoice::Window(target("c", "C")));
        assert_eq!(window.label, "C");
        assert_eq!(
            window.choice(window.current),
            Some(&SourceChoice::Window(target("c", "C")))
        );
        assert_eq!(window.choice(2), None);
        assert_eq!(window.choice(OTHER), None);
        assert_eq!(menu(SourceChoice::Window(target("d", "D"))).current, OTHER);
    }

    #[test]
    fn every_choice_is_an_item() {
        let mut source = Source::default();
        source.set_windows(vec![target("c", "my_app")]);
        let menu = gio::Menu::new();
        let sources = SourceMenu::new(&source, &SourceChoice::Auto, &[target("a", "A")]);
        sources.fill(&menu);
        let mut items = Vec::new();
        for section in 0..menu.n_items() {
            let section = menu.item_link(section, "section").unwrap();
            for index in 0..section.n_items() {
                let value = |name| section.item_attribute_value(index, name, None).unwrap();
                let choice = sources.choice(value("target").get().unwrap());
                assert!(choice.is_some());
                items.push(value("label").get::<String>().unwrap());
            }
        }
        assert_eq!(
            items,
            [
                "Auto: Your Games",
                "Entire Monitor",
                "A (not running)",
                "my__app"
            ]
        );
    }
}
