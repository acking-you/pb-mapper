//! What a platform fills: a [`Platform`] names a session's parts (the
//! desktop binding, the fused capture and encoder, the injector, the
//! pointer, display modes and stills), each built and used on the session's
//! thread C. The host's `PlatformBackend<P>` drives them as one `Backend`,
//! with static calls only.

use crate::{
    BackendError, FailureKind, HostSupport, Permission, Result, Waker,
    modes::{Mode, Setting},
};
use pb_mapper_desktop_proto::{
    Button, CursorShape, DesktopKind, Display, DoubleClickGuard, EncodedFrame, HostOs, Key,
    RateModel, VideoCodec, VideoLimits, VideoRate, input::held::Pressed,
};
use serde::{Deserialize, Serialize};
use std::{
    future::Future,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// Which display a host shares.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum DisplaySelection {
    /// The primary display.
    #[default]
    Primary,
    /// The display of this [`Display::id`]. The id belongs to the running
    /// system: a reboot or a mode change may give the display another one.
    ///
    /// [`Display::id`]: pb_mapper_desktop_proto::Display::id
    Id(u32),
    /// The display of this [`Display::name`] (`\\.\DISPLAY1` on Windows),
    /// which stays the same: the key to keep when a choice is saved.
    ///
    /// [`Display::name`]: pb_mapper_desktop_proto::Display::name
    Device(String),
}

/// An operating system that hosts: a session's parts, built on its thread C.
pub trait Platform: Sized + 'static {
    const OS: HostOs;
    /// Host-scoped consent and resources, acquired once per host, never per
    /// session. Windows: `()`.
    type Grant: Send + Sync + 'static;
    type Desktop: Desktop;
    type Video: VideoSource<Grant = Self::Grant>;
    type Input: Injector;
    type Cursor: CursorSource;
    type Modes: DisplayModes;
    type Still: StillCapture;

    /// Can this machine host now, and if not why. Cheap.
    fn support() -> HostSupport;
    /// Ask the owner for `permission` where the operating system asks;
    /// whether it is granted now. Elsewhere there is nothing to ask.
    fn request(permission: Permission) -> bool {
        let _ = permission;
        true
    }
    fn displays() -> Result<Vec<Display>>;
    /// Outside thread C, when a host starts and before it registers; it may
    /// wait on a person (a consent dialog). Resolves the selection. Windows:
    /// ready at once.
    fn acquire(
        selection: &DisplaySelection,
    ) -> impl Future<Output = Result<(Self::Grant, Display)>> + Send;
    /// On thread C: the session's parts, built there because they are not
    /// `Send`. Re-resolves the display by `Display::name` when its id is
    /// stale.
    fn open(grant: &Self::Grant, display: &Display) -> Result<Parts<Self>>;
    /// Where an in-process host keeps what it must restore after a crash.
    fn default_state_dir() -> Option<PathBuf>;
    /// Replay the display-mode journal under `state_dir`: restore what a
    /// host left changed, unless its owner changed it since. How many
    /// entries it restored.
    fn recover(state_dir: &Path) -> Result<usize>;
}

/// A session's parts. They drop in this order: the desktop binding last,
/// after everything that may still touch the desktop.
pub struct Parts<P: Platform> {
    pub input: P::Input,
    pub cursor: P::Cursor,
    pub modes: P::Modes,
    pub still: P::Still,
    pub desktop: P::Desktop,
}

/// The input desktop this thread captures and injects on.
pub trait Desktop: Sized {
    /// Held around every OS call on thread C. Windows: per-monitor DPI
    /// awareness.
    type Scope;
    fn scope(&self) -> Self::Scope;
    /// Foreground window identity for on-demand input. This value never
    /// goes to a viewer and is never queried by normal video or input.
    fn focus_marker(&self) -> Option<u64> {
        None
    }
    /// Bind to the current input desktop. Runs `on_switch` (release held
    /// input, drop the video source) before returning when the binding
    /// moved, and when the ordinary desktop is not the input desktop, which
    /// fails with `SecureDesktop`.
    fn prepare(&mut self, on_switch: impl FnOnce()) -> Result<()>;
    /// `prepare` around a capture or a pointer read, where a check that
    /// passed a moment ago may answer instead: a platform whose check is a
    /// costly round trip reuses a pass briefly (macOS: 16 ms), never a
    /// failure, and `on_switch` does not run on a reuse. The injection
    /// boundary and the context check always call `prepare`, which renews
    /// what this reuses. By default, `prepare`.
    fn prepare_recent(&mut self, on_switch: impl FnOnce()) -> Result<()> {
        self.prepare(on_switch)
    }
    /// The geometry now. A display whose handle went stale is found again
    /// by its device name before this fails.
    fn display(&mut self) -> Result<Display>;
    /// Whether the display is still `expected`, without allocating its name.
    fn display_matches(&mut self, expected: &Display) -> Result<bool> {
        Ok(&self.display()? == expected)
    }
    /// `display_matches` around a capture or a pointer read, where a
    /// geometry read a moment ago that matched may answer, as
    /// `prepare_recent`. By default, `display_matches`.
    fn display_matches_recent(&mut self, expected: &Display) -> Result<bool> {
        self.display_matches(expected)
    }
    /// Nothing `prepare_recent` and `display_matches_recent` reuse answers
    /// any more: the next of each checks now. After this backend's own
    /// display mode change or restore, whose new geometry a check a moment
    /// before would not see. By default nothing is reused, so nothing.
    fn forget_recent(&mut self) {}
    fn generation(&self) -> u64 {
        0
    }
    fn kind(&self) -> DesktopKind {
        DesktopKind::Ordinary
    }
    /// The desktop moved since the last `prepare` (a privileged binding).
    fn changed(&self) -> bool {
        false
    }
}

/// Capture and encode fused, as thread C sees them.
pub trait VideoSource: Sized {
    type Grant;
    /// `Some(poll)`: output that thread C polls for. `None`: the source
    /// pushes, and wakes thread C. `PlatformBackend` reports it while no
    /// source is open, and the open source's `drain_poll` once one is.
    const DRAIN: Option<Duration>;
    /// `Some(poll)`: a capture with no new picture that thread C asks again
    /// this often while the desktop is active. `None`: the source wakes
    /// thread C for a new picture. Reported while no source is open, as
    /// `DRAIN` is.
    const CAPTURE_POLL: Option<Duration> = Self::DRAIN;
    /// How its encoder budgets the bitrate, which each session's QoS starts
    /// from: one frame's share at the nominal rate per frame, unless the
    /// platform's encoder was measured to budget per second.
    const RATE_MODEL: RateModel = RateModel::Nominal;
    /// Asked only for a viewer that decodes the codec; the platform caches
    /// the answer per adapter.
    fn encodes(display: &Display, codec: VideoCodec) -> bool;
    fn open(
        grant: &Self::Grant,
        display: &Display,
        codec: VideoCodec,
        limits: VideoLimits,
        rate: VideoRate,
        waker: &Waker,
    ) -> Result<Self>;
    fn codec(&self) -> VideoCodec;
    fn set_rate(&mut self, rate: VideoRate) -> Result<()>;
    /// Capture and submit one picture, without blocking. A source with no
    /// new picture to submit, or whose encoder has not asked for input yet,
    /// reports `false`, leaving the worker's tick armed: a push source names
    /// when it needs the next one (`idle_until`) or wakes the worker, and the
    /// worker asks a pull source (`capture_poll` is `Some`) again, after that
    /// interval while the desktop is active or units are pending and a period
    /// later while it is still. A source whose encoder is full returns
    /// `true`, which spends the tick as backpressure, and keeps the IDR
    /// request; one that can tell before it captures says so in `full`.
    fn submit(&mut self, keyframe: bool) -> Result<bool>;
    /// The encoder holds as many units as this source lets it, fewer than
    /// thread C's own bound: thread C skips the due tick without a `submit`,
    /// and counts it, as for its own bound (`Backend::video_full`).
    fn full(&self) -> bool {
        false
    }
    /// When the display presented the picture the last `submit` submitted,
    /// and the presents it covers; `None` when it submitted nothing, a
    /// repeat, or a picture it cannot date (`Backend::submitted_picture`).
    fn presented(&self) -> Option<Presented> {
        None
    }
    /// When the display presented the new picture a push source has ready
    /// for the next `submit`, and the presents it covers; `None` when it has
    /// none, or cannot date it. Asked only by the privileged helper's worker,
    /// which tells its host the picture's age.
    fn published(&self) -> Option<Presented> {
        None
    }
    /// When to try again on a push source, if it has nothing ready now.
    fn idle_until(&self, keyframe_due: Option<Instant>) -> Option<Instant> {
        let _ = keyframe_due;
        None
    }
    fn drain(&mut self) -> Result<Option<EncodedFrame>>;
    fn pending(&self) -> usize;
    /// How often thread C polls this source's output (`DRAIN`). A method,
    /// so that an encoder that cannot push after all can fall back to
    /// polling.
    fn drain_poll(&self) -> Option<Duration> {
        Self::DRAIN
    }
    /// How often thread C asks this source's idle capture again
    /// (`CAPTURE_POLL`), as `drain_poll` is a method.
    fn capture_poll(&self) -> Option<Duration> {
        Self::CAPTURE_POLL
    }
    /// Every viewer paused, or one resumed (`Backend::video_paused`). A pull
    /// source does nothing while thread C captures nothing.
    fn paused(&mut self, paused: bool) {
        let _ = paused;
    }
    /// Serve `limits` on `display` as this source is, without a rebuild:
    /// `Ok(true)` when it now does (only the frame rate changed, say), and
    /// `Ok(false)` or a failure when it must be built again.
    fn retune(&mut self, display: &Display, limits: VideoLimits) -> Result<bool> {
        let _ = (display, limits);
        Ok(false)
    }
}

/// Injection primitives. The release obligation, validation and the desktop
/// checks live once, in `PlatformBackend`.
pub trait Injector: Sized {
    /// The compile-time default; the runtime truth is `can_lock`.
    const LOCK: bool;
    /// The compile-time default; the runtime truth is `can_unlock`.
    const UNLOCK: bool = false;
    /// Whether [`Injector::physical_key`] presses keys: a host lists
    /// `physical_keys` only then.
    const PHYSICAL_KEYS: bool = false;
    /// Whether [`Injector::scroll`] scrolls in 1/120 of a notch: a host
    /// lists `wheel_hires` only then. Without it `PlatformBackend` turns an
    /// `Input::Scroll` into whole notches of [`Injector::wheel`].
    const HIRES_WHEEL: bool = false;
    fn can_lock(&self) -> bool {
        Self::LOCK
    }
    fn can_unlock(&self) -> bool {
        Self::UNLOCK
    }
    /// Absolute physical virtual-desktop pixels: display origin plus offset.
    fn pointer(&mut self, x: i32, y: i32) -> Result<()>;
    fn button(&mut self, button: Button, down: bool) -> Result<()>;
    fn wheel(&mut self, horizontal: i32, vertical: i32) -> Result<()>;
    fn key(&mut self, key: Key, down: bool) -> Result<()>;
    /// Unicode insertion. `text` holds no `\n`, `\r` or `\t`: those reach
    /// the platform as Enter and Tab through [`Injector::key`].
    fn text(&mut self, text: &str) -> Result<()>;
    /// Press or release the key at a place on the keyboard, as the hardware
    /// would: `usage` is its USB HID usage on the keyboard page (0x07),
    /// within 0x04..=0xE7, already validated. The layout and input method
    /// active on the host decide what it types, so the host's own input
    /// method composes; modifiers are physical keys too (0xE0..=0xE7, left
    /// and right apart). A usage this platform has no key for is ignored:
    /// `Ok`, nothing pressed, and so nothing to release. The release
    /// obligation lives in `PlatformBackend`, which releases a held usage
    /// through [`Injector::release`]. Called only when
    /// [`Injector::PHYSICAL_KEYS`]; the default refuses.
    fn physical_key(&mut self, usage: u16, down: bool) -> Result<()> {
        let _ = (usage, down);
        Err(BackendError::new(FailureKind::Unsupported, "physical keys").into())
    }
    /// Scroll by `(horizontal, vertical)` units of 1/120 of a notch
    /// ([`SCROLL_UNITS_PER_NOTCH`](pb_mapper_desktop_proto::input::SCROLL_UNITS_PER_NOTCH)),
    /// already validated, positive down and right. `continuous` is a
    /// trackpad's travel or a fling, which a platform may scroll smoothly;
    /// otherwise a wheel's notches and parts of one. Called only when
    /// [`Injector::HIRES_WHEEL`]; the default refuses.
    fn scroll(&mut self, horizontal: i32, vertical: i32, continuous: bool) -> Result<()> {
        let _ = (horizontal, vertical, continuous);
        Err(BackendError::new(FailureKind::Unsupported, "high-resolution scrolling").into())
    }
    /// Drop what [`Injector::scroll`] kept short of a step of its own (a
    /// line, a point): `PlatformBackend` calls it as it releases held input,
    /// so what one controller scrolled never completes the next one's step.
    /// The default keeps nothing.
    fn forget_scroll(&mut self) {}
    /// Called only when `can_lock`.
    fn lock(&mut self) -> Result<()>;
    /// Called only when `can_unlock`.
    fn unlock(&mut self, password: &str) -> Result<()> {
        let _ = password;
        Err(BackendError::new(FailureKind::Unsupported, "unlock the desktop").into())
    }
    fn double_click(&mut self) -> Option<DoubleClickGuard> {
        None
    }
    /// Everything is about to be let go of: the controller lost the
    /// desktop. An injector that queues its input drops what has not been
    /// played yet, so nothing asked before plays after; the others have
    /// played it already.
    fn cut(&mut self) {}
    /// Let go of a held key or button. A failure keeps it held for the next
    /// release, and is not an input failure to diagnose.
    fn release(&mut self, pressed: Pressed) -> Result<()> {
        match pressed {
            Pressed::Button(button) => self.button(button, false),
            Pressed::Key(key) => self.key(key, false),
            Pressed::Physical(usage) => self.physical_key(usage, false),
        }
    }
}

pub trait CursorSource: Sized {
    const MODE: CursorMode;
    /// `shape` reports the pointer's shape: the host lists `cursor_shape`.
    const SHAPES: bool = false;
    fn mode(&self) -> CursorMode {
        Self::MODE
    }
    /// The absolute pointer and whether it shows; `None` where the platform
    /// has none.
    fn read(&mut self) -> Result<Option<(i32, i32, bool)>>;
    /// The shape of the pointer the last `read` saw, when it may have
    /// changed since the last `Some` this source returned; the first call
    /// returns the shape now.
    ///
    /// - When: on thread C, only in a session whose viewer reads shapes,
    ///   right after a `read` that found the pointer showing on the shared
    ///   display, every 16 ms while capturing (once a period at a faster
    ///   pace, down to 8 ms), and 2 ms and 8 ms after the last move from a
    ///   controller that reads shapes (sooner for a look an earlier move
    ///   left), inside the desktop's scope.
    ///   `PlatformBackend` checked the desktop around that `read`. Never
    ///   while the pointer is hidden or on another display: nothing of it
    ///   reaches the viewer then, which keeps the last shape.
    /// - Unchanged: decide it by the cheapest identity the OS gives the
    ///   pointer (Windows: the `HCURSOR` the `read` saw; macOS: the window
    ///   server's cursor seed), never by reading pixels each call, and
    ///   return `None`. Thread C compares content, so a new identity with an
    ///   equal image costs one extraction and nothing on the wire. `None`
    ///   also when the pointer has no shape now: the last one stays.
    ///   [`ShapeReads`] keeps the identities.
    /// - Units and bounds: the bitmap in the host's physical pixels,
    ///   straight RGBA8. Check the image's size with `CursorShape::readable`
    ///   before allocating or copying a pixel of it, then build the shape
    ///   with `CursorShape::fitted`, which scales anything larger than
    ///   `CursorShape::MAX_SIDE` down. `kind` names a standard shape the OS
    ///   identifies as such, else `Custom`.
    /// - Failure: thread C keeps the last shape and goes on capturing. A
    ///   refusal (`InvalidData`: too large, or not a bitmap of its size) is
    ///   not read again for that identity; any other failure is, after
    ///   `SHAPE_RETRY` ([`ShapeReads`]).
    fn shape(&mut self) -> Result<Option<CursorShape>> {
        Ok(None)
    }
}

/// How soon a pointer shape whose read failed is read again.
pub const SHAPE_RETRY: Duration = Duration::from_millis(250);

/// Which pointer identity a [`CursorSource`] last read the shape of: one is
/// read once, a failed read of it again after [`SHAPE_RETRY`], and one the
/// size rule refused (`InvalidData`) never again, so a broken or huge cursor
/// costs one read, not one per tick.
pub struct ShapeReads<I> {
    /// The identity read last, and, after a failure that may pass, when it
    /// is due again.
    tried: Option<(I, Option<std::time::Instant>)>,
}
impl<I> Default for ShapeReads<I> {
    fn default() -> Self {
        Self { tried: None }
    }
}
impl<I: Copy + PartialEq> ShapeReads<I> {
    /// The identity read last, whatever the read gave.
    pub fn last(&self) -> Option<I> {
        self.tried.map(|(identity, _)| identity)
    }
    /// Whether to read the shape of `identity` at `now`.
    pub fn due(&self, identity: I, now: std::time::Instant) -> bool {
        match self.tried {
            Some((tried, retry)) if tried == identity => retry.is_some_and(|at| now >= at),
            _ => true,
        }
    }
    /// What the read of `identity` at `now` gave.
    pub fn record<T>(&mut self, identity: I, read: &Result<T>, now: std::time::Instant) {
        let retry = match read {
            Err(failure) if failure.kind() != std::io::ErrorKind::InvalidData => {
                Some(now + SHAPE_RETRY)
            }
            Ok(_) | Err(_) => None,
        };
        self.tried = Some((identity, retry));
    }
}

/// A display's modes, by its device name (`Display::name`), the key that
/// stays when a mode change gives the display another id, and the only one
/// a journal replay knows.
pub trait DisplayModes: Sized {
    const SUPPORTED: bool;
    /// The runtime truth: `SUPPORTED && available()` gates everything.
    fn available(&mut self, device: &str) -> bool {
        let _ = device;
        Self::SUPPORTED
    }
    /// Physical pixels, deduplicated, largest first, at most 64.
    fn list(&mut self, device: &str) -> Result<Vec<Mode>>;
    fn current(&mut self, device: &str) -> Result<Setting>;
    /// What `apply` would set for `mode`: its refresh rate and depth.
    fn target(&mut self, device: &str, mode: Mode) -> Result<Setting>;
    /// Dynamic: the OS must not keep it.
    fn apply(&mut self, device: &str, setting: &Setting) -> Result<()>;
    /// Back to the user's own mode.
    fn reset(&mut self, device: &str, original: &Setting) -> Result<()>;
    /// What a dynamic mode of `device` lives as long as: the login and the
    /// monitor attached there now. A journal entry made under another scope
    /// is stale, its mode gone with that login or monitor. A display that is
    /// not attached fails with `FailureKind::DisplayLost`.
    fn scope(&mut self, device: &str) -> Result<String>;
}

/// No mode changes: the unsupported platform's, and Android's, whose
/// display mode is not an app's to change.
pub struct NoModes;
impl DisplayModes for NoModes {
    const SUPPORTED: bool = false;
    fn list(&mut self, _: &str) -> Result<Vec<Mode>> {
        Err(no_modes())
    }
    fn current(&mut self, _: &str) -> Result<Setting> {
        Err(no_modes())
    }
    fn target(&mut self, _: &str, _: Mode) -> Result<Setting> {
        Err(no_modes())
    }
    fn apply(&mut self, _: &str, _: &Setting) -> Result<()> {
        Err(no_modes())
    }
    fn reset(&mut self, _: &str, _: &Setting) -> Result<()> {
        Err(no_modes())
    }
    fn scope(&mut self, _: &str) -> Result<String> {
        Err(no_modes())
    }
}
pub fn no_modes() -> std::io::Error {
    BackendError::new(FailureKind::Unsupported, "display modes").into()
}

pub trait StillCapture: Sized + 'static {
    /// Construct an independent ordinary-desktop source on its own
    /// thread. Default to unavailable if it would block or reconfigure
    /// the video encoder. Never pass an input or display-mode grant.
    fn independent(&self) -> impl FnOnce() -> Option<Self> + Send + 'static {
        || None
    }
    /// A screen observation on the independent source. The host checks
    /// display generation and desktop on both sides of this call.
    fn observe(&mut self, display: &Display) -> Result<Vec<u8>> {
        self.jpeg(display)
    }

    fn jpeg(&mut self, display: &Display) -> Result<Vec<u8>>;
}

/// No stills: an encoder the OS fuses with capture has no CPU pixels.
pub struct NoStill;
impl StillCapture for NoStill {
    fn jpeg(&mut self, _: &Display) -> Result<Vec<u8>> {
        Err(BackendError::new(FailureKind::Unsupported, "still capture").into())
    }
}

/// When the display presented a picture a backend submitted
/// (`Backend::submitted_picture`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Presented {
    /// When the display presented it, or, where the operating system says
    /// only when a picture reached the capture, then.
    pub at: Instant,
    /// The presents it covers, at least 1: 1 when none was skipped, more
    /// when newer ones replaced older before a capture took them.
    pub presents: u32,
}
impl Presented {
    /// A picture presented `at`, covering `presents` presents (at least 1).
    pub fn new(at: Instant, presents: u32) -> Self {
        Self {
            at,
            presents: presents.max(1),
        }
    }
}

/// How the host reports the pointer. `Embedded`: drawn into the picture, so
/// the viewer must not draw its own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CursorMode {
    #[default]
    Separate,
    Embedded,
    None,
}
