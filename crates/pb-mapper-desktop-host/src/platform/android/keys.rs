//! Keys as an Android host takes them. A key of the vocabulary is an
//! Android key code under the modifiers held, sent to the focused field as a
//! keyboard's would be; the modifiers themselves send nothing, since no app
//! acts on one alone. The keys and chords Android's own hardware-keyboard
//! shortcuts give to the system never reach a field: they are global
//! actions, which the accessibility service performs.
//!
//! | Pressed | Does |
//! | --- | --- |
//! | Esc, Meta+Backspace | Back |
//! | Meta+H, Meta+Enter | Home |
//! | Alt+Tab, Meta+Tab | Recent apps |
//! | Meta+N | Notifications |

use crate::Key;
use pb_mapper_android_bridge::input::Op;
use pb_mapper_android_bridge::keycodes::{global, key as code, meta};

/// The keys held, and what each press and release becomes.
#[derive(Default)]
pub(super) struct Keyboard {
    /// `KeyEvent.META_*` of the modifiers held.
    modifiers: i32,
    /// Keys whose press was a global action: their release does nothing.
    acted: Vec<Key>,
}

impl Keyboard {
    /// What pressing or releasing `key` does, if anything.
    pub(super) fn key(&mut self, key: Key, down: bool) -> Option<Op> {
        if let Some(bit) = modifier(key) {
            if down {
                self.modifiers |= bit;
            } else {
                self.modifiers &= !bit;
            }
            return None;
        }
        if !down {
            if let Some(at) = self.acted.iter().position(|acted| *acted == key) {
                self.acted.swap_remove(at);
                return None;
            }
        } else if let Some(action) = self.global(key) {
            if !self.acted.contains(&key) {
                self.acted.push(key);
            }
            return Some(Op::Global(action));
        }
        Some(Op::Key {
            code: key_code(key)?,
            meta: self.modifiers,
            down,
        })
    }

    /// The global action Android's keyboard shortcuts give `key` under the
    /// modifiers held.
    fn global(&self, key: Key) -> Option<i32> {
        let only = |bit: i32| self.modifiers == bit;
        match key {
            Key::Escape if self.modifiers == 0 => Some(global::BACK),
            Key::Backspace if only(meta::META) => Some(global::BACK),
            Key::H | Key::Enter if only(meta::META) => Some(global::HOME),
            Key::Tab if only(meta::META) || only(meta::ALT) => Some(global::RECENTS),
            Key::N if only(meta::META) => Some(global::NOTIFICATIONS),
            _ => None,
        }
    }

    /// Nothing is held any more: thread C released every key.
    pub(super) fn clear(&mut self) {
        self.modifiers = 0;
        self.acted.clear();
    }
}

fn modifier(key: Key) -> Option<i32> {
    match key {
        Key::Shift => Some(meta::SHIFT),
        Key::Control => Some(meta::CTRL),
        Key::Alt => Some(meta::ALT),
        Key::Meta => Some(meta::META),
        _ => None,
    }
}

/// `KeyEvent.KEYCODE_*` for `key`; none for the modifiers, which are a
/// meta state.
fn key_code(key: Key) -> Option<i32> {
    use crate::input::ExhaustiveKey as K;
    let letter = |letter: char| code::letter(letter);
    let digit = |digit: char| code::digit(digit);
    match key.exhaustive() {
        K::Shift | K::Control | K::Alt | K::Meta => None,
        K::Enter => Some(code::ENTER),
        K::Escape => Some(code::ESCAPE),
        K::Tab => Some(code::TAB),
        K::Backspace => Some(code::DEL),
        K::Delete => Some(code::FORWARD_DEL),
        K::Left => Some(code::DPAD_LEFT),
        K::Right => Some(code::DPAD_RIGHT),
        K::Up => Some(code::DPAD_UP),
        K::Down => Some(code::DPAD_DOWN),
        K::Home => Some(code::MOVE_HOME),
        K::End => Some(code::MOVE_END),
        K::PageUp => Some(code::PAGE_UP),
        K::PageDown => Some(code::PAGE_DOWN),
        K::Insert => Some(code::INSERT),
        K::Space => Some(code::SPACE),
        K::A => letter('a'),
        K::B => letter('b'),
        K::C => letter('c'),
        K::D => letter('d'),
        K::E => letter('e'),
        K::F => letter('f'),
        K::G => letter('g'),
        K::H => letter('h'),
        K::I => letter('i'),
        K::J => letter('j'),
        K::K => letter('k'),
        K::L => letter('l'),
        K::M => letter('m'),
        K::N => letter('n'),
        K::O => letter('o'),
        K::P => letter('p'),
        K::Q => letter('q'),
        K::R => letter('r'),
        K::S => letter('s'),
        K::T => letter('t'),
        K::U => letter('u'),
        K::V => letter('v'),
        K::W => letter('w'),
        K::X => letter('x'),
        K::Y => letter('y'),
        K::Z => letter('z'),
        K::Digit0 => digit('0'),
        K::Digit1 => digit('1'),
        K::Digit2 => digit('2'),
        K::Digit3 => digit('3'),
        K::Digit4 => digit('4'),
        K::Digit5 => digit('5'),
        K::Digit6 => digit('6'),
        K::Digit7 => digit('7'),
        K::Digit8 => digit('8'),
        K::Digit9 => digit('9'),
        K::F1 => code::function(1),
        K::F2 => code::function(2),
        K::F3 => code::function(3),
        K::F4 => code::function(4),
        K::F5 => code::function(5),
        K::F6 => code::function(6),
        K::F7 => code::function(7),
        K::F8 => code::function(8),
        K::F9 => code::function(9),
        K::F10 => code::function(10),
        K::F11 => code::function(11),
        K::F12 => code::function(12),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tap(keyboard: &mut Keyboard, key: Key) -> [Option<Op>; 2] {
        [keyboard.key(key, true), keyboard.key(key, false)]
    }

    #[test]
    fn a_key_goes_to_the_field_under_the_modifiers_held() {
        let mut keyboard = Keyboard::default();
        assert_eq!(keyboard.key(Key::Control, true), None);
        assert_eq!(keyboard.key(Key::Shift, true), None);
        let both = meta::CTRL | meta::SHIFT;
        assert_eq!(
            tap(&mut keyboard, Key::A),
            [true, false].map(|down| Some(Op::Key {
                code: 29,
                meta: both,
                down
            }))
        );
        assert_eq!(keyboard.key(Key::Control, false), None);
        assert_eq!(
            keyboard.key(Key::Home, true),
            Some(Op::Key {
                code: code::MOVE_HOME,
                meta: meta::SHIFT,
                down: true
            })
        );
        keyboard.clear();
        assert_eq!(
            keyboard.key(Key::F12, true),
            Some(Op::Key {
                code: 142,
                meta: 0,
                down: true
            })
        );
    }

    /// Android's own system shortcuts are global actions, performed at the
    /// press; the release that follows sends nothing, and the same key with
    /// other modifiers is a key.
    #[test]
    fn androids_system_shortcuts_are_global_actions() {
        let mut keyboard = Keyboard::default();
        assert_eq!(
            tap(&mut keyboard, Key::Escape),
            [Some(Op::Global(global::BACK)), None]
        );
        keyboard.key(Key::Meta, true);
        for (key, action) in [
            (Key::H, global::HOME),
            (Key::Enter, global::HOME),
            (Key::Tab, global::RECENTS),
            (Key::N, global::NOTIFICATIONS),
            (Key::Backspace, global::BACK),
        ] {
            assert_eq!(tap(&mut keyboard, key), [Some(Op::Global(action)), None]);
        }
        // Not a shortcut: the key, under Meta.
        assert!(matches!(
            keyboard.key(Key::A, true),
            Some(Op::Key {
                meta: meta::META,
                ..
            })
        ));
        keyboard.key(Key::Meta, false);
        keyboard.key(Key::Alt, true);
        assert_eq!(
            tap(&mut keyboard, Key::Tab),
            [Some(Op::Global(global::RECENTS)), None]
        );
        // With a modifier Escape is the field's.
        assert!(matches!(
            keyboard.key(Key::Escape, true),
            Some(Op::Key { code: 111, .. })
        ));
        // A global action's key released after the modifier is still
        // swallowed, once.
        keyboard.clear();
        keyboard.key(Key::Meta, true);
        assert_eq!(keyboard.key(Key::H, true), Some(Op::Global(global::HOME)));
        keyboard.key(Key::Meta, false);
        assert_eq!(keyboard.key(Key::H, false), None);
        assert!(matches!(
            keyboard.key(Key::H, false),
            Some(Op::Key { down: false, .. })
        ));
    }
}
