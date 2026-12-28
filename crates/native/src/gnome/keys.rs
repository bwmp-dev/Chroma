use std::cell::Cell;

use library::browse::Direction;
use library::session::ClipAction;

/// What a key does to the selected card.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    Act(ClipAction),
    Menu,
    Move(Motion),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Motion {
    By(Direction),
    PageUp,
    PageDown,
    First,
    Last,
}

pub const KEYS: [(&str, Command); 13] = [
    (
        "Return|KP_Enter|ISO_Enter|space",
        Command::Act(ClipAction::Open),
    ),
    ("<Control>c", Command::Act(ClipAction::Copy)),
    ("F2", Command::Act(ClipAction::Rename)),
    ("Delete|KP_Delete", Command::Act(ClipAction::Delete)),
    ("Menu|<Shift>F10", Command::Menu),
    (
        "Left|KP_Left",
        Command::Move(Motion::By(Direction::Previous)),
    ),
    ("Right|KP_Right", Command::Move(Motion::By(Direction::Next))),
    ("Up|KP_Up", Command::Move(Motion::By(Direction::Up))),
    ("Down|KP_Down", Command::Move(Motion::By(Direction::Down))),
    ("Page_Up|KP_Page_Up", Command::Move(Motion::PageUp)),
    ("Page_Down|KP_Page_Down", Command::Move(Motion::PageDown)),
    ("Home|KP_Home", Command::Move(Motion::First)),
    ("End|KP_End", Command::Move(Motion::Last)),
];

impl Command {
    /// Whether it runs again while its key is held.
    pub fn repeats(self) -> bool {
        matches!(self, Self::Move(_))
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
        for (_, command) in KEYS {
            assert_eq!(command.repeats(), matches!(command, Command::Move(_)));
        }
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
