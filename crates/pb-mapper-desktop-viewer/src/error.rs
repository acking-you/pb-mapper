//! Why a viewer could not connect, or could not send input.
use std::io;

#[derive(Debug)]
pub enum ConnectError {
    /// The host's certificate is not the invitation's: trust was revoked, or
    /// this is not that computer.
    IdentityChanged,
    /// The host speaks another desktop protocol version.
    VersionMismatch,
    /// Another viewer is connected.
    Busy,
    /// A compatible host rejected the authenticated room request.
    Room(pb_mapper_desktop_proto::RoomRejection),
    /// The invitation's token was refused.
    Denied,
    /// The codecs, limits or invitation are invalid, here or at the host.
    InvalidRequest,
    /// The embedding app abandoned the attempt.
    Cancelled,
    Transport(io::Error),
    Protocol(String),
}
impl std::fmt::Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::IdentityChanged => f.write_str(
                "the remote computer's identity changed; ask its owner for a new invitation",
            ),
            Self::VersionMismatch => f.write_str(
                "The other computer runs a different pb-mapper version. Update pb-mapper on both computers.",
            ),
            Self::Busy => f.write_str("the remote computer is already being viewed"),
            Self::Room(failure) => write!(f, "{} (video {:?}, available seats {}, room decoders {:?}, offered {:?})", failure.reason.as_str(), failure.room.video, failure.room.seats_free, failure.room.common, failure.room.offered),
            Self::Denied => f.write_str("the remote computer refused this invitation"),
            Self::InvalidRequest => f.write_str("invalid desktop invitation or video settings"),
            Self::Cancelled => f.write_str("desktop connection cancelled"),
            Self::Transport(error) => write!(f, "{error}"),
            Self::Protocol(message) => write!(f, "desktop protocol error: {message}"),
        }
    }
}
impl std::error::Error for ConnectError {}

#[derive(Debug)]
pub enum InputError {
    /// No current frame was presented recently, the viewer is paused, or the
    /// generation is not the current one.
    NotFresh,
    NotControlling,
    /// The input queue overflowed; control was revoked.
    Congestion,
    Closed,
    Invalid(String),
    /// The batch holds an input the host did not list a capability for
    /// (`Input::PhysicalKey` without `physical_keys`, `Input::Scroll`
    /// without `wheel_hires`); nothing was sent.
    NotOffered,
}
impl std::fmt::Display for InputError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFresh => f.write_str("input needs a current, recently presented picture"),
            Self::NotControlling => f.write_str("control of the remote computer is not granted"),
            Self::Congestion => {
                f.write_str("input congestion; control released while video recovers")
            }
            Self::NotOffered => f.write_str("the remote computer does not take this input"),
            Self::Closed => f.write_str("the desktop session is closed"),
            Self::Invalid(message) => f.write_str(message),
        }
    }
}
impl std::error::Error for InputError {}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum UnlockError {
    Closed,
    /// The host did not list the `unlock` capability.
    NotOffered,
    /// The host has not allowed remote control.
    ControlNotAllowed,
    /// The password is empty, exceeds the protocol bound, or contains line breaks.
    Invalid(&'static str),
}
impl std::fmt::Display for UnlockError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Closed => f.write_str("the desktop session is closed"),
            Self::NotOffered => f.write_str("the remote computer does not support remote unlock"),
            Self::ControlNotAllowed => {
                f.write_str("control of the remote computer is not allowed at the host")
            }
            Self::Invalid(message) => f.write_str(message),
        }
    }
}
impl std::error::Error for UnlockError {}

/// Why a display switch was not sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DisplaySwitchError {
    Closed,
    /// The host did not list the `display_switch` capability, or no
    /// displays yet.
    NotOffered,
    /// The viewer does not control the host.
    NotControlling,
    /// The host does not list that display.
    NotListed,
}
impl std::fmt::Display for DisplaySwitchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Closed => "the desktop session is closed",
            Self::NotOffered => "the remote computer does not offer another display",
            Self::NotControlling => "control of the remote computer is not granted",
            Self::NotListed => "the remote computer does not list that display",
        })
    }
}
impl std::error::Error for DisplaySwitchError {}
