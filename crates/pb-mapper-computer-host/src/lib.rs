//! The computer-use host: what an agent needs to work this computer, served
//! as one pb-mapper service.
//!
//! ```text
//! agent (MCP, CLI) ──pinned TLS over LAN / direct / relay──▶ ComputerHost
//!                                                             ├─ GUI thread: ComputerBackend
//!                                                             │    screenshot · input · windows
//!                                                             │    accessibility tree and actions
//!                                                             ├─ shell: exec, background jobs
//!                                                             ├─ files
//!                                                             └─ forward (ssh's ProxyCommand)
//! ```
//!
//! The service shares the running desktop host's identity. In paired mode
//! use a short-lived agent invitation issued by that host for both paths.
//! With a legacy identity one token covers both services. A `pbc1.` invitation
//! can include the desktop invitation for fallback.
//! This crate names no OS API. The GUI backend is
//! `pb-mapper-computer-mac`, `pb-mapper-computer-win` or, through the app's
//! accessibility service, `pb-mapper-computer-android`, chosen at compile
//! time, and commands, jobs and files are `pb-mapper-computer-shell`'s.
//! Every GUI call runs on one thread that owns the backend.

mod backend;
mod service;

pub use pb_mapper_computer_backend::{
    BackendInfo, CapturePlan, ComputerBackend, Picture, plan_capture,
};
pub use service::{ComputerHost, ComputerOptions, StartError};

#[cfg(target_os = "android")]
pub use pb_mapper_computer_android::AndroidComputer as NativeComputer;
#[cfg(not(any(target_os = "macos", windows, target_os = "android")))]
pub use pb_mapper_computer_backend::Unsupported as NativeComputer;
#[cfg(target_os = "macos")]
pub use pb_mapper_computer_mac::MacComputer as NativeComputer;
#[cfg(windows)]
pub use pb_mapper_computer_win::WinComputer as NativeComputer;

use pb_mapper_computer_proto::{Failure, Permissions};

/// The native backend. Call it on the thread that will use it: the GUI lane
/// calls it on its own.
pub fn native() -> Result<NativeComputer, Failure> {
    NativeComputer::new()
}

/// What a Mac, Windows or Android owner must allow before the native path
/// works, with the request made where the OS shows a prompt.
pub fn request_permissions() -> Permissions {
    NativeComputer::request_permissions()
}
