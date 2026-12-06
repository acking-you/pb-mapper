//! The seam between the service and an OS: `ComputerBackend`, and the one
//! thread that owns it. Accessibility handles and COM objects stay on the
//! thread that made them, and input from several connections must not
//! interleave, so every GUI call goes through this lane, one at a time.

use crate::picture::MAX_IMAGE;
use pb_mapper_computer_proto::{
    CaptureMeta, DisplayInfo, Failure, FailureKind, FocusRequest, HostInfo, ImageFormat,
    InputReply, InputRequest, LaunchReply, LaunchRequest, Permissions, ScreenshotRequest,
    UiActReply, UiActRequest, UiTree, UiTreeRequest, WindowInfo, WindowsReply, WindowsRequest,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

/// An encoded screenshot and where it sits on screen.
#[derive(Debug, Clone)]
pub struct Picture {
    pub meta: CaptureMeta,
    pub format: ImageFormat,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, Default)]
pub struct BackendInfo {
    pub os_version: String,
    pub displays: Vec<DisplayInfo>,
    pub permissions: Permissions,
    /// Whether the accessibility tree can be read at all.
    pub accessibility: bool,
}

/// What one OS does for the agent. Every method runs on the GUI thread;
/// none needs to be `Send`. Coordinates are in the host's screen space
/// (`pb_mapper_computer_proto::geometry`).
pub trait ComputerBackend: 'static {
    fn info(&mut self) -> BackendInfo;
    fn screenshot(&mut self, request: &ScreenshotRequest) -> Result<Picture, Failure>;
    /// Perform the actions in order; how many were performed.
    fn input(&mut self, request: &InputRequest) -> Result<u32, Failure>;
    fn windows(&mut self, request: &WindowsRequest) -> Result<Vec<WindowInfo>, Failure>;
    fn focus(&mut self, request: &FocusRequest) -> Result<(), Failure>;
    fn launch(&mut self, request: &LaunchRequest) -> Result<LaunchReply, Failure>;
    fn ui_tree(&mut self, request: &UiTreeRequest) -> Result<UiTree, Failure>;
    fn ui_act(&mut self, request: &UiActRequest) -> Result<UiActReply, Failure>;
}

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
                while let Some(Job { call, answer }) = receiver.blocking_recv() {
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
                    let _ = answer.send(run(&mut backend, call));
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

    pub async fn call(&self, call: GuiCall) -> Result<Reply, Failure> {
        let (answer, answered) = oneshot::channel();
        self.sender
            .try_send(Job { call, answer })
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

#[cfg(test)]
mod tests {
    use super::*;
    use pb_mapper_computer_proto::{Action, Point};
    use std::sync::Mutex;

    /// Records its input; the first call takes a while.
    struct Slow(Arc<Mutex<Vec<u32>>>);

    impl ComputerBackend for Slow {
        fn info(&mut self) -> BackendInfo {
            BackendInfo::default()
        }
        fn screenshot(&mut self, _: &ScreenshotRequest) -> Result<Picture, Failure> {
            Err(Failure::unsupported("no screen"))
        }
        fn input(&mut self, request: &InputRequest) -> Result<u32, Failure> {
            let mut seen = self.0.lock().unwrap();
            if seen.is_empty() {
                std::thread::sleep(Duration::from_millis(300));
            }
            seen.push(request.actions.len() as u32);
            Ok(0)
        }
        fn windows(&mut self, _: &WindowsRequest) -> Result<Vec<WindowInfo>, Failure> {
            Ok(Vec::new())
        }
        fn focus(&mut self, _: &FocusRequest) -> Result<(), Failure> {
            Ok(())
        }
        fn launch(&mut self, _: &LaunchRequest) -> Result<LaunchReply, Failure> {
            Ok(LaunchReply { pid: None })
        }
        fn ui_tree(&mut self, _: &UiTreeRequest) -> Result<UiTree, Failure> {
            Err(Failure::unsupported("no tree"))
        }
        fn ui_act(&mut self, _: &UiActRequest) -> Result<UiActReply, Failure> {
            Err(Failure::unsupported("no tree"))
        }
    }

    fn input(n: usize) -> GuiCall {
        GuiCall::Input(InputRequest {
            actions: vec![
                Action::Move {
                    at: Point::new(1.0, 1.0)
                };
                n
            ],
        })
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn queued_input_whose_caller_left_or_whose_host_stopped_never_runs() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&seen);
        let lane = GuiLane::start(move || Ok(Slow(recorded))).unwrap();
        // The first call holds the thread; the second's caller gives up.
        let first = tokio::spawn({
            let lane = lane.clone();
            async move { lane.call(input(1)).await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        let abandoned = tokio::spawn({
            let lane = lane.clone();
            async move { lane.call(input(2)).await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        abandoned.abort();
        // The third is queued when the host stops.
        let stopped = tokio::spawn({
            let lane = lane.clone();
            async move { lane.call(input(3)).await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        lane.stopper().store(true, Ordering::Release);
        assert!(first.await.unwrap().is_ok());
        assert!(stopped.await.unwrap().is_err());
        assert_eq!(*seen.lock().unwrap(), vec![1]);
    }
}
