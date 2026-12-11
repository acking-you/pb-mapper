//! How long capture and the pointer take a passing desktop check as still
//! true. Around every capture and every pointer read, thread C checks that
//! this login still owns the screen, unlocked, and that the bound display
//! still has the context's geometry: on a Mac each is a WindowServer round
//! trip, the session dictionary the costly one. A check that passed within
//! [`REUSE`] answers those instead, so a 60 FPS session reads WindowServer
//! about once a frame rather than four times. A failure is never reused,
//! and forgets what passed: the next check reads again, as after the
//! backend's own display mode change or restore. Every check that reads (the
//! injection boundary's, for each input, and the context check's) renews
//! what the others reuse.
//!
//! Pure, with the time passed in: built on every platform.

use pb_mapper_desktop_platform::Result;
use std::time::{Duration, Instant};

/// How long a passing check answers for capture and the pointer: about one
/// frame at 60 FPS, and one pointer sample.
pub(crate) const REUSE: Duration = Duration::from_millis(16);

/// The last passing session check (`S`), and the last geometry read (`G`),
/// each with when it was taken.
pub(crate) struct Reuse<G, S = ()> {
    session: Option<(Instant, S)>,
    geometry: Option<(Instant, G)>,
}

impl<G, S> Default for Reuse<G, S> {
    fn default() -> Self {
        Self {
            session: None,
            geometry: None,
        }
    }
}

impl<G: Copy, S: Copy> Reuse<G, S> {
    /// The session check at `now`. With `recent`, one that passed within
    /// [`REUSE`] answers, and `check` does not run; otherwise it does, and a
    /// pass is kept from `now`.
    pub(crate) fn session(
        &mut self,
        now: Instant,
        recent: bool,
        check: impl FnOnce() -> Result<S>,
    ) -> Result<S> {
        if recent
            && let Some((at, value)) = self.session
            && within(at, now)
        {
            return Ok(value);
        }
        let checked = check();
        match &checked {
            Ok(value) => self.session = Some((now, *value)),
            Err(_) => self.forget(),
        }
        checked
    }

    /// The geometry `read` gives at `now`, kept from then.
    pub(crate) fn geometry(&mut self, now: Instant, read: impl FnOnce() -> Result<G>) -> Result<G> {
        let read = read();
        match &read {
            Ok(geometry) => self.geometry = Some((now, *geometry)),
            Err(_) => self.forget(),
        }
        read
    }

    /// Whether the geometry `fits` at `now`. With `recent`, one read within
    /// [`REUSE`] that fits answers, and `read` does not run. Only a fit is
    /// reused: one that no longer fits is read again, as is any without
    /// `recent`.
    pub(crate) fn matches(
        &mut self,
        now: Instant,
        recent: bool,
        read: impl FnOnce() -> Result<G>,
        fits: impl Fn(&G) -> bool,
    ) -> Result<bool> {
        if recent
            && let Some((at, geometry)) = self.geometry
            && within(at, now)
            && fits(&geometry)
        {
            return Ok(true);
        }
        Ok(fits(&self.geometry(now, read)?))
    }

    /// Forget only the cached geometry (as when the lock state flips while
    /// the fresh session check itself just passed).
    pub(crate) fn forget_geometry(&mut self) {
        self.geometry = None;
    }

    /// Nothing is reused until a check passes again.
    pub(crate) fn forget(&mut self) {
        self.session = None;
        self.geometry = None;
    }
}

/// Whether a check taken `at` still answers at `now`.
fn within(at: Instant, now: Instant) -> bool {
    now.checked_duration_since(at)
        .is_some_and(|age| age < REUSE)
}
