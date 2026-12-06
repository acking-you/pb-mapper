//! A host whose OS has no native GUI backend: the shell and files work,
//! every GUI call says so.

use crate::backend::{BackendInfo, ComputerBackend, Picture};
use pb_mapper_computer_proto::{
    Failure, FocusRequest, InputRequest, LaunchReply, LaunchRequest, Permissions,
    ScreenshotRequest, UiActReply, UiActRequest, UiTree, UiTreeRequest, WindowInfo, WindowsRequest,
};

pub struct Unsupported;

fn unsupported<T>() -> Result<T, Failure> {
    Err(Failure::unsupported(format!(
        "no native GUI backend on {}; use the remote desktop path",
        std::env::consts::OS
    )))
}

impl Unsupported {
    pub fn new() -> Result<Self, Failure> {
        Ok(Self)
    }
    pub fn request_permissions() -> Permissions {
        Permissions::default()
    }
}

impl ComputerBackend for Unsupported {
    fn info(&mut self) -> BackendInfo {
        BackendInfo::default()
    }
    fn screenshot(&mut self, _: &ScreenshotRequest) -> Result<Picture, Failure> {
        unsupported()
    }
    fn input(&mut self, _: &InputRequest) -> Result<u32, Failure> {
        unsupported()
    }
    fn windows(&mut self, _: &WindowsRequest) -> Result<Vec<WindowInfo>, Failure> {
        unsupported()
    }
    fn focus(&mut self, _: &FocusRequest) -> Result<(), Failure> {
        unsupported()
    }
    fn launch(&mut self, _: &LaunchRequest) -> Result<LaunchReply, Failure> {
        unsupported()
    }
    fn ui_tree(&mut self, _: &UiTreeRequest) -> Result<UiTree, Failure> {
        unsupported()
    }
    fn ui_act(&mut self, _: &UiActRequest) -> Result<UiActReply, Failure> {
        unsupported()
    }
}
