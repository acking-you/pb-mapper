//! Thread C: the one desktop-bound thread of a host session. It owns the
//! backend (capture, encoder, input injection and the desktop binding), the
//! capture pacer and the cursor sampler. Every iteration drains the input lane
//! ahead of and after its single backend capture call, so input never waits
//! behind capture or encode, and nothing queued before a stop is executed.
//!
//! Input is authorised only by `AuthLedger`, which only a validated
//! presentation advances. Capture, receipts and cursor sampling renew nothing.

mod capture;
mod control;
mod cursor;
mod displays;
mod hold;
mod modes;
mod slots;
mod stills;
#[cfg(test)]
mod tests;
mod throughput;
mod window;

// The privileged helper's worker samples and looks at the pointer as thread
// C does.
pub(crate) use self::cursor::{CURSOR_INTERVAL, CURSOR_MIN, SHAPE_LATE, SHAPE_LOOK};
use self::{
    capture::unavailable_reason,
    cursor::{CursorEcho, ShapeLook},
    hold::{DragHold, LeftPress},
    slots::ViewerSlot,
    throughput::ThroughputCap,
    window::{Window, WindowStats},
};
use crate::{
    Backend, ControlAdmission, ControlLease, CursorShape, Description, DesktopContext, ModeList,
    Result, VideoCodec, VideoLimits, VideoSize, Waker,
    input::held::Held,
    lane::LaneCommand,
    modes::ModeCommand,
    pacer::Pacer,
    protocol::{
        DisplayList, MAX_VIEWERS, NoticeCode, PeerColor, PeerSlot, SessionState, StateReason,
    },
    scheduler::{Waiter, Wake},
    shared::{EngineState, PeerCursorSnapshot, Policy, SessionShared},
    timer::TimerResolution,
};
use std::{
    collections::VecDeque,
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

/// Thread C's time. Sessions run on `Monotonic`; tests step their own.
pub(crate) trait Clock: Send + 'static {
    fn now(&self) -> Instant;
}
/// The monotonic clock.
pub(crate) struct Monotonic;
impl Clock for Monotonic {
    #[inline]
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// An H.265 encoder failed in this process.
static H265_FAILED: AtomicBool = AtomicBool::new(false);

/// Whether an H.265 encoder failed in this process: the host offers H.265 no
/// more, and its viewers reconnect to H.264.
pub(crate) fn h265_failed() -> bool {
    H265_FAILED.load(Ordering::Acquire)
}

/// Units waiting in the hand-off for send credit at which a tick is skipped:
/// transport backpressure.
pub(crate) const TRANSPORT_GATE: usize = 2;
pub(crate) use pb_mapper_desktop_codec::pipeline::ENCODER_DEPTH;
const CONTEXT_CHECK_INTERVAL: Duration = Duration::from_millis(100);
/// How long the desktop counts as active after an input thread C injected or
/// a new picture it produced: until then, a pull source whose tick found
/// nothing new is asked again at its drain interval, and after it once a
/// period, so a still desktop costs no more capture calls than the grid.
const HOT_WINDOW: Duration = Duration::from_millis(250);
/// How long a lock notice stays in the published state.
const NOTICE_TTL: Duration = Duration::from_secs(5);

/// One viewer slot's configuration inside a shared room.
#[derive(Clone)]
pub(crate) struct RoomSlotConfig {
    pub shared: Arc<SessionShared>,
    pub color: PeerColor,
    pub limits: VideoLimits,
    pub cursor_shapes: bool,
    pub peer_cursors: bool,
    /// Both ends listed `display_switch`: the viewer reads the host's
    /// displays.
    pub display_switch: bool,
    /// The connection this one takes the slot over from: a standby its
    /// viewer resumed, which keeps the control it had, and with it the
    /// admission lease, once its held input is released.
    pub succeeds: Option<u64>,
}

/// Mutable slot membership and negotiated codec published from the acceptor to thread C.
pub(crate) struct RoomWorkerState {
    pub codec: VideoCodec,
    /// `(conn_id, config)` per slot; monotonic `conn_id` ensures thread C
    /// notices a slot replacement even between two iterations.
    pub slots: [Option<(u64, RoomSlotConfig)>; MAX_VIEWERS],
}

/// State shared between the host's room coordinator and thread C.
pub(crate) struct RoomShared {
    pub cancel: CancellationToken,
    pub wake: Wake,
    pub policy: Arc<Policy>,
    pub peer_cursors: Arc<tokio::sync::watch::Sender<PeerCursorSnapshot>>,
    restore_requested: AtomicBool,
    pub epoch: AtomicU64,
    pub state: parking_lot::Mutex<RoomWorkerState>,
}
impl RoomShared {
    pub fn new(policy: Arc<Policy>, codec: VideoCodec) -> Arc<Self> {
        Arc::new(Self {
            cancel: CancellationToken::new(),
            wake: Wake::new(),
            policy,
            peer_cursors: Arc::new(tokio::sync::watch::Sender::new(
                PeerCursorSnapshot::default(),
            )),
            restore_requested: AtomicBool::new(false),
            epoch: AtomicU64::new(1),
            state: parking_lot::Mutex::new(RoomWorkerState {
                codec,
                slots: std::array::from_fn(|_| None),
            }),
        })
    }

    pub fn request_restore(&self) {
        self.restore_requested.store(true, Ordering::Release);
        self.wake.notify();
    }

    pub fn set_codec(&self, codec: VideoCodec) {
        let mut state = self.state.lock();
        state.codec = codec;
        self.epoch.fetch_add(1, Ordering::Release);
    }

    pub fn set_slot(&self, slot: PeerSlot, conn_id: u64, config: RoomSlotConfig) {
        let mut state = self.state.lock();
        state.slots[slot.index()] = Some((conn_id, config));
        self.epoch.fetch_add(1, Ordering::Release);
    }

    pub fn clear_slot(&self, slot: PeerSlot, conn_id: u64) {
        let mut state = self.state.lock();
        if state.slots[slot.index()]
            .as_ref()
            .is_some_and(|(id, _)| *id == conn_id)
        {
            state.slots[slot.index()] = None;
            self.epoch.fetch_add(1, Ordering::Release);
        }
    }

    #[cfg(test)]
    pub fn single(shared: &Arc<SessionShared>, config: &WorkerConfig) -> Arc<Self> {
        let mut slots: [Option<(u64, RoomSlotConfig)>; MAX_VIEWERS] = std::array::from_fn(|_| None);
        slots[shared.slot.index()] = Some((
            1,
            RoomSlotConfig {
                shared: shared.clone(),
                color: PeerColor::default(),
                limits: config.limits,
                cursor_shapes: config.cursor_shapes,
                peer_cursors: false,
                display_switch: config.display_switch,
                succeeds: None,
            },
        ));
        Arc::new(Self {
            cancel: shared.cancel.clone(),
            wake: shared.wake.clone(),
            policy: shared.policy.clone(),
            peer_cursors: shared.peer_cursors.clone(),
            restore_requested: AtomicBool::new(false),
            epoch: AtomicU64::new(1),
            state: parking_lot::Mutex::new(RoomWorkerState {
                codec: config.codec,
                slots,
            }),
        })
    }
}

/// What a session's thread C is started with.
#[cfg(test)]
pub(crate) struct WorkerConfig {
    pub codec: VideoCodec,
    /// The viewer's bounds; `max_fps` is the encoder's nominal rate for the
    /// whole session.
    pub limits: VideoLimits,
    pub admission: Option<Arc<dyn ControlAdmission>>,
    /// Both ends listed `cursor_shape`: C asks the backend for the shape.
    pub cursor_shapes: bool,
    /// Both ends listed `display_switch`: C keeps the host's displays listed.
    pub display_switch: bool,
}

pub(crate) struct RoomStart {
    pub room: Arc<RoomShared>,
    pub admission: Option<Arc<dyn ControlAdmission>>,
}

/// How thread C ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WorkerExit {
    /// `shared.cancel` ended it.
    Cancelled,
    /// The backend failed for good (no backend, a lost helper or an
    /// unrecoverable encoder); the session ends with `Stopped{capture_failed}`.
    CaptureFailed(String),
    /// The operating system withdrew capture consent. Ends this session without reconnecting.
    CaptureEnded(String),
}

impl WorkerExit {
    fn capture_error(failure: io::Error) -> Self {
        if capture_consent_ended(&failure) {
            Self::CaptureEnded(failure.to_string())
        } else {
            Self::CaptureFailed(failure.to_string())
        }
    }
}

fn capture_consent_ended(failure: &io::Error) -> bool {
    crate::failure_kind(failure) == Some(crate::FailureKind::ConsentRevoked)
        || crate::missing_permission(failure) == Some(crate::Permission::ScreenCapture)
}

/// Thread C of one session. It exits on `shared.cancel` or fatally; `exited`
/// reports which, once it has also dropped its backend. Dropping the handle
/// ends the session, so thread C never outlives it.
pub(crate) struct WorkerHandle {
    join: Option<tokio::task::JoinHandle<WorkerExit>>,
    exit: Option<WorkerExit>,
    cancel: CancellationToken,
    wake: Wake,
}
impl Drop for WorkerHandle {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.wake.notify();
    }
}
impl WorkerHandle {
    /// Cancel-safe, and repeatable after the worker has exited.
    pub async fn exited(&mut self) -> WorkerExit {
        if let Some(join) = &mut self.join {
            let exit = join
                .await
                .unwrap_or_else(|failure| WorkerExit::CaptureFailed(failure.to_string()));
            self.join = None;
            self.exit = Some(exit);
        }
        self.exit.clone().unwrap_or(WorkerExit::Cancelled)
    }
}

/// Thread C before its session: it builds the backend at once, so that the
/// host can ask what it captures and encodes before it answers the viewer,
/// then waits for `start`. Dropped unstarted, it drops the backend on its own
/// thread.
pub(crate) struct Prepared {
    /// The backend's description, H.265 unprobed: the display that sizes the
    /// first IDR, and the capabilities. Nothing arrives when it could not be
    /// built.
    pub description: oneshot::Receiver<Result<Description>>,
    /// Whether it encodes H.265, when asked: probed after the description,
    /// so a slow probe never costs the display.
    pub h265: Option<oneshot::Receiver<bool>>,
    pub start: oneshot::Sender<RoomStart>,
    pub thread: tokio::task::JoinHandle<WorkerExit>,
}

/// Start thread C on `factory`'s backend, which describes itself at once, and
/// then, when `probe_h265`, says whether it encodes H.265.
pub(crate) fn prepare<B, F>(factory: F, probe_h265: bool) -> Prepared
where
    B: Backend,
    F: FnOnce() -> Result<B> + Send + 'static,
{
    let (described, description) = oneshot::channel();
    let (probed, h265) = oneshot::channel();
    let (start, started) = oneshot::channel::<RoomStart>();
    let thread = tokio::task::spawn_blocking(move || {
        let backend = factory().map(|mut backend| {
            let _ = described.send(backend.describe(false));
            if probe_h265 {
                let _ = probed.send(backend.describe(true).is_ok_and(|probed| probed.caps.h265));
            }
            backend
        });
        let Ok(RoomStart { room, admission }) = started.blocking_recv() else {
            return WorkerExit::Cancelled;
        };
        run(&room, backend, admission)
    });
    Prepared {
        description,
        h265: probe_h265.then_some(h265),
        start,
        thread,
    }
}

impl Prepared {
    /// Run a shared multi-viewer room. Whoever cancels `room.cancel`, C is woken at once.
    pub fn start_room(
        self,
        room: Arc<RoomShared>,
        admission: Option<Arc<dyn ControlAdmission>>,
    ) -> WorkerHandle {
        let (cancel, wake) = (room.cancel.clone(), room.wake.clone());
        let (cancelled, woken) = (cancel.clone(), wake.clone());
        // Only a thread that already ended misses this, and then it reports
        // how it ended.
        let _ = self.start.send(RoomStart { room, admission });
        let mut thread = self.thread;
        let join = tokio::spawn(async move {
            let joined = tokio::select! {
                joined = &mut thread => joined,
                () = cancelled.cancelled() => {
                    woken.notify();
                    thread.await
                }
            };
            joined.unwrap_or_else(|failure| WorkerExit::CaptureFailed(failure.to_string()))
        });
        WorkerHandle {
            join: Some(join),
            exit: None,
            cancel,
            wake,
        }
    }
}

fn run<B: Backend>(
    room: &Arc<RoomShared>,
    backend: Result<B>,
    admission: Option<Arc<dyn ControlAdmission>>,
) -> WorkerExit {
    let started = Waiter::new(&room.wake).and_then(|waiter| {
        Ok((
            waiter,
            Engine::start_room(room, backend?, admission, Monotonic)?,
        ))
    });
    let (waiter, mut engine) = match started {
        Ok(started) => started,
        Err(failure) => {
            // Without a backend this session can never capture. Report why;
            // the viewer reconnects with backoff, which retries the backend.
            let reason = unavailable_reason(&failure);
            let message = failure.to_string();
            let state = room.state.lock();
            for (_, cfg) in state.slots.iter().flatten() {
                cfg.shared.state.send_modify(|published| {
                    published.record.state = SessionState::CaptureUnavailable;
                    published.record.reason = Some(reason);
                    published.record.message = message.clone();
                });
            }
            drop(state);
            return WorkerExit::capture_error(failure);
        }
    };
    loop {
        match engine.iterate() {
            Step::Wait(deadline) => {
                if let Err(failure) = waiter.wait(deadline) {
                    return WorkerExit::capture_error(failure);
                }
            }
            Step::Exit(exit) => return exit,
        }
    }
}

enum Step {
    Wait(Instant),
    Exit(WorkerExit),
}

/// A sticky backend link failure (`Backend`'s `NotConnected`): the session
/// ends instead of retrying.
fn link_lost(failure: &io::Error) -> bool {
    failure.kind() == io::ErrorKind::NotConnected
}

/// The engine of thread C: its backend, the desktop generation and the
/// control grant, the pacer and the published state.
struct Engine<B: Backend, K: Clock = Monotonic> {
    room: Arc<RoomShared>,
    slots: [Option<ViewerSlot>; MAX_VIEWERS],
    backend: B,
    clock: K,
    codec: VideoCodec,
    limits: VideoLimits,
    admission: Option<Arc<dyn ControlAdmission>>,
    lease: Option<Box<dyn ControlLease>>,
    /// The policy epoch control was last checked against.
    policy: u64,
    context: Option<DesktopContext>,
    modes: Option<ModeList>,
    /// The host's displays, as the backend listed them last; `None` when it
    /// cannot switch, or listed none the protocol carries.
    displays: Option<DisplayList>,
    /// When the context check reads the displays again, while a viewer
    /// reads them.
    displays_due: Instant,
    video: Option<VideoSize>,
    stills: stills::Stills,
    gop: u32,
    /// Why capture is unavailable, while it is.
    unavailable: Option<(StateReason, String)>,
    /// A frame was produced since the last desktop change.
    streaming: bool,
    paused: bool,
    frame_id: u64,
    /// The next submit must be an IDR (new encoder, pause); the submit that
    /// carries it clears it.
    keyframe: bool,
    pacer: Pacer,
    /// The pace in force: the viewers' least, within the cap at the
    /// encoder's throughput.
    pace_fps: u32,
    /// The cap at the encoder's throughput, moved once a second.
    throughput: ThroughputCap,
    /// When a pull source that had nothing to submit is asked again, its tick
    /// still armed (`capture_poll_after`).
    capture_poll_due: Option<Instant>,
    /// Until when the desktop counts as active (`HOT_WINDOW`).
    hot_until: Instant,
    /// The next context check, or the next retry while unavailable.
    context_due: Instant,
    cursor_due: Instant,
    /// The shape look a controller's move left, while one is pending.
    shape_due: Option<ShapeLook>,
    /// At least one attached viewer reads shapes, and the backend reports them.
    cursor_shapes: bool,
    cursor_shape: Option<CursorShape>,
    /// When to poll the encoder again while it holds units.
    drain_due: Instant,
    /// Held while this session captures.
    timer: Option<TimerResolution>,
    /// A terminal backend error, kept typed until the session chooses its stop reason.
    fatal: Option<io::Error>,
    window: Window,
    stats: WindowStats,
    /// Until when the display is still changing after a mode change: a
    /// capture failure is `DisplayChanging` then, and no other change is
    /// taken.
    settle_until: Option<Instant>,
    last_left_press: Option<LeftPress>,
    /// Which viewer's move last positioned the OS cursor, and where.
    last_pointer_owner: Option<(PeerSlot, u32, u32)>,
    /// Which viewer last sent a fine scroll, so another does not inherit its carry.
    last_scroll_slot: Option<PeerSlot>,
    mover_moved_since_sample: bool,
    peer_cursors_local: PeerCursorSnapshot,
    peer_cursor_seq: u64,
    room_epoch: u64,
}

impl<B: Backend, K: Clock> Engine<B, K> {
    #[cfg(test)]
    fn start(
        shared: &Arc<SessionShared>,
        backend: B,
        config: WorkerConfig,
        clock: K,
    ) -> Result<Self> {
        config.limits.validate()?;
        let room = RoomShared::single(shared, &config);
        Self::start_room(&room, backend, config.admission, clock)
    }

    fn start_room(
        room: &Arc<RoomShared>,
        mut backend: B,
        admission: Option<Arc<dyn ControlAdmission>>,
        clock: K,
    ) -> Result<Self> {
        let (codec, initial_limits, pace_fps) = {
            let state = room.state.lock();
            let mut limits: Option<VideoLimits> = None;
            let mut pace_fps: Option<u32> = None;
            for (_, cfg) in state.slots.iter().flatten() {
                cfg.limits.validate()?;
                if cfg.shared.stills {
                    continue;
                }
                limits = Some(match limits {
                    None => cfg.limits,
                    Some(cur) => VideoLimits {
                        max_width: cur.max_width.min(cfg.limits.max_width),
                        max_height: cur.max_height.min(cfg.limits.max_height),
                        max_fps: cur.max_fps.max(cfg.limits.max_fps),
                    },
                });
                let slot_pace = cfg.shared.targets.pace_fps.load(Ordering::Acquire).max(1);
                pace_fps = Some(pace_fps.map_or(slot_pace, |cur| cur.max(slot_pace)));
            }
            let limits = limits.unwrap_or_else(|| VideoLimits::for_viewer(60.0));
            let pace_fps = pace_fps.unwrap_or_else(|| limits.max_fps.max(1));
            (state.codec, limits, pace_fps)
        };
        initial_limits.validate()?;
        backend.bind(Waker(room.wake.clone()));
        backend.configure_video(initial_limits, initial_limits.max_fps)?;
        let now = clock.now();
        let mut engine = Self {
            room: room.clone(),
            slots: std::array::from_fn(|_| None),
            backend,
            clock,
            codec,
            limits: initial_limits,
            admission,
            lease: None,
            policy: room.policy.get(),
            context: None,
            modes: None,
            displays: None,
            displays_due: now,
            video: None,
            stills: Default::default(),
            gop: 0,
            unavailable: None,
            streaming: false,
            paused: false,
            frame_id: 0,
            keyframe: true,
            pacer: Pacer::new(pace_fps, now),
            pace_fps,
            throughput: ThroughputCap::default(),
            capture_poll_due: None,
            hot_until: now,
            context_due: now,
            cursor_due: now,
            shape_due: None,
            cursor_shapes: false,
            cursor_shape: None,
            drain_due: now,
            timer: None,
            fatal: None,
            window: Window::new(now),
            stats: WindowStats::default(),
            settle_until: None,
            last_pointer_owner: None,
            last_scroll_slot: None,
            last_left_press: None,
            mover_moved_since_sample: false,
            peer_cursors_local: PeerCursorSnapshot::default(),
            peer_cursor_seq: 0,
            room_epoch: 0,
        };
        engine.sync_slots();
        Ok(engine)
    }

    fn iterate(&mut self) -> Step {
        let now = self.clock.now();
        if self.room.cancel.is_cancelled() {
            return Step::Exit(WorkerExit::Cancelled);
        }
        self.sync_slots();
        let policy = self.room.policy.get();
        let allowed = self.room.policy.allowed();
        if policy != self.policy {
            self.policy = policy;
            self.release_all_control();
            // Revoking control gives the owner their display back; a grant,
            // which moves the epoch too, does not.
            if !allowed {
                self.restore_mode(now);
            }
        }
        for idx in 0..MAX_VIEWERS {
            let Some(slot) = &mut self.slots[idx] else {
                continue;
            };
            let Some(permit) = &slot.shared.access else {
                slot.state.record.control_allowed = allowed;
                continue;
            };
            let access = permit.access();
            let revised = slot
                .state
                .record
                .access
                .is_some_and(|old| old.revision != access.revision);
            if slot.shared.scoped {
                slot.state.record.access = Some(access);
            }
            let write = allowed
                && access.controls()
                && permit.live()
                && (slot.shared.collaboration || access.collaboration.is_none());
            slot.state.record.control_allowed = write;
            let stale = slot.writing.as_ref().is_some_and(|w| !w.current());
            if !write && slot.writing.is_some() {
                self.release_slot_control(idx);
                // Scope changes do not advance the global policy. Keep
                // the writing guard through restoration, even while
                // other viewers keep the room alive.
                if allowed {
                    self.restore_mode(now);
                }
                if let Some(slot) = &mut self.slots[idx] {
                    slot.shared.lane.drain_into(&mut slot.drained);
                    slot.drained.clear();
                    slot.writing = None;
                }
                continue;
            }
            if stale || revised && access.role != pb_mapper_desktop_access::Role::Observer {
                if access.role == pb_mapper_desktop_access::Role::Agent {
                    // The new turn requires a new still and presentation.
                    self.release_slot_control(idx);
                } else {
                    // A human's first event is already queued with the
                    // new revision. Keep their live picture and input lane.
                    self.drop_slot_held(idx);
                    self.release_slot_inputs(idx);
                }
                if let Some(slot) = &mut self.slots[idx] {
                    slot.writing = None;
                }
            }
            if write
                && let Some(slot) = &mut self.slots[idx]
                && slot.writing.is_none()
            {
                slot.writing = slot.shared.access.as_ref().and_then(|p| p.writing());
            }
        }
        if self.room.restore_requested.swap(false, Ordering::AcqRel) {
            self.display_mode(None, ModeCommand::HostRestore, now);
        }
        for idx in 0..MAX_VIEWERS {
            let Some(cancelled) = self.slots[idx]
                .as_ref()
                .map(|slot| slot.shared.cancel.is_cancelled() || !slot.shared.live())
            else {
                continue;
            };
            if cancelled {
                if self.room.cancel.is_cancelled() {
                    return Step::Exit(WorkerExit::Cancelled);
                }
                self.detach_slot(idx);
                continue;
            }
            if self.slots[idx]
                .as_ref()
                .is_some_and(|slot| slot.shared.lane.take_overflow())
            {
                self.slot_overflowed(idx);
            }
            if self.slots[idx]
                .as_ref()
                .is_some_and(|slot| slot.shared.auth.lock().take_stale())
            {
                self.release_slot_inputs(idx);
                self.drop_slot_held(idx);
            }
            self.release_slot_if_stale(idx, now);
            if self.slots[idx]
                .as_ref()
                .and_then(|slot| slot.hold.until)
                .is_some_and(|until| now >= until)
                && !self.release_slot_hold(idx)
            {
                if self.room.cancel.is_cancelled() {
                    return Step::Exit(WorkerExit::Cancelled);
                }
                self.detach_slot(idx);
                continue;
            }
            if !self.drain_slot_lane(idx) {
                if self.room.cancel.is_cancelled() {
                    return Step::Exit(WorkerExit::Cancelled);
                }
                self.detach_slot(idx);
            }
        }
        if self.fatal.is_none() {
            self.renew_leases(now);
            self.capture_step(self.clock.now());
            if self.stills.subscribed && self.fatal.is_none() {
                self.capture_stills(self.clock.now());
            }
        }
        // Only a live capture may execute input queued during its backend call.
        if self.fatal.is_none() {
            if self.room.cancel.is_cancelled() {
                return Step::Exit(WorkerExit::Cancelled);
            }
            self.sync_slots();
            for idx in 0..MAX_VIEWERS {
                if self.slots[idx].is_some() && !self.drain_slot_lane(idx) {
                    if self.room.cancel.is_cancelled() {
                        return Step::Exit(WorkerExit::Cancelled);
                    }
                    self.detach_slot(idx);
                }
            }
        }
        if let Some(failure) = self.fatal.take() {
            return Step::Exit(WorkerExit::capture_error(failure));
        }
        let now = self.clock.now();
        self.sample_cursor(now);
        if let Some(rolled) = self.window.roll(now) {
            self.stats = rolled;
            for slot in self.slots.iter_mut().flatten() {
                slot.state.capture_fps = rolled.capture_fps;
                slot.state.encoder_dwell = rolled.encoder_dwell;
                slot.state.input_wait = rolled.input_wait;
            }
            self.cap_throughput(&rolled, now);
        }
        // Fine process timers while capturing serve the network tasks too;
        // a paused or unavailable session gives them back.
        let has_slots = self.slots.iter().any(Option::is_some);
        let capturing = !self.paused && self.unavailable.is_none() && has_slots;
        if capturing != self.timer.is_some() {
            self.timer = capturing.then(TimerResolution::hold);
        }
        for slot in self.slots.iter_mut().flatten() {
            if slot.notice_until.is_some_and(|until| now >= until) {
                slot.notice_until = None;
                slot.state.notice = None;
            }
        }
        self.publish_all();
        Step::Wait(self.deadline(now))
    }

    /// The earliest of the next tick, cursor sample or shape look, context
    /// check, encoder poll, hold end and notice expiry; every wait also ends
    /// on a wake.
    fn deadline(&self, now: Instant) -> Instant {
        let mut deadline = now + CONTEXT_CHECK_INTERVAL;
        if let Some(due) = self.stills.due {
            deadline = deadline.min(due);
        }
        for slot in self.slots.iter().flatten() {
            if let Some(until) = slot.hold.until {
                deadline = deadline.min(until);
            }
            if let Some(until) = slot.notice_until {
                deadline = deadline.min(until);
            }
        }
        if self.unavailable.is_some() && !self.paused {
            return deadline.min(self.context_due);
        }
        if self.backend.pending_video() > 0 {
            deadline = deadline.min(self.drain_due);
        }
        if self.paused || !self.slots.iter().any(Option::is_some) {
            return deadline;
        }
        let deadline = deadline
            .min(self.context_due)
            .min(self.capture_at())
            .min(self.cursor_due);
        self.shape_due
            .map_or(deadline, |look| deadline.min(look.due()))
    }
}
impl<B: Backend, K: Clock> Drop for Engine<B, K> {
    /// The session ends, however it ends (a panic on thread C unwinds here
    /// too): held input is released, and the owner's display gets its own
    /// mode back. A failed restore stays journalled for the host to retry.
    fn drop(&mut self) {
        self.backend.release();
        if let Err(failure) = self.backend.restore_display_mode() {
            tracing::warn!(
                target: "pb_mapper_desktop::session",
                event = "display_mode_not_restored",
                detail = %failure,
            );
        }
    }
}
