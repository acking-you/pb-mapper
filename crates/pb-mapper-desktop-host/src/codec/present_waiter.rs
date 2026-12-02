//! The thread that captures for a push source, the Windows host's Desktop
//! Duplication, while thread C wants a picture.
//!
//! Thread C arms it when its tick is due and nothing new was taken. Armed,
//! it looks once for a present that already came, then waits for the next,
//! at most its source's `WAIT` a time; it converts a new picture at once
//! into the target thread C handed it, publishes it, disarms itself and
//! wakes thread C. A look that finds nothing new marks it idle: a repeat
//! now repeats what the display still shows, and thread C, when it waits
//! for that answer, is woken for it. Unarmed, it waits for thread C while
//! the operating system folds the display's presents together. A failure is
//! published, and ends it. Dropping it stops and joins it, at most
//! `STOP_WAIT`.
//!
//! A picture that waited `FRESH_FOR` or longer before thread C takes it
//! (thread C skipped ticks, every viewer paused, or a repeat went first) may
//! have a newer present behind it that nobody looked for: thread C holds it
//! back and arms the thread to look past it first. An armed thread that
//! thread C has not asked again within its source's `ASKED_WITHIN` stops
//! looking, as when its caller paused without saying so.
//!
//! Neutral, and tested everywhere with a stub source.

use crate::{
    DRAIN_POLL, Result, Waker,
    codec::{
        pipeline::{FIRST_SUBMIT_WAIT, LIVENESS_INTERVAL},
        refine::{Repeat, Repeats},
    },
    error,
};
use parking_lot::{Condvar, Mutex};
use std::{
    sync::{Arc, mpsc},
    thread::JoinHandle,
    time::{Duration, Instant},
};

/// How long dropping a waiter waits for its thread to end: past one of its
/// source's waits and a conversion. A thread still busy then is left behind
/// rather than holding thread C.
const STOP_WAIT: Duration = Duration::from_millis(100);

/// A published picture this old or older when thread C takes it is looked
/// past first: it waited beyond the wake its publish gave thread C, and
/// the thread, disarmed as it published, has not looked for what the
/// display presented since. Thread C's poll interval while the desktop was
/// active, which a present waited at most for when thread C polled the
/// source itself.
pub(crate) const FRESH_FOR: Duration = DRAIN_POLL;

/// How long an armed thread that thread C has not asked again goes on
/// looking: past the slowest pace's period (1 s), and past the liveness
/// repeat, by which thread C asks, in process or as the privileged
/// helper's worker tells its host to (a refinement repeat, which leaves the
/// thread armed, asks it again, `PresentWaiter::keep_armed`), so that only
/// a caller that stopped asking (it went, or paused without saying so)
/// trips it.
pub(crate) const ASKED_WITHIN: Duration = Duration::from_secs(2);
const _: () = assert!(
    ASKED_WITHIN.as_millis() > 1_000 && ASKED_WITHIN.as_millis() > LIVENESS_INTERVAL.as_millis(),
    "a caller that asks at its pace, or repeats, keeps the thread armed"
);

/// What a capture thread captures from.
pub(crate) trait PresentSource: Send + 'static {
    /// What a picture is converted into, which thread C hands over before
    /// it arms the thread.
    type Target: Send + 'static;
    /// A converted picture, which holds its target.
    type Picture: Send + 'static;
    /// The longest one look waits for a present: what bounds how long the
    /// thread takes to see that it was stopped or disarmed.
    const WAIT: Duration;
    /// How long the thread, armed, goes on looking without thread C asking
    /// again (`PresentWaiter::arm`).
    const ASKED_WITHIN: Duration = ASKED_WITHIN;
    /// On the capture thread, before anything else.
    fn start(&mut self) -> Result<()>;
    /// Wait at most `wait` for a new picture, and convert it into the
    /// target `take` hands out; `take` gives none only to a thread armed
    /// without one, which is a failure. `Ok(None)`: no new picture came,
    /// or only something else changed (the pointer).
    fn next(
        &mut self,
        wait: Duration,
        take: impl FnOnce() -> Option<Self::Target>,
    ) -> Result<Option<Self::Picture>>;
    /// `newer` replaces `older`, a picture thread C held back and never
    /// sent: what `older` covered (its presents) counts for `newer`, and
    /// `older`'s target goes.
    fn fold(older: Self::Picture, newer: &mut Self::Picture);
}

/// What one [`PresentWaiter::arm`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Arm {
    /// Armed: the thread publishes the next picture and wakes thread C.
    Armed,
    /// No target to hand over (its pool is empty): left unarmed.
    Empty,
    /// A picture or a failure waits to be taken: left unarmed.
    Published,
}

/// What the capture thread tells thread C, read at once.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Status {
    /// A picture or a failure waits to be taken.
    pub(crate) published: bool,
    /// Since when the thread is armed, while it is, or since it began
    /// converting a present it found: what thread C, waiting for its
    /// answer, waits at most `look` after.
    pub(crate) armed: Option<Instant>,
    /// Armed, and a look since found no new picture: a repeat now repeats
    /// what the display still shows.
    pub(crate) idle: bool,
    /// Thread C holds back a picture that waited, while the thread looks
    /// past it (`PresentWaiter::next_picture`).
    pub(crate) held: bool,
}
impl Status {
    /// Whether thread C, waiting for the armed thread's answer, has it or
    /// has waited long enough: a look found nothing new, or `look` passed
    /// since the arming (or since the thread began converting a present).
    pub(crate) fn answered(&self, now: Instant, look: Duration) -> bool {
        self.idle || self.armed.is_some_and(|at| now >= at + look)
    }
}

struct State<T, P> {
    stop: bool,
    /// Since when thread C wants a picture, while it does; then since the
    /// thread began converting the present it found.
    armed: Option<Instant>,
    /// When thread C last armed the thread, or found it armed.
    asked: Instant,
    /// Counts the armings, so that the thread tells a new one from the one
    /// it looked for.
    arming: u64,
    idle: bool,
    /// Thread C waits for the look's answer: wake it once it is in.
    verdict: bool,
    /// The target of the next picture: handed over by thread C, and never
    /// taken back, so that a thread that is told to stop looking while it
    /// holds a new picture still has one to convert it into.
    target: Option<T>,
    /// The picture published, and when.
    picture: Option<(P, Instant)>,
    failure: Option<std::io::Error>,
    /// The thread ended, after a failure.
    ended: bool,
    /// How often the thread waited unarmed.
    #[cfg(test)]
    parks: u64,
}
impl<T, P> State<T, P> {
    fn disarm(&mut self) {
        self.armed = None;
        self.idle = false;
        self.verdict = false;
    }

    fn published(&self) -> bool {
        self.picture.is_some() || self.failure.is_some() || self.ended
    }

    fn status(&self, held: bool) -> Status {
        Status {
            published: self.published(),
            armed: self.armed,
            idle: self.idle,
            held,
        }
    }
}

struct Shared<T, P> {
    state: Mutex<State<T, P>>,
    /// Ends an unarmed thread's wait: an arming, or the stop.
    armed: Condvar,
}
impl<T, P> Shared<T, P> {
    /// The target for a present the thread found: from now on a due repeat
    /// waits for the picture it becomes, at most `look` past now.
    fn take_target(&self) -> Option<T> {
        let mut state = self.state.lock();
        state.idle = false;
        if state.armed.is_some() {
            state.armed = Some(Instant::now());
        }
        state.target.take()
    }

    /// A new picture: the newer replaces one not taken yet, as it shows
    /// the display as it is now.
    fn publish(&self, picture: P, waker: &Waker) {
        {
            let mut state = self.state.lock();
            state.picture = Some((picture, Instant::now()));
            state.disarm();
        }
        waker.wake();
    }

    /// The look for `arming` found nothing new.
    fn looked(&self, arming: u64, waker: &Waker) {
        let wake = {
            let mut state = self.state.lock();
            if state.armed.is_none() || state.arming != arming || state.idle {
                return;
            }
            state.idle = true;
            std::mem::take(&mut state.verdict)
        };
        if wake {
            waker.wake();
        }
    }

    fn fail(&self, failure: std::io::Error, waker: &Waker) {
        {
            let mut state = self.state.lock();
            state.failure = Some(failure);
            state.ended = true;
            state.disarm();
        }
        waker.wake();
    }
}

/// A capture thread and its source, which thread C arms.
pub(crate) struct PresentWaiter<S: PresentSource> {
    shared: Arc<Shared<S::Target, S::Picture>>,
    thread: Option<JoinHandle<()>>,
    /// Disconnects once the thread is done, its source dropped on it.
    ended: mpsc::Receiver<()>,
    /// Thread C's: a published picture that waited, held back while the
    /// thread looks past it.
    held: Option<S::Picture>,
}
impl<S: PresentSource> PresentWaiter<S> {
    /// Start `source`'s thread, `name`d, which wakes `waker` for what it
    /// publishes. It starts unarmed.
    pub(crate) fn spawn(name: &str, source: S, waker: Waker) -> Result<Self> {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                stop: false,
                armed: None,
                asked: Instant::now(),
                arming: 0,
                idle: false,
                verdict: false,
                target: None,
                picture: None,
                failure: None,
                ended: false,
                #[cfg(test)]
                parks: 0,
            }),
            armed: Condvar::new(),
        });
        let (exit, ended) = mpsc::sync_channel::<()>(0);
        let thread = {
            let shared = shared.clone();
            std::thread::Builder::new()
                .name(name.into())
                .spawn(move || {
                    run(source, &shared, &waker);
                    drop(exit);
                })?
        };
        Ok(Self {
            shared,
            thread: Some(thread),
            ended,
            held: None,
        })
    }

    /// The picture thread C submits now, as of `now`, if any.
    ///
    /// The one the thread published, unless it waited `FRESH_FOR` or
    /// longer: then it is held back (`Status::held`), and thread C arms the
    /// thread to look past it, asking for the answer. The look decides: a
    /// newer picture, which this returns with the held one folded into it;
    /// or, once the look found nothing newer, or `look` passed since the
    /// arming without an answer, the held one.
    pub(crate) fn next_picture(&mut self, now: Instant, look: Duration) -> Option<S::Picture> {
        let (published, status) = {
            let mut state = self.shared.state.lock();
            let status = state.status(self.held.is_some());
            (state.picture.take(), status)
        };
        if let Some((mut picture, at)) = published {
            // A picture published while one is held answers the look past
            // it: published later, it shows what came after.
            if let Some(older) = self.held.take() {
                S::fold(older, &mut picture);
                return Some(picture);
            }
            if now.saturating_duration_since(at) < FRESH_FOR {
                return Some(picture);
            }
            self.held = Some(picture);
            return None;
        }
        if status.held && status.answered(now, look) {
            return self.held.take();
        }
        None
    }

    /// The picture held back, whatever the look: for a thread that cannot
    /// be armed to look past it.
    pub(crate) fn take_held(&mut self) -> Option<S::Picture> {
        self.held.take()
    }

    /// What `read` makes of the picture thread C would take next, without
    /// taking it: the one the thread published, else the one thread C holds
    /// back; `None` when there is neither. For the privileged helper's
    /// worker, which dates the picture to its host.
    pub(crate) fn peek<R>(&self, read: impl FnOnce(&S::Picture) -> R) -> Option<R> {
        let state = self.shared.state.lock();
        match (&state.picture, &self.held) {
            (Some((picture, _)), _) | (None, Some(picture)) => Some(read(picture)),
            (None, None) => None,
        }
    }

    /// The failure that ended the thread, once; then that it ended.
    pub(crate) fn failed(&self) -> Result<()> {
        let mut state = self.shared.state.lock();
        if let Some(failure) = state.failure.take() {
            return Err(failure);
        }
        if state.ended {
            return Err(error("the capture thread ended after a failure"));
        }
        Ok(())
    }

    /// Arm the thread for the next picture, unless one waits to be taken,
    /// handing it a target first when it has none and is not converting a
    /// present into the one it had: `target` makes one, or none when its
    /// pool is empty. With `verdict`, thread C waits for the thread's look:
    /// it is woken once that found nothing new.
    pub(crate) fn arm(
        &self,
        verdict: bool,
        target: impl FnOnce() -> Result<Option<S::Target>>,
    ) -> Result<Arm> {
        {
            let state = self.shared.state.lock();
            if state.published() {
                return Ok(Arm::Published);
            }
            // Armed without a target, the thread is converting the present
            // it found into the one it had, and publishes that next.
            if state.target.is_some() || state.armed.is_some() {
                return Ok(self.armed(state, verdict));
            }
        }
        // Outside the lock: only thread C hands targets over, so none
        // arrives meanwhile.
        let Some(target) = target()? else {
            return Ok(Arm::Empty);
        };
        let mut state = self.shared.state.lock();
        state.target = Some(target);
        if state.published() {
            return Ok(Arm::Published);
        }
        Ok(self.armed(state, verdict))
    }

    fn armed(
        &self,
        mut state: parking_lot::MutexGuard<'_, State<S::Target, S::Picture>>,
        verdict: bool,
    ) -> Arm {
        let now = Instant::now();
        state.asked = now;
        let newly = state.armed.is_none();
        if newly {
            state.armed = Some(now);
            state.arming += 1;
            state.idle = false;
        }
        state.verdict |= verdict;
        drop(state);
        if newly {
            self.shared.armed.notify_one();
        }
        Arm::Armed
    }

    /// Thread C took the tick otherwise (a repeat, a full encoder, every
    /// viewer paused): the next present waits for the next arming. A look
    /// under way still publishes what it finds.
    pub(crate) fn disarm(&self) {
        self.shared.state.lock().disarm();
    }

    /// Thread C sent something that leaves its tick armed (a refinement
    /// repeat): an armed thread goes on looking as if asked again, so that
    /// it stops on its own only `ASKED_WITHIN` after thread C last did
    /// either. An unarmed one stays so.
    pub(crate) fn keep_armed(&self) {
        let mut state = self.shared.state.lock();
        if state.armed.is_some() {
            state.asked = Instant::now();
        }
    }

    pub(crate) fn status(&self) -> Status {
        self.shared.state.lock().status(self.held.is_some())
    }
}
impl<S: PresentSource> Drop for PresentWaiter<S> {
    /// Stop the thread and join it, at most `STOP_WAIT`; one still busy
    /// then is left behind, with its source.
    fn drop(&mut self) {
        let started = Instant::now();
        self.shared.state.lock().stop = true;
        self.shared.armed.notify_one();
        let Some(thread) = self.thread.take() else {
            return;
        };
        match self.ended.recv_timeout(STOP_WAIT) {
            Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                let _ = thread.join();
                tracing::debug!(
                    target: "pb_mapper_desktop::session",
                    event = "desktop_capture_thread_joined",
                    join_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
                );
            }
            Err(mpsc::RecvTimeoutError::Timeout) => tracing::warn!(
                target: "pb_mapper_desktop::session",
                event = "desktop_capture_thread_stuck",
                "the capture thread did not stop within 100 ms; it is left behind",
            ),
        }
    }
}

/// The capture thread: start the source, then, while armed, look for each
/// new picture and publish it, until stopped or a failure. Armed and not
/// asked again within `S::ASKED_WITHIN`, it disarms itself.
fn run<S: PresentSource>(mut source: S, shared: &Shared<S::Target, S::Picture>, waker: &Waker) {
    if let Err(failure) = source.start() {
        shared.fail(failure, waker);
        return;
    }
    // The arming last looked for, and the last one found idle.
    let (mut seen, mut idle) = (0, 0);
    loop {
        let first = {
            let mut state = shared.state.lock();
            loop {
                if state.stop {
                    return;
                }
                if state.armed.is_some() {
                    if Instant::now() < state.asked + S::ASKED_WITHIN {
                        break;
                    }
                    // Thread C stopped asking: its caller paused, or went,
                    // without saying so.
                    state.disarm();
                }
                #[cfg(test)]
                {
                    state.parks += 1;
                }
                shared.armed.wait(&mut state);
            }
            let first = state.arming != seen;
            seen = state.arming;
            first
        };
        // A new arming first takes what came meanwhile, without waiting.
        let wait = if first { Duration::ZERO } else { S::WAIT };
        match source.next(wait, || shared.take_target()) {
            Ok(Some(picture)) => shared.publish(picture, waker),
            Ok(None) if idle != seen => {
                idle = seen;
                shared.looked(seen, waker);
            }
            Ok(None) => {}
            Err(failure) => {
                shared.fail(failure, waker);
                return;
            }
        }
    }
}

/// What thread C knows of a source whose pictures a [`PresentWaiter`]
/// captures, to decide when it needs that source again.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Idle {
    /// The last submit found the encoder without an input request then;
    /// and whether a request has since come that wakes thread C.
    pub(crate) waiting: Option<(Instant, bool)>,
    pub(crate) status: Status,
    pub(crate) created: Instant,
    /// The last submit of a picture, new or repeated; `None` before the
    /// first.
    pub(crate) last_submit: Option<Instant>,
    /// A keyframe was asked for and not sent yet.
    pub(crate) keyframe: bool,
    /// How long after arming the thread thread C waits for its look before
    /// it repeats anyway, or sends what it held back.
    pub(crate) look: Duration,
    /// When the last picture goes again on its own: a refinement burst's
    /// repeat, or the liveness repeat.
    pub(crate) repeats: Repeats,
}
impl Idle {
    /// Whether the last picture is due again at `now`: a keyframe was asked
    /// for, or `repeats` says a repeat is due (a refinement repeat, or
    /// liveness, `LIVENESS_INTERVAL` after the last submit).
    pub(crate) fn repeat_due(&self, now: Instant) -> bool {
        self.last_submit
            .is_some_and(|at| self.keyframe || self.repeats.repeat_now(now, at).is_some())
    }

    /// Whether the repeat due at `now` refines the picture: no keyframe was
    /// asked for, and a refinement burst's repeat is due. It leaves thread
    /// C's tick, and the thread, armed, so that a present that comes after
    /// it goes at once.
    pub(crate) fn refines(&self, now: Instant) -> bool {
        !self.keyframe
            && self
                .last_submit
                .is_some_and(|at| self.repeats.repeat_now(now, at) == Some(Repeat::Refine))
    }

    /// Whether thread C waits for the armed thread's look: it holds a
    /// picture back, or a repeat is due.
    pub(crate) fn wants_answer(&self, now: Instant) -> bool {
        self.status.held || self.repeat_due(now)
    }

    /// Whether a due repeat goes now: nothing is held back, which goes
    /// instead, and the thread looked and found nothing new, or has not
    /// said so within `look` of its arming. Otherwise a new picture may
    /// already wait in the operating system, which the repeat would hold
    /// back a tick.
    pub(crate) fn repeat_now(&self, now: Instant) -> bool {
        !self.status.held && self.repeat_due(now) && self.status.answered(now, self.look)
    }

    /// When thread C needs the source again, if not at its next tick
    /// (`None`), as of `now`, with a keyframe due at `keyframe_due`.
    ///
    /// - An encoder that had not asked for input: its request wakes thread
    ///   C, which retries `DRAIN_POLL` after that submit meanwhile.
    /// - A picture or failure published, or the thread unarmed (the tick
    ///   arms it): the tick.
    /// - Armed with a picture held back or a repeat due: the tick once the
    ///   thread found nothing new, its wake or `look` after the arming
    ///   before.
    /// - Armed before the first picture: the wake, or the first picture's
    ///   deadline.
    /// - Otherwise the wake, or the next repeat: a refinement repeat,
    ///   liveness, or the keyframe due.
    pub(crate) fn until(&self, now: Instant, keyframe_due: Option<Instant>) -> Option<Instant> {
        if let Some((asked, requested)) = self.waiting {
            return Some(if requested { asked } else { asked + DRAIN_POLL });
        }
        if self.status.published {
            return None;
        }
        let armed = self.status.armed?;
        if self.wants_answer(now) {
            return (!self.status.answered(now, self.look)).then_some(armed + self.look);
        }
        let Some(last) = self.last_submit else {
            return Some(self.created + FIRST_SUBMIT_WAIT);
        };
        let repeat = self.repeats.next_due(last);
        Some(keyframe_due.map_or(repeat, |due| due.min(repeat)))
    }
}

#[cfg(test)]
mod tests;
