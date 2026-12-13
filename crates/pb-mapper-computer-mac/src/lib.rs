//! The macOS backend: ScreenCaptureKit stills (macOS 14), Core Graphics
//! events, the window server's window list and the accessibility tree.
//! Screen space is global points, top left of the main display. Input and
//! the tree need Accessibility, screenshots and window titles Screen
//! Recording, both granted to the app that runs the host (the terminal, for
//! the CLI).
#![cfg(target_os = "macos")]

mod apps;
mod ax;
mod cf;
mod display;
mod input;
mod screen;

use pb_mapper_computer_backend::{BackendInfo, ComputerBackend, Picture};
use pb_mapper_computer_proto::{
    Failure, FailureKind, FocusRequest, InputRequest, LaunchReply, LaunchRequest, Permissions,
    ScreenshotRequest, UiActReply, UiActRequest, UiTree, UiTreeRequest, WindowInfo, WindowsRequest,
};

pub struct MacComputer {
    input: input::MacInput,
    screen: screen::Screen,
    snapshots: ax::Snapshots,
}

impl MacComputer {
    pub fn new() -> Result<Self, Failure> {
        Ok(Self {
            input: input::MacInput::new()?,
            screen: screen::Screen::default(),
            snapshots: ax::Snapshots::default(),
        })
    }

    /// Ask for Screen Recording and Accessibility where they are missing;
    /// macOS shows its prompts and the owner grants them in System Settings.
    pub fn request_permissions() -> Permissions {
        let screen = objc2_core_graphics::CGPreflightScreenCaptureAccess()
            || objc2_core_graphics::CGRequestScreenCaptureAccess();
        let accessibility = ax::trusted() || ax::prompt_trust();
        Permissions {
            accessibility: Some(accessibility),
            screen_recording: Some(screen),
        }
    }
}

fn permissions() -> Permissions {
    Permissions {
        accessibility: Some(ax::trusted()),
        screen_recording: Some(objc2_core_graphics::CGPreflightScreenCaptureAccess()),
    }
}

/// Input and the tree work only for an Accessibility client.
pub(crate) fn accessibility_failure() -> Failure {
    Failure::new(
        FailureKind::PermissionDenied,
        "macOS has not granted Accessibility to the app running pb-mapper: allow it in System Settings > Privacy & Security > Accessibility, then restart the host",
    )
}

fn locked() -> Failure {
    Failure::new(
        FailureKind::SecureDesktop,
        "the Mac is locked or another user owns the screen",
    )
}

impl ComputerBackend for MacComputer {
    fn clear_snapshots(&mut self) {
        self.snapshots.clear();
    }

    fn input_displays(&mut self) -> Vec<pb_mapper_computer_proto::DisplayInfo> {
        display::displays()
    }

    fn info(&mut self) -> BackendInfo {
        BackendInfo {
            os_version: display::os_version(),
            displays: display::displays(),
            permissions: permissions(),
            accessibility: ax::trusted(),
        }
    }

    fn screenshot(&mut self, request: &ScreenshotRequest) -> Result<Picture, Failure> {
        if display::locked() {
            return Err(locked());
        }
        let window = match request.window {
            Some(id) => Some(apps::window(id)?.bounds),
            None => None,
        };
        self.screen.capture(&display::displays(), request, window)
    }

    fn input(&mut self, request: &InputRequest) -> Result<u32, Failure> {
        if display::locked() {
            return Err(locked());
        }
        if !ax::trusted() {
            return Err(accessibility_failure());
        }
        self.input.perform(&request.actions)
    }

    fn windows(&mut self, request: &WindowsRequest) -> Result<Vec<WindowInfo>, Failure> {
        apps::windows(request.app.as_deref())
    }

    fn focus(&mut self, request: &FocusRequest) -> Result<(), Failure> {
        apps::focus(request)
    }

    fn launch(&mut self, request: &LaunchRequest) -> Result<LaunchReply, Failure> {
        apps::launch(request)
    }

    fn ui_tree(&mut self, request: &UiTreeRequest) -> Result<UiTree, Failure> {
        if !ax::trusted() {
            return Err(accessibility_failure());
        }
        objc2::rc::autoreleasepool(|_| ax::tree(&mut self.snapshots, request))
    }

    fn ui_act(&mut self, request: &UiActRequest) -> Result<UiActReply, Failure> {
        if !ax::trusted() {
            return Err(accessibility_failure());
        }
        ax::act(&self.snapshots, request)
    }
}
