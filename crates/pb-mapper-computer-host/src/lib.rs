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
//! The service shares the desktop host's identity, so one certificate and one
//! token cover both; the `pbc1.` invitation carries the desktop's `pbd1.`
//! along, for the agent's fallback when the native path fails (UAC, a lock
//! screen, a permission). The OS is named only under `platform/<os>/`, chosen
//! at compile time; every GUI call runs on one thread that owns the backend.

mod backend;
mod files;
mod jobs;
mod picture;
mod platform;
mod service;
mod shell;

pub use backend::{BackendInfo, ComputerBackend, Picture};
pub use picture::{CapturePlan, plan_capture};
pub use platform::{NativeComputer, native};
pub use service::{ComputerHost, ComputerOptions, StartError};

/// What a Mac or Windows owner must allow before the native path works,
/// with the request made where the OS shows a prompt.
pub fn request_permissions() -> pb_mapper_computer_proto::Permissions {
    platform::request_permissions()
}
