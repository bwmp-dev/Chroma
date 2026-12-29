use chroma_overlay::annotate::TOOLS;
use chroma_overlay::selection::Tool;
use library::browse::Direction;
use windows_reactor::*;

const F2: VirtualKey = VirtualKey(0x71);
const COMMA: VirtualKey = VirtualKey(0xBC);

const NONE: InputModifiers = InputModifiers::NONE;
const CONTROL: InputModifiers = InputModifiers::CONTROL;
const SHIFT: InputModifiers = InputModifiers::SHIFT;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    Search,
    Settings,
    Move(Direction),
    /// Move, and select everything from where the selection started.
    Extend(Direction),
    /// Move, and leave the selection as it is.
    MoveFocus(Direction),
    ToggleSelected,
    SelectAll,
    Open,
    Rename,
    Delete,
    Copy,
    /// Return from a clip's page to the library.
    Back,
    /// Stop editing a clip, or else do the same as `Back`. In the library, select nothing.
    Cancel,
    PlayPause,
    Tool(Tool),
    Undo,
    Redo,
    /// Save a copy of the screenshot with its marks.
    Save,
}

impl Command {
    /// Whether it runs again while its key is held.
    fn repeats(self) -> bool {
        matches!(self, Self::Move(_) | Self::Extend(_) | Self::MoveFocus(_))
    }

    /// Whether it only changes what is selected in the library.
    fn selects(self) -> bool {
        matches!(
            self,
            Self::Extend(_) | Self::MoveFocus(_) | Self::ToggleSelected | Self::SelectAll
        )
    }
}

/// Where a key is pressed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Focus {
    Dialog,
    /// While a shortcut is recorded, which takes the keys itself.
    Recording,
    Card,
    /// The favorite button of a card.
    Favorite,
    /// Elsewhere on a library page.
    Page,
    /// The command bar of a clip's page, which has its own arrow keys.
    Commands,
    /// Elsewhere on a clip's page.
    Player,
    /// The trim strip, whose handles have their own arrow keys.
    Strip,
    /// The boxes and buttons for trimming.
    Trim,
    /// The screenshot being drawn on, and the tools to do so.
    Drawing,
    /// The text box on the screenshot.
    Text,
    /// A settings page, whose controls have their own keys.
    Settings,
    /// Anywhere else, such as while typing in the search box.
    Elsewhere,
}

fn drawing_command(key: VirtualKey, modifiers: InputModifiers) -> Option<Command> {
    let mut control_shift = CONTROL;
    control_shift |= InputModifiers::SHIFT;
    if modifiers == NONE {
        return TOOLS
            .into_iter()
            .find(|(_, _, name)| name.to_uppercase().bytes().map(u32::from).eq([key.0]))
            .map(|(tool, ..)| Command::Tool(tool));
    }
    match key {
        VirtualKey::Z if modifiers == CONTROL => Some(Command::Undo),
        VirtualKey::Z if modifiers == control_shift => Some(Command::Redo),
        VirtualKey::Y if modifiers == CONTROL => Some(Command::Redo),
        VirtualKey::S if modifiers == CONTROL => Some(Command::Save),
        _ => None,
    }
}

fn direction(key: VirtualKey) -> Option<Direction> {
    Some(match key {
        VirtualKey::LEFT => Direction::Previous,
        VirtualKey::RIGHT => Direction::Next,
        VirtualKey::UP => Direction::Up,
        VirtualKey::DOWN => Direction::Down,
        _ => return None,
    })
}

fn command(key: VirtualKey, modifiers: InputModifiers, focus: Focus) -> Option<Command> {
    if matches!(focus, Focus::Dialog | Focus::Recording) {
        return None;
    }
    let drawing = match drawing_command(key, modifiers) {
        Some(Command::Save) => matches!(focus, Focus::Drawing | Focus::Text),
        Some(_) => focus == Focus::Drawing,
        None => false,
    };
    if drawing {
        return drawing_command(key, modifiers);
    }
    let command = match (modifiers, key) {
        (CONTROL, VirtualKey::F) => return Some(Command::Search),
        (CONTROL, COMMA) => return Some(Command::Settings),
        (InputModifiers::ALT, VirtualKey::LEFT) => return Some(Command::Back),
        (CONTROL, VirtualKey::C) => Command::Copy,
        (CONTROL, VirtualKey::A) => Command::SelectAll,
        (CONTROL, VirtualKey::SPACE) => Command::ToggleSelected,
        (NONE, key) if let Some(direction) = direction(key) => Command::Move(direction),
        (SHIFT, key) if let Some(direction) = direction(key) => Command::Extend(direction),
        (CONTROL, key) if let Some(direction) = direction(key) => Command::MoveFocus(direction),
        (NONE, VirtualKey::ENTER) if focus == Focus::Card => Command::Open,
        (NONE, VirtualKey::DELETE) => Command::Delete,
        (NONE, F2) => Command::Rename,
        (NONE, VirtualKey::ESCAPE) => Command::Cancel,
        (NONE, VirtualKey::SPACE) => Command::PlayPause,
        _ => return None,
    };
    let file = matches!(command, Command::Rename | Command::Delete | Command::Copy);
    let runs = match focus {
        Focus::Card | Focus::Favorite => command != Command::PlayPause,
        Focus::Page => command.selects() || matches!(command, Command::Move(_) | Command::Cancel),
        _ if command.selects() => false,
        Focus::Commands => file || command == Command::Cancel,
        Focus::Player => !matches!(command, Command::Move(Direction::Up | Direction::Down)),
        Focus::Strip => !matches!(command, Command::Move(_)),
        Focus::Trim | Focus::Settings => command == Command::Cancel,
        Focus::Drawing => file || command == Command::Cancel,
        Focus::Dialog | Focus::Recording | Focus::Text | Focus::Elsewhere => false,
    };
    runs.then_some(command)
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
            assert_eq!(
                command(key, modifiers, Focus::Player).is_some(),
                !matches!(
                    expected,
                    Command::Move(Direction::Up | Direction::Down) | Command::Open
                )
            );
            let moves = matches!(expected, Command::Move(_));
            let on_page = moves.then_some(expected);
            assert_eq!(command(key, modifiers, Focus::Page), on_page);
        }
    }

    #[test]
    fn selection_keys_work_only_in_the_library() {
        for (key, modifiers, expected) in [
            (VirtualKey::A, CONTROL, Command::SelectAll),
            (VirtualKey::SPACE, CONTROL, Command::ToggleSelected),
            (VirtualKey::RIGHT, SHIFT, Command::Extend(Direction::Next)),
            (VirtualKey::UP, CONTROL, Command::MoveFocus(Direction::Up)),
            (VirtualKey::ESCAPE, NONE, Command::Cancel),
        ] {
            for focus in [Focus::Card, Focus::Favorite, Focus::Page] {
                assert_eq!(command(key, modifiers, focus), Some(expected));
            }
            // The search box has its own.
            assert_eq!(command(key, modifiers, Focus::Elsewhere), None);
            assert_eq!(command(key, modifiers, Focus::Dialog), None);
            let on_player = command(key, modifiers, Focus::Player);
            assert_eq!(on_player.is_some(), expected == Command::Cancel);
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
    fn recording_a_shortcut_takes_every_key() {
        let settings = |key, modifiers| command(key, modifiers, Focus::Settings);
        assert_eq!(settings(VirtualKey::ESCAPE, NONE), Some(Command::Cancel));
        assert_eq!(settings(VirtualKey::DELETE, NONE), None);
        assert_eq!(settings(VirtualKey::F, CONTROL), Some(Command::Search));
        for (key, modifiers) in [
            (VirtualKey::ESCAPE, NONE),
            (VirtualKey::F, CONTROL),
            (COMMA, CONTROL),
            (VirtualKey::LEFT, InputModifiers::ALT),
        ] {
            assert_eq!(command(key, modifiers, Focus::Recording), None);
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
    fn a_clips_page_keeps_the_keys_of_its_controls() {
        let left = Command::Move(Direction::Previous);
        for (key, on_page, on_commands) in [
            (VirtualKey::SPACE, Some(Command::PlayPause), None),
            (VirtualKey::LEFT, Some(left), None),
            (VirtualKey::UP, None, None),
            (VirtualKey::ENTER, None, None),
            (F2, Some(Command::Rename), Some(Command::Rename)),
            (
                VirtualKey::ESCAPE,
                Some(Command::Cancel),
                Some(Command::Cancel),
            ),
        ] {
            assert_eq!(command(key, NONE, Focus::Player), on_page);
            assert_eq!(command(key, NONE, Focus::Commands), on_commands);
        }
        assert_eq!(command(VirtualKey::SPACE, NONE, Focus::Card), None);
        for key in [VirtualKey::SPACE, VirtualKey::ESCAPE] {
            assert_eq!(command(key, NONE, Focus::Elsewhere), None);
        }
        let alt_left = |focus| command(VirtualKey::LEFT, InputModifiers::ALT, focus);
        assert_eq!(alt_left(Focus::Player), Some(Command::Back));
        assert_eq!(alt_left(Focus::Elsewhere), Some(Command::Back));
        assert_eq!(alt_left(Focus::Dialog), None);
    }

    #[test]
    fn trimming_keeps_the_keys_of_its_controls() {
        for (key, on_strip, on_trim) in [
            (
                VirtualKey::ESCAPE,
                Some(Command::Cancel),
                Some(Command::Cancel),
            ),
            (VirtualKey::SPACE, Some(Command::PlayPause), None),
            (VirtualKey::DELETE, Some(Command::Delete), None),
            (VirtualKey::LEFT, None, None),
            (VirtualKey::ENTER, None, None),
        ] {
            assert_eq!(command(key, NONE, Focus::Strip), on_strip);
            assert_eq!(command(key, NONE, Focus::Trim), on_trim);
        }
    }

    #[test]
    fn drawing_keys_are_left_to_the_text_box() {
        let mut control_shift = CONTROL;
        control_shift |= InputModifiers::SHIFT;
        for (key, modifiers, expected) in [
            (VirtualKey::P, NONE, Command::Tool(Tool::Pen)),
            (VirtualKey::B, NONE, Command::Tool(Tool::Redact)),
            (VirtualKey::L, NONE, Command::Tool(Tool::Line)),
            (VirtualKey::E, NONE, Command::Tool(Tool::Ellipse)),
            (VirtualKey::N, NONE, Command::Tool(Tool::Step)),
            (VirtualKey::X, NONE, Command::Tool(Tool::Crop)),
            (VirtualKey::Z, CONTROL, Command::Undo),
            (VirtualKey::Z, control_shift, Command::Redo),
            (VirtualKey::Y, CONTROL, Command::Redo),
            (VirtualKey::C, CONTROL, Command::Copy),
            (VirtualKey::ESCAPE, NONE, Command::Cancel),
        ] {
            assert_eq!(command(key, modifiers, Focus::Drawing), Some(expected));
            assert_eq!(command(key, modifiers, Focus::Text), None);
        }
        assert_eq!(command(VirtualKey::P, NONE, Focus::Card), None);
        assert_eq!(command(VirtualKey::SPACE, NONE, Focus::Drawing), None);
        for focus in [Focus::Drawing, Focus::Text] {
            let save = command(VirtualKey::S, CONTROL, focus);
            assert_eq!(save, Some(Command::Save));
        }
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
        assert!(Command::Extend(Direction::Next).repeats());
        assert!(!Command::ToggleSelected.repeats());
        assert!(!Command::Delete.repeats());
        assert!(!Command::Open.repeats());
    }
}
