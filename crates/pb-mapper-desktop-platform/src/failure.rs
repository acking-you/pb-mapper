//! Why a part failed, as a kind thread C acts on rather than a text it
//! would have to parse. A kind rides inside the `io::Error` every call
//! returns, so `Result` stays `io::Result`.

use pb_mapper_desktop_proto::VideoCodec;
use serde::{Deserialize, Serialize};
use std::io;

/// A backend failure of a known kind. Its text is the message alone, so a
/// failure reads as it did before it carried a kind.
#[derive(Clone, Debug)]
pub struct BackendError {
    kind: FailureKind,
    message: String,
    permission: Option<Permission>,
}
impl BackendError {
    pub fn new(kind: FailureKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            permission: None,
        }
    }
    /// `FailureKind::PermissionMissing`, for `permission`.
    pub fn permission_missing(permission: Permission, message: impl Into<String>) -> Self {
        Self {
            permission: Some(permission),
            ..Self::new(FailureKind::PermissionMissing, message)
        }
    }
    pub fn kind(&self) -> FailureKind {
        self.kind
    }
    /// The permission a `PermissionMissing` failure lacks, when the backend
    /// said which.
    pub fn permission(&self) -> Option<Permission> {
        self.permission
    }
}
impl std::fmt::Display for BackendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for BackendError {}
/// `ErrorKind::Unsupported` for `FailureKind::Unsupported`, else `Other`.
impl From<BackendError> for io::Error {
    fn from(failure: BackendError) -> Self {
        let kind = if failure.kind == FailureKind::Unsupported {
            io::ErrorKind::Unsupported
        } else {
            io::ErrorKind::Other
        };
        io::Error::new(kind, failure)
    }
}

/// The kind `error` carries, if a backend gave it one.
pub fn failure_kind(error: &io::Error) -> Option<FailureKind> {
    error
        .get_ref()?
        .downcast_ref::<BackendError>()
        .map(BackendError::kind)
}

/// The permission `error` lacks, if a backend said which.
pub fn missing_permission(error: &io::Error) -> Option<Permission> {
    error
        .get_ref()?
        .downcast_ref::<BackendError>()?
        .permission()
}

/// A permission the operating system asks the computer's owner for before
/// this process may host. Only macOS asks today.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Permission {
    /// Recording the screen (macOS: Screen Recording): hosting at all.
    ScreenCapture,
    /// Posting input events (macOS: Accessibility): control.
    Input,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum FailureKind {
    /// Input belongs to a desktop this backend cannot reach (UAC, the lock
    /// screen) until it returns.
    SecureDesktop,
    /// The selected display is gone.
    DisplayLost,
    CaptureFailed,
    /// The hardware codec itself failed, not the capture around it.
    EncoderFailed {
        codec: VideoCodec,
    },
    Unsupported,
    PermissionMissing,
    ConsentRevoked,
}

/// An error of the hardware codec itself, rather than of the capture or the
/// scaler around it. An H.265 one is `EncoderFailed`: thread C then ends the
/// session, and this host offers H.265 no more. Its kind crosses the
/// helper pipe as it is.
pub fn codec_error(kind: VideoCodec, failure: io::Error) -> io::Error {
    if kind == VideoCodec::H265 {
        BackendError::new(
            FailureKind::EncoderFailed { codec: kind },
            failure.to_string(),
        )
        .into()
    } else {
        failure
    }
}

/// [`FailureKind`] for the desktop crates that decide every kind: a match in
/// another crate on a `#[non_exhaustive]` enum needs a wildcard arm and this
/// needs none, so a new kind does not compile until each decides.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExhaustiveFailureKind {
    SecureDesktop,
    DisplayLost,
    CaptureFailed,
    EncoderFailed { codec: VideoCodec },
    Unsupported,
    PermissionMissing,
    ConsentRevoked,
}
impl FailureKind {
    #[doc(hidden)]
    pub const fn exhaustive(self) -> ExhaustiveFailureKind {
        match self {
            Self::SecureDesktop => ExhaustiveFailureKind::SecureDesktop,
            Self::DisplayLost => ExhaustiveFailureKind::DisplayLost,
            Self::CaptureFailed => ExhaustiveFailureKind::CaptureFailed,
            Self::EncoderFailed { codec } => ExhaustiveFailureKind::EncoderFailed { codec },
            Self::Unsupported => ExhaustiveFailureKind::Unsupported,
            Self::PermissionMissing => ExhaustiveFailureKind::PermissionMissing,
            Self::ConsentRevoked => ExhaustiveFailureKind::ConsentRevoked,
        }
    }
}

/// [`Permission`] for the platforms that answer for every permission, as
/// [`ExhaustiveFailureKind`] is for every kind.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExhaustivePermission {
    ScreenCapture,
    Input,
}
impl Permission {
    #[doc(hidden)]
    pub const fn exhaustive(self) -> ExhaustivePermission {
        match self {
            Self::ScreenCapture => ExhaustivePermission::ScreenCapture,
            Self::Input => ExhaustivePermission::Input,
        }
    }
}
