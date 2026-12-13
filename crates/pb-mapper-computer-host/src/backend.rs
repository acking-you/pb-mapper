//! The one thread that owns the native backend. Accessibility handles and
//! COM objects stay on the thread that made them, and input from several
//! connections must not interleave, so every GUI call goes through this
//! lane, one at a time.

use pb_mapper_computer_backend::{BackendInfo, ComputerBackend, MAX_IMAGE, Picture};
use pb_mapper_computer_proto::{
    Action, Failure, FailureKind, FocusRequest, HostInfo, InputReply, InputRequest, LaunchRequest,
    MouseButton, ScreenshotRequest, UiActRequest, UiTreeRequest, WindowsReply, WindowsRequest,
};
use pb_mapper_desktop_access::Permit;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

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
    Input(InputRequest),
    Windows(WindowsRequest),
    Focus(FocusRequest),
    Launch(LaunchRequest),
    UiTree(UiTreeRequest),
    UiAct(UiActRequest),
}

struct Job {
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
    /// Set when the host stops: what is still queued is dropped, not run.
    stopped: Arc<AtomicBool>,
}

impl GuiLane {
    /// Start the GUI thread, which makes its backend with `factory` and
    /// ends when every lane is dropped. Fails as `factory` does.
    pub fn start<B, F>(factory: F) -> Result<Self, Failure>
    where
        B: ComputerBackend,
        F: FnOnce() -> Result<B, Failure> + Send + 'static,
    {
        let (sender, mut receiver) = mpsc::channel::<Job>(LANE_DEPTH);
        let (ready, started) = std::sync::mpsc::sync_channel(1);
        let stopped = Arc::new(AtomicBool::new(false));
        let halt = Arc::clone(&stopped);
        let runtime = tokio::runtime::Handle::current();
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
                let mut scope = GuiScope::default();
                loop {
                    let job = if let Some(permit) = &scope.permit {
                        // A pressed button or tree can outlive its connection.
                        // Clean up as soon as the grant ends, even on an idle lane.
                        runtime.block_on(async {
                            tokio::select! {
                                biased;
                                () = permit.cancelled() => None,
                                next = receiver.recv() => Some(next),
                            }
                        })
                    } else {
                        Some(receiver.blocking_recv())
                    };
                    let Some(job) = job else {
                        scope.release(&mut backend);
                        continue;
                    };
                    let Some(Job {
                        permit,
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
                    let result = if let Some(permit) = permit {
                        if permit.may_write() {
                            scope.permit = Some(permit.clone());
                            match call {
                                GuiCall::Input(request) => {
                                    scope.input(&mut backend, request, &permit, &halt)
                                }
                                call => run(&mut backend, call),
                            }
                        } else {
                            Err(revoked())
                        }
                    } else {
                        run(&mut backend, call)
                    };
                    let _ = answer.send(result);
                }
            })
            .map_err(|e| Failure::failed(format!("cannot start the GUI thread: {e}")))?;
        started
            .recv()
            .map_err(|_| Failure::failed("the GUI thread ended while starting"))??;
        Ok(Self { sender, stopped })
    }

    /// What stops the lane: once set, every queued call is dropped unrun.
    pub fn stopper(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.stopped)
    }

    pub async fn call(&self, permit: Option<&Permit>, call: GuiCall) -> Result<Reply, Failure> {
        let (answer, answered) = oneshot::channel();
        self.sender
            .try_send(Job {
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

#[derive(Default)]
struct GuiScope {
    permit: Option<Permit>,
    buttons: Vec<MouseButton>,
}

impl GuiScope {
    fn release(&mut self, backend: &mut impl ComputerBackend) {
        let Some(permit) = self.permit.take() else {
            return;
        };
        backend.clear_snapshots();
        for button in self.buttons.drain(..) {
            let release = InputRequest {
                actions: vec![Action::Button {
                    button,
                    down: false,
                }],
            };
            if !matches!(backend.input(&release), Ok(1)) {
                permit.uncertain();
            }
        }
    }

    /// Split long waits and text only for a revocable desktop grant. A
    /// chord, drag or click remains a balanced OS operation, including its
    /// release. Never run the tail of a batch after the authority changes.
    fn input(
        &mut self,
        backend: &mut impl ComputerBackend,
        request: InputRequest,
        permit: &Permit,
        halt: &AtomicBool,
    ) -> Result<Reply, Failure> {
        request.validate()?;
        let mut performed = 0;
        let check = || {
            if permit.may_write() && !halt.load(Ordering::Acquire) {
                Ok(())
            } else {
                Err(revoked())
            }
        };
        let mut step = |action| {
            check()?;
            let button = match &action {
                Action::Button { button, down } => Some((*button, *down)),
                _ => None,
            };
            if let Some((button, true)) = button
                && !self.buttons.contains(&button)
            {
                self.buttons.push(button);
            }
            let count = backend.input(&InputRequest {
                actions: vec![action],
            })?;
            if count != 1 {
                return Err(Failure::failed("an input step did not complete"));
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
            performed += 1;
        }
        Reply::ok(&InputReply { performed })
    }
}

fn run<B: ComputerBackend>(backend: &mut B, call: GuiCall) -> Result<Reply, Failure> {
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
        GuiCall::Screenshot(request) => {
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
            Reply::with_binary(
                &pb_mapper_computer_proto::ScreenshotReply { meta, format },
                bytes,
            )
        }
        GuiCall::Input(request) => {
            request.validate()?;
            let performed = backend.input(&request)?;
            Reply::ok(&InputReply { performed })
        }
        GuiCall::Windows(request) => Reply::ok(&WindowsReply {
            windows: backend.windows(&request)?,
        }),
        GuiCall::Focus(request) => {
            backend.focus(&request)?;
            Reply::ok(&pb_mapper_computer_proto::Empty {})
        }
        GuiCall::Launch(request) => {
            if request.target.trim().is_empty() {
                return Err(Failure::invalid("launch needs a target"));
            }
            Reply::ok(&backend.launch(&request)?)
        }
        GuiCall::UiTree(request) => Reply::ok(&backend.ui_tree(&request)?),
        GuiCall::UiAct(request) => Reply::ok(&backend.ui_act(&request)?),
    }
}
