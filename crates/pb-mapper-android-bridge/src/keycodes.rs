//! Android's own numbers for what the accessibility service is asked to
//! press: `KeyEvent.KEYCODE_*`, `KeyEvent.META_*` and
//! `AccessibilityService.GLOBAL_ACTION_*`. They are part of Android's public
//! API and never change; naming them here keeps the planning on the Rust
//! side, where it is tested on every platform.

/// `KeyEvent.KEYCODE_*`.
pub mod key {
    pub const DIGIT_0: i32 = 7;
    pub const DPAD_UP: i32 = 19;
    pub const DPAD_DOWN: i32 = 20;
    pub const DPAD_LEFT: i32 = 21;
    pub const DPAD_RIGHT: i32 = 22;
    pub const A: i32 = 29;
    pub const COMMA: i32 = 55;
    pub const PERIOD: i32 = 56;
    pub const TAB: i32 = 61;
    pub const SPACE: i32 = 62;
    pub const ENTER: i32 = 66;
    /// Deletes backwards: Backspace.
    pub const DEL: i32 = 67;
    pub const GRAVE: i32 = 68;
    pub const MINUS: i32 = 69;
    pub const EQUALS: i32 = 70;
    pub const LEFT_BRACKET: i32 = 71;
    pub const RIGHT_BRACKET: i32 = 72;
    pub const BACKSLASH: i32 = 73;
    pub const SEMICOLON: i32 = 74;
    pub const APOSTROPHE: i32 = 75;
    pub const SLASH: i32 = 76;
    pub const PAGE_UP: i32 = 92;
    pub const PAGE_DOWN: i32 = 93;
    pub const ESCAPE: i32 = 111;
    pub const FORWARD_DEL: i32 = 112;
    pub const CAPS_LOCK: i32 = 115;
    pub const SYSRQ: i32 = 120;
    pub const MOVE_HOME: i32 = 122;
    pub const MOVE_END: i32 = 123;
    pub const INSERT: i32 = 124;
    pub const F1: i32 = 131;

    /// The key of the letter `a..=z`, lower case.
    pub fn letter(letter: char) -> Option<i32> {
        letter
            .is_ascii_lowercase()
            .then(|| A + (letter as i32 - 'a' as i32))
    }

    /// The key of the digit `0..=9`.
    pub fn digit(digit: char) -> Option<i32> {
        digit
            .is_ascii_digit()
            .then(|| DIGIT_0 + (digit as i32 - '0' as i32))
    }

    /// The key F`n`, for 1 to 12.
    pub fn function(n: u8) -> Option<i32> {
        (1..=12).contains(&n).then(|| F1 + i32::from(n - 1))
    }
}

/// `KeyEvent.META_*`: each modifier's own bit with its left key's, as a
/// keyboard reports a left modifier held.
pub mod meta {
    pub const SHIFT: i32 = 0x1 | 0x40;
    pub const ALT: i32 = 0x2 | 0x10;
    pub const CTRL: i32 = 0x1000 | 0x2000;
    pub const META: i32 = 0x1_0000 | 0x2_0000;
}

/// `AccessibilityService.GLOBAL_ACTION_*`.
pub mod global {
    pub const BACK: i32 = 1;
    pub const HOME: i32 = 2;
    pub const RECENTS: i32 = 3;
    pub const NOTIFICATIONS: i32 = 4;
    pub const QUICK_SETTINGS: i32 = 5;
    pub const POWER_DIALOG: i32 = 6;
    /// Android 9 and later.
    pub const LOCK_SCREEN: i32 = 8;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The numbers Android documents for the ends of each run.
    #[test]
    fn runs_of_keys_start_and_end_where_android_puts_them() {
        assert_eq!((key::letter('a'), key::letter('z')), (Some(29), Some(54)));
        assert_eq!((key::digit('0'), key::digit('9')), (Some(7), Some(16)));
        assert_eq!(
            (key::function(1), key::function(12)),
            (Some(131), Some(142))
        );
        assert_eq!(key::letter('A'), None);
        assert_eq!(key::function(13), None);
        assert_eq!(key::function(0), None);
    }
}
