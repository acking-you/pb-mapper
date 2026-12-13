//! The Android host: a phone shared as a desktop.
//!
//! Android gives native code neither the screen nor input, so this platform
//! names no Android API. The app's services do: its screen-share service
//! holds the owner's `MediaProjection` consent and draws the mirrored
//! display into a hardware encoder, and its accessibility service plays a
//! controller's finger, keys and text. Both are driven from here through
//! `pb-mapper-android-bridge`, pull-only, so thread C never calls into
//! Java:
//!
//! ```text
//! thread C ─ PlatformBackend<Android>
//!   AndroidDesktop  the display and its rotation, the consent still held
//!   AndroidVideo    open · submit · rate ─▶ capture ◀─ the screen-share service
//!   AndroidInput    finger · keys · text ─▶ input   ◀─ the accessibility service
//!   AndroidStill    one JPEG             ─▶ capture
//! ```
//!
//! What follows from the phone:
//!
//! - **Consent is the grant.** The owner agrees in Android's own dialog
//!   each time sharing starts, and the service attaches; a host starts only
//!   then (`acquire`), on that one consent. When the owner or Android ends
//!   it, every call fails `ConsentRevoked` and the session ends without
//!   reconnecting; a consent given later is the next host's, not this one's.
//! - **Control is a second permission.** Without the accessibility service
//!   the phone is watched, not controlled: input fails `PermissionMissing`
//!   for `Permission::Input`, as on a Mac without Accessibility.
//! - **A rotation is a new display.** The geometry follows the screen, so
//!   thread C starts a new generation at the new size.
//! - **No pointer, no display modes.** A touch screen shows no cursor
//!   (`CursorMode::None`), and its mode is not an app's to change.
//! - **The lock screen is the screen.** It is shared and worked like any
//!   other, where Android leaves the projection running; a window an app
//!   marked secure is black in the picture, by Android's doing.
//!
//! Everything here builds on every platform, and `pb-mapper-desktop-host`,
//! which chooses this platform on Android, tests it on every platform
//! through its `PlatformBackend` and a whole host, against services played
//! by threads; only `sdk_level` names the operating system.

mod input;
mod keys;
mod video;

use pb_mapper_android_bridge::{
    capture::{Capture, DisplayGeometry, Still},
    input::InputQueue,
};
use pb_mapper_desktop_platform::{
    BackendError, CursorMode, CursorSource, Desktop, DisplaySelection, ExhaustiveHostPermissions,
    ExhaustiveHostSupport, ExhaustivePermission, HostSupport, NoModes, Parts, Permission, Platform,
    Result, StillCapture, UnsupportedReason, error,
};
use pb_mapper_desktop_proto::{Display, HostOs, VideoCodec};
use std::{
    future::Future,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

/// Android, as the host's platform.
pub enum Android {}

/// Android 11: the first whose accessibility service takes screenshots,
/// which computer use on the same service needs, and so the one line for
/// everything the app's services do.
pub(crate) const MIN_SDK: u32 = 30;
/// The display's name in a session: a phone shares its built-in display.
const DISPLAY_NAME: &str = "android:0";
/// How long the service is given to read one picture back.
const STILL_WAIT: Duration = Duration::from_secs(3);
const STILL_QUALITY: u8 = 80;

/// What a host on this phone rests on: the screen-share service's capture,
/// which the owner's consent attached, and the accessibility service's
/// input.
pub struct Grant {
    /// The screen-share service's side of the capture bridge.
    pub capture: Arc<Capture>,
    /// The accessibility service's input queue.
    pub input: Arc<InputQueue>,
    /// The screen-share session the host claimed: the owner's one consent.
    pub session: u64,
}

/// The owner has not agreed to share the screen yet, as a failure.
fn not_shared() -> std::io::Error {
    BackendError::permission_missing(
        Permission::ScreenCapture,
        "Android has not been asked to share this phone's screen: start sharing in the app, and agree when Android asks",
    )
    .into()
}

/// The display a session shares, for the screen share's geometry.
pub fn display_of(geometry: DisplayGeometry) -> Display {
    Display {
        id: 0,
        name: DISPLAY_NAME.into(),
        x: 0,
        y: 0,
        width: geometry.width,
        height: geometry.height,
    }
}

/// `Build.VERSION.SDK_INT`, from the system property Android keeps it in.
#[cfg(target_os = "android")]
fn sdk_level() -> u32 {
    // A property's value with its NUL: `PROP_VALUE_MAX` bytes at most.
    let mut value: [libc::c_char; 92] = [0; 92];
    const _: () = assert!(
        libc::PROP_VALUE_MAX == 92,
        "the buffer a property's value takes"
    );
    // SAFETY: a NUL-terminated name, and a buffer of `PROP_VALUE_MAX`.
    let length = unsafe {
        libc::__system_property_get(c"ro.build.version.sdk".as_ptr(), value.as_mut_ptr())
    };
    let length = usize::try_from(length).unwrap_or(0).min(value.len());
    value
        .iter()
        .take(length)
        // A C character as its byte, whatever its sign on this target.
        .map(|character| character.to_ne_bytes()[0])
        .try_fold(0u32, |level, digit| {
            digit.is_ascii_digit().then(|| {
                level
                    .saturating_mul(10)
                    .saturating_add(u32::from(digit - b'0'))
            })
        })
        .unwrap_or(0)
}
/// Where the module is only tested: a phone new enough to host.
#[cfg(not(target_os = "android"))]
fn sdk_level() -> u32 {
    MIN_SDK
}

impl Platform for Android {
    const OS: HostOs = HostOs::Android;
    type Grant = Grant;
    type Desktop = AndroidDesktop;
    type Video = video::AndroidVideo;
    type Input = input::AndroidInput;
    type Cursor = NoCursor;
    type Modes = NoModes;
    type Still = AndroidStill;

    /// A phone on Android 11 or later can host. The owner's consent to
    /// share the screen is asked for as sharing starts, not before, so its
    /// absence is no reason here: `permissions` says whether the screen is
    /// shared now, and whether the accessibility service is on, which
    /// control needs.
    fn support() -> HostSupport {
        let bridge = pb_mapper_android_bridge::shared();
        let reason = (sdk_level() < MIN_SDK).then_some(UnsupportedReason::Platform);
        ExhaustiveHostSupport {
            host: reason.is_none(),
            viewer: true,
            secure_desktop: false,
            os: Some(HostOs::Android),
            reason,
            permissions: Some(
                ExhaustiveHostPermissions {
                    screen_capture: bridge.capture.attached(),
                    input: bridge.input.attached(),
                }
                .into(),
            ),
        }
        .into()
    }
    /// Android asks through the app's own screens, which a host cannot
    /// raise: whether it is granted now.
    fn request(permission: Permission) -> bool {
        let bridge = pb_mapper_android_bridge::shared();
        match permission.exhaustive() {
            ExhaustivePermission::ScreenCapture => bridge.capture.attached(),
            ExhaustivePermission::Input => bridge.input.attached(),
        }
    }
    /// The display the screen share mirrors; none until the owner shares.
    fn displays() -> Result<Vec<Display>> {
        let capture = &pb_mapper_android_bridge::shared().capture;
        Ok(capture.display().map(display_of).into_iter().collect())
    }
    /// Ready at once where the owner already agreed and the service is
    /// attached; a host cannot wait on Android's dialog, which only the
    /// app's own screen raises.
    fn acquire(_: &DisplaySelection) -> impl Future<Output = Result<(Grant, Display)>> + Send {
        let bridge = pb_mapper_android_bridge::shared();
        let acquired = match (bridge.capture.claim(), bridge.capture.display()) {
            (Ok(session), Some(geometry)) => {
                let grant = Grant {
                    capture: Arc::clone(&bridge.capture),
                    input: Arc::clone(&bridge.input),
                    session,
                };
                Ok((grant, display_of(geometry)))
            }
            _ => Err(not_shared()),
        };
        std::future::ready(acquired)
    }
    fn open(grant: &Grant, _: &Display) -> Result<Parts<Self>> {
        Ok(Parts {
            input: input::AndroidInput::new(Arc::clone(&grant.input), Arc::clone(&grant.capture)),
            cursor: NoCursor,
            modes: NoModes,
            still: AndroidStill(Arc::clone(&grant.capture)),
            desktop: AndroidDesktop::new(Arc::clone(&grant.capture), grant.session)?,
        })
    }
    /// Nothing to restore after a crash: a phone's display mode is never
    /// changed.
    fn default_state_dir() -> Option<PathBuf> {
        None
    }
    fn recover(_: &Path) -> Result<usize> {
        Ok(0)
    }
}

/// The phone's screen as the session's desktop: its geometry now, and the
/// consent the host rests on.
pub struct AndroidDesktop {
    capture: Arc<Capture>,
    /// The screen-share session the host claimed.
    session: u64,
}

impl AndroidDesktop {
    fn new(capture: Arc<Capture>, session: u64) -> Result<Self> {
        let desktop = Self { capture, session };
        desktop.held()?;
        Ok(desktop)
    }

    /// The host's consent still holds. Another one in its place (the owner
    /// stopped and agreed again) was not given to this host: it is the
    /// next one's.
    fn held(&self) -> Result<()> {
        match self.capture.session() {
            Some(session) if session == self.session => Ok(()),
            _ => Err(video::revoked()),
        }
    }
}

impl Desktop for AndroidDesktop {
    type Scope = ();
    fn scope(&self) {}
    fn prepare(&mut self, on_switch: impl FnOnce()) -> Result<()> {
        self.held().inspect_err(|_| on_switch())
    }
    fn display(&mut self) -> Result<Display> {
        self.capture
            .display()
            .map(display_of)
            .ok_or_else(video::revoked)
    }
    fn display_matches(&mut self, expected: &Display) -> Result<bool> {
        let geometry = self.capture.display().ok_or_else(video::revoked)?;
        Ok(expected.id == 0
            && expected.x == 0
            && expected.y == 0
            && expected.width == geometry.width
            && expected.height == geometry.height
            && expected.name == DISPLAY_NAME)
    }
    /// One consent, one desktop: a rotation changes the display, not this.
    fn generation(&self) -> u64 {
        0
    }
}

/// A touch screen shows no pointer.
pub struct NoCursor;
impl CursorSource for NoCursor {
    const MODE: CursorMode = CursorMode::None;
    fn read(&mut self) -> Result<Option<(i32, i32, bool)>> {
        Ok(None)
    }
}

/// One picture read back from the screen share, for a session without a
/// video decoder.
pub struct AndroidStill(Arc<Capture>);
impl StillCapture for AndroidStill {
    fn independent(&self) -> impl FnOnce() -> Option<Self> + Send + 'static {
        let capture = self.0.clone();
        move || Some(Self(capture))
    }
    fn jpeg(&mut self, display: &Display) -> Result<Vec<u8>> {
        let still = Still {
            crop: [0, 0, display.width, display.height],
            width: display.width,
            height: display.height,
            quality: STILL_QUALITY,
        };
        self.0
            .still(still, STILL_WAIT)
            .map_err(|failure| video::failed(VideoCodec::Jpeg, failure))
            .and_then(|jpeg| match jpeg.is_empty() {
                true => Err(error("the screen share read back no picture")),
                false => Ok(jpeg),
            })
    }
}
