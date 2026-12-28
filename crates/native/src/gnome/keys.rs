use std::cell::Cell;

use library::browse::Direction;
use library::session::ClipAction;

/// What a key does to the selected card.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    Act(ClipAction),
    Menu,
    Move(Motion),
    /// Move, and select everything from where the selection started.
    Extend(Motion),
    /// Move, and leave the selection as it is.
    MoveFocus(Motion),
    ToggleSelected,
    SelectAll,
    ClearSelection,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Motion {
    By(Direction),
    PageUp,
    PageDown,
    First,
    Last,
}

const KEYS: [(&str, Command); 8] = [
    (
        "Return|KP_Enter|ISO_Enter|space",
        Command::Act(ClipAction::Open),
    ),
    ("<Control>c", Command::Act(ClipAction::Copy)),
    ("F2", Command::Act(ClipAction::Rename)),
    ("Delete|KP_Delete", Command::Act(ClipAction::Delete)),
    ("Menu|<Shift>F10", Command::Menu),
    ("<Control>space", Command::ToggleSelected),
    ("<Control>a", Command::SelectAll),
    ("Escape", Command::ClearSelection),
];

/// The keys that move, each also on the number pad.
const MOTIONS: [(&str, Motion); 8] = [
    ("Left", Motion::By(Direction::Previous)),
    ("Right", Motion::By(Direction::Next)),
    ("Up", Motion::By(Direction::Up)),
    ("Down", Motion::By(Direction::Down)),
    ("Page_Up", Motion::PageUp),
    ("Page_Down", Motion::PageDown),
    ("Home", Motion::First),
    ("End", Motion::Last),
];

/// Each command with its keys, as `gtk::ShortcutTrigger::parse_string` reads them.
pub fn keys() -> impl Iterator<Item = (String, Command)> {
    let moves = MOTIONS.into_iter().flat_map(|(key, motion)| {
        [
            ("", Command::Move(motion)),
            ("<Shift>", Command::Extend(motion)),
            ("<Control>", Command::MoveFocus(motion)),
        ]
        .map(|(modifier, command)| (format!("{modifier}{key}|{modifier}KP_{key}"), command))
    });
    let keys = KEYS.into_iter();
    keys.map(|(keys, command)| (keys.into(), command))
        .chain(moves)
}

impl Command {
    /// Whether it runs again while its key is held.
    pub fn repeats(self) -> bool {
        self.motion().is_some()
    }

    pub fn motion(self) -> Option<Motion> {
        match self {
            Self::Move(motion) | Self::Extend(motion) | Self::MoveFocus(motion) => Some(motion),
            _ => None,
        }
    }
}

/// Whether the last key press is the repeat of a held key, which GTK doesn't tell. A key held in a
/// dialog goes on repeating on the card that gets the focus back.
#[derive(Default)]
pub struct Held {
    key: Cell<Option<u32>>,
    repeating: Cell<bool>,
}

impl Held {
    pub fn press(&self, key: u32) {
        let last = self.key.replace(Some(key));
        self.repeating.set(last == Some(key));
    }

    pub fn release(&self, key: u32) {
        if self.key.get() == Some(key) {
            self.key.set(None);
        }
    }

    /// Forgets a key whose release may go to another window.
    pub fn clear(&self) {
        self.key.set(None);
    }

    pub fn repeating(&self) -> bool {
        self.repeating.get()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_moving_repeats_while_a_key_is_held() {
        let repeating = keys().filter(|(_, command)| command.repeats()).count();
        assert_eq!(repeating, 3 * MOTIONS.len());
        assert!(KEYS.iter().all(|(_, command)| !command.repeats()));
    }

    #[test]
    fn moving_with_shift_selects_and_with_control_does_not() {
        let command = |key: &str| {
            let mut found = keys().filter(|(keys, _)| keys.split('|').any(|other| other == key));
            let (_, command) = found.next().unwrap();
            assert_eq!(found.count(), 0, "{key} has one command");
            command
        };
        let down = Motion::By(Direction::Down);
        assert_eq!(command("Down"), Command::Move(down));
        assert_eq!(command("<Shift>KP_Down"), Command::Extend(down));
        assert_eq!(command("<Control>Down"), Command::MoveFocus(down));
        assert_eq!(command("<Shift>End"), Command::Extend(Motion::Last));
    }

    #[test]
    fn a_key_repeats_until_it_is_released() {
        let held = Held::default();
        held.press(36);
        assert!(!held.repeating());
        held.press(36);
        assert!(held.repeating());
        held.press(119);
        assert!(!held.repeating());
        held.release(36);
        held.press(119);
        assert!(held.repeating());
        held.release(119);
        held.press(119);
        assert!(!held.repeating());
        held.clear();
        held.press(119);
        assert!(!held.repeating());
    }
}
