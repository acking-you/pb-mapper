//! A controlling viewer's input, as the accessibility service plays it: a
//! finger's strokes, global actions, keys and text, in order, never
//! answered. The injector that plans them must not wait for Android, so it
//! only queues; the service's input worker pulls each one and does it.
//!
//! A finger is one stroke Android continues piece by piece
//! (`StrokeDescription.continueStroke`): [`TouchPhase::Down`] starts it,
//! each [`TouchPhase::Move`] continues it from where the last piece ended,
//! and [`TouchPhase::Up`] ends it. Moves that queue up behind a busy service
//! merge into one piece, so a slow service plays fewer, longer pieces
//! instead of falling further behind.
//!
//! One op may be deferred: it is handed over at its time unless it is
//! cancelled or replaced first. The scroll finger's lift is one, so a scroll
//! that stops lifts the finger without a timer thread.

use parking_lot::{Condvar, Mutex};
use serde::Deserialize;
use std::collections::VecDeque;
use std::fmt;
use std::time::{Duration, Instant};

/// The most points one piece of a stroke carries.
pub const MAX_POINTS: usize = 16;
/// Ops waiting for the service before the queue is emptied and the finger
/// lifted: the service is not keeping up at all.
const MAX_QUEUED: usize = 64;
/// The longest a piece made of merged moves plays for: merged moves keep
/// their path and give up their timing, so a service that fell behind
/// catches up.
pub const MERGED_MOVE_MS: u32 = 32;

/// The points of one piece of a stroke, in the display's physical pixels.
#[derive(Clone, Copy, PartialEq)]
pub struct Points {
    len: u8,
    xy: [[f32; 2]; MAX_POINTS],
}

impl Points {
    pub fn one(point: [f32; 2]) -> Self {
        let mut xy = [[0.0; 2]; MAX_POINTS];
        xy[0] = point;
        Self { len: 1, xy }
    }

    /// Add `point`; false when the piece is full.
    pub fn push(&mut self, point: [f32; 2]) -> bool {
        let Some(slot) = self.xy.get_mut(usize::from(self.len)) else {
            return false;
        };
        *slot = point;
        self.len += 1;
        true
    }

    pub fn as_slice(&self) -> &[[f32; 2]] {
        self.xy.get(..usize::from(self.len)).unwrap_or_default()
    }

    /// Where the piece ends.
    pub fn last(&self) -> [f32; 2] {
        self.as_slice().last().copied().unwrap_or_default()
    }

    fn room(&self) -> usize {
        MAX_POINTS - usize::from(self.len)
    }
}

impl fmt::Debug for Points {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.as_slice()).finish()
    }
}

/// What a piece does to the finger. The numbers cross to the service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum TouchPhase {
    /// The finger lands on the first point and follows the rest.
    Down = 0,
    /// The finger, already down, follows the points.
    Move = 1,
    /// The finger follows the points and lifts at the last.
    Up = 2,
    /// The finger lifts where it is; nothing when none is down.
    Cancel = 3,
}

/// One piece of the finger's stroke, played over `duration_ms`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Touch {
    pub phase: TouchPhase,
    pub points: Points,
    pub duration_ms: u32,
}

impl Touch {
    pub fn new(phase: TouchPhase, point: [f32; 2], duration_ms: u32) -> Self {
        Self {
            phase,
            points: Points::one(point),
            duration_ms,
        }
    }

    /// The finger lifts where it is.
    pub fn cancel() -> Self {
        Self::new(TouchPhase::Cancel, [0.0; 2], 1)
    }
}

/// One thing the service does for a controller.
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    Touch(Touch),
    /// `performGlobalAction` with a [`crate::keycodes::global`] value.
    Global(i32),
    /// A key to the focused field: a [`crate::keycodes::key`] code under a
    /// [`crate::keycodes::meta`] state, pressed or released.
    Key {
        code: i32,
        meta: i32,
        down: bool,
    },
    /// Text into the focused field.
    Text(String),
}

/// What a service's `next` gets.
#[derive(Clone, Debug, PartialEq)]
pub enum Pulled {
    Op(Op),
    /// Nothing came within the wait.
    Idle,
    /// The session is not the attached one: its worker stops.
    Detached,
}

/// Why an op was not queued.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputError {
    /// No accessibility service is attached.
    Off,
    /// The service is not taking its input: the queue was emptied and the
    /// finger lifted.
    Stalled,
}

impl fmt::Display for InputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Off => "the accessibility service is off",
            Self::Stalled => "the accessibility service is not taking input",
        })
    }
}
impl std::error::Error for InputError {}

/// What the service says of the phone when it attaches, which the planning
/// needs: Android's own gesture timings, in its `ViewConfiguration`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct InputInfo {
    /// `Build.VERSION.SDK_INT`.
    pub sdk: u32,
    /// A second tap within this long of the first is a double tap.
    pub double_tap_ms: u32,
    /// And within this many pixels of it.
    pub double_tap_slop: u32,
}

#[derive(Default)]
struct State {
    session: Option<u64>,
    sessions: u64,
    info: InputInfo,
    queue: VecDeque<Op>,
    deferred: Option<(Instant, Op)>,
    /// The finger was lifted behind the planner's back: Android cancelled
    /// the stroke, or the service or the queue went.
    interrupted: bool,
    /// How many times the injector cut what waited. An op the service took
    /// under an earlier count is no longer wanted.
    cuts: u64,
}

impl State {
    /// Nothing is left to play, and no finger is down any more.
    fn reset(&mut self) {
        self.queue.clear();
        self.deferred = None;
        self.interrupted = true;
    }
}

/// The queue between an injector and the accessibility service's input
/// worker.
#[derive(Default)]
pub struct InputQueue {
    state: Mutex<State>,
    changed: Condvar,
}

impl InputQueue {
    /// Whether a service is attached now.
    pub fn attached(&self) -> bool {
        self.state.lock().session.is_some()
    }

    /// What the attached service said of the phone; none while none is.
    pub fn info(&self) -> Option<InputInfo> {
        let state = self.state.lock();
        state.session.map(|_| state.info)
    }

    /// A service connected: its session, which replaces any other. Nothing
    /// queued for the other reaches it, and no finger of the other's is
    /// down.
    pub fn attach(&self, info: InputInfo) -> u64 {
        let mut state = self.state.lock();
        state.sessions = state.sessions.wrapping_add(1).max(1);
        let session = state.sessions;
        state.session = Some(session);
        state.info = info;
        state.reset();
        drop(state);
        self.changed.notify_all();
        session
    }

    /// The service of `session` went away. Nothing when another replaced
    /// it already.
    pub fn detach(&self, session: u64) {
        let mut state = self.state.lock();
        if state.session != Some(session) {
            return;
        }
        state.session = None;
        state.reset();
        drop(state);
        self.changed.notify_all();
    }

    /// Queue `op` for the service. A move joins a move still waiting.
    pub fn push(&self, op: Op) -> Result<(), InputError> {
        let mut state = self.state.lock();
        if state.session.is_none() {
            return Err(InputError::Off);
        }
        if let Op::Touch(moved) = &op
            && moved.phase == TouchPhase::Move
            && let Some(Op::Touch(waiting)) = state.queue.back_mut()
            && waiting.phase == TouchPhase::Move
            && waiting.points.room() >= moved.points.as_slice().len()
        {
            for point in moved.points.as_slice() {
                waiting.points.push(*point);
            }
            waiting.duration_ms = waiting
                .duration_ms
                .saturating_add(moved.duration_ms)
                .min(MERGED_MOVE_MS.max(waiting.duration_ms));
            return Ok(());
        }
        if state.queue.len() >= MAX_QUEUED {
            state.reset();
            state.queue.push_back(Op::Touch(Touch::cancel()));
            drop(state);
            self.changed.notify_all();
            return Err(InputError::Stalled);
        }
        state.queue.push_back(op);
        drop(state);
        self.changed.notify_all();
        Ok(())
    }

    /// The controller lost the phone: its control was withdrawn, or its
    /// session ended. What waits is dropped and never played, and what the
    /// service already took but has not played yet (it may be waiting for
    /// the screen to light, or for a touch to finish) is no longer wanted
    /// ([`Self::wanted`]). What is queued from now on plays as usual: the
    /// lifts and key releases that follow a cut among it.
    pub fn cut(&self) {
        let mut state = self.state.lock();
        state.queue.clear();
        state.deferred = None;
        state.cuts = state.cuts.wrapping_add(1);
    }

    /// Whether an op `session` took under cut count `cut` is still wanted:
    /// nothing was cut since.
    pub fn wanted(&self, session: u64, cut: u64) -> bool {
        let state = self.state.lock();
        state.session == Some(session) && state.cuts == cut
    }

    /// Hand `op` over at `at`, after whatever is queued by then, unless it
    /// is cancelled or replaced first. One op is deferred at a time.
    pub fn defer(&self, at: Instant, op: Op) {
        let mut state = self.state.lock();
        if state.session.is_none() {
            return;
        }
        state.deferred = Some((at, op));
        drop(state);
        self.changed.notify_all();
    }

    /// Drop the deferred op; whether there was one.
    pub fn cancel_deferred(&self) -> bool {
        self.state.lock().deferred.take().is_some()
    }

    /// Whether the finger was lifted behind the planner's back since this
    /// was last asked.
    pub fn take_interrupted(&self) -> bool {
        std::mem::take(&mut self.state.lock().interrupted)
    }

    /// The service's: Android cancelled the stroke `session` held (someone
    /// touched the screen).
    pub fn interrupted(&self, session: u64) {
        let mut state = self.state.lock();
        if state.session == Some(session) {
            state.deferred = None;
            state.interrupted = true;
        }
    }

    /// The next op for `session`, waiting up to `wait` for one.
    pub fn next(&self, session: u64, wait: Duration) -> Pulled {
        self.next_cut(session, wait).0
    }

    /// [`Self::next`], with the cut count the op was taken under, which
    /// [`Self::wanted`] is asked with before the op is played.
    pub fn next_cut(&self, session: u64, wait: Duration) -> (Pulled, u64) {
        let deadline = Instant::now() + wait;
        let mut state = self.state.lock();
        loop {
            if state.session != Some(session) {
                return (Pulled::Detached, state.cuts);
            }
            if let Some(op) = state.queue.pop_front() {
                return (Pulled::Op(op), state.cuts);
            }
            let now = Instant::now();
            let due = state.deferred.as_ref().map(|(at, _)| *at);
            if due.is_some_and(|at| at <= now)
                && let Some((_, op)) = state.deferred.take()
            {
                return (Pulled::Op(op), state.cuts);
            }
            if now >= deadline {
                return (Pulled::Idle, state.cuts);
            }
            let until = due.map_or(deadline, |at| at.min(deadline));
            self.changed.wait_until(&mut state, until);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn moved(x: f32, duration_ms: u32) -> Op {
        Op::Touch(Touch::new(TouchPhase::Move, [x, 0.0], duration_ms))
    }

    fn pull(queue: &InputQueue, session: u64) -> Pulled {
        queue.next(session, Duration::ZERO)
    }

    #[test]
    fn ops_are_played_in_order_and_waiting_moves_merge() {
        let queue = InputQueue::default();
        assert_eq!(queue.push(Op::Global(1)), Err(InputError::Off));
        let session = queue.attach(InputInfo {
            sdk: 34,
            double_tap_ms: 300,
            double_tap_slop: 262,
        });
        assert_eq!(queue.info().map(|info| info.double_tap_ms), Some(300));
        // Attaching lifted whatever finger the planner thought was down.
        assert!(queue.take_interrupted() && !queue.take_interrupted());

        let down = Op::Touch(Touch::new(TouchPhase::Down, [1.0, 0.0], 1));
        queue.push(down.clone()).unwrap();
        queue.push(moved(2.0, 8)).unwrap();
        queue.push(moved(3.0, 8)).unwrap();
        queue.push(moved(4.0, 40)).unwrap();
        queue
            .push(Op::Key {
                code: 66,
                meta: 0,
                down: true,
            })
            .unwrap();
        // A move after a key is a piece of its own: order is kept.
        queue.push(moved(5.0, 8)).unwrap();

        assert_eq!(pull(&queue, session), Pulled::Op(down));
        let Pulled::Op(Op::Touch(merged)) = pull(&queue, session) else {
            panic!("the moves did not merge");
        };
        assert_eq!(
            merged.points.as_slice(),
            [[2.0, 0.0], [3.0, 0.0], [4.0, 0.0]]
        );
        // Their path is whole; their time is capped, so the service
        // catches up.
        assert_eq!(merged.duration_ms, MERGED_MOVE_MS);
        assert!(matches!(
            pull(&queue, session),
            Pulled::Op(Op::Key { code: 66, .. })
        ));
        assert_eq!(pull(&queue, session), Pulled::Op(moved(5.0, 8)));
        assert_eq!(pull(&queue, session), Pulled::Idle);
    }

    #[test]
    fn a_piece_holds_only_so_many_points() {
        let queue = InputQueue::default();
        let session = queue.attach(InputInfo::default());
        for x in 0..=MAX_POINTS {
            queue.push(moved(x as f32, 1)).unwrap();
        }
        let Pulled::Op(Op::Touch(full)) = pull(&queue, session) else {
            panic!("no piece");
        };
        assert_eq!(full.points.as_slice().len(), MAX_POINTS);
        assert_eq!(
            pull(&queue, session),
            Pulled::Op(moved(MAX_POINTS as f32, 1))
        );
    }

    #[test]
    fn a_service_that_takes_nothing_has_its_queue_emptied_and_the_finger_lifted() {
        let queue = InputQueue::default();
        let session = queue.attach(InputInfo::default());
        queue.take_interrupted();
        for action in 0..MAX_QUEUED {
            queue.push(Op::Global(action as i32)).unwrap();
        }
        assert_eq!(queue.push(Op::Global(99)), Err(InputError::Stalled));
        assert!(queue.take_interrupted());
        assert_eq!(
            pull(&queue, session),
            Pulled::Op(Op::Touch(Touch::cancel()))
        );
        assert_eq!(pull(&queue, session), Pulled::Idle);
    }

    #[test]
    fn a_deferred_op_comes_at_its_time_unless_cancelled_or_replaced() {
        let queue = InputQueue::default();
        let session = queue.attach(InputInfo::default());
        let lift = Op::Touch(Touch::new(TouchPhase::Up, [9.0, 9.0], 1));
        let soon = Instant::now() + Duration::from_millis(40);
        queue.defer(soon, lift.clone());
        assert_eq!(pull(&queue, session), Pulled::Idle);
        // What is queued meanwhile goes first; the wait ends at its time.
        queue.push(Op::Global(1)).unwrap();
        assert_eq!(pull(&queue, session), Pulled::Op(Op::Global(1)));
        assert_eq!(
            queue.next(session, Duration::from_secs(5)),
            Pulled::Op(lift.clone())
        );
        assert!(Instant::now() >= soon);

        queue.defer(Instant::now(), lift.clone());
        assert!(queue.cancel_deferred() && !queue.cancel_deferred());
        assert_eq!(pull(&queue, session), Pulled::Idle);
        // Android cancelling the stroke drops the lift that would follow.
        queue.defer(Instant::now(), lift);
        queue.take_interrupted();
        queue.interrupted(session);
        assert!(queue.take_interrupted());
        assert_eq!(pull(&queue, session), Pulled::Idle);
    }

    #[test]
    fn a_cut_drops_what_waits_and_what_was_taken_is_no_longer_wanted() {
        let queue = InputQueue::default();
        let session = queue.attach(InputInfo::default());
        queue.push(Op::Global(1)).unwrap();
        queue.push(Op::Text("late".into())).unwrap();
        queue.defer(Instant::now(), Op::Global(2));
        // The service took the first and waits before it plays it.
        let (taken, cut) = queue.next_cut(session, Duration::ZERO);
        assert_eq!(taken, Pulled::Op(Op::Global(1)));
        assert!(queue.wanted(session, cut));
        queue.cut();
        assert!(!queue.wanted(session, cut));
        // What follows the cut plays as usual, and nothing from before it.
        queue.push(Op::Touch(Touch::cancel())).unwrap();
        let (lift, cut) = queue.next_cut(session, Duration::ZERO);
        assert_eq!(lift, Pulled::Op(Op::Touch(Touch::cancel())));
        assert!(queue.wanted(session, cut));
        assert_eq!(pull(&queue, session), Pulled::Idle);
        assert!(!queue.wanted(session + 1, cut));
    }

    #[test]
    fn a_newer_session_replaces_the_old_one() {
        let queue = InputQueue::default();
        let old = queue.attach(InputInfo::default());
        queue.push(Op::Global(1)).unwrap();
        let new = queue.attach(InputInfo::default());
        assert_eq!(pull(&queue, old), Pulled::Detached);
        // What was queued for the old service is not played by the new.
        assert_eq!(pull(&queue, new), Pulled::Idle);
        queue.interrupted(old);
        queue.detach(old);
        assert!(queue.attached());
        queue.detach(new);
        assert!(!queue.attached() && queue.info().is_none());
        assert_eq!(pull(&queue, new), Pulled::Detached);
    }
}
