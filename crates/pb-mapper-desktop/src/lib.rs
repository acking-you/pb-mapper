//! Endpoint-owned desktop sharing, carried by an existing pb-mapper deployment.
//! Hosts explicitly grant view access through a secret invitation. Control is
//! separately enabled at the host and requested by the viewer. TLS 1.3 pins the
//! host certificate from that invitation before sending its bearer capability.
//! The native Windows and macOS backends capture the ordinary desktop. On
//! Windows, an explicitly installed, authorized helper handles UAC/Winlogon
//! on its bound desktop.
//!
//! The host is `pb-mapper-desktop-host`, the viewer `pb-mapper-desktop-viewer` and
//! what they say to each other `pb-mapper-desktop-proto`; this crate is all three,
//! each item at the path it has always had.
#![cfg_attr(docsrs, feature(doc_cfg))]

pub use pb_mapper_desktop_cursors as cursors;
/// What only a Windows build has.
#[cfg(windows)]
#[cfg_attr(docsrs, doc(cfg(windows)))]
pub use pb_mapper_desktop_host::windows;
pub use pb_mapper_desktop_host::{
    Access, Backend, BackendCaps, BackendError, ControlAdmission, ControlLease, CursorMode, Custom,
    DRAIN_POLL, Description, DisplaySelection, FailureKind, Host, HostBuilder, HostChanges,
    HostIdentity, HostOptions, HostPath, HostPermissions, HostState, HostStatus, HostSupport,
    HostViewer, Native, NativeBackend, Permission, Presented, Result, UnsupportedReason, Waker,
    displays, failure_kind, host_support, missing_permission, native_backend, privileged,
    recover_display_modes, request_permission, trust,
};
pub use pb_mapper_desktop_proto::{
    Adaptation, AdmissionReason, Button, Codecs, CursorKind, CursorPosition, CursorShape,
    DesktopContext, DesktopKind, Display, DisplayModeError, DoubleClickGuard, EncodedFrame, HostOs,
    Input, InputEvent, Invitation, InvitationError, InvitationFormat, Key, KeyframeReason, Mode,
    ModeList, ModeTarget, NoticeCode, QualityPreset, RateModel, RejectReason, Resolution, RoomInfo,
    RoomRejection, Route, SessionState, StateReason, StopReason, VideoCodec, VideoFormat,
    VideoLimits, VideoRate, VideoSize, valid_service,
};
pub use pb_mapper_desktop_proto::{access, activity};
pub use pb_mapper_desktop_viewer::{
    AttachError, ConnectError, ConnectStage, DecoderInfo, DecoderState, Decoders, DesktopConnector,
    DesktopExchange, DesktopView, DisplaySwitchError, InputError, IntervalStats, NoticeInfo,
    PresentedInfo, Pull, UnlockError, VideoConsumer, VideoInfo, VideoSink, VideoUnit, Viewer,
    ViewerConfig, ViewerInputState, ViewerLink, ViewerReason, ViewerState, ViewerStats,
    ViewerStatus, supervisor,
};
pub use pb_mapper_exchange as exchange;
