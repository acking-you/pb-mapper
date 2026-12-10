//! When the host encodes an IDR. The GOP is infinite: IDRs come only on
//! demand, never periodically and never for an fps, bitrate, preset or
//! congestion change. Requests are deferred and coalesced, never dropped, and
//! recovery never waits for a presentation acknowledgement.
use crate::KeyframeReason;
use std::time::{Duration, Instant};

/// The least time between a requested IDR and the previous one.
pub(crate) const HOST_IDR_MIN_INTERVAL: Duration = Duration::from_millis(300);

/// Why an IDR is asked for. A new encoder and late encoder output need no
/// request: the encoder starts with an IDR and replaces late output with one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IdrReason {
    /// `Engine::invalidate`: a control grant or revoke, an input failure, a
    /// new desktop, or a capture failure that ended streaming.
    Generation,
    Resume,
    Viewer(KeyframeReason),
    /// The outgoing head grew stale, or the hand-off overflowed.
    HostResync,
}

pub(crate) struct IdrPolicy {
    /// The first reason since the last IDR (coalesced).
    pending: Option<IdrReason>,
    forced: bool,
    /// When the last IDR was handed to the encoder, or left it.
    last: Option<Instant>,
}
impl IdrPolicy {
    pub fn new() -> Self {
        Self {
            pending: None,
            forced: false,
            last: None,
        }
    }

    /// Immediate, on the next submit.
    pub fn force(&mut self, reason: IdrReason) {
        self.forced = true;
        self.note(reason);
    }

    /// Deferred until `HOST_IDR_MIN_INTERVAL` after the last IDR.
    pub fn request(&mut self, reason: IdrReason) {
        self.note(reason);
    }

    /// Whether the next submit must be an IDR.
    pub fn take_due(&self, now: Instant) -> bool {
        self.due_at(now).is_some_and(|due| due <= now)
    }

    /// Earliest submit a pending request can use, bounded below by `tick`.
    pub fn due_at(&self, tick: Instant) -> Option<Instant> {
        self.pending.map(|_| match self.last {
            Some(last) if !self.forced => tick.max(last + HOST_IDR_MIN_INTERVAL),
            _ => tick,
        })
    }

    /// An IDR was handed to the encoder, or left it: it answers every request
    /// made so far. Handing one over is enough, since the encoder keeps a
    /// request it has no room for yet and replaces late output with an IDR;
    /// asking again while it encodes would only add a second one. One that
    /// leaves the encoder also answers what was asked meanwhile.
    pub fn answered(&mut self, now: Instant) {
        self.pending = None;
        self.forced = false;
        self.last = Some(now);
    }

    fn note(&mut self, reason: IdrReason) {
        self.pending.get_or_insert(reason);
    }
}
