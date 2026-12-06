//! `SendInput`, in physical pixels of the virtual desktop. The pointer
//! moves for real; text goes as Unicode key events, whatever the layout.

use pb_mapper_computer_proto::{
    Action, Chord, Failure, FailureKind, KeyName, Modifiers, MouseButton, Point,
};
use std::time::Duration;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MOUSE_EVENT_FLAGS,
    MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, SendInput,
    VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

const WHEEL_DELTA: i32 = 120;
/// UTF-16 units per `SendInput` of text.
const TEXT_RUN: usize = 32;

fn pause(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

fn mouse(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                // The wheel's signed delta, as the field carries it.
                mouseData: data as u32,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn key(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn press(vk: u16, down: bool) -> INPUT {
    let mut flags = if down {
        KEYBD_EVENT_FLAGS(0)
    } else {
        KEYEVENTF_KEYUP
    };
    if extended(vk) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    key(vk, 0, flags)
}

/// The keys whose scan codes carry the E0 prefix.
fn extended(vk: u16) -> bool {
    matches!(vk, 0x21..=0x28 | 0x2d | 0x2e | 0x5b | 0x5c | 0x2c)
}

fn held(modifiers: Modifiers) -> Vec<u16> {
    let mut held = Vec::new();
    if modifiers.ctrl {
        held.push(0x11);
    }
    if modifiers.alt {
        held.push(0x12);
    }
    if modifiers.shift {
        held.push(0x10);
    }
    if modifiers.meta {
        held.push(0x5b);
    }
    held
}

/// One request's input. What it injected so far decides what a refusal
/// means: refused before anything went in, the input is the system's to
/// refuse (UIPI keeps a process from an elevated window, and another desktop
/// takes none), and the remote desktop's helper may do it instead; refused
/// after, part of it happened, and nothing is done again.
pub(super) struct Injector {
    injected: bool,
}

impl Injector {
    pub(super) fn new() -> Self {
        Self { injected: false }
    }

    fn send(&mut self, inputs: &[INPUT]) -> Result<(), Failure> {
        // SAFETY: initialised `INPUT`s and their size, as the call requires.
        let sent = unsafe { SendInput(inputs, size_of::<INPUT>() as i32) } as usize;
        if sent == inputs.len() {
            self.injected |= sent > 0;
            return Ok(());
        }
        if sent == 0 && !self.injected {
            return Err(Failure::new(
                FailureKind::PermissionDenied,
                "Windows refused the input: an elevated window or another desktop has it",
            ));
        }
        self.injected = true;
        Err(Failure::failed("SendInput took only part of the input"))
    }

    fn move_to(&mut self, at: Point) -> Result<(), Failure> {
        // SAFETY: plain metrics reads.
        let (left, top, width, height) = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN).max(2),
                GetSystemMetrics(SM_CYVIRTUALSCREEN).max(2),
            )
        };
        let normal = |value: f64, origin: i32, side: i32| {
            (((value - f64::from(origin)) * 65535.0) / f64::from(side - 1))
                .round()
                .clamp(0.0, 65535.0) as i32
        };
        self.send(&[mouse(
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
            normal(at.x, left, width),
            normal(at.y, top, height),
            0,
        )])
    }

    fn button(&mut self, button: MouseButton, down: bool) -> Result<(), Failure> {
        let flags = match (button, down) {
            (MouseButton::Left, true) => MOUSEEVENTF_LEFTDOWN,
            (MouseButton::Left, false) => MOUSEEVENTF_LEFTUP,
            (MouseButton::Right, true) => MOUSEEVENTF_RIGHTDOWN,
            (MouseButton::Right, false) => MOUSEEVENTF_RIGHTUP,
            (MouseButton::Middle, true) => MOUSEEVENTF_MIDDLEDOWN,
            (MouseButton::Middle, false) => MOUSEEVENTF_MIDDLEUP,
        };
        self.send(&[mouse(flags, 0, 0, 0)])
    }

    pub(super) fn perform(&mut self, actions: &[Action]) -> Result<u32, Failure> {
        let mut performed = 0;
        for action in actions {
            match action {
                Action::Move { at } => self.move_to(*at)?,
                Action::Click { at, button, count } => {
                    if let Some(at) = at {
                        self.move_to(*at)?;
                        pause(15);
                    }
                    for _ in 0..*count {
                        self.button(*button, true)?;
                        pause(8);
                        self.button(*button, false)?;
                        pause(8);
                    }
                }
                Action::Button { button, down } => self.button(*button, *down)?,
                Action::Drag { from, to, button } => self.drag(*from, *to, *button)?,
                Action::Scroll { at, dx, dy } => {
                    if let Some(at) = at {
                        self.move_to(*at)?;
                        pause(15);
                    }
                    // Windows counts up and right as positive.
                    if *dy != 0 {
                        self.send(&[mouse(MOUSEEVENTF_WHEEL, 0, 0, -dy * WHEEL_DELTA)])?;
                    }
                    if *dx != 0 {
                        self.send(&[mouse(MOUSEEVENTF_HWHEEL, 0, 0, dx * WHEEL_DELTA)])?;
                    }
                }
                Action::Type { text } => self.text(text)?,
                Action::Keys { chord } => {
                    let chord =
                        Chord::parse(chord, false).map_err(|e| Failure::invalid(e.to_string()))?;
                    self.chord(chord)?;
                }
                Action::Wait { ms } => pause(u64::from(*ms)),
            }
            performed += 1;
        }
        Ok(performed)
    }

    fn drag(&mut self, from: Point, to: Point, button: MouseButton) -> Result<(), Failure> {
        self.move_to(from)?;
        pause(30);
        self.button(button, true)?;
        pause(60);
        const STEPS: u32 = 16;
        let mut moved = Ok(());
        for step in 1..=STEPS {
            let t = f64::from(step) / f64::from(STEPS);
            moved = self.move_to(Point::new(
                from.x + (to.x - from.x) * t,
                from.y + (to.y - from.y) * t,
            ));
            if moved.is_err() {
                break;
            }
            pause(12);
        }
        pause(60);
        // The button goes up whatever happened: none is left held.
        let released = self.button(button, false);
        moved.and(released)
    }

    pub(super) fn chord(&mut self, chord: Chord) -> Result<(), Failure> {
        let held = held(chord.modifiers);
        let mut inputs: Vec<INPUT> = held.iter().map(|&vk| press(vk, true)).collect();
        if let Some(name) = chord.key {
            let vk = virtual_key(name);
            inputs.push(press(vk, true));
            inputs.push(press(vk, false));
        }
        inputs.extend(held.iter().rev().map(|&vk| press(vk, false)));
        let sent = self.send(&inputs);
        if sent.is_err() {
            // SendInput may have taken only the first events: let every
            // modifier go, so none is left held.
            let ups: Vec<INPUT> = held.iter().rev().map(|&vk| press(vk, false)).collect();
            // SAFETY: initialised `INPUT`s and their size.
            let _ = unsafe { SendInput(&ups, size_of::<INPUT>() as i32) };
        }
        sent
    }

    fn text(&mut self, text: &str) -> Result<(), Failure> {
        let mut run: Vec<INPUT> = Vec::with_capacity(TEXT_RUN * 2);
        for c in text.chars() {
            let named = match c {
                '\n' => Some(KeyName::Enter),
                '\t' => Some(KeyName::Tab),
                '\r' => continue,
                _ => None,
            };
            if let Some(name) = named {
                self.flush(&mut run)?;
                self.chord(Chord {
                    modifiers: Modifiers::default(),
                    key: Some(name),
                })?;
                continue;
            }
            let mut units = [0u16; 2];
            for &unit in c.encode_utf16(&mut units).iter() {
                run.push(key(0, unit, KEYEVENTF_UNICODE));
                run.push(key(0, unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
            }
            if run.len() >= TEXT_RUN * 2 {
                self.flush(&mut run)?;
            }
        }
        self.flush(&mut run)
    }

    fn flush(&mut self, run: &mut Vec<INPUT>) -> Result<(), Failure> {
        if run.is_empty() {
            return Ok(());
        }
        self.send(run)?;
        run.clear();
        pause(4);
        Ok(())
    }
}

pub(super) fn perform(actions: &[Action]) -> Result<u32, Failure> {
    Injector::new().perform(actions)
}

pub(super) fn chord(chord: Chord) -> Result<(), Failure> {
    Injector::new().chord(chord)
}

/// The US-layout virtual key of `name`.
fn virtual_key(name: KeyName) -> u16 {
    match name {
        KeyName::Char(c) => match c {
            'a'..='z' => 0x41 + (c as u16 - 'a' as u16),
            '0'..='9' => 0x30 + (c as u16 - '0' as u16),
            '-' => 0xbd,
            '=' => 0xbb,
            '[' => 0xdb,
            ']' => 0xdd,
            '\\' => 0xdc,
            ';' => 0xba,
            '\'' => 0xde,
            '`' => 0xc0,
            ',' => 0xbc,
            '.' => 0xbe,
            '/' => 0xbf,
            // `Chord::parse` admits no other character.
            _ => 0x20,
        },
        KeyName::Enter => 0x0d,
        KeyName::Tab => 0x09,
        KeyName::Space => 0x20,
        KeyName::Escape => 0x1b,
        KeyName::Backspace => 0x08,
        KeyName::Delete => 0x2e,
        KeyName::Insert => 0x2d,
        KeyName::Home => 0x24,
        KeyName::End => 0x23,
        KeyName::PageUp => 0x21,
        KeyName::PageDown => 0x22,
        KeyName::Left => 0x25,
        KeyName::Up => 0x26,
        KeyName::Right => 0x27,
        KeyName::Down => 0x28,
        KeyName::CapsLock => 0x14,
        KeyName::PrintScreen => 0x2c,
        KeyName::F(n) => 0x70 + u16::from(n.clamp(1, 24) - 1),
    }
}
