//! The seam between pb-mapper's remote desktop host and an operating
//! system. A [`Platform`] names a session's parts (the desktop binding, the
//! fused capture and encoder, the injector, the pointer, display modes and
//! stills), which the host's thread C drives with static calls only. A part
//! fails with a [`BackendError`] of a [`FailureKind`] thread C acts on, and a
//! push source wakes thread C through its [`Waker`]. Display modes change
//! only dynamically, journalled first ([`modes`]), so a crashed host's are
//! undone at its next start; [`wait`] is thread C's one wait.
//!
//! The platforms are `pb-mapper-desktop-mac`, `pb-mapper-desktop-android`
//! and the Windows backend of `pb-mapper-desktop-host`, which chooses one at
//! compile time and re-exports what an app uses of this crate at the paths
//! it always had.

mod failure;
pub mod modes;
mod parts;
mod support;
pub mod wait;

pub use failure::{
    BackendError, ExhaustiveFailureKind, ExhaustivePermission, FailureKind, Permission,
    codec_error, failure_kind, missing_permission,
};
pub use parts::{
    CursorMode, CursorSource, Desktop, DisplayModes, DisplaySelection, Injector, NoModes, NoStill,
    Parts, Platform, Presented, SHAPE_RETRY, ShapeReads, StillCapture, VideoSource, no_modes,
};
pub use support::{
    ExhaustiveHostPermissions, ExhaustiveHostSupport, ExhaustiveUnsupportedReason, HostPermissions,
    HostSupport, UnsupportedReason,
};
pub use wait::Waker;

use std::{io, path::Path};

pub type Result<T> = io::Result<T>;

/// A failure as `ErrorKind::Other`: a message this crate writes, or an
/// error value, which stays the cause; either way its text is the failure's.
pub fn error(e: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::other(e)
}

/// Replaces `path` with `bytes` all at once: a new file beside it, readable
/// by its owner alone where the platform has modes, synced, renamed over it
/// and its directory synced, so a crash leaves the old file or the new one,
/// never a torn one. The directory is created first.
///
/// The sequence is core's `durable_file::replace_contents`; its failures
/// arrive as the I/O error of the step that failed.
pub fn write_durably(path: &Path, bytes: &[u8]) -> Result<()> {
    use pb_mapper_core::durable_file::{NewFileMode, replace_contents};
    let (Some(directory), Some(_)) = (path.parent(), path.file_stem()) else {
        return Err(error("invalid private file path"));
    };
    std::fs::create_dir_all(directory)?;
    replace_contents(path, bytes, NewFileMode::Exactly(0o600)).map_err(io::Error::from)
}
