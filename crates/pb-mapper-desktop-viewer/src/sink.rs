//! The viewer's video hand-off to exactly one native consumer: the network
//! read task pushes, the consumer's own thread pulls on a `Condvar`, never
//! through tokio. The sink is also the viewer's single enforcement point for
//! presentation: only a frame it handed out, of the current generation,
//! received less than `PRESENTED_FRESH` ago and newer than the last one, is
//! accepted and forwarded to the host, as input authorisation and nothing else.
//!
//! The queue keeps only what can still be decoded and shown in time:
//!
//! - an IDR supersedes everything queued before it, and a JPEG picture any
//!   older one;
//! - while only an IDR can be decoded (after an overflow, a new generation or
//!   a pause), predicted frames are dropped and one is asked for;
//! - when the head waited longer than `BACKLOG_AGE` behind enough units, the
//!   consumer fell behind: a backlog episode opens, an IDR is asked for and
//!   the fps cap learns of it, once. The queue is kept, and the consumer
//!   drains it, so a consumer back from a stall shows newer and newer
//!   pictures rather than a frozen one, until the IDR supersedes what is left.
//!   The episode ends with that IDR, or once the head is younger than half
//!   `BACKLOG_AGE`. No episode opens within `IDR_GRACE` of handing out an
//!   IDR, whose decode may be slow, nor before the consumer took its first:
//!   until then the wait is the hand-off to a consumer still attaching;
//! - when the queue overflows, it drops to the next IDR and one is asked for,
//!   at any time: the bound on memory and on the lag shown.
//!
//! The fps cap judges the consumer only from `IDR_GRACE` after its first IDR:
//! what queued during the hand-off and its decoder's start, and an overflow
//! then, are not its falling behind. The sink tells it what the consumer
//! takes: each unit handed out, each time the consumer found nothing, the
//! time from each hand-off to that unit's accepted presentation, and whether
//! it took an IDR within `IDR_GRACE`.
//!
//! Keyframe requests go through the viewer's recovery state machine and its
//! limiter, and the viewer tick runs the fps cap and the stall watchdog here.
//! One made while predicted frames are thrown away until the next IDR names
//! the last seq read, for a host that listed `keyframe_seq`, which then stops
//! sending them unless it sent an IDR after that seq.
use super::{
    DecoderInfo, InputError, IntervalStats, ViewerShared,
    fps_cap::{FpsCap, Observed},
    recovery::{Recovery, STALL_WATCHDOG},
    stats::PresentStats,
};
use crate::{
    KeyframeReason, QualityPreset, VideoCodec,
    protocol::{PRESENTED_FRESH, RECENT_FRAMES},
};
use std::{
    collections::VecDeque,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

/// Units queued at most; more means the consumer fell far behind.
const SINK_MAX_UNITS: usize = 32;
/// Bytes queued at most.
const SINK_MAX_BYTES: usize = 8 * 1024 * 1024;
/// A head older than this, with `BACKLOG_MIN_UNITS` queued, is a backlog;
/// one younger than half of it ends the backlog episode.
const BACKLOG_AGE: Duration = Duration::from_millis(250);
const BACKLOG_MIN_UNITS: usize = 3;
/// No backlog episode, and no fps cap probe failed by the queue, this soon
/// after an IDR was handed out, and no fps cap judgment this soon after the
/// first.
const IDR_GRACE: Duration = Duration::from_millis(500);
/// Longest decoder name kept for the overlay.
const DECODER_NAME_MAX: usize = 64;
/// Longest decoder failure text kept for the end message.
const DECODER_ERROR_MAX: usize = 160;
/// A detached sink has no session limits; this is the largest allowed.
const DETACHED_MAX_FPS: u32 = crate::video::MAX_FPS;
const _: () = assert!(
    crate::wire::MAX_PAYLOAD <= SINK_MAX_BYTES,
    "the largest unit fits an empty sink"
);
const _: () = assert!(
    BACKLOG_MIN_UNITS <= SINK_MAX_UNITS,
    "a backlog is reachable before overflow"
);
const _: () = assert!(
    RECENT_FRAMES as u128 * 1000 >= PRESENTED_FRESH.as_millis() * DETACHED_MAX_FPS as u128,
    "every unit handed out within PRESENTED_FRESH at the top frame rate is remembered"
);

/// One encoded access unit (or JPEG picture) as received.
#[derive(Debug)]
pub struct VideoUnit {
    pub seq: u64,
    pub generation: u64,
    pub frame_id: u64,
    pub codec: VideoCodec,
    pub width: u32,
    pub height: u32,
    pub keyframe: bool,
    pub duplicate: bool,
    /// The first unit after any drop, generation change or resume: the decoder
    /// drops what it still holds, restarts at this IDR and rebuilds only if
    /// the size changed. A session's codec is fixed, but a native decoder
    /// outlives its session: it also rebuilds when the next session's first
    /// IDR is of another codec.
    pub discontinuity: bool,
    pub pts_us: u64,
    pub bytes: bytes::Bytes,
    pub received_at: Instant,
}

#[derive(Debug)]
pub enum Pull {
    Unit(VideoUnit),
    /// The head needs this many bytes; it stays queued for a larger buffer.
    NeedCapacity(usize),
    Timeout,
    /// The viewer is paused: suspend stall checks and call again.
    Paused,
    /// The sink closed or this consumer was replaced: the consumer must exit.
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachError {
    Closed,
    AlreadyAttached,
}
impl std::fmt::Display for AttachError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Closed => "the desktop session's video has ended",
            Self::AlreadyAttached => "another consumer already takes this session's video",
        })
    }
}
impl std::error::Error for AttachError {}

/// A unit the consumer took, remembered to validate its presentation.
#[derive(Clone, Copy)]
struct Handed {
    generation: u64,
    frame_id: u64,
    seq: u64,
    received_at: Instant,
    handed_at: Instant,
}

/// The newest accepted presentation.
#[derive(Clone, Copy, Debug)]
pub(super) struct Presented {
    pub generation: u64,
    pub frame_id: u64,
    pub presented_at: Instant,
    pub received_at: Instant,
}
impl Presented {
    /// Whether this presentation still authorises input: the session streams a
    /// generation this frame belongs to, and both the frame and its
    /// presentation are recent.
    pub fn fresh(&self, streaming: bool, generation: u64, now: Instant) -> bool {
        streaming
            && self.generation == generation
            && now.saturating_duration_since(self.presented_at) < PRESENTED_FRESH
            && now.saturating_duration_since(self.received_at) < PRESENTED_FRESH
    }
}

/// What the viewer's status reads from the sink.
pub(super) struct SinkStats {
    pub presented: Option<Presented>,
    pub presented_fps: f32,
    pub present_interval: IntervalStats,
    pub viewer_ms: Option<u32>,
    /// Units the sink discarded without handing them out.
    pub discarded: u64,
    /// Backlog episodes and overflow drops.
    pub backlog_drops: u64,
    pub keyframes_requested: u64,
    pub decoder: DecoderInfo,
}

struct SinkState {
    queue: VecDeque<VideoUnit>,
    bytes: usize,
    generation: u64,
    /// Only an IDR can be decoded next.
    wait_key: bool,
    /// The next IDR handed out carries `discontinuity`.
    next_discontinuity: bool,
    /// The encoded size of the last keyframe in this generation.
    last_size: Option<(u32, u32)>,
    /// When the consumer last took an IDR.
    idr_pulled_at: Option<Instant>,
    /// When it took its first, which starts its decoder.
    first_idr_pulled_at: Option<Instant>,
    handed: VecDeque<Handed>,
    presented: Option<Presented>,
    recovery: Recovery,
    fps_cap: FpsCap,
    present: PresentStats,
    discarded: u64,
    /// A backlog episode is open: an IDR was asked for, and the queue drains
    /// until it arrives or the head is fresh again.
    backlog: bool,
    /// Backlog episodes and overflow drops.
    backlog_drops: u64,
    /// The name and hardware flag the consumer reported; the state comes
    /// from `recovery`.
    decoder: DecoderInfo,
    /// The text of the consumer's last `failed`.
    decoder_error: String,
}
impl SinkState {
    fn new(epoch: Instant, max_fps: u32, fps_override: bool) -> Self {
        Self {
            queue: VecDeque::new(),
            bytes: 0,
            generation: 0,
            wait_key: true,
            next_discontinuity: true,
            last_size: None,
            idr_pulled_at: None,
            first_idr_pulled_at: None,
            handed: VecDeque::with_capacity(RECENT_FRAMES),
            presented: None,
            recovery: Recovery::default(),
            fps_cap: FpsCap::new(epoch, max_fps, fps_override),
            present: PresentStats::new(epoch),
            discarded: 0,
            backlog: false,
            backlog_drops: 0,
            decoder: DecoderInfo::default(),
            decoder_error: String::new(),
        }
    }
    /// Drops everything queued, which ends a backlog episode, and returns how
    /// many units that was.
    fn clear(&mut self) -> u64 {
        let dropped = self.queue.len() as u64;
        self.queue.clear();
        self.bytes = 0;
        self.discarded += dropped;
        self.backlog = false;
        if dropped > 0 {
            self.fps_cap.on_cleared();
        }
        dropped
    }
    /// Everything queued belongs to an older picture chain: start over at an IDR.
    fn restart(&mut self) -> u64 {
        self.wait_key = true;
        self.next_discontinuity = true;
        self.last_size = None;
        self.clear()
    }
    fn enqueue(&mut self, unit: VideoUnit) {
        self.bytes += unit.bytes.len();
        self.queue.push_back(unit);
    }
    /// The consumer fell behind, outside a backlog episode: the head waited
    /// longer than `BACKLOG_AGE` with at least `BACKLOG_MIN_UNITS` queued
    /// (counting `arriving`), and the consumer last took an IDR at least
    /// `IDR_GRACE` ago.
    fn backlogged(&self, now: Instant, arriving: usize) -> bool {
        !self.backlog
            && self
                .idr_pulled_at
                .is_some_and(|at| now.saturating_duration_since(at) >= IDR_GRACE)
            && self.queue.len() + arriving >= BACKLOG_MIN_UNITS
            && self
                .queue
                .front()
                .is_some_and(|head| now.saturating_duration_since(head.received_at) > BACKLOG_AGE)
    }
    /// Whether a request for `reason` comes while predicted frames are of no
    /// use before the next IDR, so the host may stop sending them until it:
    /// the sink's own wait for one (a gap, an overflow, a new generation), a
    /// runner's after a gap or a failure, which drops them until its next
    /// keyframe, or a stall, after which the Linux runner rebuilds its
    /// pipeline at the next keyframe and the watchdog's decoder presents
    /// nothing. The host ends such a skip only at an IDR, so a decoder that
    /// keeps decoding is never sent a frame whose reference was skipped. A
    /// backlog episode keeps decoding its queue, and a user's request drops
    /// nothing.
    fn discarding(&self, reason: KeyframeReason) -> bool {
        match reason {
            KeyframeReason::User => false,
            KeyframeReason::Backlog => self.wait_key,
            KeyframeReason::Gap | KeyframeReason::DecoderError | KeyframeReason::Stall => true,
        }
    }
    /// The fps cap judges the consumer from `IDR_GRACE` after its first IDR;
    /// before then the queue holds the hand-off's wait and its decoder's start.
    fn judged(&self, now: Instant) -> bool {
        self.first_idr_pulled_at
            .is_some_and(|at| now.saturating_duration_since(at) >= IDR_GRACE)
    }
    /// The consumer still takes frames, but the oldest it took after the last
    /// presented one has waited `STALL_WATCHDOG`, and nothing was presented
    /// for as long.
    fn stalled(&self, now: Instant) -> bool {
        let Some(presented) = self
            .presented
            .filter(|presented| presented.generation == self.generation)
        else {
            return false;
        };
        if now.saturating_duration_since(presented.presented_at) < STALL_WATCHDOG {
            return false;
        }
        let mut waiting = self.handed.iter().rev().take_while(|handed| {
            handed.generation == presented.generation && handed.frame_id > presented.frame_id
        });
        let Some(newest) = waiting.next() else {
            return false;
        };
        let oldest = waiting.last().unwrap_or(newest);
        now.saturating_duration_since(newest.handed_at) < STALL_WATCHDOG
            && now.saturating_duration_since(oldest.handed_at) >= STALL_WATCHDOG
    }
}

pub struct VideoSink {
    state: parking_lot::Mutex<SinkState>,
    ready: parking_lot::Condvar,
    closed: AtomicBool,
    /// Written under the state lock, so a waiting `next` never misses it.
    paused: AtomicBool,
    /// 0 = none, else the attached consumer's token.
    attached: AtomicU64,
    /// Where accepted presentations and keyframe requests go. `Weak`, so a
    /// late native call never keeps a session alive.
    shared: Weak<ViewerShared>,
    /// Session start, for the trace.
    epoch: Instant,
}

/// Consumer tokens are never reused, so a stale consumer can never match.
static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

fn micros(epoch: Instant, at: Instant) -> u64 {
    pb_mapper_core::time::saturating_micros(at.saturating_duration_since(epoch))
}

impl VideoSink {
    fn new(shared: Weak<ViewerShared>, max_fps: u32, fps_override: bool) -> Self {
        let epoch = Instant::now();
        Self {
            state: parking_lot::Mutex::new(SinkState::new(epoch, max_fps, fps_override)),
            ready: parking_lot::Condvar::new(),
            closed: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            attached: AtomicU64::new(0),
            shared,
            epoch,
        }
    }

    /// `max_fps` is the session's `limits.max_fps`, which bounds the fps cap;
    /// with `fps_override` it is the cap's ceiling for every preset.
    pub(super) fn for_session(
        shared: Weak<ViewerShared>,
        max_fps: u32,
        fps_override: bool,
    ) -> Arc<Self> {
        Arc::new(Self::new(shared, max_fps, fps_override))
    }

    /// The single consumer of this sink: exactly one pops video.
    pub fn attach(self: &Arc<Self>) -> Result<VideoConsumer, AttachError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(AttachError::Closed);
        }
        let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
        self.attached
            .compare_exchange(0, token, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| AttachError::AlreadyAttached)?;
        Ok(VideoConsumer {
            sink: self.clone(),
            token,
        })
    }

    /// The read task. Never blocks. Units that cannot be decoded are dropped
    /// here, and the sink asks for an IDR; so are all queued when the queue
    /// overflows.
    pub(super) fn push(&self, unit: VideoUnit) {
        self.push_at(unit, Instant::now());
    }

    fn push_at(&self, mut unit: VideoUnit, now: Instant) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        let mut guard = self.state.lock();
        let state = &mut *guard;
        if self.paused.load(Ordering::Acquire) {
            // Sent before the host saw the pause; it resumes with an IDR.
            state.discarded += 1;
            return;
        }
        if unit.generation != state.generation {
            state.restart();
            state.generation = unit.generation;
            state.fps_cap.forget();
        }
        if unit.codec == VideoCodec::Jpeg {
            // Every JPEG stands alone: only the newest is worth showing.
            state.clear();
            state.wait_key = false;
            unit.discontinuity = std::mem::take(&mut state.next_discontinuity);
            state.recovery.on_idr_received(now);
        } else if unit.keyframe {
            // Independently decodable: whatever is queued is superseded.
            let superseded = state.clear();
            if superseded > 0 {
                tracing::debug!(
                    target: "pb_mapper_desktop::frames",
                    units = superseded,
                    "desktop_sink_superseded"
                );
            }
            state.wait_key = false;
            let resized = state
                .last_size
                .replace((unit.width, unit.height))
                .is_some_and(|previous| previous != (unit.width, unit.height));
            if resized {
                state.fps_cap.forget();
            }
            unit.discontinuity =
                std::mem::take(&mut state.next_discontinuity) || superseded > 0 || resized;
            state.recovery.on_idr_received(now);
        } else if state.wait_key {
            state.discarded += 1;
            self.request(state, KeyframeReason::Gap, now);
            return;
        } else if state.queue.len() >= SINK_MAX_UNITS
            || state.bytes + unit.bytes.len() > SINK_MAX_BYTES
        {
            // Checked first: an overflow drops the queue, so the same unit
            // never also opens a backlog episode over it.
            state.discarded += 1;
            self.overflow(state, now);
            return;
        } else if state.backlogged(now, 1) {
            self.open_backlog(state, now);
        }
        state.enqueue(unit);
        drop(guard);
        self.ready.notify_one();
    }

    /// The read task read an IDR's header: its payload is on the way, so the
    /// awaited IDR is answered now, not once its last byte lands. The timer
    /// then follows an IDR that takes longer than the hold or a backoff step
    /// to cross instead of asking for another.
    pub(super) fn idr_arriving(&self) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        self.state.lock().recovery.on_idr_arriving();
    }

    /// The consumer fell behind: ask for an IDR, which supersedes the queue
    /// when it lands, and let the fps cap know once it judges the consumer.
    /// The queue is kept: the consumer drains it meanwhile.
    fn open_backlog(&self, state: &mut SinkState, now: Instant) {
        state.backlog = true;
        state.backlog_drops += 1;
        if state.judged(now) {
            state.fps_cap.on_backlog();
        }
        tracing::debug!(
            target: "pb_mapper_desktop::frames",
            units = state.queue.len(),
            "desktop_sink_backlog"
        );
        self.request(state, KeyframeReason::Backlog, now);
    }

    /// The queue overflowed: drop it, wait for the next IDR and ask for one,
    /// and let the fps cap know once it judges the consumer.
    fn overflow(&self, state: &mut SinkState, now: Instant) {
        let units = state.restart();
        state.backlog_drops += 1;
        if state.judged(now) {
            state.fps_cap.on_backlog();
        }
        tracing::debug!(
            target: "pb_mapper_desktop::frames",
            units,
            "desktop_sink_overflow_drop"
        );
        self.request(state, KeyframeReason::Backlog, now);
    }

    /// Every host `State`. A new generation makes everything queued
    /// unshowable; recovery follows whether the host is `available`: not
    /// connecting, and its capture not unavailable.
    pub(super) fn on_state(&self, generation: u64, available: bool) {
        self.on_state_at(generation, available, Instant::now());
    }

    fn on_state_at(&self, generation: u64, available: bool, now: Instant) {
        let mut state = self.state.lock();
        let new_generation = state.generation != generation;
        if new_generation {
            state.restart();
            state.generation = generation;
            state.fps_cap.forget();
        }
        state.recovery.on_host_state(available, new_generation, now);
    }

    /// The session moved to a standby's connection, whose host session
    /// starts its own generations: whatever is queued belongs to the old
    /// one, and the next unit handed out is an IDR that carries a
    /// discontinuity. No presentation of the old session admits input, and
    /// recovery waits for the new session's state. Returns the fps cap in
    /// force, which the new session must hear again.
    pub(super) fn switch(&self) -> Option<u32> {
        let now = Instant::now();
        let mut state = self.state.lock();
        state.restart();
        state.generation = 0;
        state.presented = None;
        state.handed.clear();
        state.recovery.on_host_state(false, true, now);
        state.fps_cap.resend(now)
    }

    /// The viewer is hidden: drop the queue and wait for the IDR the host
    /// sends on resume. `next` returns `Paused`, so native stall checks stop;
    /// no keyframe is asked for, and the fps cap and the watchdog hold still.
    pub(super) fn pause(&self) {
        let mut state = self.state.lock();
        self.paused.store(true, Ordering::Release);
        state.restart();
        state.recovery.pause();
        drop(state);
        self.ready.notify_all();
    }

    pub(super) fn resume(&self) {
        let mut state = self.state.lock();
        self.paused.store(false, Ordering::Release);
        state.recovery.resume(Instant::now());
        drop(state);
        self.ready.notify_all();
    }

    /// Drop everything queued and wake a blocked consumer, which then exits.
    /// Public because the FFI closes a source the moment its session is torn
    /// down, before the session's own stop has finished.
    pub fn close(&self) {
        let mut state = self.state.lock();
        self.closed.store(true, Ordering::Release);
        state.clear();
        drop(state);
        self.ready.notify_all();
    }

    /// The display the viewer's window is on refreshes `fps` times a second
    /// now: the fps cap stays within it from the next tick.
    pub(super) fn set_display_fps(&self, fps: u32) {
        self.state.lock().fps_cap.set_display(fps);
    }

    /// The viewer tick (every 250 ms). Returns the fps the host should be
    /// capped at, when that changes; it is judged only while the session
    /// streams and is not paused, from `IDR_GRACE` after the consumer took its
    /// first IDR, and a probe under watch when that stops is taken back. A
    /// new display rate goes at the next tick in either case. Also
    /// re-requests an awaited IDR on its backoff, and runs the stall watchdog.
    pub(super) fn tick(
        &self,
        now: Instant,
        streaming: bool,
        direct: bool,
        quality: QualityPreset,
    ) -> Option<u32> {
        if self.closed.load(Ordering::Acquire) {
            return None;
        }
        let paused = self.paused.load(Ordering::Acquire);
        let mut guard = self.state.lock();
        let state = &mut *guard;
        let cap = if streaming && !paused && state.judged(now) {
            let observed = Observed {
                presented_fps: state.present.presented_fps(now),
                queued: state.queue.len(),
                head_wait: state.queue.front().map_or(Duration::ZERO, |head| {
                    now.saturating_duration_since(head.received_at)
                }),
                idr_recent: state
                    .idr_pulled_at
                    .is_some_and(|at| now.saturating_duration_since(at) < IDR_GRACE),
            };
            state.fps_cap.tick(now, observed, direct, quality)
        } else {
            state.fps_cap.freeze(now)
        };
        let stalled = !paused && state.stalled(now);
        if let Some(reason) = state.recovery.tick(now, stalled) {
            self.forward(reason, state.discarding(reason));
        }
        cap
    }

    /// The decoder failed `DECODER_FAILURE_LIMIT` times without showing a
    /// picture, so the session's video cannot recover: why it last failed,
    /// empty when the consumer did not say.
    pub(super) fn decoder_failure(&self) -> Option<String> {
        let state = self.state.lock();
        state.recovery.failed().then(|| state.decoder_error.clone())
    }

    /// The presentation that stamps new input, only while it is fresh.
    pub(super) fn presented_for_input(&self) -> Result<(u64, u64), InputError> {
        let shared = self.shared.upgrade().ok_or(InputError::Closed)?;
        let (streaming, generation) = {
            let state = shared.state.lock();
            (state.streaming(), state.generation())
        };
        if self.closed.load(Ordering::Acquire) {
            return Err(InputError::Closed);
        }
        match self.state.lock().presented {
            Some(presented) if presented.fresh(streaming, generation, Instant::now()) => {
                Ok((presented.generation, presented.frame_id))
            }
            _ => Err(InputError::NotFresh),
        }
    }

    pub(super) fn presented(&self) -> Option<Presented> {
        self.state.lock().presented
    }

    /// Ask the host for an IDR, through recovery and its limiter.
    pub(super) fn request_keyframe(&self, reason: KeyframeReason) -> bool {
        if self.closed.load(Ordering::Acquire) {
            return false;
        }
        self.request(&mut self.state.lock(), reason, Instant::now())
    }

    fn request(&self, state: &mut SinkState, reason: KeyframeReason, now: Instant) -> bool {
        if !state.recovery.request(reason, now) {
            return false;
        }
        self.forward(reason, state.discarding(reason));
        true
    }

    /// Under the sink lock: the outbound slots only ever follow it.
    fn forward(&self, reason: KeyframeReason, discarding: bool) {
        if let Some(shared) = self.shared.upgrade() {
            shared.outbound.keyframe(reason, discarding);
        }
    }

    pub(super) fn snapshot(&self, now: Instant) -> SinkStats {
        let mut state = self.state.lock();
        let decoder = DecoderInfo {
            state: state.recovery.decoder_state(state.presented.is_some()),
            ..state.decoder.clone()
        };
        SinkStats {
            presented: state.presented,
            presented_fps: state.present.presented_fps(now),
            present_interval: state.present.intervals(now),
            viewer_ms: state.present.viewer_ms(now),
            discarded: state.discarded,
            backlog_drops: state.backlog_drops,
            keyframes_requested: state.recovery.requested(),
            decoder,
        }
    }

    /// Take the head for the consumer, after the backlog check. `None` when
    /// nothing is ready.
    fn take(&self, state: &mut SinkState, now: Instant, capacity: usize) -> Option<Pull> {
        if state.backlogged(now, 0) {
            self.open_backlog(state, now);
        }
        let Some(head) = state.queue.front() else {
            state.fps_cap.on_starved();
            return None;
        };
        let len = head.bytes.len();
        if len > capacity {
            return Some(Pull::NeedCapacity(len));
        }
        let unit = state.queue.pop_front()?;
        state.bytes -= len;
        state.fps_cap.on_pull();
        if state.backlog
            && state.queue.front().is_none_or(|head| {
                now.saturating_duration_since(head.received_at) < BACKLOG_AGE / 2
            })
        {
            // Drained: the head is fresh again.
            state.backlog = false;
        }
        if state.handed.len() == RECENT_FRAMES {
            state.handed.pop_front();
        }
        state.handed.push_back(Handed {
            generation: unit.generation,
            frame_id: unit.frame_id,
            seq: unit.seq,
            received_at: unit.received_at,
            handed_at: now,
        });
        if unit.keyframe || unit.codec == VideoCodec::Jpeg {
            state.idr_pulled_at = Some(now);
            state.first_idr_pulled_at.get_or_insert(now);
            state.recovery.on_idr_handed(unit.generation, unit.frame_id);
        }
        Some(Pull::Unit(unit))
    }

    /// A sink with no session, for FFI and native tests. It validates
    /// presentations and forwards them nowhere.
    #[doc(hidden)]
    pub fn detached_for_test() -> Arc<Self> {
        Arc::new(Self::new(Weak::new(), DETACHED_MAX_FPS, false))
    }

    /// Feed a detached sink: the FFI's synthetic source and native tests.
    #[doc(hidden)]
    pub fn push_for_test(&self, unit: VideoUnit) {
        self.push(unit);
    }

    /// Pause or resume a detached sink, so a native consumer's `Paused`
    /// handling can run against the FFI's synthetic source.
    #[doc(hidden)]
    pub fn set_paused_for_test(&self, paused: bool) {
        if paused {
            self.pause();
        } else {
            self.resume();
        }
    }
}

/// The attached consumer. Dropping it detaches and wakes a blocked `next`.
pub struct VideoConsumer {
    sink: Arc<VideoSink>,
    token: u64,
}
impl VideoConsumer {
    fn current(&self) -> bool {
        !self.sink.closed.load(Ordering::Acquire)
            && self.sink.attached.load(Ordering::Acquire) == self.token
    }

    /// Blocks on the sink's `Condvar` only, never on tokio. While paused it
    /// waits `timeout`, then returns `Paused`. A head larger than `capacity`
    /// returns `NeedCapacity` and stays queued.
    pub fn next(&self, timeout: Duration, capacity: usize) -> Pull {
        let sink = &*self.sink;
        let deadline = Instant::now() + timeout;
        let mut state = sink.state.lock();
        loop {
            if !self.current() {
                return Pull::Closed;
            }
            if !sink.paused.load(Ordering::Acquire)
                && let Some(pull) = sink.take(&mut state, Instant::now(), capacity)
            {
                return pull;
            }
            if sink.ready.wait_until(&mut state, deadline).timed_out() {
                return if sink.closed.load(Ordering::Acquire) {
                    Pull::Closed
                } else if sink.paused.load(Ordering::Acquire) {
                    Pull::Paused
                } else {
                    Pull::Timeout
                };
            }
        }
    }

    /// The native renderer presented `(generation, frame_id)`. Accepted only
    /// for a frame this sink handed out, of the current generation, received
    /// less than `PRESENTED_FRESH` ago and newer than the last accepted one,
    /// while the viewer is not paused. An accepted presentation goes to the
    /// host as input authorisation; a rejected one goes nowhere.
    pub fn presented(&self, generation: u64, frame_id: u64) -> bool {
        self.presented_at(generation, frame_id, Instant::now())
    }

    fn presented_at(&self, generation: u64, frame_id: u64, now: Instant) -> bool {
        let sink = &*self.sink;
        let mut guard = sink.state.lock();
        let state = &mut *guard;
        let handed = state
            .handed
            .iter()
            .rev()
            .find(|handed| handed.generation == generation && handed.frame_id == frame_id)
            .copied();
        let Some(handed) = handed.filter(|handed| {
            self.current()
                && !sink.paused.load(Ordering::Acquire)
                && generation == state.generation
                && now.saturating_duration_since(handed.received_at) < PRESENTED_FRESH
                && state.presented.is_none_or(|presented| {
                    presented.generation != generation || frame_id > presented.frame_id
                })
        }) else {
            tracing::debug!(
                target: "pb_mapper_desktop::frames",
                generation,
                frame_id,
                "desktop_presentation_rejected"
            );
            return false;
        };
        state.presented = Some(Presented {
            generation,
            frame_id,
            presented_at: now,
            received_at: handed.received_at,
        });
        state
            .present
            .record(now, now.saturating_duration_since(handed.received_at));
        state
            .fps_cap
            .on_presented(now, now.saturating_duration_since(handed.handed_at));
        state.recovery.on_presented(generation, frame_id);
        tracing::trace!(
            target: "pb_mapper_desktop::frames",
            seq = handed.seq,
            received_us = micros(sink.epoch, handed.received_at),
            handed_us = micros(sink.epoch, handed.handed_at),
            presented_us = micros(sink.epoch, now),
            "desktop_frame_view"
        );
        // Under the sink lock, so input is never stamped with a presentation
        // the outbound slots have not seen yet.
        if let Some(shared) = sink.shared.upgrade() {
            shared.outbound.presented(generation, frame_id);
        }
        true
    }

    /// The decoder needs an independently decodable picture. The request goes
    /// through the viewer's recovery and its limiter; false means it was held
    /// back. Decoder errors go through `failed`.
    pub fn keyframe(&self, reason: KeyframeReason) -> bool {
        self.current() && self.sink.request_keyframe(reason)
    }

    /// The decoder failed: like `keyframe(DecoderError)`, which counts toward
    /// giving up on the video, plus why, which is logged and kept for the end
    /// message. At most 160 characters are kept.
    pub fn failed(&self, message: &str) -> bool {
        if !self.current() {
            return false;
        }
        let message: String = message.chars().take(DECODER_ERROR_MAX).collect();
        // Debug-formatted, as the lifecycle lines' details are: the decoder's
        // text may carry a newline, which must not break the log line.
        tracing::warn!(
            target: "pb_mapper_desktop::frames",
            event = "desktop_decoder_error",
            detail = ?message,
        );
        self.sink.state.lock().decoder_error = message;
        self.sink.request_keyframe(KeyframeReason::DecoderError)
    }

    /// The decoder in use, for the overlay. At most 64 characters are kept.
    pub fn report(&self, decoder: &str, hardware: bool) {
        let mut state = self.sink.state.lock();
        state.decoder.name = decoder.chars().take(DECODER_NAME_MAX).collect();
        state.decoder.hardware = Some(hardware);
    }

    /// Detach now, even while another thread is blocked in `next`: that call
    /// returns `Closed`, and the sink takes a new consumer at once. Idempotent;
    /// dropping the consumer does the same.
    pub fn detach(&self) {
        let _ =
            self.sink
                .attached
                .compare_exchange(self.token, 0, Ordering::AcqRel, Ordering::Acquire);
        // A `next` holds the lock from its check until it waits, so taking it
        // here means the notification cannot fall between the two.
        drop(self.sink.state.lock());
        self.sink.ready.notify_all();
    }

    /// `next` at `now`, without waiting.
    #[cfg(test)]
    fn pull_at(&self, now: Instant, capacity: usize) -> Option<Pull> {
        let sink = &*self.sink;
        let mut state = sink.state.lock();
        (self.current() && !sink.paused.load(Ordering::Acquire))
            .then(|| sink.take(&mut state, now, capacity))
            .flatten()
    }
}
impl Drop for VideoConsumer {
    fn drop(&mut self) {
        self.detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn video(generation: u64, frame_id: u64, keyframe: bool, received_at: Instant) -> VideoUnit {
        VideoUnit {
            seq: frame_id,
            generation,
            frame_id,
            codec: VideoCodec::H264,
            width: 16,
            height: 16,
            keyframe,
            duplicate: false,
            discontinuity: false,
            pts_us: 0,
            bytes: bytes::Bytes::from(vec![0; 10]),
            received_at,
        }
    }

    fn unit(generation: u64, frame_id: u64, len: usize) -> VideoUnit {
        VideoUnit {
            bytes: bytes::Bytes::from(vec![0; len]),
            ..video(generation, frame_id, frame_id == 1, Instant::now())
        }
    }

    fn pull(consumer: &VideoConsumer) -> VideoUnit {
        match consumer.next(Duration::ZERO, 1 << 20) {
            Pull::Unit(unit) => unit,
            other => panic!("expected a unit, got {other:?}"),
        }
    }

    #[test]
    fn single_consumer_need_capacity_keeps_unit_and_close_wakes() {
        let sink = VideoSink::detached_for_test();
        let consumer = sink.attach().unwrap();
        assert_eq!(sink.attach().err(), Some(AttachError::AlreadyAttached));

        sink.push(unit(1, 1, 1000));
        sink.push(unit(1, 2, 10));
        assert!(matches!(
            consumer.next(Duration::ZERO, 999),
            Pull::NeedCapacity(1000)
        ));
        assert!(matches!(
            consumer.next(Duration::ZERO, 1000),
            Pull::Unit(VideoUnit { frame_id: 1, .. })
        ));
        assert!(matches!(
            consumer.next(Duration::ZERO, 1000),
            Pull::Unit(VideoUnit { frame_id: 2, .. })
        ));
        assert!(matches!(
            consumer.next(Duration::from_millis(5), 1000),
            Pull::Timeout
        ));

        // Detaching frees the sink for the next consumer.
        drop(consumer);
        let consumer = sink.attach().unwrap();

        // A consumer blocked in `next` returns once the sink closes, long
        // before its 5 s timeout.
        let blocked = std::thread::spawn(move || {
            let started = Instant::now();
            let pulled = consumer.next(Duration::from_secs(5), 1000);
            (pulled, started.elapsed())
        });
        std::thread::sleep(Duration::from_millis(50));
        let closed_at = Instant::now();
        sink.close();
        let (pulled, _) = blocked.join().unwrap();
        assert!(matches!(pulled, Pull::Closed));
        assert!(closed_at.elapsed() < Duration::from_secs(1));
        assert_eq!(sink.attach().err(), Some(AttachError::Closed));
    }

    #[test]
    fn presentation_requires_handed_current_fresh_monotonic() {
        let sink = VideoSink::detached_for_test();
        let consumer = sink.attach().unwrap();
        for frame_id in 1..=3 {
            sink.push(unit(1, frame_id, 10));
        }
        let first = pull(&consumer);
        assert!(first.keyframe && first.discontinuity);
        // Never handed out.
        assert!(!consumer.presented(1, 2));
        pull(&consumer);
        pull(&consumer);
        assert!(consumer.presented(1, 2));
        // Not newer than the last accepted presentation.
        assert!(!consumer.presented(1, 2));
        assert!(!consumer.presented(1, 1));
        assert!(consumer.presented(1, 3));

        // Received longer than PRESENTED_FRESH ago.
        let mut old = unit(1, 4, 10);
        old.received_at = Instant::now()
            .checked_sub(PRESENTED_FRESH + Duration::from_millis(1))
            .unwrap();
        sink.push(old);
        pull(&consumer);
        assert!(!consumer.presented(1, 4));

        // An older generation: its frames were handed but are not current.
        sink.push(unit(1, 5, 10));
        pull(&consumer);
        sink.on_state(2, true);
        assert!(!consumer.presented(1, 5));

        // Paused: nothing is accepted, not even a frame handed just before.
        sink.push(unit(2, 1, 10));
        pull(&consumer);
        sink.pause();
        assert!(!consumer.presented(2, 1));
        sink.resume();
        assert!(consumer.presented(2, 1));
        assert!(
            sink.presented()
                .is_some_and(|p| (p.generation, p.frame_id) == (2, 1))
        );
    }

    /// A sink on a synthetic clock, streaming generation 1, and its consumer.
    struct Clocked {
        sink: Arc<VideoSink>,
        consumer: VideoConsumer,
        start: Instant,
    }
    impl Clocked {
        fn new() -> Self {
            let sink = VideoSink::detached_for_test();
            let consumer = sink.attach().unwrap();
            let start = Instant::now();
            sink.on_state_at(1, true, start);
            Self {
                sink,
                consumer,
                start,
            }
        }
        fn at(&self, millis: u64) -> Instant {
            self.start + Duration::from_millis(millis)
        }
        /// A unit received at `millis`, pushed then.
        fn push(&self, frame_id: u64, keyframe: bool, millis: u64) {
            let at = self.at(millis);
            self.sink.push_at(video(1, frame_id, keyframe, at), at);
        }
        fn pull(&self, millis: u64) -> Option<VideoUnit> {
            match self.consumer.pull_at(self.at(millis), 1 << 20) {
                Some(Pull::Unit(unit)) => Some(unit),
                None => None,
                Some(other) => panic!("expected a unit, got {other:?}"),
            }
        }
        fn pulled(&self, millis: u64) -> Option<u64> {
            self.pull(millis).map(|unit| unit.frame_id)
        }
        fn presented(&self, frame_id: u64, millis: u64) -> bool {
            self.consumer.presented_at(1, frame_id, self.at(millis))
        }
        fn tick(&self, millis: u64) -> Option<u32> {
            self.sink
                .tick(self.at(millis), true, true, QualityPreset::Balanced)
        }
        /// Backlog episodes and drops, and keyframes asked for.
        fn counts(&self) -> (u64, u64) {
            let stats = self.sink.snapshot(self.start);
            (stats.backlog_drops, stats.keyframes_requested)
        }
        /// The awaited IDR, if any, was presented.
        fn live(&self) -> bool {
            self.sink.state.lock().recovery.live()
        }
    }

    /// A consumer that fell behind drains the queue in order while the IDR
    /// asked for is on its way, instead of freezing until it lands; the IDR
    /// then supersedes what is left. One request and one word to the fps cap
    /// per episode.
    #[test]
    fn an_age_backlog_drains_while_one_idr_is_asked_for() {
        let clock = Clocked::new();

        // Streaming, with the first IDR shown.
        clock.push(1, true, 0);
        assert!(clock.pull(0).is_some_and(|unit| unit.discontinuity));
        assert!(clock.presented(1, 0));
        assert!(clock.live());

        // A burst of fresh units is not a backlog, however many.
        for frame_id in 2..=9 {
            clock.push(frame_id, false, 1000);
        }
        for frame_id in 2..=9 {
            assert_eq!(clock.pulled(1010), Some(frame_id));
        }
        assert!(clock.presented(9, 1010));

        // Within IDR_GRACE of handing out an IDR, old units wait for the
        // consumer; once it passed, a backlog episode opens at push: an IDR
        // is asked for, and the queue is kept.
        clock.push(10, true, 2000);
        assert_eq!(clock.pulled(2000), Some(10));
        assert!(clock.presented(10, 2000));
        clock.push(11, false, 2000);
        clock.push(12, false, 2000);
        clock.push(13, false, 2300);
        assert_eq!(clock.counts(), (0, 0));
        clock.push(14, false, 2600);
        assert_eq!(clock.counts(), (1, 1));
        // Units go on queueing behind it, and none asks again.
        clock.push(15, false, 2650);
        assert_eq!(clock.counts(), (1, 1));
        // The fps cap learned of it.
        assert_eq!(clock.tick(3099), Some(30));

        // The consumer drains the queue in order. Its pictures are accepted,
        // but they do not end the recovery, which waits for the IDR.
        assert_eq!(clock.pulled(3100), Some(11));
        assert!(clock.presented(11, 3100));
        assert!(!clock.live());
        clock.push(16, false, 3150);
        assert_eq!(clock.counts(), (1, 1));

        // The IDR supersedes what is left and says so, which ends the
        // episode; presenting it ends the recovery.
        clock.push(17, true, 3200);
        let idr = clock.pull(3200).unwrap();
        assert!(idr.frame_id == 17 && idr.keyframe && idr.discontinuity);
        assert_eq!(clock.pulled(3200), None);
        assert!(!clock.live());
        assert!(clock.presented(17, 3210));
        assert!(clock.live());
        // The fps cap was told once: nothing lowers it again.
        assert_eq!(clock.tick(4100), None);

        // The age rule also runs when the consumer pulls, from IDR_GRACE
        // after the IDR: a second episode and a second request, and the
        // consumer still gets the head.
        for frame_id in 18..=20 {
            clock.push(frame_id, false, 4200);
        }
        clock.push(21, false, 4790);
        assert_eq!(clock.pulled(4800), Some(18));
        assert_eq!(clock.counts(), (2, 2));
        // It ends once the head is younger than half the backlog age, so the
        // next backlog is another episode; its request waits for the
        // limiter.
        assert_eq!(clock.pulled(4800), Some(19));
        assert_eq!(clock.pulled(4800), Some(20));
        clock.push(22, false, 4800);
        clock.push(23, false, 4800);
        assert_eq!(clock.pulled(5100), Some(21));
        assert_eq!(clock.counts(), (3, 2));
    }

    /// The queue's bound is unchanged: past 32 units it drops to the next
    /// IDR, discards predicted frames until one comes, and asks again after
    /// 0.5, 1, 2, 4 and 4 s.
    #[test]
    fn overflow_drops_to_the_next_idr_with_limiter_backoff() {
        let clock = Clocked::new();
        clock.push(1, true, 0);
        assert!(clock.pull(0).is_some());
        assert!(clock.presented(1, 0));

        for frame_id in 2..=33 {
            clock.push(frame_id, false, 1000);
        }
        assert_eq!(clock.counts(), (0, 0));
        clock.push(34, false, 1000);
        assert_eq!(clock.counts(), (1, 1));
        assert_eq!(clock.pulled(1000), None);
        clock.push(35, false, 1050);
        assert_eq!(clock.pulled(1050), None);
        assert_eq!(clock.counts(), (1, 1));
        // The drop also capped fps.
        assert_eq!(clock.tick(1499), Some(30));
        for (quiet, due) in [
            (1499, 1500),
            (2499, 2500),
            (4499, 4500),
            (8499, 8500),
            (12_499, 12_500),
        ] {
            let (_, before) = clock.counts();
            clock.tick(quiet);
            assert_eq!(clock.counts().1, before);
            clock.tick(due);
            assert_eq!(clock.counts().1, before + 1);
        }

        clock.push(36, true, 12_600);
        let idr = clock.pull(12_600).unwrap();
        assert!(idr.frame_id == 36 && idr.discontinuity);
        assert!(!clock.live());
        assert!(clock.presented(36, 12_610));
        assert!(clock.live());
    }

    /// Under backlog the cap follows what the consumer takes, measured from
    /// its pulls, rather than halving from what it presented: 25 fps
    /// arriving, a consumer that takes one unit every 125 ms and presents it
    /// 120 ms later.
    #[test]
    fn the_cap_follows_what_the_consumer_takes_under_backlog() {
        let clock = Clocked::new();
        let mut presenting = VecDeque::new();
        let mut caps = Vec::new();
        for millis in 0..=1500u64 {
            if millis.is_multiple_of(40) {
                clock.push(millis / 40 + 1, millis == 0, millis);
            }
            if presenting.front().is_some_and(|(_, due)| *due == millis)
                && let Some((frame_id, _)) = presenting.pop_front()
            {
                assert!(clock.presented(frame_id, millis));
            }
            if millis.is_multiple_of(125) {
                let unit = clock.pull(millis).unwrap();
                presenting.push_back((unit.frame_id, millis + 120));
            }
            if millis.is_multiple_of(250) && millis > 0 {
                caps.push(clock.tick(millis));
            }
        }
        // The consumer is judged from 500 ms, where the take opened a
        // backlog episode: presentations halve the cap, with nothing measured
        // yet. A second of busy pulls (8 a second) then takes it to 90% of
        // that, where presentations alone could only halve it again, to 15.
        assert_eq!(
            caps,
            [None, Some(30), None, None, None, Some(7)],
            "{caps:?}"
        );
    }

    /// What the consumer took of one picture is not held against another:
    /// after a new picture size, or a new generation whether its `State` or
    /// its first unit comes first, raises take full steps again instead of
    /// probing just above the capacity measured before.
    #[test]
    fn a_new_picture_or_generation_forgets_the_capacity() {
        #[derive(Clone, Copy, Debug)]
        enum Change {
            None,
            Resize,
            State,
            Unit,
        }
        /// The consumer above until the cap is 7, for a capacity of 8 a
        /// second; then from 1510 ms an IDR with `change` and units at 8 a
        /// second, each taken at once and presented 120 ms later. The first
        /// raise after that, and when.
        fn first_raise(change: Change) -> (u64, u32) {
            let clock = Clocked::new();
            let (generation, size) = match change {
                Change::None => (1, 16),
                Change::Resize => (1, 32),
                Change::State | Change::Unit => (2, 16),
            };
            let mut presenting = VecDeque::new();
            for millis in 0..=6000u64 {
                if millis < 1510 && millis.is_multiple_of(40) {
                    clock.push(millis / 40 + 1, millis == 0, millis);
                }
                if millis == 1510 && matches!(change, Change::State) {
                    clock.sink.on_state_at(2, true, clock.at(millis));
                }
                let changed = millis
                    .checked_sub(1510)
                    .filter(|since| since.is_multiple_of(125));
                if let Some(since) = changed {
                    let at = clock.at(millis);
                    let mut unit = video(generation, 100 + since / 125, since == 0, at);
                    (unit.width, unit.height) = (size, size);
                    clock.sink.push_at(unit, at);
                }
                if presenting.front().is_some_and(|(_, _, due)| *due == millis)
                    && let Some((generation, frame_id, _)) = presenting.pop_front()
                {
                    clock
                        .consumer
                        .presented_at(generation, frame_id, clock.at(millis));
                }
                let pull = if millis < 1510 {
                    millis.is_multiple_of(125)
                } else {
                    changed.is_some()
                };
                if pull {
                    let unit = clock.pull(millis).unwrap();
                    presenting.push_back((unit.generation, unit.frame_id, millis + 120));
                    if millis >= 1510 {
                        // It keeps up: the next pull finds nothing.
                        assert!(clock.pull(millis).is_none());
                    }
                }
                if millis.is_multiple_of(250) && millis > 0 {
                    let cap = clock.tick(millis);
                    if millis == 1500 {
                        assert_eq!(cap, Some(7), "{change:?}");
                    } else if millis > 1500
                        && let Some(cap) = cap
                    {
                        return (millis, cap);
                    }
                }
            }
            panic!("no raise after {change:?}");
        }

        // The same picture keeps the capacity: 3 s after the queue is short,
        // a probe of a tenth of it.
        assert_eq!(first_raise(Change::None), (4750, 8));
        // Another forgets it: a full step at a ceiling of 60.
        for change in [Change::Resize, Change::State, Change::Unit] {
            assert_eq!(first_raise(change), (4750, 17), "{change:?}");
        }
    }

    /// A unit that both overflows the queue and finds its head too old is one
    /// overflow: the queue goes, and no backlog episode opens over it.
    #[test]
    fn an_overflow_is_not_also_a_backlog_episode() {
        let clock = Clocked::new();
        clock.push(1, true, 0);
        assert!(clock.pull(0).is_some());
        // Within IDR_GRACE of the IDR, 32 units queue behind its decode.
        for frame_id in 2..=33 {
            clock.push(frame_id, false, 100);
        }
        assert_eq!(clock.counts(), (0, 0));
        // Past it, the next overflows with the head 500 ms old.
        clock.push(34, false, 600);
        assert_eq!(clock.counts(), (1, 1));
        assert_eq!(clock.pulled(600), None);
    }

    /// Which requests come while predicted frames are thrown away until the
    /// next IDR: an age backlog's only while the sink itself waits for one,
    /// as after an overflow; a user's never.
    #[test]
    fn requests_that_drop_predicted_frames_are_told_apart() {
        use KeyframeReason::{Backlog, DecoderError, Gap, Stall, User};
        let mut state = SinkState::new(Instant::now(), 60, false);
        assert!(state.wait_key);
        for (reason, discarding) in [
            (Gap, true),
            (DecoderError, true),
            (Stall, true),
            (Backlog, true),
            (User, false),
        ] {
            assert_eq!(state.discarding(reason), discarding, "{reason:?}");
        }
        state.wait_key = false;
        assert!(!state.discarding(Backlog));
        assert!(!state.discarding(User));
        assert!(state.discarding(Gap) && state.discarding(Stall));
    }

    /// The session streams before its consumer attaches, and the consumer's
    /// decoder takes a while to start: neither is the consumer falling behind.
    #[test]
    fn a_starting_consumer_has_no_backlog() {
        // 60 fps from an IDR at 0 ms. The consumer attaches at `attach` ms and
        // takes the IDR, starts its decoder for `start` ms, then takes a unit
        // every 8 ms, twice the rate. Returns the backlog drops, and what the
        // ticks up to 1 s capped.
        fn run(attach: u64, start: u64) -> (u64, Vec<Option<u32>>) {
            let sink = VideoSink::detached_for_test();
            let begin = Instant::now();
            let at = |millis: u64| begin + Duration::from_millis(millis);
            sink.on_state_at(1, true, at(0));
            let mut consumer = None;
            let mut caps = Vec::new();
            for millis in 0..=1000u64 {
                if millis.is_multiple_of(16) {
                    let frame_id = millis / 16 + 1;
                    sink.push_at(video(1, frame_id, frame_id == 1, at(millis)), at(millis));
                }
                if millis == attach {
                    let attached = sink.attach().unwrap();
                    assert!(attached.pull_at(at(millis), 1 << 20).is_some());
                    consumer = Some(attached);
                } else if let Some(consumer) = &consumer
                    && millis >= attach + start
                    && (millis - attach - start).is_multiple_of(8)
                {
                    consumer.pull_at(at(millis), 1 << 20);
                }
                if millis.is_multiple_of(250) && millis > 0 {
                    caps.push(sink.tick(at(millis), true, true, QualityPreset::Balanced));
                }
            }
            (sink.snapshot(begin).backlog_drops, caps)
        }

        // Attached 450 ms late behind 28 units, none dropped for their age;
        // they are still queued on two ticks while it catches up.
        assert_eq!(run(450, 60), (0, vec![None; 4]));
        // A decoder starting for 350 ms overflows the queue late in its grace.
        assert_eq!(run(200, 350), (1, vec![None; 4]));
    }
}
