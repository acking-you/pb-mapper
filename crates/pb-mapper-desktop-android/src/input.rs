//! Injection on a phone: a controller's pointer is one finger, which the
//! app's accessibility service plays (`pb-mapper-android-bridge`'s `input`).
//!
//! - **The left button is the finger.** A press lands it where the pointer
//!   is, each move while it is held continues the stroke, and the release
//!   lifts it: a click is a tap, a held button a long press, and a drag
//!   keeps every point the controller drew. A pointer that moves with no
//!   button down touches nothing: a finger has no hover.
//! - **The right button is Back and the middle button Home**, as a mouse
//!   plugged into an Android device has them.
//! - **A scroll is a second kind of finger.** It lands at the pointer, away
//!   from the screen's edges, where a swipe would go back or open the
//!   shade; travels as far as the wheel or the trackpad says, against the
//!   scroll, as a finger drags the page; and lifts once the scrolling has
//!   stopped for [`SCROLL_IDLE`], by then still, so the page does not
//!   fling. A finger that reaches the box's far side rests, lifts and lands
//!   at the pointer again.
//! - **Keys and text** go to the focused field as a keyboard's would;
//!   Android's system shortcuts are global actions (`keys`).
//!
//! Nothing here waits for Android: every op is queued and the service's
//! input worker plays it. A stroke Android cancelled (someone touched the
//! screen) is found at the next op, and the finger counts as lifted. When
//! the controller loses the phone, what is still queued is dropped (`cut`):
//! nothing asked before plays after.

use super::keys::Keyboard;
use pb_mapper_android_bridge::{
    capture::Capture,
    input::{InputError, InputQueue, Op, Touch, TouchPhase},
    keycodes::global,
};
use pb_mapper_desktop_platform::{BackendError, FailureKind, Injector, Permission, Result};
use pb_mapper_desktop_proto::{Button, DoubleClickGuard, Key, input::SCROLL_UNITS_PER_NOTCH};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

/// A landing's piece: the finger is down at once.
const DOWN_MS: u32 = 1;
/// The longest one piece of a stroke plays for. A piece plays the time
/// since the one before it, so the finger keeps the controller's speed; a
/// controller that paused mid-stroke does not make the next piece crawl.
const MOVE_MAX_MS: u32 = 24;
/// How long the scroll finger rests before it lifts mid-scroll, to land
/// again: longer than the 40 ms after which Android's velocity tracker
/// takes a pointer as stopped, so the lift flings nothing.
const LIFT_REST_MS: u32 = 60;
/// The scroll finger lifts once no scroll came for this long: by then it
/// has rested longer than [`LIFT_REST_MS`].
pub(super) const SCROLL_IDLE: Duration = Duration::from_millis(120);
const _: () = assert!(
    SCROLL_IDLE.as_millis() > LIFT_REST_MS as u128,
    "a scroll that stopped has rested as long as a lift mid-scroll does"
);
/// How far one wheel notch drags the page, in density-independent pixels:
/// what Android scrolls for a notch of a mouse wheel.
const NOTCH_DP: f64 = 64.0;
/// A notch of continuous travel (a trackpad, a fling) is 100 logical pixels
/// on the viewer, and as many here.
const CONTINUOUS_NOTCH_DP: f64 = 100.0;
/// The share of the screen kept clear at each edge for the scroll finger.
const EDGE: f64 = 0.1;
/// Android's own, where the service has not said: its double-tap timeout
/// and slop at a density of 1.
const DOUBLE_TAP_MS: u32 = 300;
const DOUBLE_TAP_SLOP_DP: f64 = 100.0;

/// The scroll finger, down.
struct Scrolling {
    /// Where it is now.
    at: [f64; 2],
}

pub struct AndroidInput {
    queue: Arc<InputQueue>,
    /// The display's size and density.
    capture: Arc<Capture>,
    /// The pointer, in the display's pixels.
    pointer: [f64; 2],
    /// The finger the left button holds.
    pressed: bool,
    scrolling: Option<Scrolling>,
    /// When the last piece of a stroke was queued.
    piece: Option<Instant>,
    keyboard: Keyboard,
}

impl AndroidInput {
    pub(super) fn new(queue: Arc<InputQueue>, capture: Arc<Capture>) -> Self {
        Self {
            queue,
            capture,
            pointer: [0.0; 2],
            pressed: false,
            scrolling: None,
            piece: None,
            keyboard: Keyboard::default(),
        }
    }

    /// The display's width, height and pixels per density-independent
    /// pixel.
    fn screen(&self) -> (f64, f64, f64) {
        let display = self.capture.display().unwrap_or_default();
        let density = match display.density_dpi {
            0 => 1.0,
            dpi => f64::from(dpi) / 160.0,
        };
        (
            f64::from(display.width.max(1)),
            f64::from(display.height.max(1)),
            density,
        )
    }

    fn push(&self, op: Op) -> Result<()> {
        self.queue.push(op).map_err(|failure| match failure {
            InputError::Off => BackendError::permission_missing(
                Permission::Input,
                "the pb-mapper accessibility service is off: the phone can be watched, not controlled",
            )
            .into(),
            InputError::Stalled => pb_mapper_desktop_platform::error(failure),
        })
    }

    /// One piece of a stroke, on whole pixels: Android continues a stroke
    /// only from the exact point the last piece ended at, and whole numbers
    /// come back out of its path arithmetic as they went in.
    fn touch(
        &mut self,
        phase: TouchPhase,
        at: [f64; 2],
        duration_ms: u32,
        now: Instant,
    ) -> Result<()> {
        self.piece = Some(now);
        self.push(Op::Touch(Touch::new(phase, whole(at), duration_ms)))
    }

    /// How long the piece queued at `now` plays: the time since the piece
    /// before it, within bounds.
    fn since_piece(&self, now: Instant) -> u32 {
        let elapsed = self
            .piece
            .map_or(Duration::ZERO, |piece| now.saturating_duration_since(piece));
        u32::try_from(elapsed.as_millis())
            .unwrap_or(MOVE_MAX_MS)
            .clamp(1, MOVE_MAX_MS)
    }

    /// Whether Android lifted the finger behind this injector's back; then
    /// neither finger is down.
    fn interrupted(&mut self) -> bool {
        let interrupted = self.queue.take_interrupted();
        if interrupted {
            self.pressed = false;
            self.scrolling = None;
        }
        interrupted
    }

    /// The scroll finger lifts now, after a rest, if it is still down.
    fn lift_scroll(&mut self, now: Instant) -> Result<()> {
        let Some(scrolling) = self.scrolling.take() else {
            return Ok(());
        };
        // No lift waiting any more: it was handed over, and the finger is up.
        if !self.queue.cancel_deferred() {
            return Ok(());
        }
        self.touch(TouchPhase::Up, scrolling.at, LIFT_REST_MS, now)
    }

    pub(super) fn pointer_at(&mut self, x: i32, y: i32, now: Instant) -> Result<()> {
        let (width, height, _) = self.screen();
        self.pointer = [
            f64::from(x).clamp(0.0, width - 1.0),
            f64::from(y).clamp(0.0, height - 1.0),
        ];
        if self.interrupted() || !self.pressed {
            return Ok(());
        }
        let duration = self.since_piece(now);
        self.touch(TouchPhase::Move, self.pointer, duration, now)
    }

    pub(super) fn button_at(&mut self, button: Button, down: bool, now: Instant) -> Result<()> {
        self.interrupted();
        match (button, down) {
            (Button::Left, true) => {
                self.lift_scroll(now)?;
                self.touch(TouchPhase::Down, self.pointer, DOWN_MS, now)?;
                self.pressed = true;
                Ok(())
            }
            (Button::Left, false) => {
                if !std::mem::take(&mut self.pressed) {
                    return Ok(());
                }
                let duration = self.since_piece(now);
                self.touch(TouchPhase::Up, self.pointer, duration, now)
            }
            (Button::Right, true) => self.push(Op::Global(global::BACK)),
            (Button::Middle, true) => self.push(Op::Global(global::HOME)),
            (Button::Right | Button::Middle, false) => Ok(()),
        }
    }

    /// Scroll by `(horizontal, vertical)` units of 1/120 of a notch.
    pub(super) fn scroll_at(
        &mut self,
        horizontal: i32,
        vertical: i32,
        continuous: bool,
        now: Instant,
    ) -> Result<()> {
        self.interrupted();
        // The finger is the left button's: it cannot scroll as well.
        if self.pressed || (horizontal == 0 && vertical == 0) {
            return Ok(());
        }
        let (width, height, density) = self.screen();
        let notch = if continuous {
            CONTINUOUS_NOTCH_DP
        } else {
            NOTCH_DP
        } * density;
        let per_unit = notch / f64::from(SCROLL_UNITS_PER_NOTCH);
        // The finger drags the page: against the scroll.
        let mut left = [
            -f64::from(horizontal) * per_unit,
            -f64::from(vertical) * per_unit,
        ];
        let low = [width * EDGE, height * EDGE];
        let high = [width * (1.0 - EDGE), height * (1.0 - EDGE)];
        // A finger whose lift was already handed over is up.
        if self.scrolling.is_some() && !self.queue.cancel_deferred() {
            self.scrolling = None;
        }
        // A screen's worth of travel is a rest, a lift and a new landing:
        // at most a few, whatever the scroll asks.
        for _ in 0..8 {
            let mut at = match self.scrolling.take() {
                Some(scrolling) => scrolling.at,
                None => {
                    let anchor = landing(self.pointer, left, low, high);
                    self.touch(TouchPhase::Down, anchor, DOWN_MS, now)?;
                    anchor
                }
            };
            // As far as the box lets it go, the same share of both axes.
            let share = (0..2)
                .map(|axis| {
                    let room = if left[axis] > 0.0 {
                        high[axis] - at[axis]
                    } else {
                        at[axis] - low[axis]
                    };
                    match left[axis].abs() {
                        travel if travel <= room.max(0.0) => 1.0,
                        travel => room.max(0.0) / travel,
                    }
                })
                .fold(1.0_f64, f64::min);
            for axis in 0..2 {
                at[axis] += left[axis] * share;
                left[axis] *= 1.0 - share;
            }
            let duration = self.since_piece(now);
            self.touch(TouchPhase::Move, at, duration, now)?;
            if left[0].abs() < 1.0 && left[1].abs() < 1.0 {
                self.queue.defer(
                    now + SCROLL_IDLE,
                    Op::Touch(Touch::new(TouchPhase::Up, whole(at), DOWN_MS)),
                );
                self.scrolling = Some(Scrolling { at });
                return Ok(());
            }
            // The far side of the box: rest, lift, and land again.
            self.touch(TouchPhase::Up, at, LIFT_REST_MS, now)?;
        }
        Ok(())
    }
}

/// `at` on whole pixels, as a piece of a stroke carries it.
fn whole(at: [f64; 2]) -> [f32; 2] {
    [at[0].round() as f32, at[1].round() as f32]
}

/// Where the scroll finger lands to travel `travel`: at the pointer, inside
/// the box `low..high`, and on each axis far enough from the side it
/// travels toward to go as far as it is asked, up to the whole box. A
/// pointer at the top of the screen still scrolls the page down, and a long
/// scroll crosses the box in each stroke.
fn landing(pointer: [f64; 2], travel: [f64; 2], low: [f64; 2], high: [f64; 2]) -> [f64; 2] {
    let mut at = [0.0; 2];
    for axis in 0..2 {
        let room = travel[axis].abs().min(high[axis] - low[axis]);
        let (from, to) = if travel[axis] > 0.0 {
            (low[axis], (high[axis] - room).max(low[axis]))
        } else {
            ((low[axis] + room).min(high[axis]), high[axis])
        };
        at[axis] = pointer[axis].clamp(from, to);
    }
    at
}

impl Injector for AndroidInput {
    const LOCK: bool = true;
    const HIRES_WHEEL: bool = true;

    /// Locking the screen is a global action of Android 9 and later; the
    /// host needs the accessibility service for it, as for every input.
    fn can_lock(&self) -> bool {
        self.queue.info().is_some_and(|info| info.sdk >= 28)
    }
    fn pointer(&mut self, x: i32, y: i32) -> Result<()> {
        self.pointer_at(x, y, Instant::now())
    }
    fn button(&mut self, button: Button, down: bool) -> Result<()> {
        self.button_at(button, down, Instant::now())
    }
    fn wheel(&mut self, horizontal: i32, vertical: i32) -> Result<()> {
        self.scroll_at(
            horizontal.saturating_mul(SCROLL_UNITS_PER_NOTCH),
            vertical.saturating_mul(SCROLL_UNITS_PER_NOTCH),
            false,
            Instant::now(),
        )
    }
    fn scroll(&mut self, horizontal: i32, vertical: i32, continuous: bool) -> Result<()> {
        self.scroll_at(horizontal, vertical, continuous, Instant::now())
    }
    fn forget_scroll(&mut self) {
        // The next controller's scroll is a finger of its own.
        let _ = self.lift_scroll(Instant::now());
    }
    /// What waits for the service is dropped, and what it already took is
    /// no longer wanted: a tap, a key or text queued while the service
    /// waited on the screen or on a touch must not play after the owner
    /// took control back. A finger may be down on the phone whatever was
    /// queued last (its lift may be among what was just dropped), so one is
    /// always lifted where it is, as the first thing played after the cut;
    /// with none down the service makes nothing of that lift.
    fn cut(&mut self) {
        self.pressed = false;
        self.scrolling = None;
        self.piece = None;
        self.queue.cut();
        let _ = self.queue.push(Op::Touch(Touch::cancel()));
    }
    fn key(&mut self, key: Key, down: bool) -> Result<()> {
        match self.keyboard.key(key, down) {
            Some(op) => self.push(op),
            None => Ok(()),
        }
    }
    fn text(&mut self, text: &str) -> Result<()> {
        if text.is_empty() {
            return Ok(());
        }
        self.push(Op::Text(text.to_string()))
    }
    fn lock(&mut self) -> Result<()> {
        if !self.can_lock() {
            return Err(BackendError::new(FailureKind::Unsupported, "lock the screen").into());
        }
        self.push(Op::Global(global::LOCK_SCREEN))
    }
    /// Android's own double-tap time and slop, which a tap and the press
    /// of a drag right after it must not fall inside.
    fn double_click(&mut self) -> Option<DoubleClickGuard> {
        let info = self.queue.info()?;
        let (_, _, density) = self.screen();
        let slop = match info.double_tap_slop {
            0 => (DOUBLE_TAP_SLOP_DP * density) as u32,
            slop => slop,
        };
        Some(DoubleClickGuard {
            time_ms: match info.double_tap_ms {
                0 => DOUBLE_TAP_MS,
                time => time,
            },
            half_box: (slop, slop),
        })
    }
}

impl Drop for AndroidInput {
    /// A session that ends lifts its fingers: `PlatformBackend` released
    /// the left button already, and the scroll finger is this injector's
    /// own.
    fn drop(&mut self) {
        let _ = self.lift_scroll(Instant::now());
        self.keyboard.clear();
    }
}
