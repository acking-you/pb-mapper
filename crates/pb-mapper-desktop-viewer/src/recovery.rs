//! The viewer's decoder recovery (D7) and its keyframe limiter. Every keyframe
//! request (the native decoder's, the sink's own on a backlog or an overflow,
//! the stall watchdog's, the user's) goes through `Recovery::request`, the only
//! path to `ViewerMessage::Keyframe`, so the host never sees a request storm.
//! Recovery never depends on presentation receipts reaching the host: the
//! picture is back once the sink accepts a presentation of the IDR it handed
//! out.
//!
//! ```text
//! Live --decoder error | backlog episode | overflow drop | gap | stall--> AwaitingIdr
//! AwaitingIdr --an IDR handed out, then it or a later frame presented--> Live
//! any --pause--> Paused --resume--> AwaitingIdr, held (the host resumes with an IDR)
//! any --State connecting or capture unavailable--> HostUnavailable
//! HostUnavailable --State streaming--> AwaitingIdr, held
//! Live --new generation--> AwaitingIdr, held (the host's invalidate sends the IDR)
//! AwaitingIdr --5 decoder errors in 30 s, nothing presented--> Failed (terminal)
//! ```
//!
//! The host's `State` says `paused` only because this viewer paused, which
//! `Paused` already covers; after a resume the host's IDR may arrive before
//! its `State` says `streaming` again, so that `paused` is no unavailability.
//!
//! While an IDR is awaited, requests go at most at 0.5, 1, 2, 4, 4 … s
//! intervals, and a received IDR resets that backoff. The timer re-requests
//! only while no IDR answered the last request, and an IDR answers once its
//! header is read, so neither an IDR slower to cross than the next request
//! nor a renderer that takes frames but shows nothing brings another IDR
//! every half second.
use super::DecoderState;
use crate::KeyframeReason;
use pb_mapper_core::timeout::RetryBackoff;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

/// Requests leave at most this often, `User` ones included.
pub(crate) const KEYFRAME_MIN_INTERVAL: Duration = Duration::from_millis(500);
/// The backoff between requests for one awaited IDR doubles up to this.
pub(crate) const KEYFRAME_BACKOFF_MAX: Duration = Duration::from_secs(4);
const _: () = assert!(
    !KEYFRAME_MIN_INTERVAL.is_zero()
        && KEYFRAME_MIN_INTERVAL.as_nanos() <= KEYFRAME_BACKOFF_MAX.as_nanos(),
    "RetryBackoff::new's preconditions"
);
/// The host sends an IDR by itself after a generation change or a resume; no
/// request goes for this long.
pub(crate) const HOLD_AFTER_DISCONTINUITY: Duration = Duration::from_secs(1);
/// Frames handed out but not presented for this long, while the consumer
/// keeps taking frames, are a stall.
pub(crate) const STALL_WATCHDOG: Duration = Duration::from_millis(700);
/// This many decoder errors within `DECODER_FAILURE_WINDOW`, with no frame
/// presented in between, give up on the session's video.
pub(crate) const DECODER_FAILURE_LIMIT: usize = 5;
pub(crate) const DECODER_FAILURE_WINDOW: Duration = Duration::from_secs(30);

/// One episode of waiting for an IDR.
#[derive(Clone, Copy, Debug)]
struct Awaiting {
    /// Why the episode started; the timer's requests carry it.
    reason: KeyframeReason,
    /// The wait after each request since the last IDR arrived: 0.5, 1, 2,
    /// then 4 s.
    backoff: RetryBackoff,
    /// No request but a `User` one goes before this.
    not_before: Instant,
    /// An IDR began to arrive since the last request: the timer waits for it
    /// to be shown instead of asking again.
    answered: bool,
    /// The first IDR handed out in this episode, `(generation, frame_id)`.
    /// Presenting it, or a later frame of its generation, ends the episode.
    idr: Option<(u64, u64)>,
}
impl Awaiting {
    fn new(reason: KeyframeReason, not_before: Instant) -> Self {
        Self {
            reason,
            backoff: RetryBackoff::new(KEYFRAME_MIN_INTERVAL, KEYFRAME_BACKOFF_MAX),
            not_before,
            answered: false,
            idr: None,
        }
    }
    /// The host sends an IDR by itself: ask only if none came after the hold.
    fn held(now: Instant) -> Self {
        Self::new(KeyframeReason::Gap, now + HOLD_AFTER_DISCONTINUITY)
    }
}

#[derive(Clone, Copy, Debug)]
enum Phase {
    Live,
    AwaitingIdr(Awaiting),
    Paused,
    HostUnavailable,
    Failed,
}

/// Owned by the sink and changed under its lock.
pub(crate) struct Recovery {
    phase: Phase,
    /// The host's last `State` was available; remembered across a pause.
    host_available: bool,
    last_request: Option<Instant>,
    requested: u64,
    /// Decoder errors since the last presented frame, within the window.
    failures: VecDeque<Instant>,
}
impl Default for Recovery {
    fn default() -> Self {
        Self {
            // Nothing is requested before the host's first streaming `State`,
            // whose IDR starts the picture.
            phase: Phase::HostUnavailable,
            host_available: false,
            last_request: None,
            requested: 0,
            failures: VecDeque::with_capacity(DECODER_FAILURE_LIMIT),
        }
    }
}
impl Recovery {
    /// A request for an IDR, for `reason`. True when it goes to the host now.
    /// Nothing goes while paused, while the host does not stream, or after
    /// the decoder failed. A decoder error counts toward the failure limit;
    /// any failure but `User` starts waiting for an IDR, whose requests
    /// follow the backoff. `User` bypasses the backoff but not
    /// `KEYFRAME_MIN_INTERVAL`.
    pub fn request(&mut self, reason: KeyframeReason, now: Instant) -> bool {
        if !matches!(self.phase, Phase::Live | Phase::AwaitingIdr(_)) {
            return false;
        }
        if reason == KeyframeReason::DecoderError && self.decoder_failed(now) {
            return false;
        }
        if reason == KeyframeReason::User {
            return self.interval_elapsed(now) && self.sent(now);
        }
        if matches!(self.phase, Phase::Live) {
            self.phase = Phase::AwaitingIdr(Awaiting::new(reason, now));
        }
        self.retry(now)
    }

    /// The viewer tick: the backoff's next request while an unanswered IDR is
    /// awaited, or the stall watchdog's while live. Returns what was sent.
    pub fn tick(&mut self, now: Instant, stalled: bool) -> Option<KeyframeReason> {
        match self.phase {
            Phase::Live if stalled => self
                .request(KeyframeReason::Stall, now)
                .then_some(KeyframeReason::Stall),
            Phase::AwaitingIdr(awaiting) if !awaiting.answered => {
                self.retry(now).then_some(awaiting.reason)
            }
            Phase::Live
            | Phase::AwaitingIdr(_)
            | Phase::Paused
            | Phase::HostUnavailable
            | Phase::Failed => None,
        }
    }

    /// An IDR's header was read: the host answered, so the timer waits for it
    /// instead of asking again. The hold and the backoff still apply to other
    /// requests until it reaches the sink.
    pub fn on_idr_arriving(&mut self) {
        if let Phase::AwaitingIdr(awaiting) = &mut self.phase {
            awaiting.answered = true;
        }
    }

    /// An IDR (or a JPEG picture) reached the sink: the host answered, so the
    /// backoff starts over.
    pub fn on_idr_received(&mut self, now: Instant) {
        if let Phase::AwaitingIdr(awaiting) = &mut self.phase {
            awaiting.backoff.reset();
            awaiting.answered = true;
            awaiting.not_before = now;
        }
    }

    /// The consumer took an IDR: presenting it brings the picture back.
    pub fn on_idr_handed(&mut self, generation: u64, frame_id: u64) {
        if let Phase::AwaitingIdr(awaiting) = &mut self.phase
            && awaiting.idr.is_none()
        {
            awaiting.idr = Some((generation, frame_id));
        }
    }

    /// The sink accepted a presentation.
    pub fn on_presented(&mut self, generation: u64, frame_id: u64) {
        self.failures.clear();
        if let Phase::AwaitingIdr(Awaiting {
            idr: Some((idr_generation, idr_frame)),
            ..
        }) = self.phase
            && generation == idr_generation
            && frame_id >= idr_frame
        {
            self.phase = Phase::Live;
        }
    }

    /// The host's `State`: `available` unless it is connecting or its capture
    /// is unavailable. A generation change while live, or available again,
    /// waits for the IDR the host sends by itself.
    pub fn on_host_state(&mut self, available: bool, new_generation: bool, now: Instant) {
        self.host_available = available;
        self.phase = match self.phase {
            phase @ (Phase::Failed | Phase::Paused) => phase,
            _ if !available => Phase::HostUnavailable,
            Phase::HostUnavailable => Phase::AwaitingIdr(Awaiting::held(now)),
            Phase::Live | Phase::AwaitingIdr(_) if new_generation => {
                Phase::AwaitingIdr(Awaiting::held(now))
            }
            phase @ (Phase::Live | Phase::AwaitingIdr(_)) => phase,
        };
    }

    pub fn pause(&mut self) {
        if !matches!(self.phase, Phase::Failed) {
            self.phase = Phase::Paused;
        }
    }

    /// The host answers `Resume` with an IDR.
    pub fn resume(&mut self, now: Instant) {
        if matches!(self.phase, Phase::Paused) {
            self.phase = if self.host_available {
                Phase::AwaitingIdr(Awaiting::held(now))
            } else {
                Phase::HostUnavailable
            };
        }
    }

    pub fn failed(&self) -> bool {
        matches!(self.phase, Phase::Failed)
    }

    /// How the overlay sees the decoder. Waiting for the first picture is not
    /// recovering.
    pub fn decoder_state(&self, presented_before: bool) -> DecoderState {
        match self.phase {
            Phase::Failed => DecoderState::Failed,
            Phase::AwaitingIdr(_) if presented_before => DecoderState::Recovering,
            Phase::Live | Phase::AwaitingIdr(_) | Phase::Paused | Phase::HostUnavailable => {
                DecoderState::Ok
            }
        }
    }

    pub fn requested(&self) -> u64 {
        self.requested
    }

    /// Records a decoder error; true once the limit is reached.
    fn decoder_failed(&mut self, now: Instant) -> bool {
        while self
            .failures
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) >= DECODER_FAILURE_WINDOW)
        {
            self.failures.pop_front();
        }
        self.failures.push_back(now);
        if self.failures.len() < DECODER_FAILURE_LIMIT {
            return false;
        }
        self.phase = Phase::Failed;
        tracing::warn!(
            target: "pb_mapper_desktop::frames",
            failures = self.failures.len(),
            "desktop_decoder_failed"
        );
        true
    }

    /// The next request of the awaited IDR, if its backoff allows one now.
    fn retry(&mut self, now: Instant) -> bool {
        let elapsed = self.interval_elapsed(now);
        let Phase::AwaitingIdr(awaiting) = &mut self.phase else {
            return false;
        };
        if !elapsed || now < awaiting.not_before {
            return false;
        }
        awaiting.answered = false;
        awaiting.not_before = now + awaiting.backoff.next_delay();
        self.sent(now)
    }

    fn interval_elapsed(&self, now: Instant) -> bool {
        self.last_request
            .is_none_or(|last| now.saturating_duration_since(last) >= KEYFRAME_MIN_INTERVAL)
    }

    fn sent(&mut self, now: Instant) -> bool {
        self.last_request = Some(now);
        self.requested += 1;
        true
    }
}
