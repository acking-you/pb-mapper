//! What names an OS's process APIs: each command in a tree killed whole, a
//! process group on Unix and a job object on Windows; and the host's name.

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod win;

#[cfg(unix)]
pub use unix::hostname;
#[cfg(unix)]
pub(crate) use unix::{Tree, contain};
#[cfg(windows)]
pub use win::hostname;
#[cfg(windows)]
pub(crate) use win::{Tree, cmd, contain};
