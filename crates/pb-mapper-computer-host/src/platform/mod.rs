//! What names an OS's APIs, chosen at compile time: the GUI backends
//! `mac/` and `win/` (elsewhere the GUI is unsupported while the shell and
//! files still work), and processes in `unix.rs` and `win/process.rs`.
//! Nothing outside this module calls an OS API.

#[cfg(target_os = "macos")]
mod mac;
#[cfg(unix)]
mod unix;
#[cfg(not(any(target_os = "macos", windows)))]
mod unsupported;
#[cfg(windows)]
mod win;

/// Processes and the host's name, per OS family.
#[cfg(unix)]
pub(crate) use unix::{Tree, contain, hostname};
#[cfg(windows)]
pub(crate) use win::process::{Tree, cmd, contain, hostname};

#[cfg(target_os = "macos")]
pub use mac::MacComputer as NativeComputer;
#[cfg(not(any(target_os = "macos", windows)))]
pub use unsupported::Unsupported as NativeComputer;
#[cfg(windows)]
pub use win::WinComputer as NativeComputer;

use pb_mapper_computer_proto::{Failure, Permissions};

/// The native backend. Call it on the thread that will use it: the GUI lane
/// calls it on its own.
pub fn native() -> Result<NativeComputer, Failure> {
    NativeComputer::new()
}

pub(crate) fn request_permissions() -> Permissions {
    NativeComputer::request_permissions()
}
