//! Keys as macOS posts them: the virtual key codes of `Events.h` (`kVK_*`),
//! which name a key's place on an ANSI keyboard whatever the layout. A named
//! letter or digit of the vocabulary goes to the key that types it in the
//! Mac's layout ([`Layout`]), as a Windows virtual key does: macOS matches a
//! shortcut by the character a place types, and Command at the ANSI A place
//! is Command-Q on a French AZERTY layout. Every other key, and the physical
//! keys of a viewer's keyboard by their USB HID usage, go by place. Also the
//! flags the modifiers held set on every posted event, and text cut into the
//! runs one keyboard event carries.

use pb_mapper_desktop_proto::Key;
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
    use pb_mapper_desktop_proto::input::ExhaustiveKey;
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
