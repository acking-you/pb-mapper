//! Whether this machine can host, and if not why: what a platform's
//! `support` answers and an app reads.

use pb_mapper_desktop_proto::HostOs;
use serde::{Deserialize, Serialize};

/// Whether this machine can host and view, and if it cannot host, why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct HostSupport {
    pub host: bool,
    pub viewer: bool,
    /// The secure desktop (UAC, the lock screen) without the privileged
    /// helper.
    pub secure_desktop: bool,
    pub os: Option<HostOs>,
    pub reason: Option<UnsupportedReason>,
    /// Whether each permission hosting needs is granted, where the operating
    /// system asks the owner for them (macOS); `None` elsewhere. Screen
    /// capture missing is `UnsupportedReason::PermissionMissing`; input
    /// missing leaves hosting view-only.
    pub permissions: Option<HostPermissions>,
}

/// The permissions hosting asks the owner for, and whether each is granted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct HostPermissions {
    /// Recording the screen ([`Permission::ScreenCapture`](crate::Permission::ScreenCapture)).
    pub screen_capture: bool,
    /// Posting input events ([`Permission::Input`](crate::Permission::Input)).
    pub input: bool,
}

/// Why this machine cannot host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum UnsupportedReason {
    /// Hosting is not implemented on this operating system yet.
    Platform,
    /// Windows without Media Foundation (N and KN editions without the Media
    /// Feature Pack, Windows Server without the feature).
    MediaFoundationMissing,
    NoDisplay,
    PermissionMissing,
}

/// [`HostSupport`] as a platform builds it: a literal of a
/// `#[non_exhaustive]` struct cannot be written in another crate, and one of
/// this names every field, so a new field does not compile until each
/// platform sets it.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct ExhaustiveHostSupport {
    pub host: bool,
    pub viewer: bool,
    pub secure_desktop: bool,
    pub os: Option<HostOs>,
    pub reason: Option<UnsupportedReason>,
    pub permissions: Option<HostPermissions>,
}
impl From<ExhaustiveHostSupport> for HostSupport {
    fn from(support: ExhaustiveHostSupport) -> Self {
        let ExhaustiveHostSupport {
            host,
            viewer,
            secure_desktop,
            os,
            reason,
            permissions,
        } = support;
        Self {
            host,
            viewer,
            secure_desktop,
            os,
            reason,
            permissions,
        }
    }
}

/// [`HostPermissions`] as a platform builds it, as
/// [`ExhaustiveHostSupport`] is.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct ExhaustiveHostPermissions {
    pub screen_capture: bool,
    pub input: bool,
}
impl From<ExhaustiveHostPermissions> for HostPermissions {
    fn from(permissions: ExhaustiveHostPermissions) -> Self {
        let ExhaustiveHostPermissions {
            screen_capture,
            input,
        } = permissions;
        Self {
            screen_capture,
            input,
        }
    }
}

/// [`UnsupportedReason`] for the desktop crates that decide every reason: a
/// match in another crate on a `#[non_exhaustive]` enum needs a wildcard arm
/// and this needs none, so a new reason does not compile until each decides.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExhaustiveUnsupportedReason {
    Platform,
    MediaFoundationMissing,
    NoDisplay,
    PermissionMissing,
}
impl UnsupportedReason {
    #[doc(hidden)]
    pub const fn exhaustive(self) -> ExhaustiveUnsupportedReason {
        match self {
            Self::Platform => ExhaustiveUnsupportedReason::Platform,
            Self::MediaFoundationMissing => ExhaustiveUnsupportedReason::MediaFoundationMissing,
            Self::NoDisplay => ExhaustiveUnsupportedReason::NoDisplay,
            Self::PermissionMissing => ExhaustiveUnsupportedReason::PermissionMissing,
        }
    }
}
