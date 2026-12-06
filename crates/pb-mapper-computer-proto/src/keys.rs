//! Key chords as an agent writes them: `"cmd+shift+s"`, `"enter"`,
//! `"ctrl+alt+delete"`. Names are case-insensitive; `primary` (or `mod`) is
//! Command on macOS and Control elsewhere, so one instruction works on both.
//! Each key also has its USB HID usage, which is how the remote desktop's
//! physical keys name it.

use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Modifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    /// Command on macOS, the Windows key elsewhere.
    pub meta: bool,
}

impl Modifiers {
    pub fn any(self) -> bool {
        self.shift || self.ctrl || self.alt || self.meta
    }
}

/// One key, independent of layout: the key at the US-layout position of the
/// character it names, or a named key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyName {
    /// `a`..`z`, `0`..`9` and the US punctuation keys `-=[]\\;',./\``.
    Char(char),
    Enter,
    Tab,
    Space,
    Escape,
    Backspace,
    /// Forward delete.
    Delete,
    Insert,
    Home,
    End,
    PageUp,
    PageDown,
    Up,
    Down,
    Left,
    Right,
    CapsLock,
    PrintScreen,
    /// F1..F24.
    F(u8),
}

impl KeyName {
    /// The USB HID keyboard usage of this key.
    pub fn hid_usage(self) -> u16 {
        match self {
            Self::Char(c) => match c {
                'a'..='z' => 0x04 + (c as u16 - 'a' as u16),
                '1'..='9' => 0x1e + (c as u16 - '1' as u16),
                '0' => 0x27,
                '-' => 0x2d,
                '=' => 0x2e,
                '[' => 0x2f,
                ']' => 0x30,
                '\\' => 0x31,
                ';' => 0x33,
                '\'' => 0x34,
                '`' => 0x35,
                ',' => 0x36,
                '.' => 0x37,
                '/' => 0x38,
                // `parse` admits no other character.
                _ => 0x2c,
            },
            Self::Enter => 0x28,
            Self::Escape => 0x29,
            Self::Backspace => 0x2a,
            Self::Tab => 0x2b,
            Self::Space => 0x2c,
            Self::CapsLock => 0x39,
            Self::F(n @ 1..=12) => 0x3a + u16::from(n - 1),
            Self::F(n) => 0x68 + u16::from(n.saturating_sub(13)),
            Self::PrintScreen => 0x46,
            Self::Insert => 0x49,
            Self::Home => 0x4a,
            Self::PageUp => 0x4b,
            Self::Delete => 0x4c,
            Self::End => 0x4d,
            Self::PageDown => 0x4e,
            Self::Right => 0x4f,
            Self::Left => 0x50,
            Self::Down => 0x51,
            Self::Up => 0x52,
        }
    }

    fn parse(name: &str) -> Option<Self> {
        let mut chars = name.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            let c = c.to_ascii_lowercase();
            return (c.is_ascii_alphanumeric() || "-=[]\\;',./`".contains(c))
                .then_some(Self::Char(c));
        }
        Some(match name {
            "enter" | "return" => Self::Enter,
            "tab" => Self::Tab,
            "space" | "spacebar" => Self::Space,
            "escape" | "esc" => Self::Escape,
            "backspace" => Self::Backspace,
            "delete" | "del" | "forwarddelete" => Self::Delete,
            "insert" | "ins" => Self::Insert,
            "home" => Self::Home,
            "end" => Self::End,
            "pageup" | "pgup" => Self::PageUp,
            "pagedown" | "pgdn" => Self::PageDown,
            "up" | "arrowup" => Self::Up,
            "down" | "arrowdown" => Self::Down,
            "left" | "arrowleft" => Self::Left,
            "right" | "arrowright" => Self::Right,
            "capslock" => Self::CapsLock,
            "printscreen" | "prtsc" => Self::PrintScreen,
            "minus" => Self::Char('-'),
            "plus" | "equal" | "equals" => Self::Char('='),
            "comma" => Self::Char(','),
            "period" | "dot" => Self::Char('.'),
            "slash" => Self::Char('/'),
            "backslash" => Self::Char('\\'),
            "semicolon" => Self::Char(';'),
            "quote" | "apostrophe" => Self::Char('\''),
            "backquote" | "grave" | "backtick" => Self::Char('`'),
            "bracketleft" => Self::Char('['),
            "bracketright" => Self::Char(']'),
            _ => {
                let n: u8 = name.strip_prefix('f')?.parse().ok()?;
                if !(1..=24).contains(&n) {
                    return None;
                }
                Self::F(n)
            }
        })
    }
}

/// Modifiers held around at most one key: `"cmd+s"`, or `"shift"` alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chord {
    pub modifiers: Modifiers,
    pub key: Option<KeyName>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseKeyError(pub String);

impl fmt::Display for ParseKeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "unknown key chord {:?}: write keys like \"enter\", \"cmd+s\" or \"ctrl+shift+tab\"",
            self.0
        )
    }
}
impl std::error::Error for ParseKeyError {}

impl Chord {
    /// Parse `text`, resolving `primary` for a macOS host when `mac`.
    pub fn parse(text: &str, mac: bool) -> Result<Self, ParseKeyError> {
        let fail = || ParseKeyError(text.to_owned());
        let lowered = text.trim().to_ascii_lowercase();
        if lowered.is_empty() || lowered.len() > 64 {
            return Err(fail());
        }
        // "ctrl++" names the key that types '+', the US layout's '=' key.
        let mut parts: Vec<&str> = lowered.split('+').map(str::trim).collect();
        if lowered.ends_with("++") {
            parts.truncate(parts.len().saturating_sub(2));
            parts.push("plus");
        }
        let mut chord = Chord {
            modifiers: Modifiers::default(),
            key: None,
        };
        for part in parts {
            match part {
                "shift" => chord.modifiers.shift = true,
                "ctrl" | "control" | "ctl" => chord.modifiers.ctrl = true,
                "alt" | "option" | "opt" => chord.modifiers.alt = true,
                "cmd" | "command" | "meta" | "super" | "win" | "windows" => {
                    chord.modifiers.meta = true
                }
                "primary" | "mod" => {
                    if mac {
                        chord.modifiers.meta = true;
                    } else {
                        chord.modifiers.ctrl = true;
                    }
                }
                name => {
                    if chord.key.is_some() {
                        return Err(fail());
                    }
                    chord.key = Some(KeyName::parse(name).ok_or_else(fail)?);
                }
            }
        }
        if chord.key.is_none() && !chord.modifiers.any() {
            return Err(fail());
        }
        Ok(chord)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chords() {
        let save = Chord::parse("Cmd+S", true).unwrap();
        assert!(save.modifiers.meta && !save.modifiers.ctrl);
        assert_eq!(save.key, Some(KeyName::Char('s')));
        let primary = Chord::parse("primary+shift+p", false).unwrap();
        assert!(primary.modifiers.ctrl && primary.modifiers.shift && !primary.modifiers.meta);
        assert_eq!(
            Chord::parse("enter", false).unwrap().key,
            Some(KeyName::Enter)
        );
        assert_eq!(
            Chord::parse("ctrl++", false).unwrap().key,
            Some(KeyName::Char('='))
        );
        assert_eq!(Chord::parse("f12", true).unwrap().key, Some(KeyName::F(12)));
        assert!(Chord::parse("shift", true).unwrap().key.is_none());
        assert!(Chord::parse("ctrl+a+b", true).is_err());
        assert!(Chord::parse("hyper+x", true).is_err());
        assert!(Chord::parse("", true).is_err());
        assert!(Chord::parse("f25", true).is_err());
    }

    #[test]
    fn hid_usages() {
        assert_eq!(KeyName::Char('a').hid_usage(), 0x04);
        assert_eq!(KeyName::Char('z').hid_usage(), 0x1d);
        assert_eq!(KeyName::Char('1').hid_usage(), 0x1e);
        assert_eq!(KeyName::Char('0').hid_usage(), 0x27);
        assert_eq!(KeyName::F(1).hid_usage(), 0x3a);
        assert_eq!(KeyName::F(12).hid_usage(), 0x45);
        assert_eq!(KeyName::F(13).hid_usage(), 0x68);
        assert_eq!(KeyName::Up.hid_usage(), 0x52);
    }
}
