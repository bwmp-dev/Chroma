use anyhow::{Result, anyhow};
use windows::Win32::UI::Input::KeyboardAndMouse::*;

#[derive(Debug, PartialEq, Eq)]
pub struct Hotkey {
    pub modifiers: HOT_KEY_MODIFIERS,
    pub vk: u32,
}

impl Hotkey {
    /// Parses strings such as `Alt+F10` or `Ctrl+Shift+S`.
    pub fn parse(text: &str) -> Result<Self> {
        let mut modifiers = HOT_KEY_MODIFIERS(0);
        let normalized = protocol::canonical_hotkey(text).map_err(anyhow::Error::msg)?;
        let mut parts = normalized.split('+');
        let name = parts.next_back().unwrap_or_default();
        let vk =
            key_code(&name.to_ascii_lowercase()).ok_or_else(|| anyhow!("unknown key in hotkey"))?;
        for part in parts {
            modifiers |= match part {
                "Ctrl" => MOD_CONTROL,
                "Alt" => MOD_ALT,
                "Shift" => MOD_SHIFT,
                "Win" => MOD_WIN,
                _ => return Err(anyhow!("unknown modifier in hotkey")),
            };
        }
        Ok(Self { modifiers, vk })
    }
}

fn key_code(key: &str) -> Option<u32> {
    let named = match key {
        "space" => VK_SPACE,
        "home" => VK_HOME,
        "end" => VK_END,
        "insert" => VK_INSERT,
        "delete" => VK_DELETE,
        "pageup" => VK_PRIOR,
        "pagedown" => VK_NEXT,
        "printscreen" => VK_SNAPSHOT,
        "pause" => VK_PAUSE,
        "scrolllock" => VK_SCROLL,
        _ => VIRTUAL_KEY(0),
    };
    if named.0 != 0 {
        return Some(named.0 as u32);
    }
    if let Some(n) = key.strip_prefix('f').and_then(|n| n.parse::<u16>().ok())
        && (1..=24).contains(&n)
    {
        return Some((VK_F1.0 + n - 1) as u32);
    }
    let mut chars = key.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_alphanumeric() => Some(c.to_ascii_uppercase() as u32),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_modifiers_and_function_key() {
        let hotkey = Hotkey::parse("Alt+F10").unwrap();
        assert_eq!(hotkey.modifiers, MOD_ALT);
        assert_eq!(hotkey.vk, VK_F10.0 as u32);
    }

    #[test]
    fn parses_letters_case_insensitively() {
        let hotkey = Hotkey::parse("ctrl + Shift + s").unwrap();
        assert_eq!(hotkey.modifiers, MOD_CONTROL | MOD_SHIFT);
        assert_eq!(hotkey.vk, 'S' as u32);
    }

    #[test]
    fn rejects_invalid_hotkeys() {
        assert!(Hotkey::parse("Alt").is_err());
        assert!(Hotkey::parse("Alt+F25").is_err());
        assert!(Hotkey::parse("A+B").is_err());
        assert!(Hotkey::parse("Ctrl+Banana").is_err());
    }
}
