//! Key chords on a phone. A bare system name is a global action (`back`,
//! `home`, `recents`, `notifications`, `quick_settings`, `power`, `lock`;
//! `escape` is Back, as a keyboard's Esc is on Android). Anything else is a
//! chord as on every host, whose key becomes an Android key code and whose
//! modifiers its meta state, sent to the focused field; `primary` is Ctrl.
//! So `home` here is the home screen, and `shift+home` the start of the
//! line.

use pb_mapper_android_bridge::keycodes::{global, key, meta as bits};
use pb_mapper_computer_proto::{Chord, Failure, KeyName, Modifiers};

/// The `AccessibilityService.GLOBAL_ACTION_*` this backend offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Global {
    Back,
    Home,
    Recents,
    Notifications,
    QuickSettings,
    PowerDialog,
    LockScreen,
}

impl Global {
    /// Android's value of the constant.
    pub fn code(self) -> i32 {
        match self {
            Self::Back => global::BACK,
            Self::Home => global::HOME,
            Self::Recents => global::RECENTS,
            Self::Notifications => global::NOTIFICATIONS,
            Self::QuickSettings => global::QUICK_SETTINGS,
            Self::PowerDialog => global::POWER_DIALOG,
            Self::LockScreen => global::LOCK_SCREEN,
        }
    }

    fn named(name: &str) -> Option<Self> {
        Some(match name {
            "back" | "escape" | "esc" => Self::Back,
            "home" | "home_screen" => Self::Home,
            "recents" | "app_switch" | "overview" => Self::Recents,
            "notifications" => Self::Notifications,
            "quick_settings" => Self::QuickSettings,
            "power" | "power_dialog" => Self::PowerDialog,
            "lock" | "lock_screen" => Self::LockScreen,
            _ => return None,
        })
    }
}

/// What one chord is on Android.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyPress {
    Global(Global),
    /// `KeyEvent.KEYCODE_*` and `KeyEvent.META_*` bits.
    Key {
        code: i32,
        meta: i32,
    },
}

pub fn parse(chord: &str) -> Result<KeyPress, Failure> {
    let lowered = chord.trim().to_ascii_lowercase();
    if let Some(global) = Global::named(&lowered) {
        return Ok(KeyPress::Global(global));
    }
    let parsed = Chord::parse(&lowered, false).map_err(|e| {
        Failure::invalid(format!(
            "{e}; on Android also \"back\", \"home\", \"recents\", \"notifications\", \"quick_settings\", \"power\" or \"lock\""
        ))
    })?;
    let Some(key) = parsed.key else {
        return Err(Failure::invalid(
            "a modifier alone does nothing on Android: name a key with it",
        ));
    };
    let code = code(key)
        .ok_or_else(|| Failure::unsupported(format!("Android has no key code for {chord:?}")))?;
    Ok(KeyPress::Key {
        code,
        meta: meta(parsed.modifiers),
    })
}

/// `KeyEvent.KEYCODE_*`, by US-layout position.
fn code(name: KeyName) -> Option<i32> {
    Some(match name {
        KeyName::Char(c) => match c {
            'a'..='z' => key::letter(c)?,
            '0'..='9' => key::digit(c)?,
            ',' => key::COMMA,
            '.' => key::PERIOD,
            '`' => key::GRAVE,
            '-' => key::MINUS,
            '=' => key::EQUALS,
            '[' => key::LEFT_BRACKET,
            ']' => key::RIGHT_BRACKET,
            '\\' => key::BACKSLASH,
            ';' => key::SEMICOLON,
            '\'' => key::APOSTROPHE,
            '/' => key::SLASH,
            _ => return None,
        },
        KeyName::Up => key::DPAD_UP,
        KeyName::Down => key::DPAD_DOWN,
        KeyName::Left => key::DPAD_LEFT,
        KeyName::Right => key::DPAD_RIGHT,
        KeyName::Tab => key::TAB,
        KeyName::Space => key::SPACE,
        KeyName::Enter => key::ENTER,
        KeyName::Backspace => key::DEL,
        KeyName::PageUp => key::PAGE_UP,
        KeyName::PageDown => key::PAGE_DOWN,
        KeyName::Escape => key::ESCAPE,
        KeyName::Delete => key::FORWARD_DEL,
        KeyName::CapsLock => key::CAPS_LOCK,
        KeyName::PrintScreen => key::SYSRQ,
        KeyName::Home => key::MOVE_HOME,
        KeyName::End => key::MOVE_END,
        KeyName::Insert => key::INSERT,
        KeyName::F(n) => key::function(n)?,
    })
}

/// `KeyEvent.META_*`: each modifier's own bit and its left key's.
fn meta(modifiers: Modifiers) -> i32 {
    let Modifiers {
        shift,
        ctrl,
        alt,
        meta,
    } = modifiers;
    [
        (shift, bits::SHIFT),
        (alt, bits::ALT),
        (ctrl, bits::CTRL),
        (meta, bits::META),
    ]
    .into_iter()
    .filter(|(held, _)| *held)
    .fold(0, |state, (_, bit)| state | bit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_names_are_global_actions_and_chords_are_key_events() {
        assert_eq!(parse("Back").unwrap(), KeyPress::Global(Global::Back));
        assert_eq!(parse("esc").unwrap(), KeyPress::Global(Global::Back));
        assert_eq!(parse(" home ").unwrap(), KeyPress::Global(Global::Home));
        assert_eq!(Global::LockScreen.code(), 8);
        // The text key Home, with a modifier.
        assert_eq!(
            parse("shift+home").unwrap(),
            KeyPress::Key {
                code: 122,
                meta: 0x41
            }
        );
        assert_eq!(
            parse("primary+a").unwrap(),
            KeyPress::Key {
                code: 29,
                meta: 0x3000
            }
        );
        assert_eq!(parse("enter").unwrap(), KeyPress::Key { code: 66, meta: 0 });
        assert_eq!(parse("9").unwrap(), KeyPress::Key { code: 16, meta: 0 });
        assert_eq!(parse("f12").unwrap(), KeyPress::Key { code: 142, meta: 0 });
        assert!(parse("shift").is_err());
        assert!(parse("hyper+x").is_err());
        assert!(parse("f13").is_err());
    }
}
