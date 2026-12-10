//! When a Mac host lights a sleeping display. ScreenCaptureKit delivers no
//! picture of a display that sleeps, and a viewer gets input only for a
//! picture it was shown, so a display left to sleep would keep a session
//! dark until someone at the Mac touched it. The host declares the local
//! user active instead (`power.rs`), as `caffeinate -u` does, which lights
//! every display: at most once every [`WAKE_EVERY`], however often capture
//! retries, and never for the built-in panel behind a closed lid, which
//! macOS would light for a few seconds and turn off again, over and over.
//! A display that turns off under a running capture is left dark for
//! [`SETTLE`] first ([`SleepWatch`]).
//!
//! Pure, with the time passed in: built on every platform.

use std::time::{Duration, Instant};

/// The shortest time between two declarations: capture retries every
/// 200 ms while the display sleeps.
pub(crate) const WAKE_EVERY: Duration = Duration::from_secs(2);

/// When the host last declared the user active.
pub(crate) struct WakeLimiter {
    last: Option<Instant>,
}

impl WakeLimiter {
    pub(crate) const fn new() -> Self {
        Self { last: None }
    }

    /// Whether a declaration may go out at `now`, which then counts from
    /// `now`: none was made within [`WAKE_EVERY`] before it.
    pub(crate) fn admit(&mut self, now: Instant) -> bool {
        if !self.settled(now) {
            return false;
        }
        self.last = Some(now);
        true
    }

    /// Whether the last declaration, if any, is [`WAKE_EVERY`] old at
    /// `now`: a display it woke has had the time to light, so it may be
    /// released.
    pub(crate) fn settled(&self, now: Instant) -> bool {
        self.last.is_none_or(|at| {
            now.checked_duration_since(at)
                .is_some_and(|age| age >= WAKE_EVERY)
        })
    }
}

/// Whether a declaration should light a display that is `asleep`, which
/// `builtin` says is the built-in panel and `lid_closed` whether its lid is
/// closed: a sleeping one, unless it is the built-in panel behind a closed
/// lid. `builtin` is read only for a sleeping display, and `lid_closed`
/// only for a sleeping built-in panel.
pub(crate) fn wakeable(
    asleep: bool,
    builtin: impl FnOnce() -> bool,
    lid_closed: impl FnOnce() -> bool,
) -> bool {
    asleep && !(builtin() && lid_closed())
}

/// Whether a declaration should light a display that is not listed as awake
/// or asleep (an external monitor in deep standby that dropped HPD): when no
/// display is awake at all and no lid is closed. A portable with a closed lid
/// must never light its built-in panel over and over when its external
/// display was unplugged.
pub(crate) fn wake_unlisted(any_awake: bool, lid_closed: impl FnOnce() -> bool) -> bool {
    !any_awake && !lid_closed()
}

/// How long a display that turned off under a running capture is left
/// dark before it is lit, the session checked before each look: a Mac that
/// locks as its display turns off then has the time to say so, and stays
/// dark.
pub(crate) const SETTLE: Duration = Duration::from_secs(1);

/// What one capture found of its display. Found asleep with nothing found
/// in the [`SETTLE`] before (a session's start, a resume after a pause), it
/// is lit at once. Found asleep within [`SETTLE`] of being found awake, it
/// may just have turned off as the Mac locks, and is lit only once it has
/// been found asleep for [`SETTLE`].
#[derive(Default)]
pub(crate) struct SleepWatch {
    /// When the display was last found awake.
    awake: Option<Instant>,
    /// When it was first found asleep since.
    asleep: Option<Instant>,
}

impl SleepWatch {
    /// The display was found awake at `now`.
    pub(crate) fn awake(&mut self, now: Instant) {
        self.awake = Some(now);
        self.asleep = None;
    }

    /// The display was found asleep at `now`, after the session check
    /// passed: whether to light it now.
    pub(crate) fn asleep(&mut self, now: Instant) -> bool {
        let since = *self.asleep.get_or_insert(now);
        let turned_off = self
            .awake
            .is_some_and(|awake| since.saturating_duration_since(awake) < SETTLE);
        !turned_off || now.saturating_duration_since(since) >= SETTLE
    }
}
