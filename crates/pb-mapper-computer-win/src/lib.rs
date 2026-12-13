//! The Windows backend: screen space is virtual-desktop physical pixels,
//! which the GUI thread sees by being per-monitor DPI aware. Stills come
//! from GDI through xcap, input from `SendInput`, the tree from UI
//! Automation in one cached round trip per window. A non-elevated host
//! cannot drive an elevated window (UIPI), and UAC or the lock screen is
//! another desktop: both are the remote desktop's, through its helper.
#![cfg(windows)]

mod apps;
mod desktop;
mod encode;
mod input;
mod screen;
mod uia;

use pb_mapper_computer_backend::{BackendInfo, ComputerBackend, Picture};
use pb_mapper_computer_proto::{
    Failure, FocusRequest, InputRequest, LaunchReply, LaunchRequest, Permissions,
    ScreenshotRequest, UiActReply, UiActRequest, UiTree, UiTreeRequest, WindowInfo, WindowsRequest,
};

pub struct WinComputer {
    uia: Result<uia::Uia, Failure>,
}

impl WinComputer {
    pub fn new() -> Result<Self, Failure> {
        desktop::enter_gui_thread();
        Ok(Self {
            uia: uia::Uia::new(),
        })
    }

    /// Windows asks no permission of a process in the user's session.
    pub fn request_permissions() -> Permissions {
        Permissions::default()
    }

    fn uia(&mut self) -> Result<&mut uia::Uia, Failure> {
        self.uia.as_mut().map_err(|failure| failure.clone())
    }
}

impl ComputerBackend for WinComputer {
    fn clear_snapshots(&mut self) {
        if let Ok(uia) = &mut self.uia {
            uia.clear();
        }
    }

    fn input_focus(&mut self) -> Result<Option<(u64, u32)>, Failure> {
        desktop::ordinary()?;
        Ok(apps::input_focus())
    }

    fn input_displays(&mut self) -> Vec<pb_mapper_computer_proto::DisplayInfo> {
        desktop::displays()
    }

    fn info(&mut self) -> BackendInfo {
        BackendInfo {
            os_version: desktop::os_version(),
            displays: desktop::displays(),
            permissions: Permissions::default(),
            accessibility: self.uia.is_ok(),
        }
    }

    fn screenshot(&mut self, request: &ScreenshotRequest) -> Result<Picture, Failure> {
        desktop::ordinary()?;
        let window = match request.window {
            Some(id) => Some(apps::window(id)?.bounds),
            None => None,
        };
        screen::capture(&desktop::displays(), request, window)
    }

    fn input(&mut self, request: &InputRequest) -> Result<u32, Failure> {
        desktop::ordinary()?;
        input::perform(&request.actions)
    }

    fn windows(&mut self, request: &WindowsRequest) -> Result<Vec<WindowInfo>, Failure> {
        apps::windows(request.app.as_deref())
    }

    fn focus(&mut self, request: &FocusRequest) -> Result<(), Failure> {
        desktop::ordinary()?;
        apps::focus(request)
    }

    fn launch(&mut self, request: &LaunchRequest) -> Result<LaunchReply, Failure> {
        apps::launch(request)
    }

    fn ui_tree(&mut self, request: &UiTreeRequest) -> Result<UiTree, Failure> {
        desktop::ordinary()?;
        self.uia()?.tree(request)
    }

    fn ui_act(&mut self, request: &UiActRequest) -> Result<UiActReply, Failure> {
        desktop::ordinary()?;
        self.uia()?.act(request)
    }
}
