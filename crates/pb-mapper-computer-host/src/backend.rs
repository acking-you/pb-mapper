//! The one thread that owns the native backend. Accessibility handles and
//! COM objects stay on the thread that made them, and input from several
//! connections must not interleave, so every GUI call goes through this
//! lane, one at a time.

use pb_mapper_computer_backend::{BackendInfo, ComputerBackend, MAX_IMAGE, Picture};
use pb_mapper_computer_proto::{
    Action, Failure, FailureKind, FocusRequest, HostInfo, InputReply, InputRequest, LaunchRequest,
    MouseButton, ScreenshotRequest, UiActRequest, UiTreeRequest, WindowsReply, WindowsRequest,
};
use pb_mapper_computer_proto::{
    CaptureTarget, Captured, Observed, Point, Rect,
    activity::{Activity, Kind, Position, Publisher, Source},
};
use pb_mapper_desktop_access::{
    OperatorKind, PauseReason, Permit,
    operators::{InputLease, Operators, Seat},
};
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use std::time::Instant;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

/// The JSON and binary data of one reply.
#[derive(Debug, Default)]
pub(crate) struct Reply {
    pub json: Vec<u8>,
    pub binary: Vec<u8>,
}

impl Reply {
    pub fn ok<T: serde::Serialize>(value: &T) -> Result<Self, Failure> {
        Self::with_binary(value, Vec::new())
    }
    pub fn with_binary<T: serde::Serialize>(value: &T, binary: Vec<u8>) -> Result<Self, Failure> {
        let json = serde_json::to_vec(&pb_mapper_computer_proto::Outcome::Ok(value))
            .map_err(|e| Failure::failed(format!("the reply does not encode: {e}")))?;
        Ok(Self { json, binary })
    }
    pub fn error(failure: &Failure) -> Self {
        let outcome: pb_mapper_computer_proto::Outcome<()> =
            pb_mapper_computer_proto::Outcome::Error(failure.clone());
        Self {
            // A failure is two strings: it always encodes.
            json: serde_json::to_vec(&outcome).unwrap_or_default(),
            binary: Vec::new(),
        }
    }
}

/// A GUI request, with what the service adds to `info`.
pub(crate) enum GuiCall {
    Info(Box<HostInfo>),
    Screenshot(ScreenshotRequest),
    Input(InputRequest, Option<CaptureTarget>),
    Windows(WindowsRequest),
    Focus(FocusRequest),
    Launch(LaunchRequest),
    UiTree(UiTreeRequest),
    UiAct(UiActRequest),
}

/// The native connection serving the request. Its id is private to this
/// host. Disconnecting it also releases an unfinished drag on an idle lane.
#[derive(Clone)]
struct Origin {
    id: u128,
    participant: Option<u32>,
    ended: CancellationToken,
    seat: Option<Arc<Seat>>,
}

pub(crate) struct GuiSession {
    origin: Origin,
    cleanup: Arc<tokio::sync::Notify>,
}

impl GuiSession {
    pub fn participant(&self) -> Option<u32> {
        self.origin.participant
    }

    pub fn reserve(&mut self, operators: &Operators) -> Result<(), Failure> {
        if self.origin.participant.is_none() {
            let seat = operators
                .reserve(OperatorKind::Agent, None)
                .map_err(|error| Failure::new(FailureKind::Busy, error.to_string()))?;
            self.origin.participant = Some(seat.participant());
            self.origin.seat = Some(Arc::new(seat));
        }
        Ok(())
    }
}

impl Drop for GuiSession {
    fn drop(&mut self) {
        self.origin.ended.cancel();
        self.cleanup.notify_one();
    }
}

struct Job {
    origin: Origin,
    permit: Option<Permit>,
    call: GuiCall,
    answer: oneshot::Sender<Result<Reply, Failure>>,
}

/// Calls queued for the GUI thread before `call` answers `busy`.
const LANE_DEPTH: usize = 16;
/// The longest a GUI call is waited for. A walk of a hung app's tree is
/// bounded by its own deadline well within this, and the longest input the
/// protocol allows (30 s of waits, 8 KiB typed a character at a time, 64
/// drags) too.
const GUI_WAIT: Duration = Duration::from_secs(120);

#[derive(Clone)]
pub(crate) struct GuiLane {
    sender: mpsc::Sender<Job>,
    cleanup: Arc<tokio::sync::Notify>,
    /// Set when the host stops: what is still queued is dropped, not run.
    stopped: Arc<AtomicBool>,
}

impl GuiLane {
    pub fn session(&self, permit: Option<&Permit>) -> GuiSession {
        GuiSession {
            origin: Origin {
                id: rand::random(),
                participant: permit.map(Permit::participant),
                ended: CancellationToken::new(),
                seat: None,
            },
            cleanup: self.cleanup.clone(),
        }
    }

    /// Start the GUI thread, which makes its backend with `factory` and
    /// ends when every lane is dropped. Fails as `factory` does.
    pub fn start<B, F>(
        factory: F,
        activity: Publisher,
        operators: Operators,
    ) -> Result<Self, Failure>
    where
        B: ComputerBackend,
        F: FnOnce() -> Result<B, Failure> + Send + 'static,
    {
        let (sender, mut receiver) = mpsc::channel::<Job>(LANE_DEPTH);
        let (ready, started) = std::sync::mpsc::sync_channel(1);
        let stopped = Arc::new(AtomicBool::new(false));
        let halt = Arc::clone(&stopped);
        let runtime = tokio::runtime::Handle::current();
        let cleanup = Arc::new(tokio::sync::Notify::new());
        let closed = cleanup.clone();
        std::thread::Builder::new()
            .name("pb-mapper-computer-gui".into())
            .spawn(move || {
                let mut backend = match factory() {
                    Ok(backend) => {
                        let _ = ready.send(Ok(()));
                        backend
                    }
                    Err(failure) => {
                        let _ = ready.send(Err(failure));
                        return;
                    }
                };
                let mut scope = GuiScope {
                    operators,
                    activity,
                    ..Default::default()
                };
                loop {
                    let job = runtime.block_on(async {
                        let revoked = async {
                            match &scope.permit {
                                Some(p) => p.cancelled().await,
                                None => std::future::pending().await,
                            }
                        };
                        tokio::select! {
                            biased;
                            () = revoked => None,
                            () = closed.notified() => None,
                            next = receiver.recv() => Some(next),
                        }
                    });
                    let Some(job) = job else {
                        scope.cleanup(&mut backend);
                        continue;
                    };
                    let Some(Job {
                        permit,
                        origin,
                        call,
                        answer,
                    }) = job
                    else {
                        scope.release(&mut backend);
                        break;
                    };
                    // A call whose caller left (its connection closed, its
                    // wait ran out) or whose host stopped is not run: input
                    // must not land after the owner ended the session.
                    if answer.is_closed() {
                        continue;
                    }
                    if halt.load(Ordering::Acquire) {
                        let _ =
                            answer.send(Err(Failure::failed("the computer service is stopping")));
                        continue;
                    }
                    let result =
                        scope.dispatch(&mut backend, call, &origin, permit.as_ref(), &halt);
                    if let Err(failure) = &result
                        && failure.kind == FailureKind::SecureDesktop
                    {
                        if let Some(permit) = &permit {
                            permit.pause(PauseReason::SecureDesktop);
                        }
                        scope.release(&mut backend);
                        scope.activity.clear();
                        scope.operators.clear(None, None);
                        scope.frames.clear();
                        scope.trees.clear();
                        backend.clear_snapshots();
                    }
                    if scope.writer.as_ref().is_some_and(|w| w.id == origin.id)
                        && (scope.buttons.is_empty() || result.is_err())
                    {
                        scope.release(&mut backend);
                    }
                    let _ = answer.send(result);
                }
            })
            .map_err(|e| Failure::failed(format!("cannot start the GUI thread: {e}")))?;
        started
            .recv()
            .map_err(|_| Failure::failed("the GUI thread ended while starting"))??;
        Ok(Self {
            sender,
            stopped,
            cleanup,
        })
    }

    /// What stops the lane: once set, every queued call is dropped unrun.
    pub fn stopper(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.stopped)
    }

    pub async fn call(
        &self,
        permit: Option<&Permit>,
        session: &GuiSession,
        call: GuiCall,
    ) -> Result<Reply, Failure> {
        let (answer, answered) = oneshot::channel();
        self.sender
            .try_send(Job {
                origin: session.origin.clone(),
                permit: permit.cloned(),
                call,
                answer,
            })
            .map_err(|_| Failure::new(FailureKind::Busy, "the GUI lane is full; try again"))?;
        match tokio::time::timeout(GUI_WAIT, answered).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(Failure::failed("the GUI thread ended")),
            Err(_) => Err(Failure::new(
                FailureKind::Timeout,
                format!(
                    "the GUI call did not finish within {} s",
                    GUI_WAIT.as_secs()
                ),
            )),
        }
    }
}

fn revoked() -> Failure {
    Failure::new(
        FailureKind::Revoked,
        "the host withdrew this agent's control",
    )
}

fn changed() -> Failure {
    Failure::new(
        FailureKind::Stale,
        "the frame or input target has changed; take another screenshot",
    )
}

fn interrupted(permit: &Permit) -> Failure {
    if permit.live() {
        Failure::new(
            FailureKind::ControlDenied,
            "input paused before completion; verify any partial input",
        )
    } else {
        revoked()
    }
}

/// Private to this GUI thread. Never retain a title, label or frame
/// bytes, or use a caller's claimed foreground window for authorization.
#[derive(Clone, PartialEq)]
struct Screen {
    displays: Vec<(u32, Rect, f64)>,
    focus: Option<(u64, u32)>,
    window: Option<(u64, u32, Rect)>,
}

impl Screen {
    fn read(backend: &mut impl ComputerBackend, window: Option<u64>) -> Result<Self, Failure> {
        let displays = backend
            .target_displays()?
            .into_iter()
            .map(|d| (d.id, d.bounds, d.scale))
            .collect();
        let focus = match backend.input_focus() {
            Ok(focus) => focus,
            Err(failure)
                if matches!(
                    failure.kind,
                    FailureKind::PermissionDenied | FailureKind::Unsupported
                ) =>
            {
                None
            }
            Err(failure) => return Err(failure),
        };
        let window = if let Some(id) = window {
            let w = backend
                .windows(&WindowsRequest::default())?
                .into_iter()
                .find(|w| w.id == id)
                .ok_or_else(changed)?;
            Some((w.id, w.pid, w.bounds))
        } else {
            None
        };
        Ok(Self {
            displays,
            focus,
            window,
        })
    }

    fn check(
        &self,
        backend: &mut impl ComputerBackend,
        permit: Option<&Permit>,
    ) -> Result<(), Failure> {
        let now = Self::read(backend, self.window.map(|w| w.0));
        if now.as_ref().is_ok_and(|s| s == self) {
            return Ok(());
        }
        if let Some(permit) = permit {
            permit.pause(match &now {
                Err(failure) if failure.kind == FailureKind::SecureDesktop => {
                    PauseReason::SecureDesktop
                }
                Ok(s) if self.displays != s.displays => PauseReason::Display,
                _ => PauseReason::Focus,
            });
        }
        Err(now.err().unwrap_or_else(changed))
    }
}

struct Frame {
    session: u128,
    target: CaptureTarget,
    screen: Screen,
    at: Instant,
}

struct Tree {
    snapshot: u32,
    session: u128,
    revision: Option<u64>,
    ended: CancellationToken,
    at: Instant,
}

#[derive(Default)]
struct GuiScope {
    generation: u64,
    frames: VecDeque<Frame>,
    trees: VecDeque<Tree>,
    operators: Operators,
    writer: Option<Origin>,
    lease: Option<InputLease>,
    activity: Publisher,
    permit: Option<Permit>,
    buttons: Vec<MouseButton>,
}

impl GuiScope {
    fn dispatch(
        &mut self,
        backend: &mut impl ComputerBackend,
        call: GuiCall,
        origin: &Origin,
        permit: Option<&Permit>,
        halt: &AtomicBool,
    ) -> Result<Reply, Failure> {
        if origin.ended.is_cancelled() || permit.is_some_and(|p| !p.live()) {
            return Err(revoked());
        }
        match call {
            GuiCall::Info(_) | GuiCall::Windows(_) => return self.run(backend, call),
            GuiCall::Screenshot(request) => {
                return self.capture(backend, request, permit, origin.id);
            }
            _ => {}
        }
        if let Some(permit) = permit
            && !permit.may_write()
        {
            return Err(interrupted(permit));
        }
        if let GuiCall::UiTree(request) = call {
            let tree = backend.ui_tree(&request)?;
            self.trees.retain(|t| t.snapshot != tree.snapshot);
            if self.trees.len() == 6 {
                self.trees.pop_front();
            }
            self.trees.push_back(Tree {
                snapshot: tree.snapshot,
                session: origin.id,
                revision: permit.map(|p| p.access().revision),
                ended: origin.ended.clone(),
                at: Instant::now(),
            });
            return Reply::ok(&tree);
        }
        if let GuiCall::UiAct(request) = &call {
            let snapshot = request
                .element
                .strip_prefix('s')
                .and_then(|s| s.split_once(':'))
                .and_then(|(id, _)| id.parse::<u32>().ok());
            if !self.trees.iter().any(|t| {
                Some(t.snapshot) == snapshot
                    && t.session == origin.id
                    && t.revision == permit.map(|p| p.access().revision)
                    && t.at.elapsed() < Duration::from_secs(30)
            }) {
                return Err(changed());
            }
        }
        let busy = || {
            Failure::new(
                FailureKind::Busy,
                "another controller has an active gesture",
            )
        };
        if self.writer.as_ref().is_some_and(|w| w.id != origin.id) {
            return Err(busy());
        }
        if self.lease.is_none() {
            self.lease = Some(self.operators.try_native_input().ok_or_else(busy)?);
        }
        self.writer = Some(origin.clone());
        self.permit = permit.cloned();
        if let GuiCall::Input(request, target) = call {
            let screen = target
                .map(|target| {
                    self.frames
                        .iter()
                        .find(|frame| {
                            frame.session == origin.id
                                && frame.target == target
                                && frame.at.elapsed() < Duration::from_secs(30)
                        })
                        .map(|frame| frame.screen.clone())
                        .ok_or_else(changed)
                })
                .transpose()?;
            return self.input(backend, request, screen.as_ref(), permit, halt);
        }
        self.run(backend, call)
    }

    fn capture(
        &mut self,
        backend: &mut impl ComputerBackend,
        request: ScreenshotRequest,
        permit: Option<&Permit>,
        session: u128,
    ) -> Result<Reply, Failure> {
        let access = permit.map(Permit::access);
        let at = Instant::now();
        let screen = Screen::read(backend, request.window)?;
        let Picture {
            meta,
            format,
            bytes,
        } = backend.screenshot(&request)?;
        if bytes.len() > MAX_IMAGE {
            return Err(Failure::failed(
                "the screenshot is too large to send; ask for a smaller max_size or JPEG",
            ));
        }
        screen.check(backend, permit)?;
        if access.map(|a| a.revision) != permit.map(|p| p.access().revision) {
            return Err(changed());
        }
        let target = CaptureTarget {
            nonce: rand::random(),
            participant: access.map(|a| a.participant),
            access_revision: access.map(|a| a.revision),
        };
        if self.frames.back().is_none_or(|frame| {
            frame.screen.displays != screen.displays || frame.screen.focus != screen.focus
        }) {
            self.frames.clear();
            self.generation = self.generation.wrapping_add(1);
        }
        // The newest six targets per stream, also bounded across reconnects.
        self.frames
            .retain(|f| f.at.elapsed() < Duration::from_secs(30));
        if self.frames.iter().filter(|f| f.session == session).count() >= 6
            && let Some(i) = self.frames.iter().position(|f| f.session == session)
        {
            self.frames.remove(i);
        }
        if self.frames.len() >= 6 * usize::from(pb_mapper_computer_proto::access::MAX_OPERATORS) {
            self.frames.pop_front();
        }
        self.frames.push_back(Frame {
            session,
            target,
            screen,
            at,
        });
        Reply::with_binary(
            &Captured {
                display_generation: Some(self.generation),
                access,
                screenshot: pb_mapper_computer_proto::ScreenshotReply { meta, format },
                target: Some(target),
            },
            bytes,
        )
    }

    fn cleanup(&mut self, backend: &mut impl ComputerBackend) {
        if self.writer.as_ref().is_some_and(|w| w.ended.is_cancelled())
            || self.permit.as_ref().is_some_and(|p| !p.may_write())
        {
            self.release(backend);
        }
        if !self.trees.is_empty() {
            self.trees.retain(|t| !t.ended.is_cancelled());
            if self.trees.is_empty() {
                backend.clear_snapshots();
            }
        }
    }

    fn release(&mut self, backend: &mut impl ComputerBackend) {
        let permit = self.permit.take();
        for button in self.buttons.drain(..) {
            let release = InputRequest {
                actions: vec![Action::Button {
                    button,
                    down: false,
                }],
            };
            if !matches!(backend.input(&release), Ok(1))
                && let Some(permit) = &permit
            {
                permit.uncertain();
            }
        }
        self.writer = None;
        self.lease = None;
    }

    /// A native batch can start with a press, click or scroll at the OS
    /// pointer. It may have moved on behalf of a different participant
    /// since this one last pointed. Restore the caller's physical pixel
    /// in logical units before planning the batch, including on Android.
    fn restore_pointer(
        &self,
        backend: &mut impl ComputerBackend,
        request: &mut InputRequest,
    ) -> Result<(), Failure> {
        if !self.buttons.is_empty() {
            return Ok(());
        }
        let first = request.actions.iter().position(|a| {
            !matches!(
                a,
                Action::Wait { .. }
                    | Action::Type { .. }
                    | Action::Keys { .. }
                    | Action::Button { down: false, .. }
            )
        });
        let Some(index) = first else { return Ok(()) };
        if !matches!(
            request.actions[index],
            Action::Button { down: true, .. }
                | Action::Scroll { at: None, .. }
                | Action::Click { at: None, .. }
        ) {
            return Ok(());
        }
        let id = self
            .writer
            .as_ref()
            .and_then(|w| w.participant)
            .ok_or_else(changed)?;
        let (own, other) = self.operators.pointer(id);
        if !other {
            return Ok(());
        }
        let p = own.ok_or_else(changed)?;
        let display = backend
            .input_displays()
            .into_iter()
            .find(|d| {
                d.id == p.display
                    && d.scale.is_finite()
                    && d.scale > 0.0
                    && p.on_display(
                        d.id,
                        (d.bounds.width * d.scale).round() as u32,
                        (d.bounds.height * d.scale).round() as u32,
                    )
            })
            .ok_or_else(changed)?;
        let point = Point::new(
            display.bounds.x + f64::from(p.x) / display.scale,
            display.bounds.y + f64::from(p.y) / display.scale,
        );
        match &mut request.actions[index] {
            Action::Scroll { at, .. } | Action::Click { at, .. } => *at = Some(point),
            _ => request.actions.insert(index, Action::Move { at: point }),
        }
        Ok(())
    }

    /// Split waits and text for revocable grants and bound targets. A
    /// chord, drag or click remains a balanced OS operation, including its
    /// release. Never run the tail of a batch after the authority changes.
    fn input(
        &mut self,
        backend: &mut impl ComputerBackend,
        mut request: InputRequest,
        screen: Option<&Screen>,
        permit: Option<&Permit>,
        halt: &AtomicBool,
    ) -> Result<Reply, Failure> {
        request.validate()?;
        let performed = request.actions.len() as u32;
        self.restore_pointer(backend, &mut request)?;
        let mut feedback = None;
        let ended = self.writer.as_ref().map(|w| w.ended.clone());
        let check = || {
            if halt.load(Ordering::Acquire) {
                Err(Failure::failed("the computer service is stopping"))
            } else if ended.as_ref().is_some_and(CancellationToken::is_cancelled) {
                Err(revoked())
            } else if let Some(p) = permit
                && !p.may_write()
            {
                Err(interrupted(p))
            } else {
                Ok(())
            }
        };
        if let Some(result) = backend.planned_input(
            &request,
            |backend| {
                check()?;
                if let Some(screen) = screen {
                    screen.check(backend, permit)?;
                }
                check()
            },
            check,
        ) {
            return self.applied(backend, &request, result?, performed);
        }
        let mut applied = false;
        let run = || -> Result<(), Failure> {
            let mut step = |action| {
                check()?;
                if let Some(screen) = screen {
                    screen.check(backend, permit)?;
                    check()?;
                }
                let button = match &action {
                    Action::Button { button, down } => Some((*button, *down)),
                    _ => None,
                };
                if let Some((button, true)) = button
                    && !self.buttons.contains(&button)
                {
                    self.buttons.push(button);
                }
                let single = InputRequest {
                    actions: vec![action],
                };
                let count = backend.input(&single)?;
                if count != 1 {
                    return Err(Failure::failed("an input step did not complete"));
                }
                applied = true;
                if let Some(activity) = self.record(backend, &single.actions[0]) {
                    feedback = Some(activity);
                }
                if let Some((button, false)) = button {
                    self.buttons.retain(|b| *b != button);
                }
                Ok(())
            };
            for action in request.actions {
                match action {
                    Action::Wait { mut ms } => {
                        while ms > 0 {
                            check()?;
                            let wait = ms.min(25);
                            std::thread::sleep(Duration::from_millis(u64::from(wait)));
                            ms -= wait;
                        }
                    }
                    Action::Type { text } => {
                        let mut rest = text.as_str();
                        while !rest.is_empty() {
                            let (part, tail) =
                                rest.split_at(rest.floor_char_boundary(32.min(rest.len())));
                            step(Action::Type {
                                text: part.to_owned(),
                            })?;
                            rest = tail;
                        }
                    }
                    action => step(action)?,
                }
            }
            Ok(())
        };
        if let Err(failure) = run() {
            if failure.kind == FailureKind::SecureDesktop
                && let Some(permit) = permit
            {
                permit.pause(PauseReason::SecureDesktop);
            }
            if applied || !self.buttons.is_empty() {
                self.release(backend);
            }
            if applied && failure.kind != FailureKind::Revoked {
                return Err(Failure::new(
                    FailureKind::Partial,
                    "part of the batch was applied; inspect the desktop before continuing",
                ));
            }
            return Err(failure);
        }
        Reply::ok(&Observed {
            access: self.permit.as_ref().map(Permit::access),
            reply: InputReply { performed },
            // A trailing wait can outlive the marker. Never restart
            // its clock or pick up another source's latest input.
            agent_activity: feedback
                .and_then(|last| self.activity.latest().filter(|a| a.seq == last.seq)),
        })
    }

    fn publish(&self, kind: Kind, position: Option<Position>) -> Activity {
        let scope = self.permit.as_ref().map(|permit| {
            let access = permit.access();
            (access.participant, access.revision)
        });
        if let Some(id) = self.writer.as_ref().and_then(|w| w.participant) {
            self.operators.observe(id, Source::Native, kind, position);
        }
        self.activity.publish(Source::Native, kind, position, scope)
    }

    fn record(&self, backend: &mut impl ComputerBackend, action: &Action) -> Option<Activity> {
        let (kind, point) = match action {
            Action::Move { at } if !self.buttons.is_empty() => (Kind::Drag, Some(*at)),
            Action::Move { at } => (Kind::Move, Some(*at)),
            Action::Click { at, .. } => (Kind::Click, *at),
            Action::Drag { to, .. } => (Kind::Drag, Some(*to)),
            Action::Scroll { at, .. } => (Kind::Scroll, *at),
            Action::Button { down: true, .. } => (Kind::Click, None),
            Action::Type { .. } => (Kind::Typing, None),
            Action::Keys { .. } => (Kind::Keys, None),
            Action::Wait { .. } | Action::Button { down: false, .. } => return None,
        };
        let position = point.and_then(|at| input_position(backend, at));
        Some(self.publish(kind, position))
    }

    fn observed<T: serde::Serialize>(&self, reply: T, kind: Kind) -> Result<Reply, Failure> {
        Reply::ok(&Observed {
            access: self.permit.as_ref().map(Permit::access),
            reply,
            agent_activity: Some(self.publish(kind, None)),
        })
    }

    fn applied(
        &self,
        backend: &mut impl ComputerBackend,
        request: &InputRequest,
        applied: u32,
        performed: u32,
    ) -> Result<Reply, Failure> {
        if applied as usize != request.actions.len() {
            return Err(Failure::new(
                FailureKind::Partial,
                "input stopped before the whole batch completed",
            ));
        }
        let agent_activity = request
            .actions
            .iter()
            .take(applied as usize)
            .rev()
            .take_while(|a| !matches!(a, Action::Wait { .. }))
            .find_map(|a| self.record(backend, a));
        Reply::ok(&Observed {
            access: self.permit.as_ref().map(Permit::access),
            reply: InputReply { performed },
            agent_activity,
        })
    }

    fn run<B: ComputerBackend>(&self, backend: &mut B, call: GuiCall) -> Result<Reply, Failure> {
        match call {
            GuiCall::Info(mut info) => {
                let BackendInfo {
                    os_version,
                    displays,
                    permissions,
                    accessibility,
                } = backend.info();
                info.os_version = os_version;
                info.displays = displays;
                info.permissions = permissions;
                info.features.gui = true;
                info.features.accessibility = accessibility;
                Reply::ok(&*info)
            }
            GuiCall::Screenshot(_) | GuiCall::Input(..) | GuiCall::UiTree(_) => {
                Err(Failure::invalid("request needs the GUI scope"))
            }
            GuiCall::Windows(request) => Reply::ok(&WindowsReply {
                windows: backend.windows(&request)?,
            }),
            GuiCall::Focus(request) => {
                backend.focus(&request)?;
                self.observed(pb_mapper_computer_proto::Empty {}, Kind::Focus)
            }
            GuiCall::Launch(request) => {
                if request.target.trim().is_empty() {
                    return Err(Failure::invalid("launch needs a target"));
                }
                Reply::ok(&backend.launch(&request)?)
            }
            GuiCall::UiAct(request) => {
                self.observed(backend.ui_act(&request)?, Kind::Accessibility)
            }
        }
    }
}

/// Work in logical points only until the origin has been subtracted.
/// This also handles a secondary Retina display left of the primary.
fn input_position(backend: &mut impl ComputerBackend, point: Point) -> Option<Position> {
    let display = backend
        .input_displays()
        .into_iter()
        .find(|d| d.bounds.contains(point) && d.scale.is_finite() && d.scale > 0.0)?;
    let pixel = |v: f64| (v * display.scale).round() as u32;
    let width = pixel(display.bounds.width);
    let height = pixel(display.bounds.height);
    if width == 0 || height == 0 {
        return None;
    }
    Some(Position {
        display: display.id,
        width,
        height,
        x: pixel(point.x - display.bounds.x).min(width - 1),
        y: pixel(point.y - display.bounds.y).min(height - 1),
    })
}
