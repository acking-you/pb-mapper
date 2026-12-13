//! Desktop protocol v2's vocabulary: what the host, the viewer and the
//! Windows helper say to each other and agree on. The messages and their
//! capabilities (`protocol`), a session's video (`video`), a controlling
//! viewer's input and the neutral rules every injector follows (`input`),
//! display modes (`modes`), the invitation (`invite`), and the displays and
//! desktops a host captures.
//!
//! Pure data and its validation: no async runtime and no I/O, so every
//! desktop crate, and an app that only reads the vocabulary, builds on it.
//! `pb-mapper-desktop` re-exports what an embedding app uses.

pub use pb_mapper_desktop_activity as activity;

pub mod access;
pub mod input;
pub mod invite;
pub mod modes;
pub mod protocol;
pub mod video;

use serde::{Deserialize, Serialize};
use std::io;

pub use input::cursor::{CursorKind, CursorPosition, CursorShape};
pub use input::{Button, DoubleClickGuard, Input, InputEvent, Key};
pub use invite::{Invitation, InvitationError, InvitationFormat, valid_service};
pub use modes::{DisplayModeError, Mode, ModeList, ModeTarget};
pub use protocol::{
    Adaptation, AdmissionReason, Codecs, DesktopKind, HostOs, NoticeCode, RateModel, RejectReason,
    RoomInfo, RoomRejection, Route, SessionState, StateReason, StopReason, VideoSize,
};
pub use video::{
    EncodedFrame, KeyframeReason, QualityPreset, Resolution, VideoCodec, VideoFormat, VideoLimits,
    VideoRate,
};

pub type Result<T> = io::Result<T>;
/// A failure as `ErrorKind::Other`: a message this crate writes, or an
/// error value, which stays the cause; either way its text is the failure's.
pub(crate) fn error(e: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::other(e)
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Display {
    pub id: u32,
    pub name: String,
    /// Physical desktop pixels; coordinates may be negative on secondary displays.
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// The capture backend's desktop identity, independent of display resolution.
/// Every switch into/out of a secure desktop must advance `generation`, even
/// when the same monitor and desktop name are reused.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct DesktopContext {
    pub display: Display,
    pub generation: u64,
    pub desktop: DesktopKind,
}
