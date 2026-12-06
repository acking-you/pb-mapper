//! The native backend, chosen at compile time: `mac/` and `win/` name their
//! OS's APIs, and nothing outside them does. Elsewhere the GUI is
//! unsupported while the shell and files still work.

#[cfg(target_os = "macos")]
mod mac;
#[cfg(not(any(target_os = "macos", windows)))]
mod unsupported;
#[cfg(windows)]
mod win;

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
