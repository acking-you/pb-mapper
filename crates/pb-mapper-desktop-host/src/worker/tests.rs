use super::displays::DISPLAYS_REFRESH;
use super::*;
use crate::{
    CursorPosition, DRAIN_POLL, Display, EncodedFrame, Input, InputEvent, KeyframeReason,
    VideoFormat, VideoRate,
    codec::{
        present_waiter::{FRESH_FOR, Idle, Status},
        refine::Repeats,
    },
    error,
    idr::IdrReason,
    lane::LANE_CAPACITY,
    modes::{Journal, ModeCommand},
    native::PlatformBackend,
    outgoing::HostUnit,
    platform::synthetic::{Probe, Synthetic},
    shared::{Policy, Targets},
};
use parking_lot::Mutex;
use std::{
    collections::VecDeque,
    sync::atomic::{AtomicBool, AtomicU32, AtomicU64},
};
use tokio_util::sync::CancellationToken;

const LIMITS: VideoLimits = VideoLimits {
    max_width: 1920,
    max_height: 1080,
    max_fps: 60,
};
const MOVE: Input = Input::Move { x: 3, y: 3 };

/// The fake backend's own reading of the engine's time.
type Time = Arc<dyn Fn() -> Instant + Send + Sync>;

/// A clock the test sets.
struct Manual(Arc<Mutex<Instant>>);
impl Clock for Manual {
    fn now(&self) -> Instant {
        *self.0.lock()
    }
}

/// What the fake backend was asked to do, at the engine's clock.
#[derive(Default)]
struct Log {
    configured: u32,
    /// `(started, finished, keyframe requested, rate)`
    captures: Vec<(Instant, Instant, bool, VideoRate)>,
    inputs: Vec<(Instant, Input)>,
    releases: u32,
    /// Display mode restores asked for.
    restores: u32,
    /// Display mode changes asked for.
    modes_set: Vec<crate::Mode>,
    /// The displays switched to, by id, as asked.
    selected: Vec<u32>,
    /// How often thread C read the displays.
    display_reads: u32,
    /// Desktop reads, by context checks, the cursor and the injection boundary.
    contexts: u32,
    /// Each pause and resume the backend heard of, with the capture calls
    /// made before it.
    paused: Vec<(bool, usize)>,
}

#[derive(Clone)]
struct Fake {
    log: Arc<Mutex<Log>>,
    clock: Time,
    width: Arc<AtomicU32>,
    fail_input: Arc<AtomicBool>,
    fail_move: Arc<AtomicBool>,
    fail_lock: Arc<AtomicBool>,
    /// While `Some(secret)`, capture fails as `SecureDesktop` until `unlock`
    /// is called with `secret`.
    locked_secret: Arc<Mutex<Option<String>>>,
    /// Every capture fails, while the desktop stays as it was.
    fail_capture: Arc<AtomicBool>,
    /// The OS double-click time and box; `None` never holds a press.
    guard: Arc<Mutex<Option<crate::DoubleClickGuard>>>,
    /// Where the pointer is: where the last move put it, or where the test
    /// moved it.
    pointer: Arc<Mutex<(i32, i32)>>,
    /// A `ClipCursor` bound: a move further right stops there.
    clip: Arc<Mutex<Option<u32>>>,
    /// The pointer is hidden, and reads as the Windows backend reads it then.
    hidden: Arc<AtomicBool>,
    /// How long a capture call takes, in real time.
    delay: Duration,
    /// Told when a capture call starts.
    started: Option<std::sync::mpsc::SyncSender<()>>,
    /// How long a picture stays in the encoder, at the engine's clock; zero
    /// returns it from the capture call itself.
    latency: Arc<Mutex<Duration>>,
    /// Submitted pictures, with when each was submitted and is ready to drain.
    encoding: Arc<Mutex<VecDeque<(Instant, Instant, EncodedFrame)>>>,
    /// While set, every other capture call drops the oldest picture rather
    /// than return anything, as the Windows encoder discards a late output in
    /// the call that submits the next: the encoder holds as many as before.
    discard: Arc<AtomicBool>,
    /// The display's modes; `None` offers none.
    modes: Arc<Mutex<Option<crate::ModeList>>>,
    /// The displays it lists; `None` switches none.
    displays: Arc<Mutex<Option<Vec<Display>>>>,
    /// The id of the display it shares: 1, the fake's own, or one of
    /// `displays`.
    shown: Arc<AtomicU32>,
    /// The id of a display that cannot be read (unplugged, or still
    /// waking): reading it, or putting its mode back, fails as lost.
    lost: Arc<AtomicU32>,
    /// A shape the pointer took under a new handle, until the next read.
    shape: Arc<Mutex<Option<crate::CursorShape>>>,
    /// How often thread C asked for the shape.
    shape_reads: Arc<AtomicU32>,
    /// When thread C read the pointer, at its clock.
    cursor_reads: Arc<Mutex<Vec<Instant>>>,
    /// The backend was told the pointer changed since thread C last read
    /// it, as the privileged helper's is by its worker's push.
    told_cursor: Arc<AtomicBool>,
    /// A push capture source stays idle until this instant or a callback.
    idle_until: Arc<Mutex<Option<Instant>>>,
    /// A pull source on a still desktop: a capture submits nothing unless
    /// it carries a keyframe, and the source names no time to try again.
    still: Arc<AtomicBool>,
    /// A capture thread that thread C arms, as the Windows encoder's.
    armed: Arc<Mutex<Option<Armed>>>,
    /// Each unit repeats an unchanged picture, as the Windows encoder's
    /// liveness frame does.
    duplicate: Arc<AtomicBool>,
    /// The encoder is at a bound of its own, as a Mac host's VideoToolbox
    /// with two units in flight.
    full: Arc<AtomicBool>,
    /// An encoder that asks for input only once it has output its last
    /// unit, as some Windows MFTs do: a capture that finds a unit still
    /// inside after draining submits nothing and leaves the tick armed
    /// (`Submit::Waiting`).
    serial: Arc<AtomicBool>,
    /// Its output wakes thread C (`drain_poll` is `None`) while its capture
    /// is still polled, as the Windows encoder's was with its event watcher
    /// before its capture thread; while a serial encoder waits for input it
    /// names a retry `DRAIN_POLL` after the capture that found it waiting,
    /// and asks for input (the wake) once its unit is out.
    push_drain: Arc<AtomicBool>,
    /// An encoder serial at its bottleneck that still takes input, up to
    /// thread C's bound, as a Media Foundation encoder slower than the pace
    /// can: each unit starts once the one before it is out and then takes
    /// `latency`, so its dwell grows with the units ahead of it.
    queueing: Arc<AtomicBool>,
    /// When the last capture found a serial encoder waiting for input.
    waiting: Arc<Mutex<Option<Instant>>>,
    /// The next capture that finds a serial encoder waiting has its unit
    /// finish, and the encoder ask for input, right after its drain: the
    /// request lands before thread C chooses when to ask again.
    asks_late: Arc<AtomicBool>,
    repeatable: bool,
    submitted_video: bool,
}
impl Fake {
    fn new(clock: Time) -> Self {
        Self {
            log: Arc::default(),
            clock,
            width: Arc::new(AtomicU32::new(10)),
            fail_input: Arc::default(),
            fail_move: Arc::default(),
            fail_lock: Arc::default(),
            locked_secret: Arc::default(),
            fail_capture: Arc::default(),
            guard: Arc::default(),
            pointer: Arc::new(Mutex::new((3, 3))),
            clip: Arc::default(),
            hidden: Arc::default(),
            delay: Duration::ZERO,
            started: None,
            latency: Arc::default(),
            encoding: Arc::default(),
            discard: Arc::default(),
            modes: Arc::default(),
            displays: Arc::default(),
            shown: Arc::new(AtomicU32::new(1)),
            lost: Arc::default(),
            shape: Arc::default(),
            shape_reads: Arc::default(),
            cursor_reads: Arc::default(),
            told_cursor: Arc::default(),
            idle_until: Arc::default(),
            still: Arc::default(),
            armed: Arc::default(),
            duplicate: Arc::default(),
            full: Arc::default(),
            serial: Arc::default(),
            push_drain: Arc::default(),
            queueing: Arc::default(),
            waiting: Arc::default(),
            asks_late: Arc::default(),
            repeatable: false,
            submitted_video: true,
        }
    }

    /// The oldest picture the encoder has finished, if any, with its submit
    /// to output time as the Windows encoder measures it.
    fn finished(&self) -> Option<EncodedFrame> {
        let now = (self.clock)();
        let mut encoding = self.encoding.lock();
        if encoding.front().is_none_or(|(_, ready, _)| *ready > now) {
            return None;
        }
        let (submitted, _, mut frame) = encoding.pop_front()?;
        frame.format.encode_us = u32::try_from((now - submitted).as_micros()).unwrap();
        Some(frame)
    }
}
impl Backend for Fake {
    fn configure_video(&mut self, limits: VideoLimits, _: u32) -> Result<()> {
        self.encoding.lock().clear();
        self.log.lock().configured += 1;
        limits.validate()
    }
    fn display(&mut self) -> Result<Display> {
        self.log.lock().contexts += 1;
        let shown = self.shown.load(Ordering::SeqCst);
        if self.lost.load(Ordering::SeqCst) == shown {
            return Err(
                crate::BackendError::new(crate::FailureKind::DisplayLost, "unplugged").into(),
            );
        }
        if shown != 1
            && let Some(display) = self
                .displays
                .lock()
                .iter()
                .flatten()
                .find(|display| display.id == shown)
        {
            return Ok(display.clone());
        }
        Ok(Display {
            id: 1,
            name: "fake".into(),
            x: 0,
            y: 0,
            width: self.width.load(Ordering::SeqCst),
            height: 10,
        })
    }
    fn context(&mut self) -> Result<DesktopContext> {
        let locked = self.locked_secret.lock().is_some();
        Ok(DesktopContext {
            display: self.display()?,
            generation: u64::from(!locked),
            desktop: if locked {
                crate::DesktopKind::Secure
            } else {
                crate::DesktopKind::Ordinary
            },
        })
    }
    fn capture(&mut self) -> Result<Vec<u8>> {
        Ok(vec![1])
    }
    fn cursor(&mut self, expected: &DesktopContext) -> Result<Option<CursorPosition>> {
        if &self.context()? != expected {
            return Err(error("fake desktop changed"));
        }
        self.cursor_reads.lock().push((self.clock)());
        self.told_cursor.store(false, Ordering::SeqCst);
        if self.hidden.load(Ordering::SeqCst) {
            return Ok(Some(CursorPosition::default()));
        }
        let (x, y) = *self.pointer.lock();
        Ok(Some(CursorPosition {
            x,
            y,
            visible: true,
        }))
    }
    fn cursor_changed(&self) -> bool {
        self.told_cursor.load(Ordering::SeqCst)
    }
    fn cursor_shape(&mut self, _: &DesktopContext) -> Result<Option<crate::CursorShape>> {
        self.shape_reads.fetch_add(1, Ordering::SeqCst);
        Ok(self.shape.lock().take())
    }
    fn capture_video(
        &mut self,
        _: &DesktopContext,
        codec: VideoCodec,
        keyframe: bool,
        rate: VideoRate,
    ) -> Result<Option<EncodedFrame>> {
        let started = (self.clock)();
        if let Some(notify) = &self.started {
            let _ = notify.try_send(());
        }
        std::thread::sleep(self.delay);
        let calls = {
            let mut log = self.log.lock();
            log.captures.push((started, (self.clock)(), keyframe, rate));
            log.captures.len()
        };
        if self.locked_secret.lock().is_some() {
            return Err(crate::BackendError::new(
                crate::FailureKind::SecureDesktop,
                "macOS hides the lock screen",
            )
            .into());
        }
        if self.fail_capture.load(Ordering::SeqCst) {
            return Err(error("no compatible hardware encoder"));
        }
        if let Some(armed) = self.armed.lock().as_mut() {
            return Ok(armed.submit(started, keyframe, codec, &mut self.submitted_video));
        }
        // As the Windows encoder: drain what is finished, then submit, which
        // a serial encoder still holding a unit refuses.
        let mut drained = None;
        if self.serial.load(Ordering::SeqCst) {
            drained = self.finished();
            let holding = !self.encoding.lock().is_empty();
            *self.waiting.lock() = holding.then_some(started);
            if holding {
                if self.asks_late.swap(false, Ordering::SeqCst)
                    && let Some(unit) = self.encoding.lock().front_mut()
                {
                    unit.1 = started;
                }
                self.submitted_video = false;
                return Ok(drained);
            }
        }
        let idle = self.idle_until.lock().is_some_and(|until| until > started)
            || self.still.load(Ordering::SeqCst);
        self.submitted_video = !idle || (self.repeatable && keyframe);
        if !self.submitted_video {
            return Ok(self.finished());
        }
        self.repeatable = true;
        let frame = EncodedFrame {
            format: VideoFormat {
                codec,
                width: 16,
                height: 10,
                keyframe,
                duplicate: self.duplicate.load(Ordering::SeqCst),
                gop: u32::MAX,
                ..VideoFormat::default()
            },
            bytes: vec![1; 8],
        };
        let latency = *self.latency.lock();
        if latency.is_zero() {
            return Ok(Some(frame));
        }
        // As the Windows encoder: drain what is finished, then submit.
        let finished = if drained.is_some() {
            drained
        } else if self.discard.load(Ordering::SeqCst) && calls % 2 == 0 {
            self.encoding.lock().pop_front();
            None
        } else {
            self.finished()
        };
        let mut encoding = self.encoding.lock();
        let start = match encoding.back() {
            Some((_, ready, _)) if self.queueing.load(Ordering::SeqCst) => started.max(*ready),
            _ => started,
        };
        encoding.push_back((started, start + latency, frame));
        Ok(finished)
    }
    fn drain_video(&mut self, _: &DesktopContext, _: Duration) -> Result<Option<EncodedFrame>> {
        Ok(self.finished())
    }
    fn pending_video(&self) -> usize {
        self.encoding.lock().len()
    }
    fn video_full(&self) -> bool {
        self.full.load(Ordering::SeqCst)
    }
    fn submitted_video(&self) -> bool {
        self.submitted_video
    }
    fn drain_poll(&self) -> Option<Duration> {
        (!self.push_drain.load(Ordering::SeqCst)).then_some(DRAIN_POLL)
    }
    fn capture_poll(&self) -> Option<Duration> {
        self.armed.lock().is_none().then_some(DRAIN_POLL)
    }
    fn capture_idle_until(&self, keyframe_due: Option<Instant>) -> Option<Instant> {
        if let Some(armed) = self.armed.lock().as_ref() {
            return armed.rule().until((self.clock)(), keyframe_due);
        }
        // As the Windows encoder: a pushing serial encoder waits for its
        // input request, which comes with its unit's output, and is asked
        // again `DRAIN_POLL` later meanwhile, and at once once it asked.
        if self.push_drain.load(Ordering::SeqCst)
            && let Some(waiting) = *self.waiting.lock()
        {
            let now = (self.clock)();
            let asked = self
                .encoding
                .lock()
                .front()
                .is_none_or(|(_, ready, _)| *ready <= now);
            return Some(if asked { waiting } else { waiting + DRAIN_POLL });
        }
        // The first call opens the push source and learns it has no picture.
        let until = self
            .idle_until
            .lock()
            .filter(|_| !self.log.lock().captures.is_empty())?;
        Some(if self.repeatable {
            keyframe_due.map_or(until, |due| due.min(until))
        } else {
            until
        })
    }
    fn input(&mut self, event: &Input) -> Result<()> {
        if self.fail_input.load(Ordering::SeqCst)
            || matches!(event, Input::Move { .. }) && self.fail_move.load(Ordering::SeqCst)
            || matches!(event, Input::Lock {}) && self.fail_lock.load(Ordering::SeqCst)
        {
            return Err(error("native injection rejected"));
        }
        if let Input::Move { x, y } = *event {
            let x = self.clip.lock().map_or(x, |clip| x.min(clip));
            *self.pointer.lock() = (x as i32, y as i32);
        }
        self.log.lock().inputs.push(((self.clock)(), event.clone()));
        Ok(())
    }
    fn release(&mut self) {
        self.log.lock().releases += 1;
    }
    fn video_paused(&mut self, paused: bool) {
        let mut log = self.log.lock();
        let captures = log.captures.len();
        log.paused.push((paused, captures));
    }
    fn double_click_guard(&mut self) -> Option<crate::DoubleClickGuard> {
        *self.guard.lock()
    }
    fn display_modes(&mut self, _: &DesktopContext) -> Result<Option<crate::ModeList>> {
        Ok(self.modes.lock().clone())
    }
    fn set_display_mode(&mut self, _: &DesktopContext, mode: crate::Mode) -> Result<()> {
        self.log.lock().modes_set.push(mode);
        if let Some(modes) = self.modes.lock().as_mut() {
            modes.current = mode;
        }
        Ok(())
    }
    fn restore_display_mode(&mut self) -> Result<bool> {
        self.log.lock().restores += 1;
        if self.lost.load(Ordering::SeqCst) == self.shown.load(Ordering::SeqCst) {
            return Err(
                crate::BackendError::new(crate::FailureKind::DisplayLost, "unplugged").into(),
            );
        }
        Ok(false)
    }
    fn displays(&mut self) -> Result<Option<Vec<Display>>> {
        self.log.lock().display_reads += 1;
        Ok(self.displays.lock().clone())
    }
    fn select_display(&mut self, id: u32) -> Result<()> {
        self.log.lock().selected.push(id);
        let listed = self
            .displays
            .lock()
            .iter()
            .flatten()
            .any(|display| display.id == id);
        if !listed {
            return Err(
                crate::BackendError::new(crate::FailureKind::DisplayLost, "unplugged").into(),
            );
        }
        self.shown.store(id, Ordering::SeqCst);
        Ok(())
    }
    fn unlock(&mut self, password: &str) -> Result<()> {
        let mut locked = self.locked_secret.lock();
        match locked.as_deref() {
            None => Ok(()),
            Some(expected) if expected == password => {
                *locked = None;
                Ok(())
            }
            Some(_) => Err(error("incorrect Mac login password")),
        }
    }
}

/// A capture thread that thread C arms, as the Windows encoder's, which
/// follows the encoder's rule (`present_waiter::Idle`): what it published
/// and how far it looked, and what each capture call did. Its look answers
/// at once, and each unit, 8 bytes, comes out in the call that submits it.
struct Armed {
    status: Status,
    /// When the picture that waits was published.
    published_at: Option<Instant>,
    created: Instant,
    last_submit: Option<Instant>,
    keyframe: bool,
    /// When the encoder repeats the last picture on its own: liveness only,
    /// unless a test gives it bursts.
    repeats: Repeats,
    pts: u64,
    /// Each capture call: when, and whether it armed the thread or sent a
    /// new picture or a repeat.
    calls: Vec<(Instant, Call)>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Call {
    Arm,
    Fresh,
    /// A keyframe, or the liveness repeat: it spends the tick.
    Repeat,
    /// A refinement repeat, which leaves the tick and the thread armed.
    Refine,
}
impl Armed {
    fn new(created: Instant) -> Self {
        Self {
            status: Status::default(),
            published_at: None,
            created,
            last_submit: None,
            keyframe: false,
            repeats: Repeats::default(),
            pts: 0,
            calls: Vec::new(),
        }
    }

    fn rule(&self) -> Idle {
        Idle {
            waiting: None,
            status: self.status,
            created: self.created,
            last_submit: self.last_submit,
            keyframe: self.keyframe,
            look: Self::LOOK,
            repeats: self.repeats,
        }
    }
    const LOOK: Duration = Duration::from_millis(32);

    /// The thread converted a present and published it at `at`, which
    /// disarms it.
    fn publish(&mut self, at: Instant) {
        self.status = Status {
            published: true,
            held: self.status.held,
            ..Status::default()
        };
        self.published_at = Some(at);
    }

    /// As the encoder's submit: the published picture, unless it waited
    /// `FRESH_FOR`, when it is held back while the thread looks past it,
    /// and goes once the look answered; else a due repeat once the thread
    /// found nothing newer, a refinement repeat leaving it armed; else arm
    /// the thread.
    fn submit(
        &mut self,
        now: Instant,
        keyframe: bool,
        codec: VideoCodec,
        submitted: &mut bool,
    ) -> Option<EncodedFrame> {
        self.keyframe |= keyframe;
        let waited = self
            .published_at
            .is_some_and(|at| now.saturating_duration_since(at) >= FRESH_FOR);
        if self.status.published && !self.status.held && waited {
            self.status.published = false;
            self.status.held = true;
        }
        let call = if self.status.published
            || (self.status.held && self.status.answered(now, Self::LOOK))
        {
            Call::Fresh
        } else if self.rule().repeat_now(now) {
            if self.rule().refines(now) {
                Call::Refine
            } else {
                Call::Repeat
            }
        } else {
            Call::Arm
        };
        self.calls.push((now, call));
        *submitted = !matches!(call, Call::Arm | Call::Refine);
        if call == Call::Arm {
            self.status.armed.get_or_insert(now);
            self.status.idle = true;
            return None;
        }
        if call != Call::Refine {
            self.status = Status::default();
            self.published_at = None;
        }
        self.last_submit = Some(now);
        self.pts += 1;
        let keyframe = std::mem::take(&mut self.keyframe);
        let duplicate = call != Call::Fresh;
        match call {
            Call::Refine => self.repeats.refined(now, self.pts),
            _ if !duplicate || keyframe => self.repeats.fresh(now),
            _ => self.repeats.liveness(),
        }
        let bytes = vec![1; 8];
        self.repeats
            .output(self.pts, duplicate, keyframe, bytes.len(), None);
        Some(EncodedFrame {
            format: VideoFormat {
                codec,
                width: 16,
                height: 10,
                keyframe,
                duplicate,
                gop: u32::MAX,
                ..VideoFormat::default()
            },
            bytes,
        })
    }
}

fn session(allowed: bool) -> Arc<SessionShared> {
    Arc::new(SessionShared::new(
        Arc::new(Policy::new(allowed)),
        CancellationToken::new(),
        Targets::new(60, 4_000_000, 10),
    ))
}

fn config(admission: Option<Arc<dyn ControlAdmission>>) -> WorkerConfig {
    WorkerConfig {
        codec: VideoCodec::H264,
        limits: LIMITS,
        admission,
        cursor_shapes: false,
        display_switch: false,
    }
}

/// Thread C on a fake clock: each step runs one iteration at the chosen time,
/// and the test plays B-recv and B-send through `shared`.
struct Harness {
    shared: Arc<SessionShared>,
    engine: Engine<Fake, Manual>,
    now: Arc<Mutex<Instant>>,
    fake: Fake,
    sequence: u64,
    presented: (u64, u64),
    /// The state each step published.
    published: Vec<SessionState>,
}
impl Harness {
    fn new(allowed: bool, admission: Option<Arc<dyn ControlAdmission>>) -> Self {
        Self::with(allowed, config(admission))
    }
    fn with(allowed: bool, config: WorkerConfig) -> Self {
        let now = Arc::new(Mutex::new(Instant::now()));
        let time = now.clone();
        let clock: Time = Arc::new(move || *time.lock());
        let fake = Fake::new(clock.clone());
        let shared = session(allowed);
        let engine = Engine::start(&shared, fake.clone(), config, Manual(now.clone())).unwrap();
        Self {
            shared,
            engine,
            now,
            fake,
            sequence: 0,
            presented: (0, 0),
            published: Vec::new(),
        }
    }
    fn join_watcher(&self, max_fps: u32) -> Arc<SessionShared> {
        self.join_viewer(max_fps, false)
    }
    /// A second viewer in slot 1, reading shapes as `cursor_shapes` says.
    fn join_viewer(&self, max_fps: u32, cursor_shapes: bool) -> Arc<SessionShared> {
        let room = &self.engine.room;
        let slot = PeerSlot::new(1).unwrap();
        let shared = Arc::new(SessionShared::new_in_room(
            slot,
            room.wake.clone(),
            room.peer_cursors.clone(),
            room.policy.clone(),
            room.cancel.child_token(),
            Targets::new(max_fps, 4_000_000, 10),
        ));
        room.set_slot(
            slot,
            2,
            RoomSlotConfig {
                shared: shared.clone(),
                color: PeerColor::new(slot.index()).unwrap(),
                limits: VideoLimits { max_fps, ..LIMITS },
                cursor_shapes,
                peer_cursors: true,
                display_switch: false,
                succeeds: None,
            },
        );
        shared
    }
    fn now(&self) -> Instant {
        *self.now.lock()
    }
    /// One iteration at the current time; returns its deadline.
    fn step(&mut self) -> Instant {
        let deadline = match self.engine.iterate() {
            Step::Wait(deadline) => deadline,
            Step::Exit(exit) => panic!("thread C exited: {exit:?}"),
        };
        self.published.push(self.state().record.state);
        deadline
    }
    /// Iterate at every deadline for `span`, with B-send taking every unit when
    /// `send` is set.
    fn run(&mut self, span: Duration, send: bool) {
        self.run_watching(span, send, |_| {});
    }
    /// `run`, with `watch` looking at the harness after every iteration.
    fn run_watching(&mut self, span: Duration, send: bool, mut watch: impl FnMut(&Self)) {
        let end = self.now() + span;
        let mut spins = 0;
        loop {
            let deadline = self.step();
            if send {
                self.sent();
            }
            watch(self);
            if deadline > end {
                *self.now.lock() = end;
                return;
            }
            let now = self.now();
            spins = if deadline > now { 0 } else { spins + 1 };
            assert!(spins < 1000, "thread C spins without waiting");
            *self.now.lock() = deadline.max(now);
        }
    }
    /// Iterate at each deadline until thread C makes one more capture call;
    /// when that call started.
    fn next_capture(&mut self) -> Instant {
        let calls = self.fake.log.lock().captures.len();
        for _ in 0..1000 {
            let deadline = self.step();
            if let Some(&(started, ..)) = self.fake.log.lock().captures.get(calls) {
                return started;
            }
            let now = self.now();
            *self.now.lock() = deadline.max(now);
        }
        panic!("thread C made no capture call");
    }
    /// B-send writes everything queued.
    fn sent(&self) -> Vec<HostUnit> {
        std::iter::from_fn(|| self.shared.outgoing.pop()).collect()
    }
    /// The viewer presents the newest unit of the current generation.
    fn present(&mut self) {
        self.run(Duration::from_millis(50), false);
        let generation = self.state().record.generation;
        let unit = self
            .sent()
            .into_iter()
            .rev()
            .find(|unit| unit.generation == generation)
            .unwrap();
        let now = self.now();
        assert!(
            self.shared
                .auth
                .lock()
                .on_presented(generation, unit.frame_id, now)
        );
        self.presented = (generation, unit.frame_id);
    }
    fn send(&self, command: LaneCommand) {
        assert!(self.shared.lane.push(command));
    }
    fn input(&mut self, input: Input) {
        self.sequence += 1;
        self.send(LaneCommand::Input(InputEvent {
            generation: self.presented.0,
            frame_id: self.presented.1,
            sequence: self.sequence,
            input,
        }));
    }
    fn state(&self) -> EngineState {
        self.shared.state.borrow().clone()
    }
    fn inputs(&self) -> usize {
        self.fake.log.lock().inputs.len()
    }
    /// When thread C read the pointer after `since`.
    fn cursor_reads_after(&self, since: Instant) -> Vec<Instant> {
        let reads = self.fake.cursor_reads.lock();
        reads.iter().copied().filter(|at| *at > since).collect()
    }
    /// Iterate at each deadline until thread C samples the pointer; when it
    /// did, the next sample a whole interval away.
    fn sampled(&mut self) -> Instant {
        let reads = self.fake.cursor_reads.lock().len();
        for _ in 0..1000 {
            let deadline = self.step();
            if self.fake.cursor_reads.lock().len() > reads {
                return self.now();
            }
            let now = self.now();
            *self.now.lock() = deadline.max(now);
        }
        panic!("thread C never sampled the pointer");
    }
    /// Iterate at each deadline, B-send taking every unit, until thread C
    /// reports the pointer anew; when it did.
    fn reported(&mut self) -> Instant {
        let serial = |h: &Self| h.shared.cursor.borrow().as_ref().map(|r| r.serial);
        let before = serial(self);
        for _ in 0..1000 {
            let deadline = self.step();
            self.sent();
            if serial(self) != before {
                return self.now();
            }
            let now = self.now();
            *self.now.lock() = deadline.max(now);
        }
        panic!("thread C never reported the pointer");
    }
    fn captures(&self) -> Vec<(Instant, bool, VideoRate)> {
        let log = self.fake.log.lock();
        log.captures
            .iter()
            .map(|(started, _, keyframe, rate)| (*started, *keyframe, *rate))
            .collect()
    }
}

fn spacing(captures: &[(Instant, bool, VideoRate)]) -> Vec<Duration> {
    captures
        .windows(2)
        .map(|pair| pair[1].0 - pair[0].0)
        .collect()
}

fn listed(state: &EngineState) -> Option<Vec<Display>> {
    let displays = state.record.displays.as_ref()?;
    Some(displays.as_slice().to_vec())
}

/// Thread C on the synthetic platform's own backend, on a clock the test
/// sets, with B-send taking every unit. A dated display's presents land as
/// the clock reaches them, each waking thread C, as ScreenCaptureKit's do.
struct Synth<const PUSH: bool> {
    shared: Arc<SessionShared>,
    engine: Engine<PlatformBackend<Synthetic<PUSH>>, Manual>,
    now: Arc<Mutex<Instant>>,
    probe: Probe,
    /// Viewers that joined, whose units B-send takes too.
    joined: Vec<Arc<SessionShared>>,
}
impl<const PUSH: bool> Synth<PUSH> {
    /// `dated`: a display presenting at this rate, its presents this far
    /// after the first tick's, give or take whole periods.
    fn new(dated: Option<(f64, Duration)>) -> Self {
        let start = Instant::now();
        let now = Arc::new(Mutex::new(start));
        let probe = Probe::default();
        if let Some((hz, phase)) = dated {
            let time = now.clone();
            let epoch = start.checked_sub(Duration::from_secs(1)).unwrap() + phase;
            probe.date(hz, epoch, Arc::new(move || *time.lock()));
        }
        let backend = PlatformBackend::<Synthetic<PUSH>>::open(
            Arc::new(probe.clone()),
            &Probe::display(),
            Journal::default(),
        )
        .unwrap();
        let shared = session(true);
        let engine = Engine::start(&shared, backend, config(None), Manual(now.clone())).unwrap();
        Self {
            shared,
            engine,
            now,
            probe,
            joined: Vec::new(),
        }
    }
    fn now(&self) -> Instant {
        *self.now.lock()
    }
    /// Another viewer, at `limits`.
    fn join(&mut self, limits: VideoLimits) -> Arc<SessionShared> {
        let room = &self.engine.room;
        let index = self.joined.len() + 1;
        let slot = PeerSlot::new(index).unwrap();
        let shared = Arc::new(SessionShared::new_in_room(
            slot,
            room.wake.clone(),
            room.peer_cursors.clone(),
            room.policy.clone(),
            room.cancel.child_token(),
            Targets::new(limits.max_fps, 4_000_000, 10),
        ));
        room.set_slot(
            slot,
            index as u64 + 1,
            RoomSlotConfig {
                shared: shared.clone(),
                color: PeerColor::new(slot.index()).unwrap(),
                limits,
                cursor_shapes: false,
                peer_cursors: false,
                display_switch: false,
                succeeds: None,
            },
        );
        self.joined.push(shared.clone());
        shared
    }
    /// Iterate at every deadline and every present for `span`; the units
    /// B-send took.
    fn run(&mut self, span: Duration) -> Vec<HostUnit> {
        let end = self.now() + span;
        let mut sent = Vec::new();
        let mut spins = 0;
        loop {
            let now = self.now();
            self.probe.land(now);
            let deadline = match self.engine.iterate() {
                Step::Wait(deadline) => deadline,
                Step::Exit(exit) => panic!("thread C exited: {exit:?}"),
            };
            sent.extend(std::iter::from_fn(|| self.shared.outgoing.pop()));
            for joined in &self.joined {
                while joined.outgoing.pop().is_some() {}
            }
            let next = self
                .probe
                .next_present(now)
                .map_or(deadline, |present| present.min(deadline));
            if next > end {
                *self.now.lock() = end;
                return sent;
            }
            spins = if next > now { 0 } else { spins + 1 };
            assert!(spins < 1000, "thread C spins without waiting");
            *self.now.lock() = next.max(now);
        }
    }
    /// From each present to the capture that took it, after the first
    /// `settle` takes.
    fn waits(&self, settle: usize) -> Vec<Duration> {
        self.probe
            .takes()
            .iter()
            .skip(settle)
            .map(|(presented, taken)| *taken - *presented)
            .collect()
    }
}

mod capture;
mod control;
mod cursor;
mod displays;
mod pacing;
mod recovery;
