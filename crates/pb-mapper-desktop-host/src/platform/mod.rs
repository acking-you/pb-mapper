//! The host platform, chosen once, at compile time. A [`Platform`] names a
//! session's parts: the desktop binding, the fused capture and encoder, the
//! injector, the pointer, display modes and stills. `PlatformBackend<P>`
//! (`native.rs`) drives them as one [`Backend`](crate::Backend) with static
//! calls only. The traits are `pb-mapper-desktop-platform`'s, and the macOS
//! and Android platforms crates over it (`pb-mapper-desktop-mac`,
//! `pb-mapper-desktop-android`); Windows' is `windows/`, as its helper is
//! both below this crate's host and above it. Nothing above this module
//! names an operating system: a new one is a crate over the seam and an arm
//! of [`Current`]. "Platforms" in `docs/remote-desktop.md` is the guide.

// The Android platform, `pb-mapper-desktop-android`, with its tests: no
// Android API is named there (the app's services name them), so every
// platform builds and tests it, through `PlatformBackend` and a whole host.
#[cfg(any(target_os = "android", test))]
pub(crate) mod android;
// When the Windows host keeps the display and the system awake.
#[cfg(windows)]
pub(crate) mod awake;
// The Windows background service's checks of its owner's login.
#[cfg(all(windows, feature = "windows-helper"))]
pub(crate) mod login;
// Its own crate, whose pure parts build and are tested on every platform;
// here at the path it had.
#[cfg(target_os = "macos")]
pub(crate) use pb_mapper_desktop_mac as macos;
#[cfg(test)]
pub(crate) mod synthetic;
#[cfg(not(any(windows, target_os = "macos", target_os = "android")))]
pub(crate) mod unsupported;
#[cfg(windows)]
pub(crate) mod windows;

// The seam each platform fills, its own crate; here at the paths it had.
#[cfg(not(any(windows, target_os = "macos", target_os = "android")))]
pub(crate) use pb_mapper_desktop_platform::NoModes;
#[cfg(windows)]
pub(crate) use pb_mapper_desktop_platform::ShapeReads;
pub(crate) use pb_mapper_desktop_platform::{
    CursorSource, Desktop, DisplayModes, Injector, Parts, Platform, StillCapture, VideoSource,
    no_modes,
};
pub use pb_mapper_desktop_platform::{HostPermissions, HostSupport, UnsupportedReason};

use crate::{
    Access, BackendCaps, BackendError, Display, DisplaySelection, FailureKind, HostOptions,
    Permission, Result,
    launch::{Launch, Launcher},
    modes::Journal,
    native::PlatformBackend,
};
use pb_mapper_desktop_platform::ExhaustiveUnsupportedReason;
use std::{path::Path, sync::Arc};

/// This build's platform.
#[cfg(windows)]
pub(crate) type Current = windows::Windows;
#[cfg(target_os = "macos")]
pub(crate) type Current = macos::Macos;
#[cfg(target_os = "android")]
pub(crate) type Current = android::Android;
#[cfg(not(any(windows, target_os = "macos", target_os = "android")))]
pub(crate) type Current = unsupported::Unsupported;

// Thread C's wait, the seam's: a kqueue on macOS, a waitable timer on
// Windows, a condition variable elsewhere.
pub(crate) use pb_mapper_desktop_platform::wait::{Waiter, Wake};

#[cfg(target_os = "macos")]
pub(crate) use macos::timer as timers;
/// Fine process timers, counted by `timer::TimerResolution`: on where the
/// platform coarsens them, nothing elsewhere.
#[cfg(windows)]
pub(crate) use windows::timer as timers;
#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) mod timers {
    pub(crate) fn acquire() {}
    pub(crate) fn release() {}
}

/// Whether this machine can host now, and if not why.
pub fn host_support() -> HostSupport {
    Current::support()
}

/// The displays this machine could share.
pub fn displays() -> Result<Vec<Display>> {
    Current::displays()
}

/// Ask the owner for `permission`, where the operating system asks for it:
/// on macOS the first request shows the system's prompt and lists this app
/// in System Settings, where the owner grants it. Whether it is granted now;
/// macOS applies a new Screen Recording grant once the app starts again.
/// Elsewhere nothing is asked: true.
pub fn request_permission(permission: Permission) -> bool {
    Current::request(permission)
}

/// What sessions on platform `P` can do when their backend does not describe
/// itself in time: its compile-time facts.
pub(crate) fn fallback_caps<P: Platform>() -> BackendCaps {
    BackendCaps {
        lock: <P::Input as Injector>::LOCK,
        unlock: <P::Input as Injector>::UNLOCK,
        physical_keys: <P::Input as Injector>::PHYSICAL_KEYS,
        hires_wheel: <P::Input as Injector>::HIRES_WHEEL,
        os: Some(P::OS),
        cursor: <P::Cursor as CursorSource>::MODE,
        cursor_shapes: <P::Cursor as CursorSource>::SHAPES,
        rate_model: <P::Video as VideoSource>::RATE_MODEL,
        ..BackendCaps::default()
    }
}

/// The platform's own capture and input for `options`. Refused before the
/// host registers where there are none, so that no service is published only
/// to fail every viewer at its encoder.
pub(crate) async fn native_launch(options: &HostOptions) -> Result<Arc<dyn Launch>> {
    let support = Current::support();
    if !support.host {
        return Err(unsupported(support.reason));
    }
    match options.access {
        Access::Ordinary => {
            let (grant, display) = Current::acquire(&options.display).await?;
            let grant = Arc::new(grant);
            let state_dir = options
                .state_dir
                .clone()
                .or_else(Current::default_state_dir);
            let journal = Journal::in_dir(state_dir.clone());
            let replayed = journal.clone();
            Ok(Arc::new(
                Launcher::new(
                    move || {
                        PlatformBackend::<Current>::open(grant.clone(), &display, journal.clone())
                    },
                    fallback_caps::<Current>(),
                )
                .recovering(move || {
                    if let Some(state_dir) = &state_dir {
                        Current::recover(state_dir)?;
                    }
                    Ok(replayed.pending())
                }),
            ))
        }
        // The helper's worker journals and replays in its protected
        // directory; this host keeps nothing.
        Access::Privileged => privileged_launch(&options.display),
    }
}

/// Put back the display modes a host of this process left changed: a
/// crashed one, or one whose restore failed (the ordinary desktop was away).
/// `state_dir` is the host's [`HostOptions::state_dir`]; `None` is this
/// platform's own. A display whose mode its owner changed since is left as
/// it is. How many were restored. A host replays its journal when it starts,
/// and every session before it changes anything; an app calls this once
/// when it starts too.
pub fn recover_display_modes(state_dir: Option<&Path>) -> Result<usize> {
    match state_dir
        .map(Path::to_path_buf)
        .or_else(Current::default_state_dir)
    {
        Some(state_dir) => Current::recover(&state_dir),
        None => Ok(0),
    }
}

#[cfg(windows)]
fn privileged_launch(selection: &DisplaySelection) -> Result<Arc<dyn Launch>> {
    windows::helper::launch(selection)
}
#[cfg(not(windows))]
fn privileged_launch(_: &DisplaySelection) -> Result<Arc<dyn Launch>> {
    Err(BackendError::new(
        FailureKind::Unsupported,
        "privileged desktop access requires Windows",
    )
    .into())
}

/// Whether this machine offers privileged access now, and if not why.
#[cfg(windows)]
pub(crate) fn privileged_support() -> crate::privileged::PrivilegedSupport {
    let ready = windows::helper::ensure_ready();
    crate::privileged::PrivilegedSupport {
        available: ready.is_ok(),
        reason: ready.err().map(|failure| failure.to_string()),
    }
}
#[cfg(not(windows))]
pub(crate) fn privileged_support() -> crate::privileged::PrivilegedSupport {
    crate::privileged::PrivilegedSupport {
        available: false,
        reason: Some("privileged desktop access requires Windows".into()),
    }
}

/// Why a host refuses to start: a missing permission is screen capture,
/// which hosting needs at all (input only gates control); any other reason
/// is `Unsupported`.
fn unsupported(reason: Option<UnsupportedReason>) -> std::io::Error {
    let message = match reason.map(UnsupportedReason::exhaustive) {
        Some(ExhaustiveUnsupportedReason::MediaFoundationMissing) => {
            "Desktop hosting requires Windows Media Foundation"
        }
        Some(ExhaustiveUnsupportedReason::NoDisplay) => "No display is available to share",
        Some(ExhaustiveUnsupportedReason::PermissionMissing) => {
            return BackendError::permission_missing(
                Permission::ScreenCapture,
                "Desktop hosting needs the Screen Recording permission, which this computer has not granted",
            )
            .into();
        }
        Some(ExhaustiveUnsupportedReason::Platform) | None => {
            "Desktop hosting requires Windows, macOS 12.3 or later, or Android 11 or later"
        }
    };
    BackendError::new(FailureKind::Unsupported, message).into()
}
