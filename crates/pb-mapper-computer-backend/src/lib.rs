//! The seam between pb-mapper's computer-use host and an operating system:
//! what a native backend does ([`ComputerBackend`]) and reports
//! ([`BackendInfo`]), and how a screenshot is sized to fit one reply
//! ([`plan_capture`]). The backends are `pb-mapper-computer-mac` and
//! `pb-mapper-computer-win`; elsewhere [`Unsupported`] says the GUI is not
//! there while the shell and files still work.

mod picture;
mod unsupported;

pub use picture::{CapturePlan, MAX_IMAGE, plan_capture};
pub use unsupported::Unsupported;

use pb_mapper_computer_proto::{
    Action, CaptureMeta, DisplayInfo, Failure, FocusRequest, ImageFormat, InputRequest,
    LaunchReply, LaunchRequest, Permissions, ScreenshotRequest, UiActReply, UiActRequest, UiTree,
    UiTreeRequest, WindowInfo, WindowsRequest,
};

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
    /// Forget any native element handles when a paired grant ends. Keep
    /// snapshot numbering monotonic so a late reference cannot be reused.
    fn clear_snapshots(&mut self) {}
    fn info(&mut self) -> BackendInfo;
    /// Screen-space layout for input feedback. A backend with an expensive
    /// system information query should return just the display geometry.
    fn input_displays(&mut self) -> Vec<DisplayInfo> {
        self.info().displays
    }
    /// Current geometry for authorizing a capture. Feedback may reuse
    /// the last injected point, but authorization requires a live sample.
    fn target_displays(&mut self) -> Result<Vec<DisplayInfo>, Failure> {
        Ok(self.input_displays())
    }
    /// Foreground window and process. No title or accessibility contents.
    fn input_focus(&mut self) -> Result<Option<(u64, u32)>, Failure> {
        self.windows(&WindowsRequest::default()).map(|windows| {
            windows
                .into_iter()
                .find(|w| w.focused)
                .map(|w| (w.id, w.pid))
        })
    }
    fn screenshot(&mut self, request: &ScreenshotRequest) -> Result<Picture, Failure>;
    /// Backends that must plan a whole gesture before starting any of
    /// it can execute that plan here. Check the target before each
    /// independent delivery. Call `accepted` after each action completes,
    /// before advancing to the next step, even when a later step can fail.
    /// Other backends use the host's input steps.
    fn planned_input(
        &mut self,
        _request: &InputRequest,
        _check: impl FnMut(&mut Self) -> Result<(), Failure>,
        _while_waiting: impl Fn() -> Result<(), Failure>,
        _accepted: impl FnMut(&mut Self, &Action),
    ) -> Option<Result<u32, Failure>>
    where
        Self: Sized,
    {
        None
    }
    /// Perform the actions in order; how many were performed.
    fn input(&mut self, request: &InputRequest) -> Result<u32, Failure>;
    fn windows(&mut self, request: &WindowsRequest) -> Result<Vec<WindowInfo>, Failure>;
    fn focus(&mut self, request: &FocusRequest) -> Result<(), Failure>;
    fn launch(&mut self, request: &LaunchRequest) -> Result<LaunchReply, Failure>;
    fn ui_tree(&mut self, request: &UiTreeRequest) -> Result<UiTree, Failure>;
    fn ui_act(&mut self, request: &UiActRequest) -> Result<UiActReply, Failure>;
}
