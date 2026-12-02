//! The input vocabulary a controlling viewer sends, and the neutral rules
//! every platform's injector follows.
pub mod cursor;
pub mod held;

use crate::{Display, Result, error};
use serde::{Deserialize, Serialize};

/// The most UTF-8 bytes one `Input::Text` carries.
pub const TEXT_INPUT_MAX: usize = 1024;
/// The most notches one `Input::Wheel` turns each way.
pub const WHEEL_NOTCHES_MAX: u32 = 100;
/// One notch in `Input::Scroll`'s units, as Windows' `WHEEL_DELTA`.
pub const SCROLL_UNITS_PER_NOTCH: i32 = 120;
/// The most `Input::Scroll` units each way: as far as the most notches.
pub const SCROLL_UNITS_MAX: u32 = 12_000;
const _: () = assert!(
    SCROLL_UNITS_MAX == WHEEL_NOTCHES_MAX * SCROLL_UNITS_PER_NOTCH as u32,
    "a scroll goes as far as a wheel at most"
);

/// The OS double-click time and half the double-click box, read in the
/// interactive session. A press that starts a drag waits this long after a
/// click so the two never merge into a double click.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DoubleClickGuard {
    pub time_ms: u32,
    pub half_box: (u32, u32),
}

/// Deliberately small, platform-independent input vocabulary. Text is Unicode
/// insertion, not an IME session; key events are for navigation and shortcuts;
/// physical keys let the host's own layout and input method compose.
/// Every variant is a struct variant: serde ignores extra fields on internally
/// tagged unit variants, which would undo `deny_unknown_fields`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub enum Input {
    Move {
        x: u32,
        y: u32,
    },
    Button {
        button: Button,
        down: bool,
        /// A press that starts a drag. The host only delays it past the OS
        /// double-click time after a click; it authorises nothing.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        drag_start: bool,
    },
    Wheel {
        horizontal: i32,
        vertical: i32,
    },
    Key {
        key: Key,
        down: bool,
    },
    /// Typed as it is: a `\n` or `\t` is one Enter or Tab key, and the `\r`
    /// of a `\r\n` pair adds nothing.
    Text {
        text: String,
    },
    /// Lock the workstation in the interactive session. Control-gated
    /// exactly like every other input.
    Lock {},
    /// A key by its place on the keyboard: `usage` is its USB HID usage on
    /// the keyboard page (0x07), 0x04..=0xE7. The host's layout and input
    /// method decide what it types. Only to a host that listed
    /// `physical_keys`.
    PhysicalKey {
        usage: u16,
        down: bool,
    },
    /// High-resolution scrolling, in 1/120 of a notch (120 units a notch,
    /// as Windows' `WHEEL_DELTA`), at most 12 000 each way, positive down
    /// and right as `Wheel`. `continuous`: a trackpad's travel or a fling,
    /// of which a notch is 100 logical pixels; otherwise a wheel's notches
    /// and parts of one. Only to a host that listed `wheel_hires`.
    Scroll {
        horizontal: i32,
        vertical: i32,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        continuous: bool,
    },
}

/// [`Input`] for the desktop crates that decide every input: a match in
/// another crate on a `#[non_exhaustive]` enum needs a wildcard arm and this
/// needs none, so a new input does not compile until each decides.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub enum ExhaustiveInput<'a> {
    Move {
        x: u32,
        y: u32,
    },
    Button {
        button: Button,
        down: bool,
        drag_start: bool,
    },
    Wheel {
        horizontal: i32,
        vertical: i32,
    },
    Key {
        key: Key,
        down: bool,
    },
    Text {
        text: &'a str,
    },
    Lock,
    PhysicalKey {
        usage: u16,
        down: bool,
    },
    Scroll {
        horizontal: i32,
        vertical: i32,
        continuous: bool,
    },
}
impl Input {
    #[doc(hidden)]
    pub fn exhaustive(&self) -> ExhaustiveInput<'_> {
        match *self {
            Self::Move { x, y } => ExhaustiveInput::Move { x, y },
            Self::Button {
                button,
                down,
                drag_start,
            } => ExhaustiveInput::Button {
                button,
                down,
                drag_start,
            },
            Self::Wheel {
                horizontal,
                vertical,
            } => ExhaustiveInput::Wheel {
                horizontal,
                vertical,
            },
            Self::Key { key, down } => ExhaustiveInput::Key { key, down },
            Self::Text { ref text } => ExhaustiveInput::Text { text },
            Self::Lock {} => ExhaustiveInput::Lock {},
            Self::PhysicalKey { usage, down } => ExhaustiveInput::PhysicalKey { usage, down },
            Self::Scroll {
                horizontal,
                vertical,
                continuous,
            } => ExhaustiveInput::Scroll {
                horizontal,
                vertical,
                continuous,
            },
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Button {
    Left,
    Right,
    Middle,
}
/// Keys for navigation, shortcuts and the modifier bar. Letters and
/// digits are virtual keys, never characters, so a shortcut works on any host
/// keyboard layout; text goes through `Input::Text`. `Meta` is the Windows key.
/// Ctrl+Alt+Del is deliberately unrepresentable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Key {
    Shift,
    Control,
    Alt,
    Meta,
    Enter,
    Escape,
    Tab,
    Backspace,
    Delete,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    Space,
    A,
    B,
    C,
    D,
    E,
    F,
    G,
    H,
    I,
    J,
    K,
    L,
    M,
    N,
    O,
    P,
    Q,
    R,
    S,
    T,
    U,
    V,
    W,
    X,
    Y,
    Z,
    Digit0,
    Digit1,
    Digit2,
    Digit3,
    Digit4,
    Digit5,
    Digit6,
    Digit7,
    Digit8,
    Digit9,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
}

/// [`Key`] for the desktop crates that map every key: a match in another
/// crate on a `#[non_exhaustive]` enum needs a wildcard arm and this needs
/// none, so a new key does not compile until each platform maps it.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ExhaustiveKey {
    Shift,
    Control,
    Alt,
    Meta,
    Enter,
    Escape,
    Tab,
    Backspace,
    Delete,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    Space,
    A,
    B,
    C,
    D,
    E,
    F,
    G,
    H,
    I,
    J,
    K,
    L,
    M,
    N,
    O,
    P,
    Q,
    R,
    S,
    T,
    U,
    V,
    W,
    X,
    Y,
    Z,
    Digit0,
    Digit1,
    Digit2,
    Digit3,
    Digit4,
    Digit5,
    Digit6,
    Digit7,
    Digit8,
    Digit9,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
}
impl Key {
    #[doc(hidden)]
    pub const fn exhaustive(self) -> ExhaustiveKey {
        match self {
            Self::Shift => ExhaustiveKey::Shift,
            Self::Control => ExhaustiveKey::Control,
            Self::Alt => ExhaustiveKey::Alt,
            Self::Meta => ExhaustiveKey::Meta,
            Self::Enter => ExhaustiveKey::Enter,
            Self::Escape => ExhaustiveKey::Escape,
            Self::Tab => ExhaustiveKey::Tab,
            Self::Backspace => ExhaustiveKey::Backspace,
            Self::Delete => ExhaustiveKey::Delete,
            Self::Left => ExhaustiveKey::Left,
            Self::Right => ExhaustiveKey::Right,
            Self::Up => ExhaustiveKey::Up,
            Self::Down => ExhaustiveKey::Down,
            Self::Home => ExhaustiveKey::Home,
            Self::End => ExhaustiveKey::End,
            Self::PageUp => ExhaustiveKey::PageUp,
            Self::PageDown => ExhaustiveKey::PageDown,
            Self::Insert => ExhaustiveKey::Insert,
            Self::Space => ExhaustiveKey::Space,
            Self::A => ExhaustiveKey::A,
            Self::B => ExhaustiveKey::B,
            Self::C => ExhaustiveKey::C,
            Self::D => ExhaustiveKey::D,
            Self::E => ExhaustiveKey::E,
            Self::F => ExhaustiveKey::F,
            Self::G => ExhaustiveKey::G,
            Self::H => ExhaustiveKey::H,
            Self::I => ExhaustiveKey::I,
            Self::J => ExhaustiveKey::J,
            Self::K => ExhaustiveKey::K,
            Self::L => ExhaustiveKey::L,
            Self::M => ExhaustiveKey::M,
            Self::N => ExhaustiveKey::N,
            Self::O => ExhaustiveKey::O,
            Self::P => ExhaustiveKey::P,
            Self::Q => ExhaustiveKey::Q,
            Self::R => ExhaustiveKey::R,
            Self::S => ExhaustiveKey::S,
            Self::T => ExhaustiveKey::T,
            Self::U => ExhaustiveKey::U,
            Self::V => ExhaustiveKey::V,
            Self::W => ExhaustiveKey::W,
            Self::X => ExhaustiveKey::X,
            Self::Y => ExhaustiveKey::Y,
            Self::Z => ExhaustiveKey::Z,
            Self::Digit0 => ExhaustiveKey::Digit0,
            Self::Digit1 => ExhaustiveKey::Digit1,
            Self::Digit2 => ExhaustiveKey::Digit2,
            Self::Digit3 => ExhaustiveKey::Digit3,
            Self::Digit4 => ExhaustiveKey::Digit4,
            Self::Digit5 => ExhaustiveKey::Digit5,
            Self::Digit6 => ExhaustiveKey::Digit6,
            Self::Digit7 => ExhaustiveKey::Digit7,
            Self::Digit8 => ExhaustiveKey::Digit8,
            Self::Digit9 => ExhaustiveKey::Digit9,
            Self::F1 => ExhaustiveKey::F1,
            Self::F2 => ExhaustiveKey::F2,
            Self::F3 => ExhaustiveKey::F3,
            Self::F4 => ExhaustiveKey::F4,
            Self::F5 => ExhaustiveKey::F5,
            Self::F6 => ExhaustiveKey::F6,
            Self::F7 => ExhaustiveKey::F7,
            Self::F8 => ExhaustiveKey::F8,
            Self::F9 => ExhaustiveKey::F9,
            Self::F10 => ExhaustiveKey::F10,
            Self::F11 => ExhaustiveKey::F11,
            Self::F12 => ExhaustiveKey::F12,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputEvent {
    pub generation: u64,
    pub frame_id: u64,
    pub sequence: u64,
    pub input: Input,
}

/// The keyboard page's key usages: below are error codes, above reserved.
pub const PHYSICAL_KEY_USAGES: std::ops::RangeInclusive<u16> = 0x04..=0xE7;

/// One stretch of `Input::Text` as the host types it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Typed<'a> {
    /// Characters with no line break or tab among them.
    Chars(&'a str),
    /// Enter for a line break, Tab for a tab: one tap.
    Key(Key),
}

impl Input {
    pub fn validate(&self, display: &Display) -> Result<()> {
        let refused = match self {
            Self::Move { x, y } => {
                (*x >= display.width || *y >= display.height).then_some("pointer outside display")
            }
            Self::Text { text } => (text.len() > TEXT_INPUT_MAX || text.contains('\0'))
                .then_some("text input too large or invalid"),
            Self::Wheel {
                horizontal,
                vertical,
            } => (horizontal.unsigned_abs() > WHEEL_NOTCHES_MAX
                || vertical.unsigned_abs() > WHEEL_NOTCHES_MAX)
                .then_some("scroll input too large"),
            Self::Scroll {
                horizontal,
                vertical,
                ..
            } => (horizontal.unsigned_abs() > SCROLL_UNITS_MAX
                || vertical.unsigned_abs() > SCROLL_UNITS_MAX)
                .then_some("scroll input too large"),
            Self::PhysicalKey { usage, .. } => (!PHYSICAL_KEY_USAGES.contains(usage))
                .then_some("physical key outside the keyboard page"),
            Self::Button { .. } | Self::Key { .. } | Self::Lock {} => None,
        };
        refused.map_or(Ok(()), |reason| Err(error(reason)))
    }

    /// `text` as the host types it, in order: runs of characters, and one
    /// Enter for each `\n`, `\r` or `\r\n`, one Tab for each `\t`. Every
    /// platform types text this way, so none sees a control character twice,
    /// as a key and as a character.
    pub fn typed(text: &str, mut each: impl FnMut(Typed<'_>) -> Result<()>) -> Result<()> {
        let (mut run, mut after_cr) = (0, false);
        for (at, c) in text.char_indices() {
            let key = match c {
                '\t' => Key::Tab,
                '\r' | '\n' => Key::Enter,
                _ => {
                    after_cr = false;
                    continue;
                }
            };
            if let Some(chars) = text.get(run..at).filter(|chars| !chars.is_empty()) {
                each(Typed::Chars(chars))?;
            }
            run = at + c.len_utf8();
            // The `\n` of a `\r\n` is the line break already typed.
            if !(c == '\n' && after_cr) {
                each(Typed::Key(key))?;
            }
            after_cr = c == '\r';
        }
        match text.get(run..).filter(|chars| !chars.is_empty()) {
            Some(chars) => each(Typed::Chars(chars)),
            None => Ok(()),
        }
    }
}

/// Whole steps out of a stream of `Input::Scroll` units, per axis, what
/// falls short of one kept for the next: a host that injects in steps of
/// its own (lines, points, a wheel's notches) loses nothing to rounding.
/// Units against the direction of what is kept drop it first, so a turn
/// never takes a step back.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScrollCarry {
    kept: [i64; 2],
}
impl ScrollCarry {
    /// The whole steps `(horizontal, vertical)` units complete with what
    /// was kept, each unit worth `worth` and a step `step` of those (1 and
    /// [`SCROLL_UNITS_PER_NOTCH`] for notches); the rest is kept.
    pub fn take(
        &mut self,
        (horizontal, vertical): (i32, i32),
        worth: i64,
        step: i64,
    ) -> (i32, i32) {
        let [kept_h, kept_v] = &mut self.kept;
        let step = step.max(1);
        (
            Self::axis(kept_h, horizontal, worth, step),
            Self::axis(kept_v, vertical, worth, step),
        )
    }

    fn axis(kept: &mut i64, units: i32, worth: i64, step: i64) -> i32 {
        let added = i64::from(units) * worth;
        if added.signum() * kept.signum() < 0 {
            *kept = 0;
        }
        *kept += added;
        let whole = *kept / step;
        *kept -= whole * step;
        // Validated units keep a step well within an `i32`.
        whole.clamp(i32::MIN.into(), i32::MAX.into()) as i32
    }
}

impl Input {
    /// `text` as the `Input::Text` events the host accepts: at most 1024
    /// UTF-8 bytes each, split between characters, with NUL left out. Empty
    /// text makes none. Each is one batch for `Viewer::input`.
    pub fn text_chunks(text: &str) -> impl Iterator<Item = Input> + '_ {
        let mut chars = text.chars().filter(|c| *c != '\0').peekable();
        std::iter::from_fn(move || {
            let mut chunk = String::new();
            while let Some(c) = chars.next_if(|c| chunk.len() + c.len_utf8() <= TEXT_INPUT_MAX) {
                chunk.push(c);
            }
            (!chunk.is_empty()).then_some(Input::Text { text: chunk })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{ScrollCarry, Typed};
    use crate::{Button, Display, Input, Key};

    /// The injection boundary refuses a pointer off the display, text too
    /// long or holding NUL, and a scroll too large; nothing else.
    #[test]
    fn input_is_refused_only_outside_its_bounds() {
        let display = Display {
            id: 1,
            name: "bounds".into(),
            x: -1920,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let valid = |input: Input| input.validate(&display).is_ok();
        assert!(valid(Input::Move { x: 1919, y: 1079 }));
        assert!(!valid(Input::Move { x: 1920, y: 0 }) && !valid(Input::Move { x: 0, y: 1080 }));
        assert!(valid(Input::Text {
            text: "a".repeat(1024)
        }));
        assert!(
            !valid(Input::Text {
                text: "a".repeat(1025)
            }) && !valid(Input::Text { text: "a\0".into() })
        );
        assert!(valid(Input::Wheel {
            horizontal: -100,
            vertical: 100
        }));
        assert!(
            !valid(Input::Wheel {
                horizontal: 101,
                vertical: 0
            }) && !valid(Input::Wheel {
                horizontal: 0,
                vertical: i32::MIN
            })
        );
        assert!(valid(Input::Button {
            button: Button::Left,
            down: true,
            drag_start: true
        }));
        assert!(valid(Input::Key {
            key: Key::A,
            down: true
        }));
        assert!(valid(Input::Lock {}));
        let physical = |usage| Input::PhysicalKey { usage, down: true };
        assert!(valid(physical(0x04)) && valid(physical(0xE7)));
        assert!(!valid(physical(0x03)) && !valid(physical(0xE8)));
        let scroll = |horizontal, vertical| Input::Scroll {
            horizontal,
            vertical,
            continuous: true,
        };
        assert!(valid(scroll(-12_000, 12_000)) && valid(scroll(1, -1)));
        assert!(!valid(scroll(12_001, 0)) && !valid(scroll(0, i32::MIN)));
    }

    /// A scroll is `{"kind":"scroll",...}`; `continuous` goes only when set,
    /// reads back false when absent, and nothing else is taken.
    #[test]
    fn a_scroll_names_its_continuity_only_when_it_is_continuous() {
        let notch = Input::Scroll {
            horizontal: 0,
            vertical: 120,
            continuous: false,
        };
        assert_eq!(
            serde_json::to_string(&notch).unwrap(),
            r#"{"kind":"scroll","horizontal":0,"vertical":120}"#
        );
        let travel = Input::Scroll {
            horizontal: -3,
            vertical: 7,
            continuous: true,
        };
        let json = serde_json::to_string(&travel).unwrap();
        assert_eq!(
            json,
            r#"{"kind":"scroll","horizontal":-3,"vertical":7,"continuous":true}"#
        );
        let read = |json: &str| serde_json::from_str::<Input>(json);
        assert!(matches!(
            read(r#"{"kind":"scroll","horizontal":0,"vertical":120}"#).unwrap(),
            Input::Scroll {
                horizontal: 0,
                vertical: 120,
                continuous: false
            }
        ));
        assert!(matches!(
            read(&json).unwrap(),
            Input::Scroll {
                horizontal: -3,
                vertical: 7,
                continuous: true
            }
        ));
        assert!(read(r#"{"kind":"scroll","horizontal":0,"vertical":1,"phase":1}"#).is_err());
        assert!(read(r#"{"kind":"scroll","vertical":1}"#).is_err());
    }

    /// Steps come whole, what falls short waits for the next units, and a
    /// turn drops it: 1.2 units a point, 120 a notch.
    #[test]
    fn a_scroll_carry_keeps_parts_of_a_step_until_a_turn() {
        let mut points = ScrollCarry::default();
        // A 300-point swipe in events of 1, 2 and 3 units: 360 units.
        let mut moved = (0, 0);
        for units in [1, 2, 3].repeat(60) {
            let (h, v) = points.take((-units, units), 5, 6);
            moved = (moved.0 + h, moved.1 + v);
        }
        assert_eq!(moved, (-300, 300));
        // A turn starts from nothing: no step back, nothing owed.
        let mut lines = ScrollCarry::default();
        assert_eq!(lines.take((0, 100), 1, 120), (0, 0));
        assert_eq!(lines.take((0, -100), 1, 120), (0, 0));
        assert_eq!(lines.take((0, -20), 1, 120), (0, -1));
        assert_eq!(lines.take((0, 60), 1, 120), (0, 0));
        assert_eq!(lines.take((0, 60), 1, 120), (0, 1));
        assert_eq!(lines.take((240, 0), 1, 120), (2, 0));
    }

    /// A line break or tab is one key and never also a character; the `\r`
    /// of a `\r\n` adds nothing.
    #[test]
    fn text_types_each_line_break_and_tab_once() {
        let typed = |text: &str| {
            let mut out = Vec::new();
            Input::typed(text, |piece| {
                out.push(match piece {
                    Typed::Chars(chars) => chars.to_owned(),
                    Typed::Key(key) => format!("<{key:?}>"),
                });
                Ok(())
            })
            .unwrap();
            out.concat()
        };
        assert_eq!(typed("a\nb\tc"), "a<Enter>b<Tab>c");
        assert_eq!(typed("x\r\ny\r\rz\n"), "x<Enter>y<Enter><Enter>z<Enter>");
        assert_eq!(typed("远控 ✓"), "远控 ✓");
    }

    #[test]
    fn text_splits_between_characters_within_the_host_limit() {
        let display = Display {
            id: 0,
            name: String::new(),
            x: 0,
            y: 0,
            width: 1,
            height: 1,
        };
        // 3-byte characters do not divide 1024: a split mid-character would
        // be invalid UTF-8, and NUL would be refused.
        let text = format!("{}\0{}", "語".repeat(400), "a".repeat(30));
        let chunks: Vec<String> = Input::text_chunks(&text)
            .map(|input| {
                input.validate(&display).unwrap();
                match input {
                    Input::Text { text } => text,
                    _ => unreachable!(),
                }
            })
            .collect();
        assert_eq!(
            chunks.iter().map(String::len).collect::<Vec<_>>(),
            [1023, 207]
        );
        assert_eq!(chunks.concat(), text.replace('\0', ""));
        assert_eq!(Input::text_chunks("\0").count(), 0);
    }
}
