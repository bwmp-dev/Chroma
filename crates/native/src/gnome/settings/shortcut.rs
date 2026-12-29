use gtk::gdk;
use gtk::prelude::*;

use crate::shared::settings::Event;

/// The shortcut in the form the recorder reads, such as `Ctrl+Shift+F9`.
fn text(key: gdk::Key, held: gdk::ModifierType) -> Option<String> {
    let name = match key {
        gdk::Key::space => "Space".into(),
        gdk::Key::Home => "Home".into(),
        gdk::Key::End => "End".into(),
        gdk::Key::Insert => "Insert".into(),
        gdk::Key::Delete => "Delete".into(),
        gdk::Key::Page_Up => "PageUp".into(),
        gdk::Key::Page_Down => "PageDown".into(),
        gdk::Key::Pause => "Pause".into(),
        gdk::Key::Print | gdk::Key::Sys_Req => "PrintScreen".into(),
        gdk::Key::Scroll_Lock => "ScrollLock".into(),
        key => {
            let name = key.name()?;
            let number = name.strip_prefix('F').and_then(|n| n.parse::<u32>().ok());
            match (number, name.as_bytes()) {
                (Some(1..=24), _) => name.into(),
                (_, [letter]) if letter.is_ascii_alphanumeric() => name.to_ascii_uppercase(),
                _ => return None,
            }
        }
    };
    let modifiers = [
        (gdk::ModifierType::CONTROL_MASK, "Ctrl"),
        (gdk::ModifierType::ALT_MASK, "Alt"),
        (gdk::ModifierType::SHIFT_MASK, "Shift"),
        (gdk::ModifierType::SUPER_MASK, "Win"),
    ];
    let modifiers = modifiers
        .into_iter()
        .filter(|(modifier, _)| held.contains(*modifier))
        .map(|(_, name)| name);
    Some(modifiers.chain([&*name]).collect::<Vec<_>>().join("+"))
}

pub fn is_modifier(key: gdk::Key) -> bool {
    matches!(
        key,
        gdk::Key::Control_L
            | gdk::Key::Control_R
            | gdk::Key::Shift_L
            | gdk::Key::Shift_R
            | gdk::Key::Alt_L
            | gdk::Key::Alt_R
            | gdk::Key::Meta_L
            | gdk::Key::Meta_R
            | gdk::Key::Super_L
            | gdk::Key::Super_R
            | gdk::Key::Hyper_L
            | gdk::Key::Hyper_R
            | gdk::Key::ISO_Level3_Shift
            | gdk::Key::Caps_Lock
            | gdk::Key::Num_Lock
    )
}

/// What the pressed key means without modifiers, first in the layout in use. Another layout may be
/// the only one with a letter the recorder knows.
pub fn base_keys(controller: &gtk::EventControllerKey, key: gdk::Key) -> Vec<gdk::Key> {
    let event = controller.current_event();
    let event = event.and_then(|event| event.downcast::<gdk::KeyEvent>().ok());
    let keys = event
        .zip(gdk::Display::default())
        .and_then(|(event, display)| {
            let mut keys = display.map_keycode(event.keycode())?;
            keys.retain(|(place, _)| place.level() == 0);
            keys.sort_by_key(|(place, _)| place.group() != event.layout() as i32);
            Some(keys.into_iter().map(|(_, key)| key).collect())
        });
    keys.unwrap_or_else(|| vec![key])
}

pub fn recorded(keys: &[gdk::Key], held: gdk::ModifierType) -> Event {
    if keys.first() == Some(&gdk::Key::Escape) {
        return Event::StopRecording;
    }
    Event::Recorded(keys.iter().find_map(|key| text(*key, held)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: gdk::ModifierType = gdk::ModifierType::empty();

    #[test]
    fn recorded_shortcuts_are_ones_the_recorder_reads() {
        let all = gdk::ModifierType::CONTROL_MASK
            | gdk::ModifierType::ALT_MASK
            | gdk::ModifierType::SHIFT_MASK
            | gdk::ModifierType::SUPER_MASK;
        for (key, held, expected) in [
            (gdk::Key::f, all, "Ctrl+Alt+Shift+Win+F"),
            (gdk::Key::_1, gdk::ModifierType::ALT_MASK, "Alt+1"),
            (gdk::Key::F9, NONE, "F9"),
            (gdk::Key::F24, NONE, "F24"),
            (gdk::Key::Print, NONE, "PrintScreen"),
            (gdk::Key::Page_Up, NONE, "PageUp"),
            (gdk::Key::Scroll_Lock, NONE, "ScrollLock"),
        ] {
            let shortcut = text(key, held).unwrap();
            assert_eq!(shortcut, expected);
            assert_eq!(protocol::canonical_hotkey(&shortcut).unwrap(), expected);
        }
        for key in [gdk::Key::comma, gdk::Key::F25, gdk::Key::Return] {
            assert_eq!(text(key, NONE), None);
        }
    }

    #[test]
    fn a_letter_of_another_layout_is_used_if_the_first_has_none() {
        let keys = [gdk::Key::Cyrillic_ef, gdk::Key::a];
        let Event::Recorded(Some(text)) = recorded(&keys, gdk::ModifierType::CONTROL_MASK) else {
            panic!("the key has a letter");
        };
        assert_eq!(text, "Ctrl+A");
        assert!(matches!(
            recorded(&[gdk::Key::Escape], NONE),
            Event::StopRecording
        ));
    }
}
