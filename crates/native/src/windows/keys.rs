use library::browse::Direction;
use windows_reactor::*;

const F2: VirtualKey = VirtualKey(0x71);
const COMMA: VirtualKey = VirtualKey(0xBC);

const NONE: InputModifiers = InputModifiers::NONE;
const CONTROL: InputModifiers = InputModifiers::CONTROL;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    Search,
    Settings,
    Move(Direction),
    Open,
    Rename,
    Delete,
    Copy,
}

impl Command {
    /// Whether it runs again while its key is held.
    fn repeats(self) -> bool {
        matches!(self, Self::Move(_))
    }
}

/// Where a key is pressed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Focus {
    Dialog,
    Card,
    /// The favorite button of a card.
    Favorite,
    /// Elsewhere on a library page.
    Page,
    /// Anywhere else, such as while typing in the search box.
    Elsewhere,
}

fn command(key: VirtualKey, modifiers: InputModifiers, focus: Focus) -> Option<Command> {
    if focus == Focus::Dialog {
        return None;
    }
    let command = match (modifiers, key) {
        (CONTROL, VirtualKey::F) => return Some(Command::Search),
        (CONTROL, COMMA) => return Some(Command::Settings),
        (CONTROL, VirtualKey::C) => Command::Copy,
        (NONE, VirtualKey::LEFT) => Command::Move(Direction::Previous),
        (NONE, VirtualKey::RIGHT) => Command::Move(Direction::Next),
        (NONE, VirtualKey::UP) => Command::Move(Direction::Up),
        (NONE, VirtualKey::DOWN) => Command::Move(Direction::Down),
        (NONE, VirtualKey::ENTER) if focus == Focus::Card => Command::Open,
        (NONE, VirtualKey::DELETE) => Command::Delete,
        (NONE, F2) => Command::Rename,
        _ => return None,
    };
    match focus {
        Focus::Card | Focus::Favorite => Some(command),
        Focus::Page => matches!(command, Command::Move(_)).then_some(command),
        Focus::Dialog | Focus::Elsewhere => None,
    }
}

/// Runs the commands of the keys pressed within an element, before its own keys.
pub fn on_key(focus: Focus, run: impl Fn(Command) + 'static) -> RoutedCallback<KeyEventInfo> {
    RoutedCallback::new(move |event: KeyEventInfo| {
        let Some(command) = command(event.key, event.modifiers, focus) else {
            return false;
        };
        if !event.status.was_down || command.repeats() {
            run(command);
        }
        true
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_keys_work_only_on_a_card_but_arrows_on_its_page_too() {
        for (key, modifiers, expected) in [
            (VirtualKey::LEFT, NONE, Command::Move(Direction::Previous)),
            (VirtualKey::RIGHT, NONE, Command::Move(Direction::Next)),
            (VirtualKey::UP, NONE, Command::Move(Direction::Up)),
            (VirtualKey::DOWN, NONE, Command::Move(Direction::Down)),
            (VirtualKey::ENTER, NONE, Command::Open),
            (VirtualKey::DELETE, NONE, Command::Delete),
            (F2, NONE, Command::Rename),
            (VirtualKey::C, CONTROL, Command::Copy),
        ] {
            assert_eq!(command(key, modifiers, Focus::Card), Some(expected));
            // Such as while typing in the search box.
            assert_eq!(command(key, modifiers, Focus::Elsewhere), None);
            assert_eq!(command(key, modifiers, Focus::Dialog), None);
            let moves = matches!(expected, Command::Move(_));
            let on_page = moves.then_some(expected);
            assert_eq!(command(key, modifiers, Focus::Page), on_page);
        }
    }

    #[test]
    fn app_keys_work_everywhere_but_in_a_dialog() {
        for (key, expected) in [(VirtualKey::F, Command::Search), (COMMA, Command::Settings)] {
            assert_eq!(command(key, CONTROL, Focus::Card), Some(expected));
            assert_eq!(command(key, CONTROL, Focus::Elsewhere), Some(expected));
            assert_eq!(command(key, CONTROL, Focus::Dialog), None);
        }
    }

    #[test]
    fn the_favorite_button_keeps_enter() {
        assert_eq!(command(VirtualKey::ENTER, NONE, Focus::Favorite), None);
        assert_eq!(
            command(VirtualKey::DELETE, NONE, Focus::Favorite),
            Some(Command::Delete)
        );
    }

    #[test]
    fn other_modifiers_are_left_to_windows() {
        let alt_gr = {
            let mut modifiers = CONTROL;
            modifiers |= InputModifiers::ALT;
            modifiers
        };
        for (key, modifiers) in [
            (VirtualKey::C, NONE),
            (VirtualKey::C, alt_gr),
            (VirtualKey::DELETE, InputModifiers::SHIFT),
            (VirtualKey::ENTER, InputModifiers::ALT),
            (VirtualKey::F, NONE),
            (VirtualKey::TAB, NONE),
        ] {
            assert_eq!(command(key, modifiers, Focus::Card), None);
        }
    }

    #[test]
    fn only_moving_repeats_while_a_key_is_held() {
        assert!(Command::Move(Direction::Next).repeats());
        assert!(!Command::Delete.repeats());
        assert!(!Command::Open.repeats());
    }
}
