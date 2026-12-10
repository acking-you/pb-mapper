//! When a host keeps its display and the system awake: from the first
//! capture after an idle spell until [`LINGER`] after the last, so a pause, a
//! close or a lost helper lets them sleep again soon after. Capture records
//! itself with one atomic store ([`Touches::touch`]); a [`Watchdog`] thread,
//! parked while nothing captures, decides when to take and give back the
//! requests through [`Power`]. Pure and OS-free; the Windows host drives it
//! (`windows/power.rs`).

use std::{
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

/// How long after its last capture a host stays awake. While a session
/// runs unpaused, the Windows host touches at every capture call, at least
/// once a frame period, which is at most a second (1 fps), and at every
/// pointer read, which goes on while the network or the encoder holds
/// capture back; a pause or a close stops both at once.
pub(crate) const LINGER: Duration = Duration::from_secs(2);

/// What capture writes and the watchdog reads, without a lock: when capture
/// last ran, and whether the watchdog is parked until it runs again.
pub(crate) struct Touches {
    epoch: OnceLock<Instant>,
    /// Milliseconds from `epoch` to the latest touch, plus one; zero: none.
    last: AtomicU64,
    /// The watchdog waits for a touch to wake it, or does not run yet.
    parked: AtomicBool,
}

impl Touches {
    pub(crate) const fn new() -> Self {
        Self {
            epoch: OnceLock::new(),
            last: AtomicU64::new(0),
            parked: AtomicBool::new(true),
        }
    }

    /// Capture ran at `now`. True when the watchdog is parked, or not yet
    /// started, and the caller must wake it: the first touch after an idle
    /// spell, not the ones while the watchdog runs.
    pub(crate) fn touch(&self, now: Instant) -> bool {
        let epoch = *self.epoch.get_or_init(|| now);
        let millis = u64::try_from(now.saturating_duration_since(epoch).as_millis())
            .unwrap_or(u64::MAX)
            .saturating_add(1);
        // Sequentially consistent with `park`: either this load sees the
        // watchdog parked, or its load after parking sees this store.
        self.last.store(millis, Ordering::SeqCst);
        self.parked.load(Ordering::SeqCst)
    }

    /// When capture last ran, if ever.
    fn last(&self) -> Option<Instant> {
        let millis = self.last.load(Ordering::SeqCst).checked_sub(1)?;
        self.epoch.get()?.checked_add(Duration::from_millis(millis))
    }

    /// The watchdog is about to park. True when capture ran within
    /// [`LINGER`] of `now` after all, a touch that saw the watchdog still
    /// running: it must not wait. From here on, every touch asks for a wake.
    fn park(&self, now: Instant) -> bool {
        self.parked.store(true, Ordering::SeqCst);
        live(now, self.last())
    }

    /// The watchdog runs: touches stop asking for a wake. Every look of the
    /// watchdog starts with this; a host that cannot start one calls it
    /// once, so that touches stop asking for one.
    pub(crate) fn run(&self) {
        self.parked.store(false, Ordering::SeqCst);
    }
}

/// Capture ran within [`LINGER`] of `now`: until when it counts.
fn until(now: Instant, last: Option<Instant>) -> Option<Instant> {
    last.and_then(|last| last.checked_add(LINGER))
        .filter(|until| now < *until)
}

fn live(now: Instant, last: Option<Instant>) -> bool {
    until(now, last).is_some()
}

/// What the watchdog does next.
#[derive(Debug, PartialEq, Eq)]
enum Action {
    /// Capture started: take the requests, turn a dark display on, and look
    /// again at `until`.
    Acquire { until: Instant },
    /// Capture goes on: keep them, and look again at `until`.
    Hold { until: Instant },
    /// Capture stopped [`LINGER`] ago: give them back, then park.
    Release,
    /// Nothing held, nothing captures: park.
    Park,
}

/// Whether the watchdog holds the requests.
#[derive(Default)]
struct Keeper {
    held: bool,
}

impl Keeper {
    /// The watchdog looks at `now`; capture last ran at `last`.
    fn step(&mut self, now: Instant, last: Option<Instant>) -> Action {
        let until = until(now, last);
        match (std::mem::replace(&mut self.held, until.is_some()), until) {
            (false, Some(until)) => Action::Acquire { until },
            (true, Some(until)) => Action::Hold { until },
            (true, None) => Action::Release,
            (false, None) => Action::Park,
        }
    }
}

/// What the watchdog holds while capture runs: on Windows, one power
/// request with the display and the system required.
pub(crate) trait Power {
    /// Capture started: take the requests, and turn a dark display on.
    fn acquire(&mut self);
    /// Capture stopped [`LINGER`] ago: give them back.
    fn release(&mut self);
}

/// What the watchdog waits for before it looks again.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Wait {
    /// Until then; touches meanwhile do not end the wait.
    Until(Instant),
    /// Until a touch wakes it. A spurious wake only makes it look again.
    Touch,
}

/// The watchdog's thread, started by the first touch: it holds the
/// requests while capture runs and parks while it does not.
pub(crate) struct Watchdog<'a> {
    touches: &'a Touches,
    keeper: Keeper,
}

impl<'a> Watchdog<'a> {
    pub(crate) fn new(touches: &'a Touches) -> Self {
        Self {
            touches,
            keeper: Keeper::default(),
        }
    }

    /// Looks at `now`, when the thread starts and after every wait: takes or
    /// gives back the requests, and says what to wait for next. From its
    /// first look on, touches ask for no wake until it parks.
    pub(crate) fn look(&mut self, now: Instant, power: &mut impl Power) -> Wait {
        self.touches.run();
        match self.keeper.step(now, self.touches.last()) {
            Action::Acquire { until } => {
                power.acquire();
                Wait::Until(until)
            }
            Action::Hold { until } => Wait::Until(until),
            Action::Release => {
                power.release();
                self.park(now)
            }
            Action::Park => self.park(now),
        }
    }

    /// Parks until the next touch, unless one came in since the look: then
    /// it looks again at once.
    fn park(&self, now: Instant) -> Wait {
        if self.touches.park(now) {
            Wait::Until(now)
        } else {
            Wait::Touch
        }
    }
}
