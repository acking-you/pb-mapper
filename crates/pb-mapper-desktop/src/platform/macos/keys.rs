//! Keys as macOS posts them: the virtual key codes of `Events.h` (`kVK_*`),
//! which name a key's place on an ANSI keyboard whatever the layout. A named
//! letter or digit of the vocabulary goes to the key that types it in the
//! Mac's layout ([`Layout`]), as a Windows virtual key does: macOS matches a
//! shortcut by the character a place types, and Command at the ANSI A place
//! is Command-Q on a French AZERTY layout. Every other key, and the physical
//! keys of a viewer's keyboard by their USB HID usage, go by place. Also the
//! flags the modifiers held set on every posted event, and text cut into the
//! runs one keyboard event carries.

use crate::Key;
use std::ops::RangeInclusive;

/// `kVK_Return`, `kVK_Tab`.
pub(crate) const RETURN: u16 = 0x24;
pub(crate) const TAB: u16 = 0x30;

/// The most UTF-16 code units one event's Unicode string carries; apps read
/// no more than this from a single event.
pub(crate) const TEXT_RUN: usize = 20;

/// The virtual key `key` presses. `Meta` is Command; `Insert`, which Mac
/// keyboards lack, is Help, the key in its place on an extended keyboard.
pub(crate) fn key_code(key: Key) -> u16 {
    use crate::input::ExhaustiveKey;
    match key.exhaustive() {
        ExhaustiveKey::Shift => 0x38,
        ExhaustiveKey::Control => 0x3b,
        ExhaustiveKey::Alt => 0x3a,
        ExhaustiveKey::Meta => 0x37,
        ExhaustiveKey::Enter => RETURN,
        ExhaustiveKey::Escape => 0x35,
        ExhaustiveKey::Tab => TAB,
        ExhaustiveKey::Backspace => 0x33,
        ExhaustiveKey::Delete => 0x75,
        ExhaustiveKey::Left => 0x7b,
        ExhaustiveKey::Right => 0x7c,
        ExhaustiveKey::Down => 0x7d,
        ExhaustiveKey::Up => 0x7e,
        ExhaustiveKey::Home => 0x73,
        ExhaustiveKey::End => 0x77,
        ExhaustiveKey::PageUp => 0x74,
        ExhaustiveKey::PageDown => 0x79,
        ExhaustiveKey::Insert => 0x72,
        ExhaustiveKey::Space => 0x31,
        ExhaustiveKey::A => 0x00,
        ExhaustiveKey::S => 0x01,
        ExhaustiveKey::D => 0x02,
        ExhaustiveKey::F => 0x03,
        ExhaustiveKey::H => 0x04,
        ExhaustiveKey::G => 0x05,
        ExhaustiveKey::Z => 0x06,
        ExhaustiveKey::X => 0x07,
        ExhaustiveKey::C => 0x08,
        ExhaustiveKey::V => 0x09,
        ExhaustiveKey::B => 0x0b,
        ExhaustiveKey::Q => 0x0c,
        ExhaustiveKey::W => 0x0d,
        ExhaustiveKey::E => 0x0e,
        ExhaustiveKey::R => 0x0f,
        ExhaustiveKey::Y => 0x10,
        ExhaustiveKey::T => 0x11,
        ExhaustiveKey::O => 0x1f,
        ExhaustiveKey::U => 0x20,
        ExhaustiveKey::I => 0x22,
        ExhaustiveKey::P => 0x23,
        ExhaustiveKey::L => 0x25,
        ExhaustiveKey::J => 0x26,
        ExhaustiveKey::K => 0x28,
        ExhaustiveKey::N => 0x2d,
        ExhaustiveKey::M => 0x2e,
        ExhaustiveKey::Digit1 => 0x12,
        ExhaustiveKey::Digit2 => 0x13,
        ExhaustiveKey::Digit3 => 0x14,
        ExhaustiveKey::Digit4 => 0x15,
        ExhaustiveKey::Digit6 => 0x16,
        ExhaustiveKey::Digit5 => 0x17,
        ExhaustiveKey::Digit9 => 0x19,
        ExhaustiveKey::Digit7 => 0x1a,
        ExhaustiveKey::Digit8 => 0x1c,
        ExhaustiveKey::Digit0 => 0x1d,
        ExhaustiveKey::F1 => 0x7a,
        ExhaustiveKey::F2 => 0x78,
        ExhaustiveKey::F3 => 0x63,
        ExhaustiveKey::F4 => 0x76,
        ExhaustiveKey::F5 => 0x60,
        ExhaustiveKey::F6 => 0x61,
        ExhaustiveKey::F7 => 0x62,
        ExhaustiveKey::F8 => 0x64,
        ExhaustiveKey::F9 => 0x65,
        ExhaustiveKey::F10 => 0x6d,
        ExhaustiveKey::F11 => 0x67,
        ExhaustiveKey::F12 => 0x6f,
    }
}

/// The named letters and digits, each with the character it names.
const NAMED: [(Key, char); 36] = [
    (Key::A, 'a'),
    (Key::B, 'b'),
    (Key::C, 'c'),
    (Key::D, 'd'),
    (Key::E, 'e'),
    (Key::F, 'f'),
    (Key::G, 'g'),
    (Key::H, 'h'),
    (Key::I, 'i'),
    (Key::J, 'j'),
    (Key::K, 'k'),
    (Key::L, 'l'),
    (Key::M, 'm'),
    (Key::N, 'n'),
    (Key::O, 'o'),
    (Key::P, 'p'),
    (Key::Q, 'q'),
    (Key::R, 'r'),
    (Key::S, 's'),
    (Key::T, 't'),
    (Key::U, 'u'),
    (Key::V, 'v'),
    (Key::W, 'w'),
    (Key::X, 'x'),
    (Key::Y, 'y'),
    (Key::Z, 'z'),
    (Key::Digit0, '0'),
    (Key::Digit1, '1'),
    (Key::Digit2, '2'),
    (Key::Digit3, '3'),
    (Key::Digit4, '4'),
    (Key::Digit5, '5'),
    (Key::Digit6, '6'),
    (Key::Digit7, '7'),
    (Key::Digit8, '8'),
    (Key::Digit9, '9'),
];

/// The places that type characters: a Mac keyboard's main block, without
/// the keypad and the function keys, plus the ISO section key (`0x0a`) and
/// JIS yen/underscore (`0x5d`, `0x5e`).
const TYPING: RangeInclusive<u16> = 0x00..=0x32;
const EXTRA_TYPING: [u16; 3] = [0x0a, 0x5d, 0x5e];
const PRINTABLE_ASCII: usize = (b'~' - b' ') as usize + 1;

/// US-ANSI `(kVK_*, shifted)` for printable ASCII `' '..='~'` (`0x20..=0x7E`).
const ANSI_ASCII: [(u16, bool); PRINTABLE_ASCII] = [
    (0x31, false), // ' '
    (0x12, true),  // '!'
    (0x27, true),  // '"'
    (0x14, true),  // '#'
    (0x15, true),  // '$'
    (0x17, true),  // '%'
    (0x1a, true),  // '&'
    (0x27, false), // '\''
    (0x19, true),  // '('
    (0x1d, true),  // ')'
    (0x1c, true),  // '*'
    (0x18, true),  // '+'
    (0x2b, false), // ','
    (0x1b, false), // '-'
    (0x2f, false), // '.'
    (0x2c, false), // '/'
    (0x1d, false), // '0'
    (0x12, false), // '1'
    (0x13, false), // '2'
    (0x14, false), // '3'
    (0x15, false), // '4'
    (0x17, false), // '5'
    (0x16, false), // '6'
    (0x1a, false), // '7'
    (0x1c, false), // '8'
    (0x19, false), // '9'
    (0x29, true),  // ':'
    (0x29, false), // ';'
    (0x2b, true),  // '<'
    (0x18, false), // '='
    (0x2f, true),  // '>'
    (0x2c, true),  // '?'
    (0x13, true),  // '@'
    (0x00, true),  // 'A'
    (0x0b, true),  // 'B'
    (0x08, true),  // 'C'
    (0x02, true),  // 'D'
    (0x0e, true),  // 'E'
    (0x03, true),  // 'F'
    (0x05, true),  // 'G'
    (0x04, true),  // 'H'
    (0x22, true),  // 'I'
    (0x26, true),  // 'J'
    (0x28, true),  // 'K'
    (0x25, true),  // 'L'
    (0x2e, true),  // 'M'
    (0x2d, true),  // 'N'
    (0x1f, true),  // 'O'
    (0x23, true),  // 'P'
    (0x0c, true),  // 'Q'
    (0x0f, true),  // 'R'
    (0x01, true),  // 'S'
    (0x11, true),  // 'T'
    (0x20, true),  // 'U'
    (0x09, true),  // 'V'
    (0x0d, true),  // 'W'
    (0x07, true),  // 'X'
    (0x10, true),  // 'Y'
    (0x06, true),  // 'Z'
    (0x21, false), // '['
    (0x2a, false), // '\\'
    (0x1e, false), // ']'
    (0x16, true),  // '^'
    (0x1b, true),  // '_'
    (0x32, false), // '`'
    (0x00, false), // 'a'
    (0x0b, false), // 'b'
    (0x08, false), // 'c'
    (0x02, false), // 'd'
    (0x0e, false), // 'e'
    (0x03, false), // 'f'
    (0x05, false), // 'g'
    (0x04, false), // 'h'
    (0x22, false), // 'i'
    (0x26, false), // 'j'
    (0x28, false), // 'k'
    (0x25, false), // 'l'
    (0x2e, false), // 'm'
    (0x2d, false), // 'n'
    (0x1f, false), // 'o'
    (0x23, false), // 'p'
    (0x0c, false), // 'q'
    (0x0f, false), // 'r'
    (0x01, false), // 's'
    (0x11, false), // 't'
    (0x20, false), // 'u'
    (0x09, false), // 'v'
    (0x0d, false), // 'w'
    (0x07, false), // 'x'
    (0x10, false), // 'y'
    (0x06, false), // 'z'
    (0x21, true),  // '{'
    (0x2a, true),  // '|'
    (0x1e, true),  // '}'
    (0x32, true),  // '~'
];

/// The key each named letter and digit presses in one keyboard layout, and
/// the `(kVK_*, shifted)` keystroke that types each printable ASCII character
/// on `loginwindow`'s secure password field (which ignores Unicode-only
/// `CGEventKeyboardSetUnicodeString` overrides on `UNICODE_KEY`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Layout {
    named: [u16; NAMED.len()],
    ascii: [(u16, bool); PRINTABLE_ASCII],
}

impl Layout {
    /// The ANSI places: what a layout that cannot be read gets.
    pub(crate) fn ansi() -> Self {
        Self {
            named: NAMED.map(|(key, _)| key_code(key)),
            ascii: ANSI_ASCII,
        }
    }

    /// A layout whose place `code` types `typed(code, shifted)`. Each named
    /// key goes to its ANSI place where that types its character, else to
    /// the first place that does, unshifted before shifted (a French
    /// layout's digits are shifted); where none does, as on a layout of
    /// another script, to its ANSI place. Printable ASCII strokes follow the
    /// same rule, exact-case first.
    pub(crate) fn of(typed: impl Fn(u16, bool) -> Option<char>) -> Self {
        let mut layout = Self::ansi();
        for (code, (_, named)) in layout.named.iter_mut().zip(NAMED) {
            let types = |place: u16, shifted: bool| {
                typed(place, shifted).map(|typed| typed.to_ascii_lowercase()) == Some(named)
            };
            let ansi = *code;
            let found = [false, true].into_iter().find_map(|shifted| {
                if types(ansi, shifted) {
                    return Some(ansi);
                }
                TYPING
                    .clone()
                    .filter(|place| *place != RETURN && *place != TAB)
                    .find(|place| types(*place, shifted))
            });
            if let Some(found) = found {
                *code = found;
            }
        }
        for (index, stroke) in layout.ascii.iter_mut().enumerate() {
            let wanted = char::from(b' ' + index as u8);
            let (ansi_code, ansi_shifted) = *stroke;
            if typed(ansi_code, ansi_shifted) == Some(wanted) {
                continue;
            }
            let found = [false, true].into_iter().find_map(|shifted| {
                TYPING
                    .clone()
                    .filter(|place| *place != RETURN && *place != TAB)
                    .chain(EXTRA_TYPING)
                    .find(|place| typed(*place, shifted) == Some(wanted))
                    .map(|place| (place, shifted))
            });
            if let Some(found) = found {
                *stroke = found;
            }
        }
        layout
    }

    /// The virtual key `key` presses: a named letter or digit through this
    /// layout, any other key at its place.
    pub(crate) fn code(&self, key: Key) -> u16 {
        NAMED
            .iter()
            .position(|(named, _)| *named == key)
            .map_or_else(|| key_code(key), |at| self.named[at])
    }

    /// The `(kVK_*, shifted)` keystroke that types printable ASCII `ch`
    /// (`' '..='~'`) on the Mac's keyboard layout.
    pub(crate) fn ascii_stroke(&self, ch: char) -> Option<(u16, bool)> {
        let byte = u8::try_from(ch).ok()?;
        (b' '..=b'~')
            .contains(&byte)
            .then(|| self.ascii[usize::from(byte - b' ')])
    }
}

/// The modifier flags (`kCGEventFlagMask*`) of Shift, Control, Option,
/// Command and Caps Lock.
pub(crate) const SHIFT: u64 = 0x2_0000;
pub(crate) const CONTROL: u64 = 0x4_0000;
pub(crate) const OPTION: u64 = 0x8_0000;
pub(crate) const COMMAND: u64 = 0x10_0000;
pub(crate) const CAPS_LOCK: u64 = 0x1_0000;
/// `kVK_CapsLock`.
const CAPS_LOCK_KEY: u16 = 0x39;

/// The modifier keys, left then right, with the flags each sets while it is
/// down: its modifier's, and its side's device bit (`NX_DEVICE*KEYMASK`),
/// which apps that tell left from right read.
const MODIFIERS: [(u16, u64); 8] = [
    (0x3b, CONTROL | 0x01),
    (0x38, SHIFT | 0x02),
    (0x3a, OPTION | 0x20),
    (0x37, COMMAND | 0x08),
    (0x3e, CONTROL | 0x2000),
    (0x3c, SHIFT | 0x04),
    (0x3d, OPTION | 0x40),
    (0x36, COMMAND | 0x10),
];

/// The modifier keys held down and Caps Lock's state, as every posted event
/// carries them: posted events do not take them from the keys before them.
#[derive(Clone, Copy, Default)]
pub(crate) struct Modifiers {
    /// One bit per entry of `MODIFIERS`.
    held: u8,
    caps_lock: bool,
}

impl Modifiers {
    /// Account for `code` going `down`. Whether it is a modifier, which
    /// posts as a flags change: Caps Lock turns on and off at each press.
    pub(crate) fn update(&mut self, code: u16, down: bool) -> bool {
        if code == CAPS_LOCK_KEY {
            self.caps_lock ^= down;
            return true;
        }
        let Some(at) = MODIFIERS.iter().position(|(modifier, _)| *modifier == code) else {
            return false;
        };
        if down {
            self.held |= 1 << at;
        } else {
            self.held &= !(1 << at);
        }
        true
    }

    /// The flags of everything held: a modifier stays while either of its
    /// keys is down.
    pub(crate) fn flags(&self) -> u64 {
        let held = MODIFIERS
            .iter()
            .enumerate()
            .filter(|(at, _)| self.held & (1 << at) != 0)
            .fold(0, |flags, (_, (_, flag))| flags | flag);
        if self.caps_lock {
            held | CAPS_LOCK
        } else {
            held
        }
    }
}

/// The flags a posted event's modifiers own: each modifier's, its side's
/// device bit, and Caps Lock.
const OWNED: u64 = SHIFT | CONTROL | OPTION | COMMAND | CAPS_LOCK | 0x207f;

/// `kCGEventFlagMaskSecondaryFn`, `kCGEventFlagMaskNumericPad`,
/// `kCGEventFlagMaskHelp`. Core Graphics puts them on navigation and
/// function keys. Posting a key-up that still carries Fn latches it in the
/// HID system state, and the next key is Fn plus that key: Fn-A moves focus
/// to the Dock, whose first icon is Finder.
pub(crate) const FUNCTION: u64 = 0x80_0000;
pub(crate) const NUMERIC_PAD: u64 = 0x20_0000;
pub(crate) const HELP: u64 = 0x40_0000;
const LATCHED: u64 = FUNCTION | NUMERIC_PAD | HELP;

/// `kVK_Space`, the key text is posted on, as Chrome Remote Desktop posts
/// it: an app that reads the key rather than the string sees a space. A key
/// code no key uses (0xFF, in 0.12.1) reached no app at all, with the input
/// method on or off, and the A key (before it) was Fn-A, the Dock, under a
/// latched Fn. Measured on macOS 27 with WeType Pinyin selected and ABC: the
/// Space key carries "Ab1你好" through both unchanged.
pub(crate) const UNICODE_KEY: u16 = 0x31;

/// The flags of `code` going `down` that belong to the key rather than to a
/// modifier. A key-up keeps none, so Fn does not latch. An arrow key-down
/// keeps Fn and the numeric-pad bit, which Mission Control's Control-arrow
/// spaces and apps reading those flags look for.
pub(crate) fn kept_key_flags(code: u16, down: bool) -> u64 {
    if !down {
        return 0;
    }
    match code {
        0x7b..=0x7e => FUNCTION | NUMERIC_PAD,
        0x72 => FUNCTION | HELP,
        // Keypad Clear, a keypad key that Core Graphics gives Fn.
        0x47 => FUNCTION | NUMERIC_PAD,
        // F1–F20, forward delete, home, end, page up, page down.
        0x7a | 0x78 | 0x63 | 0x76 | 0x60 | 0x61 | 0x62 | 0x64 | 0x65 | 0x6d | 0x67 | 0x6f
        | 0x69 | 0x6b | 0x71 | 0x6a | 0x40 | 0x4f | 0x50 | 0x5a | 0x75 | 0x73 | 0x77 | 0x79
        | 0x74 => FUNCTION,
        // The rest of the keypad, the JIS comma included. The numeric-pad bit
        // is how apps tell it from the main block.
        0x41 | 0x43 | 0x45 | 0x4b | 0x4c | 0x4e | 0x51 | 0x52 | 0x53 | 0x54 | 0x55 | 0x56
        | 0x57 | 0x58 | 0x59 | 0x5b | 0x5c | 0x5f => NUMERIC_PAD,
        _ => 0,
    }
}

/// The flags of an event that Core Graphics made with `made`, its modifiers
/// replaced by `held`. `keep` is [`kept_key_flags`]: anything else of Fn,
/// the numeric pad or Help is dropped, including a Fn the source state
/// copied onto a letter.
pub(crate) fn with_modifiers(made: u64, held: u64, keep: u64) -> u64 {
    (made & !OWNED & !LATCHED) | (made & keep) | held
}

/// The virtual key of the physical key at USB HID keyboard-page `usage`
/// (`0x07`), for a viewer's physical keys; `None` for a key a Mac keyboard
/// lacks (Application, Power).
pub(crate) fn usage_code(usage: u16) -> Option<u16> {
    const LETTERS: [u16; 26] = [
        0x00, 0x0b, 0x08, 0x02, 0x0e, 0x03, 0x05, 0x04, 0x22, 0x26, 0x28, 0x25, 0x2e, 0x2d, 0x1f,
        0x23, 0x0c, 0x0f, 0x01, 0x11, 0x20, 0x09, 0x0d, 0x07, 0x10, 0x06,
    ];
    // 1 to 9, then 0.
    const DIGITS: [u16; 10] = [0x12, 0x13, 0x14, 0x15, 0x17, 0x16, 0x1a, 0x1c, 0x19, 0x1d];
    // F1 to F12.
    const F1_F12: [u16; 12] = [
        0x7a, 0x78, 0x63, 0x76, 0x60, 0x61, 0x62, 0x64, 0x65, 0x6d, 0x67, 0x6f,
    ];
    // F13 to F20.
    const F13_F20: [u16; 8] = [0x69, 0x6b, 0x71, 0x6a, 0x40, 0x4f, 0x50, 0x5a];
    // Keypad 1 to 9, then 0.
    const KEYPAD: [u16; 10] = [0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5b, 0x5c, 0x52];
    let index = |first: u16| usize::from(usage - first);
    Some(match usage {
        0x04..=0x1d => LETTERS[index(0x04)],
        0x1e..=0x27 => DIGITS[index(0x1e)],
        0x28 => RETURN,
        0x29 => 0x35,
        0x2a => 0x33,
        0x2b => TAB,
        0x2c => 0x31,
        0x2d => 0x1b,
        0x2e => 0x18,
        0x2f => 0x21,
        0x30 => 0x1e,
        // Backslash, and the ISO key beside Return, which Apple maps to it.
        0x31 | 0x32 => 0x2a,
        0x33 => 0x29,
        0x34 => 0x27,
        0x35 => 0x32,
        0x36 => 0x2b,
        0x37 => 0x2f,
        0x38 => 0x2c,
        0x39 => 0x39,
        0x3a..=0x45 => F1_F12[index(0x3a)],
        // Print Screen, Scroll Lock and Pause sit where F13 to F15 are.
        0x46 => 0x69,
        0x47 => 0x6b,
        0x48 => 0x71,
        0x49 => 0x72,
        0x4a => 0x73,
        0x4b => 0x74,
        0x4c => 0x75,
        0x4d => 0x77,
        0x4e => 0x79,
        0x4f => 0x7c,
        0x50 => 0x7b,
        0x51 => 0x7d,
        0x52 => 0x7e,
        // Num Lock is the keypad's Clear.
        0x53 => 0x47,
        0x54 => 0x4b,
        0x55 => 0x43,
        0x56 => 0x4e,
        0x57 => 0x45,
        0x58 => 0x4c,
        0x59..=0x62 => KEYPAD[index(0x59)],
        0x63 => 0x41,
        0x64 => 0x0a,
        0x67 => 0x51,
        0x68..=0x6f => F13_F20[index(0x68)],
        0x75 => 0x72,
        0x7f => 0x4a,
        0x80 => 0x48,
        0x81 => 0x49,
        0x85 => 0x5f,
        0x87 => 0x5e,
        0x89 => 0x5d,
        0x90 => 0x68,
        0x91 => 0x66,
        0xe0 => 0x3b,
        0xe1 => 0x38,
        0xe2 => 0x3a,
        0xe3 => 0x37,
        0xe4 => 0x3e,
        0xe5 => 0x3c,
        0xe6 => 0x3d,
        0xe7 => 0x36,
        _ => return None,
    })
}

/// `text` cut into the UTF-16 runs one keyboard event each carries: at
/// most [`TEXT_RUN`] units, never splitting a surrogate pair. Line breaks
/// and tabs never reach here; they are typed as keys.
pub(crate) fn runs(text: &str) -> Vec<Vec<u16>> {
    let mut runs = Vec::new();
    let mut current: Vec<u16> = Vec::new();
    for c in text.chars() {
        let mut units = [0; 2];
        let units = c.encode_utf16(&mut units);
        if current.len() + units.len() > TEXT_RUN {
            runs.push(std::mem::take(&mut current));
        }
        current.extend_from_slice(units);
    }
    if !current.is_empty() {
        runs.push(current);
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The flags `code` sets alone; `None` for a key that is no modifier.
    fn modifier(code: u16) -> Option<u64> {
        let mut held = Modifiers::default();
        held.update(code, true).then(|| held.flags())
    }

    /// In a French AZERTY layout, Select All's A is the key at the ANSI Q
    /// place, and Q, Z, W and M follow their letters; the digits stay at
    /// their places, shifted there. A layout of another script types no
    /// Latin letter, and every named key keeps its ANSI place.
    #[test]
    fn named_letters_follow_the_layout_and_fall_back_to_their_places() {
        let azerty = |code: u16, shifted: bool| {
            let (plain, shift) = match code {
                0x00 => ('q', 'Q'),
                0x0c => ('a', 'A'),
                0x06 => ('w', 'W'),
                0x0d => ('z', 'Z'),
                0x29 => ('m', 'M'),
                0x2e => (',', '?'),
                0x12 => ('&', '1'),
                0x13 => ('é', '2'),
                _ => return None,
            };
            Some(if shifted { shift } else { plain })
        };
        let layout = Layout::of(azerty);
        let codes = [
            Key::A,
            Key::Q,
            Key::Z,
            Key::W,
            Key::M,
            Key::Digit1,
            Key::Digit2,
        ]
        .map(|key| layout.code(key));
        assert_eq!(codes, [0x0c, 0x00, 0x0d, 0x06, 0x29, 0x12, 0x13]);
        assert_eq!(layout.code(Key::Enter), RETURN);

        let cyrillic = |code: u16, _| char::from_u32(0x0430 + u32::from(code));
        assert_eq!(Layout::of(cyrillic), Layout::ansi());
        assert_eq!(Layout::ansi().code(Key::C), 0x08);
    }

    /// Printable ASCII password characters resolve to real virtual key codes
    /// and Shift state across both US-ANSI and French AZERTY layouts.
    #[test]
    fn printable_ascii_strokes_cover_passwords_and_follow_the_layout() {
        let ansi = Layout::ansi();
        for byte in b' '..=b'~' {
            let ch = char::from(byte);
            assert!(ansi.ascii_stroke(ch).is_some(), "missing stroke for {ch:?}");
        }
        assert_eq!(ansi.ascii_stroke('a'), Some((0x00, false)));
        assert_eq!(ansi.ascii_stroke('A'), Some((0x00, true)));
        assert_eq!(ansi.ascii_stroke('1'), Some((0x12, false)));
        assert_eq!(ansi.ascii_stroke('!'), Some((0x12, true)));
        assert_eq!(ansi.ascii_stroke('@'), Some((0x13, true)));
        assert_eq!(ansi.ascii_stroke('_'), Some((0x1b, true)));
        assert_eq!(ansi.ascii_stroke('~'), Some((0x32, true)));
        assert_eq!(ansi.ascii_stroke('你'), None);
        assert_eq!(ansi.ascii_stroke('\n'), None);

        let azerty = |code: u16, shifted: bool| {
            let (plain, shift) = match code {
                0x00 => ('q', 'Q'),
                0x0c => ('a', 'A'),
                0x12 => ('&', '1'),
                _ => return None,
            };
            Some(if shifted { shift } else { plain })
        };
        let layout = Layout::of(azerty);
        assert_eq!(layout.ascii_stroke('a'), Some((0x0c, false)));
        assert_eq!(layout.ascii_stroke('A'), Some((0x0c, true)));
        assert_eq!(layout.ascii_stroke('&'), Some((0x12, false)));
        assert_eq!(layout.ascii_stroke('1'), Some((0x12, true)));
    }

    /// An arrow key-down keeps the Fn and numeric-pad flags Core Graphics
    /// gives it, and its modifiers are the ones held now. A key-up, and a
    /// letter, drop Fn: left on a key-up it latches, and Fn-A focuses the
    /// Dock on Finder. Text uses a key code that is not a key.
    #[test]
    fn a_key_keeps_its_own_flags_and_takes_the_held_modifiers() {
        let made = FUNCTION | NUMERIC_PAD | SHIFT | 0x02;
        let keep = FUNCTION | NUMERIC_PAD;
        assert_eq!(
            with_modifiers(made, CONTROL | 0x01, keep),
            FUNCTION | NUMERIC_PAD | CONTROL | 0x01
        );
        assert_eq!(with_modifiers(made, 0, 0), 0);
        assert_eq!(kept_key_flags(key_code(Key::Left), true), keep);
        assert_eq!(kept_key_flags(key_code(Key::Left), false), 0);
        assert_eq!(kept_key_flags(key_code(Key::A), true), 0);
        assert_eq!(kept_key_flags(key_code(Key::Home), true), FUNCTION);
        assert_eq!(kept_key_flags(key_code(Key::F11), false), 0);
        // Text goes on the Space key, which owns no Fn.
        assert_eq!(UNICODE_KEY, key_code(Key::Space));
        assert_eq!(kept_key_flags(UNICODE_KEY, true), 0);
    }

    /// Every key of the vocabulary presses its own virtual key, and the four
    /// modifiers set their flags.
    #[test]
    fn every_key_has_its_own_virtual_key() {
        let keys: Vec<Key> = serde_json::from_value(serde_json::json!([
            "shift",
            "control",
            "alt",
            "meta",
            "enter",
            "escape",
            "tab",
            "backspace",
            "delete",
            "left",
            "right",
            "up",
            "down",
            "home",
            "end",
            "page_up",
            "page_down",
            "insert",
            "space",
            "a",
            "b",
            "c",
            "d",
            "e",
            "f",
            "g",
            "h",
            "i",
            "j",
            "k",
            "l",
            "m",
            "n",
            "o",
            "p",
            "q",
            "r",
            "s",
            "t",
            "u",
            "v",
            "w",
            "x",
            "y",
            "z",
            "digit0",
            "digit1",
            "digit2",
            "digit3",
            "digit4",
            "digit5",
            "digit6",
            "digit7",
            "digit8",
            "digit9",
            "f1",
            "f2",
            "f3",
            "f4",
            "f5",
            "f6",
            "f7",
            "f8",
            "f9",
            "f10",
            "f11",
            "f12"
        ]))
        .unwrap();
        let codes: Vec<u16> = keys.iter().map(|key| key_code(*key)).collect();
        assert_eq!(codes.len(), 67);
        assert!(
            codes
                .iter()
                .enumerate()
                .all(|(i, code)| !codes[..i].contains(code))
        );
        // Meta is Command and Control is Control: the Apple swap relies on it.
        assert_eq!(
            [Key::Shift, Key::Control, Key::Alt, Key::Meta].map(|key| modifier(key_code(key))),
            [
                Some(SHIFT | 0x02),
                Some(CONTROL | 0x01),
                Some(OPTION | 0x20),
                Some(COMMAND | 0x08)
            ]
        );
        assert_eq!(modifier(key_code(Key::A)), None);
    }

    /// The physical keys of a keyboard map as the vocabulary does where both
    /// name them, and a key a Mac lacks maps to nothing.
    #[test]
    fn physical_keys_match_the_vocabulary() {
        let pairs = [
            (0x04, Key::A),
            (0x1d, Key::Z),
            (0x1e, Key::Digit1),
            (0x27, Key::Digit0),
            (0x28, Key::Enter),
            (0x2a, Key::Backspace),
            (0x3a, Key::F1),
            (0x45, Key::F12),
            (0x49, Key::Insert),
            (0x4c, Key::Delete),
            (0x52, Key::Up),
            (0xe0, Key::Control),
            (0xe3, Key::Meta),
        ];
        for (usage, key) in pairs {
            assert_eq!(usage_code(usage), Some(key_code(key)), "usage {usage:#x}");
        }
        assert_eq!(usage_code(0xe7).and_then(modifier), Some(COMMAND | 0x10));
        assert_eq!((usage_code(0x65), usage_code(0x00)), (None, None));
    }

    /// Left and right modifiers are held apart: a chord keeps its flag while
    /// either key is down, each side sets its own device bit, and Caps Lock
    /// turns on and off at each press.
    #[test]
    fn modifiers_carry_their_flags_while_either_side_is_down() {
        let (left, right) = (usage_code(0xe1).unwrap(), usage_code(0xe5).unwrap());
        let mut held = Modifiers::default();
        assert!(held.update(left, true) && held.update(right, true));
        assert!(held.update(left, false));
        assert_eq!(held.flags(), SHIFT | 0x04);
        assert!(held.update(right, false));
        assert_eq!(held.flags(), 0);
        // Cmd+C: the C goes with Command's flag, and is no modifier itself.
        assert!(held.update(key_code(Key::Meta), true));
        assert!(!held.update(key_code(Key::C), true));
        assert_eq!(held.flags() & COMMAND, COMMAND);
        let caps = usage_code(0x39).unwrap();
        assert!(held.update(caps, true) && held.update(caps, false));
        assert_eq!(held.flags() & CAPS_LOCK, CAPS_LOCK);
        held.update(caps, true);
        assert_eq!(held.flags() & CAPS_LOCK, 0);
    }

    /// Runs never exceed an event's length or split a surrogate pair.
    #[test]
    fn text_runs_keep_surrogate_pairs() {
        assert_eq!(runs("ab"), [vec![u16::from(b'a'), u16::from(b'b')]]);
        // 19 letters then an emoji (two units): the pair starts the next run.
        let text = format!("{}😀", "x".repeat(19));
        let cut = runs(&text);
        assert!(matches!(&cut[..], [a, b] if a.len() == 19 && b.len() == 2));
        assert_eq!(String::from_utf16(&cut.concat()).unwrap(), text);
        assert!(runs("").is_empty());
    }
}
