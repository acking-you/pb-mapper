//! Core Graphics events at the HID tap, in global points: the pointer
//! moves for real, as a person's would. Named keys use their ANSI key codes;
//! text goes as Unicode string events, whatever the layout.

use objc2_core_foundation::{CFRetained, CGPoint};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation,
    CGEventType, CGMouseButton, CGScrollEventUnit,
};
use pb_mapper_computer_proto::{Action, Chord, Failure, KeyName, Modifiers, MouseButton, Point};
use std::time::Duration;

/// `kVK_Space`, which text is posted on: a key code no key uses reached no
/// app, and the A key under a latched Fn moved the focus to the Dock (the
/// desktop host's measurement, macOS 27, with and without an input method).
const UNICODE_KEY: u16 = 0x31;
/// `kCGEventFlagMaskSecondaryFn | NumericPad | Help`, which Core Graphics
/// puts on navigation and function keys: kept on a key-down, dropped on its
/// key-up, so that Fn never latches.
const KEY_OWNED: u64 = 0x80_0000 | 0x20_0000 | 0x40_0000;
const SHIFT: u64 = 0x0002_0000;
const CONTROL: u64 = 0x0004_0000;
const OPTION: u64 = 0x0008_0000;
const COMMAND: u64 = 0x0010_0000;

pub(super) struct MacInput {
    source: CFRetained<CGEventSource>,
}

fn pause(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

impl MacInput {
    pub fn new() -> Result<Self, Failure> {
        let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState)
            .ok_or_else(|| Failure::failed("no Core Graphics event source"))?;
        Ok(Self { source })
    }

    pub fn perform(&mut self, actions: &[Action]) -> Result<u32, Failure> {
        let mut performed = 0;
        for action in actions {
            match action {
                Action::Move { at } => self.moved(*at)?,
                Action::Click { at, button, count } => {
                    let at = match at {
                        Some(at) => {
                            self.moved(*at)?;
                            pause(15);
                            *at
                        }
                        None => self.location(),
                    };
                    for click in 1..=i64::from(*count) {
                        self.button(*button, true, at, click)?;
                        pause(8);
                        self.button(*button, false, at, click)?;
                        pause(8);
                    }
                }
                Action::Button { button, down } => {
                    let at = self.location();
                    self.button(*button, *down, at, 1)?;
                }
                Action::Drag { from, to, button } => self.drag(*from, *to, *button)?,
                Action::Scroll { at, dx, dy } => {
                    if let Some(at) = at {
                        self.moved(*at)?;
                        pause(15);
                    }
                    self.scroll(*dx, *dy)?;
                }
                Action::Type { text } => self.text(text)?,
                Action::Keys { chord } => {
                    let chord =
                        Chord::parse(chord, true).map_err(|e| Failure::invalid(e.to_string()))?;
                    self.chord(chord)?;
                }
                Action::Wait { ms } => pause(u64::from(*ms)),
            }
            performed += 1;
        }
        Ok(performed)
    }

    fn post(&self, event: Option<CFRetained<CGEvent>>) -> Result<(), Failure> {
        let event = event.ok_or_else(|| Failure::failed("Core Graphics made no event"))?;
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&event));
        Ok(())
    }

    fn location(&self) -> Point {
        let here = CGEvent::new(None);
        let point = CGEvent::location(here.as_deref());
        Point::new(point.x, point.y)
    }

    fn mouse(
        &self,
        kind: CGEventType,
        at: Point,
        button: CGMouseButton,
    ) -> Option<CFRetained<CGEvent>> {
        CGEvent::new_mouse_event(Some(&self.source), kind, CGPoint::new(at.x, at.y), button)
    }

    fn moved(&self, at: Point) -> Result<(), Failure> {
        self.post(self.mouse(CGEventType::MouseMoved, at, CGMouseButton::Left))
    }

    fn button(
        &self,
        button: MouseButton,
        down: bool,
        at: Point,
        clicks: i64,
    ) -> Result<(), Failure> {
        let (pressed, released, _, number) = kinds(button);
        let event = self.mouse(if down { pressed } else { released }, at, number);
        if let Some(event) = &event {
            CGEvent::set_integer_value_field(
                Some(event),
                CGEventField::MouseEventClickState,
                clicks,
            );
        }
        self.post(event)
    }

    fn drag(&self, from: Point, to: Point, button: MouseButton) -> Result<(), Failure> {
        let (_, _, dragged, number) = kinds(button);
        self.moved(from)?;
        pause(30);
        self.button(button, true, from, 1)?;
        pause(60);
        const STEPS: u32 = 16;
        let mut at = from;
        let mut moved = Ok(());
        for step in 1..=STEPS {
            let t = f64::from(step) / f64::from(STEPS);
            let next = Point::new(from.x + (to.x - from.x) * t, from.y + (to.y - from.y) * t);
            moved = self.post(self.mouse(dragged, next, number));
            if moved.is_err() {
                break;
            }
            at = next;
            pause(12);
        }
        pause(60);
        // The button goes up whatever happened: none is left held.
        let released = self.button(button, false, at, 1);
        moved.and(released)
    }

    fn scroll(&self, dx: i32, dy: i32) -> Result<(), Failure> {
        // Core Graphics counts up and left as positive.
        let event = CGEvent::new_scroll_wheel_event2(
            Some(&self.source),
            CGScrollEventUnit::Line,
            2,
            -dy,
            -dx,
            0,
        );
        self.post(event)
    }

    fn key(&self, code: u16, down: bool, flags: u64) -> Result<(), Failure> {
        let event = CGEvent::new_keyboard_event(Some(&self.source), code, down);
        if let Some(event) = &event {
            let own = if down {
                CGEvent::flags(Some(event)).0 & KEY_OWNED
            } else {
                0
            };
            CGEvent::set_flags(Some(event), CGEventFlags(flags | own));
        }
        self.post(event)
    }

    /// Modifiers down, the key down and up, modifiers up. The key is known
    /// before anything goes down, and every modifier that went down comes
    /// up whatever fails, so none is left held.
    fn chord(&self, chord: Chord) -> Result<(), Failure> {
        let code = match chord.key {
            Some(key) => Some(
                key_code(key)
                    .ok_or_else(|| Failure::unsupported(format!("a Mac has no {key:?} key")))?,
            ),
            None => None,
        };
        let held = held(chord.modifiers);
        let mut flags = 0;
        let mut down = 0;
        let mut pressed = Ok(());
        for &(modifier, flag) in &held {
            pressed = self.key(modifier, true, flags | flag);
            if pressed.is_err() {
                break;
            }
            flags |= flag;
            down += 1;
        }
        if pressed.is_ok()
            && let Some(code) = code
        {
            pressed = self.key(code, true, flags);
            pause(8);
            // Up even when the down failed: a half-posted key must not stick.
            pressed = pressed.and(self.key(code, false, flags));
        }
        let mut released = Ok(());
        for &(modifier, flag) in held.iter().take(down).rev() {
            flags &= !flag;
            released = released.and(self.key(modifier, false, flags));
        }
        pressed.and(released)
    }

    /// Text one character an event, on the Space key and without modifiers
    /// or Fn: an app that reads one character a key (Calculator) gets them
    /// all, an input method lets them through, and no shortcut fires.
    fn text(&self, text: &str) -> Result<(), Failure> {
        for c in text.chars() {
            let named = match c {
                '\n' => Some(KeyName::Enter),
                '\t' => Some(KeyName::Tab),
                '\r' => continue,
                _ => None,
            };
            if let Some(key) = named {
                self.chord(Chord {
                    modifiers: Modifiers::default(),
                    key: Some(key),
                })?;
                pause(4);
                continue;
            }
            let mut units = [0u16; 2];
            let units = c.encode_utf16(&mut units);
            for down in [true, false] {
                let event = CGEvent::new_keyboard_event(Some(&self.source), UNICODE_KEY, down);
                if let Some(event) = &event {
                    CGEvent::set_flags(Some(event), CGEventFlags(0));
                    // SAFETY: `units` holds that many UTF-16 units.
                    unsafe {
                        CGEvent::keyboard_set_unicode_string(
                            Some(event),
                            units.len() as _,
                            units.as_ptr(),
                        );
                    }
                }
                self.post(event)?;
            }
            pause(2);
        }
        Ok(())
    }
}

fn kinds(button: MouseButton) -> (CGEventType, CGEventType, CGEventType, CGMouseButton) {
    match button {
        MouseButton::Left => (
            CGEventType::LeftMouseDown,
            CGEventType::LeftMouseUp,
            CGEventType::LeftMouseDragged,
            CGMouseButton::Left,
        ),
        MouseButton::Right => (
            CGEventType::RightMouseDown,
            CGEventType::RightMouseUp,
            CGEventType::RightMouseDragged,
            CGMouseButton::Right,
        ),
        MouseButton::Middle => (
            CGEventType::OtherMouseDown,
            CGEventType::OtherMouseUp,
            CGEventType::OtherMouseDragged,
            CGMouseButton::Center,
        ),
    }
}

/// The modifier keys of `modifiers`, in the order they go down.
fn held(modifiers: Modifiers) -> Vec<(u16, u64)> {
    let mut held = Vec::new();
    if modifiers.meta {
        held.push((0x37, COMMAND));
    }
    if modifiers.ctrl {
        held.push((0x3b, CONTROL));
    }
    if modifiers.alt {
        held.push((0x3a, OPTION));
    }
    if modifiers.shift {
        held.push((0x38, SHIFT));
    }
    held
}

/// The ANSI virtual key code of `key` (`kVK_*`).
fn key_code(key: KeyName) -> Option<u16> {
    Some(match key {
        KeyName::Char(c) => match c {
            'a' => 0x00,
            's' => 0x01,
            'd' => 0x02,
            'f' => 0x03,
            'h' => 0x04,
            'g' => 0x05,
            'z' => 0x06,
            'x' => 0x07,
            'c' => 0x08,
            'v' => 0x09,
            'b' => 0x0b,
            'q' => 0x0c,
            'w' => 0x0d,
            'e' => 0x0e,
            'r' => 0x0f,
            'y' => 0x10,
            't' => 0x11,
            '1' => 0x12,
            '2' => 0x13,
            '3' => 0x14,
            '4' => 0x15,
            '6' => 0x16,
            '5' => 0x17,
            '=' => 0x18,
            '9' => 0x19,
            '7' => 0x1a,
            '-' => 0x1b,
            '8' => 0x1c,
            '0' => 0x1d,
            ']' => 0x1e,
            'o' => 0x1f,
            'u' => 0x20,
            '[' => 0x21,
            'i' => 0x22,
            'p' => 0x23,
            'l' => 0x25,
            'j' => 0x26,
            '\'' => 0x27,
            'k' => 0x28,
            ';' => 0x29,
            '\\' => 0x2a,
            ',' => 0x2b,
            '/' => 0x2c,
            'n' => 0x2d,
            'm' => 0x2e,
            '.' => 0x2f,
            '`' => 0x32,
            _ => return None,
        },
        KeyName::Enter => 0x24,
        KeyName::Tab => 0x30,
        KeyName::Space => 0x31,
        KeyName::Backspace => 0x33,
        KeyName::Escape => 0x35,
        KeyName::CapsLock => 0x39,
        KeyName::Delete => 0x75,
        KeyName::Insert => 0x72,
        KeyName::Home => 0x73,
        KeyName::End => 0x77,
        KeyName::PageUp => 0x74,
        KeyName::PageDown => 0x79,
        KeyName::Left => 0x7b,
        KeyName::Right => 0x7c,
        KeyName::Down => 0x7d,
        KeyName::Up => 0x7e,
        KeyName::F(n) => match n {
            1 => 0x7a,
            2 => 0x78,
            3 => 0x63,
            4 => 0x76,
            5 => 0x60,
            6 => 0x61,
            7 => 0x62,
            8 => 0x64,
            9 => 0x65,
            10 => 0x6d,
            11 => 0x67,
            12 => 0x6f,
            13 => 0x69,
            14 => 0x6b,
            15 => 0x71,
            16 => 0x6a,
            17 => 0x40,
            18 => 0x4f,
            19 => 0x50,
            20 => 0x5a,
            _ => return None,
        },
        KeyName::PrintScreen => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_parsed_key_but_print_screen_has_a_code() {
        for c in "abcdefghijklmnopqrstuvwxyz0123456789-=[]\\;',./`".chars() {
            assert!(key_code(KeyName::Char(c)).is_some(), "{c}");
        }
        assert_eq!(key_code(KeyName::Enter), Some(0x24));
        assert_eq!(key_code(KeyName::F(12)), Some(0x6f));
        assert_eq!(key_code(KeyName::F(21)), None);
    }
}
