use library::config::Field;
use protocol::{SAVE_SHORTCUT_LABEL, SaveShortcut};

pub const RECORDING_HINT: &str = "Press a shortcut or Esc to cancel.";
pub const DEFAULT_SIZE_LIMIT: u32 = 100;
pub const DEFAULT_AGE_LIMIT: u32 = 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShortcutKey {
    /// Index into `SHORTCUT_LABELS`.
    Main(usize),
    /// Index into `OPTIONAL_SHORTCUT_LABELS`.
    Optional(usize),
    Extra(usize),
}

impl ShortcutKey {
    pub fn field(self) -> Field {
        match self {
            Self::Main(index) => Field::Shortcut(index),
            Self::Optional(index) => Field::OptionalShortcut(index),
            Self::Extra(_) => Field::ExtraShortcuts,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShortcutText {
    pub hotkey: String,
    pub seconds: String,
}

impl From<&SaveShortcut> for ShortcutText {
    fn from(shortcut: &SaveShortcut) -> Self {
        Self {
            hotkey: shortcut.hotkey.clone(),
            seconds: shortcut.seconds.map(|s| s.to_string()).unwrap_or_default(),
        }
    }
}

pub fn parse(texts: &[ShortcutText]) -> Result<Vec<SaveShortcut>, String> {
    let texts = texts
        .iter()
        .map(|text| (text.hotkey.trim(), text.seconds.trim()));
    let shortcuts = texts
        .filter(|text| *text != ("", ""))
        .map(|(hotkey, text)| {
            let seconds = match text {
                "" => None,
                seconds => Some(seconds.parse().map_err(|_| {
                    format!("{SAVE_SHORTCUT_LABEL} length must be a whole number of seconds.")
                })?),
            };
            Ok(SaveShortcut {
                hotkey: hotkey.into(),
                seconds,
            })
        });
    shortcuts.collect()
}

#[derive(Clone, Debug, PartialEq)]
pub enum ExtraEdit {
    Add,
    Remove(usize),
    Hotkey(usize, String),
    Seconds(usize, String),
}

impl ExtraEdit {
    pub fn apply(self, shortcuts: &mut Vec<ShortcutText>) {
        match self {
            Self::Add => shortcuts.push(ShortcutText::default()),
            Self::Remove(index) if index < shortcuts.len() => _ = shortcuts.remove(index),
            Self::Hotkey(index, text) if index < shortcuts.len() => shortcuts[index].hotkey = text,
            Self::Seconds(index, text) if index < shortcuts.len() => {
                shortcuts[index].seconds = text;
            }
            // A removed row may still report its text.
            Self::Remove(_) | Self::Hotkey(..) | Self::Seconds(..) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_extra_shortcuts_are_left_out_and_lengths_are_optional() {
        let text = |hotkey: &str, seconds: &str| ShortcutText {
            hotkey: hotkey.into(),
            seconds: seconds.into(),
        };
        let parsed = parse(&[text(" F7 ", " 20 "), text(" ", ""), text("F8", "")]);
        let expected = [("F7", Some(20)), ("F8", None)].map(|(hotkey, seconds)| SaveShortcut {
            hotkey: hotkey.into(),
            seconds,
        });
        assert_eq!(parsed.unwrap(), expected);
        // Without a shortcut, a length is a mistake to point out.
        assert_eq!(parse(&[text("", "20")]).unwrap().len(), 1);
        let error = parse(&[text("F7", "long")]).unwrap_err();
        assert_eq!(
            library::config::field_for_error(&error),
            Some(Field::ExtraShortcuts)
        );
    }

    #[test]
    fn a_removed_extra_shortcut_reports_nothing() {
        let mut shortcuts = vec![ShortcutText::default()];
        ExtraEdit::Remove(0).apply(&mut shortcuts);
        ExtraEdit::Hotkey(0, "F7".into()).apply(&mut shortcuts);
        assert!(shortcuts.is_empty());
    }
}
