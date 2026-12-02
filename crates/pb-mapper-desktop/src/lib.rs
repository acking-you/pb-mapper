//! Endpoint-owned desktop sharing, carried by an existing pb-mapper deployment.
//! Hosts explicitly grant view access through a secret invitation. Control is
//! separately enabled at the host and requested by the viewer. TLS 1.3 pins the
//! host certificate from that invitation before sending its bearer capability.
//! The native Windows and macOS backends capture the ordinary desktop. On
//! Windows, an explicitly installed, authorized helper handles UAC/Winlogon
//! on its bound desktop.
#![cfg_attr(docsrs, feature(doc_cfg))]

mod auth;
mod backend;
// Neutral: the Windows encoder uses all of it, macOS' the sample
// conversion and the pipeline rules.
#[cfg_attr(not(windows), allow(dead_code))]
mod codec;
mod host;
mod idr;
mod lane;
mod launch;
mod mapping;
mod modes;
mod native;
// Only the Windows helper speaks it until another platform has an agent.
#[cfg_attr(not(windows), allow(dead_code))]
mod oop;
mod outgoing;
mod pacer;
mod platform;
pub mod privileged;
// Neutral: only the Windows host's video processor uses it so far.
#[cfg_attr(not(windows), allow(dead_code))]
mod scale;
mod scheduler;
mod session;
mod shared;
#[cfg(test)]
mod slow_link;
mod status;
pub mod supervisor;
#[cfg(test)]
mod test_util;
#[cfg(test)]
mod tests;
mod timer;
pub mod trust;
mod viewer;
mod watch;
mod worker;

use pb_mapper_desktop_proto::{input, invite, protocol, video};
use pb_mapper_desktop_qos::{self as qos, credit};
use pb_mapper_desktop_transport::{security, wire};
use std::io;

pub use pb_mapper_desktop_proto::{DesktopContext, Display};

pub use backend::{
    Backend, BackendCaps, BackendError, CursorMode, DRAIN_POLL, Description, FailureKind, HostOs,
    Permission, Presented, Waker, failure_kind, missing_permission,
};
pub use host::{Access, Custom, DisplaySelection, Host, HostBuilder, HostOptions, Native};
pub use input::cursor::{CursorKind, CursorShape};
pub use input::{Button, DoubleClickGuard, Input, InputEvent, Key, cursor::CursorPosition};
pub use invite::{Invitation, InvitationError, InvitationFormat, valid_service};
pub use modes::{DisplayModeError, Mode, ModeList, ModeTarget};
pub use native::{NativeBackend, native_backend};
pub use platform::{
    HostPermissions, HostSupport, UnsupportedReason, displays, host_support, recover_display_modes,
    request_permission,
};
pub use protocol::{
    Adaptation, DesktopKind, NoticeCode, RateModel, RejectReason, Route, SessionState, StateReason,
    StopReason, VideoSize,
};
pub use security::HostIdentity;
pub use status::{HostPath, HostState, HostStatus, HostViewer};
pub use video::{
    EncodedFrame, KeyframeReason, QualityPreset, Resolution, VideoCodec, VideoFormat, VideoLimits,
    VideoRate,
};
pub use viewer::{
    AttachError, ConnectError, ConnectStage, DecoderInfo, DecoderState, Decoders, DesktopView,
    DisplaySwitchError, InputError, IntervalStats, NoticeInfo, PresentedInfo, Pull, UnlockError,
    VideoConsumer, VideoInfo, VideoSink, VideoUnit, Viewer, ViewerConfig, ViewerLink, ViewerReason,
    ViewerState, ViewerStats, ViewerStatus,
};
pub use watch::HostChanges;

/// What only a Windows build has.
#[cfg(windows)]
#[cfg_attr(docsrs, doc(cfg(windows)))]
pub mod windows {
    /// The fused encoder itself, for benches.
    #[doc(hidden)]
    pub use crate::platform::windows::video;
    pub use crate::platform::windows::{dpapi, mf::media_foundation};
}

/// Embedding applications coordinate their other input writers here. Merely
/// viewing a desktop never acquires this lease. Drop releases write admission
/// on end-control, revocation, disconnect, or local stop.
pub trait ControlAdmission: Send + Sync + 'static {
    fn acquire(&self) -> Result<Box<dyn ControlLease>>;
}
pub trait ControlLease: 'static {}
impl<T: 'static> ControlLease for T {}

pub type Result<T> = io::Result<T>;
/// A failure as `ErrorKind::Other`: a message this crate writes, or an
/// error value, which stays the cause; either way its text is the failure's.
pub(crate) fn error(e: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::other(e)
}
