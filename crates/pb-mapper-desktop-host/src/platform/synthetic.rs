//! A platform for tests: in-memory parts that record what they are asked,
//! behind the same `PlatformBackend` every real platform uses. `PUSH = false`
//! is a pulled encoder that thread C polls, as Windows' MFT; `PUSH = true` is
//! a pushing one that wakes thread C when a unit is ready, as a callback
//! encoder does. `HIRES = false` is an injector that scrolls in whole notches alone, which a host
//! does not list as `wheel_hires`.

use super::{
    CursorSource, Desktop, DisplayModes, HostSupport, Injector, Parts, Platform, StillCapture,
    VideoSource,
};
use crate::{
    BackendError, Button, CursorMode, CursorShape, DRAIN_POLL, Display, DisplaySelection,
    EncodedFrame, FailureKind, HostOs, Key, Result, VideoCodec, VideoFormat, VideoLimits,
    VideoRate, Waker,
    input::held::Pressed,
    modes::{Mode, Setting},
};
use parking_lot::Mutex;
use pb_mapper_desktop_platform::ExhaustiveHostSupport;
use std::{
    collections::VecDeque,
    future::Future,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

pub(crate) enum Synthetic<const PUSH: bool, const HIRES: bool = true> {}

/// Held by every test that changes `Probe::display`'s mode: the claim on a
/// display is the process's (`modes::CLAIMS`), so one test's change would
/// keep another's restore from putting it back.
pub(crate) static DISPLAY_MODES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// One keyboard injection, as the synthetic injector saw it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Typed {
    Key(Key, bool),
    Physical(u16, bool),
    Text(String),
}

/// What every part of a session shares, and the test reads and steers.
#[derive(Clone, Default)]
pub(crate) struct Probe(Arc<Mutex<State>>);
#[derive(Default)]
struct State {
    lost: bool,
    pointer: Option<(i32, i32)>,
    down: Vec<Key>,
    released: Vec<Pressed>,
    /// Every key, physical key and text injected, in order.
    typed: Vec<Typed>,
    /// Every scroll injected, in order: its units each way and whether it
    /// was continuous.
    scrolls: Vec<(i32, i32, bool)>,
    /// Ready to drained, per unit.
    latencies: Vec<Duration>,
    /// The display's size now, once a mode changed it.
    size: Option<Mode>,
    /// The display the last parts opened: `Probe::display` unless it is
    /// `Probe::second`'s id.
    shown: u32,
    /// The modes it offers; none, and it offers no change.
    modes: Vec<Mode>,
    /// Every mode set, and how often one was reset.
    applied: Vec<Mode>,
    resets: usize,
    /// The pointer's shape under a handle: 1, 2, … as the test sets them.
    shape: Option<(u64, CursorShape)>,
}

impl Probe {
    /// The pointer takes `shape`, under a new handle, as an OS sets a cursor.
    pub(crate) fn set_shape(&self, shape: CursorShape) {
        let mut state = self.0.lock();
        let handle = state.shape.as_ref().map_or(1, |(handle, _)| handle + 1);
        state.shape = Some((handle, shape));
    }
    /// A display device no real computer has, so that nothing here ever
    /// reaches a real one's modes.
    pub(crate) fn display() -> Display {
        Display {
            id: 1,
            name: r"\\.\DISPLAY901".into(),
            x: -1920,
            y: 0,
            width: 64,
            height: 48,
        }
    }
    /// The platform's other display, beside `display`: it offers no modes.
    pub(crate) fn second() -> Display {
        Display {
            id: 2,
            name: r"\\.\DISPLAY902".into(),
            x: 0,
            y: 0,
            width: 80,
            height: 60,
        }
    }
    /// The display the session shares, as it is now.
    fn current(&self) -> Display {
        let (size, shown) = {
            let state = self.0.lock();
            (state.size, state.shown)
        };
        if shown == Self::second().id {
            return Self::second();
        }
        let display = Self::display();
        match size {
            Some(size) => Display {
                width: size.width,
                height: size.height,
                ..display
            },
            None => display,
        }
    }
    /// A display that offers its own size and a smaller one.
    pub(crate) fn with_modes() -> (Self, Vec<Mode>) {
        let probe = Self::default();
        let display = Self::display();
        let modes = vec![
            Mode {
                width: display.width,
                height: display.height,
            },
            Mode {
                width: 32,
                height: 24,
            },
        ];
        probe.0.lock().modes = modes.clone();
        (probe, modes)
    }
    pub(crate) fn lose(&self, lost: bool) {
        self.0.lock().lost = lost;
    }
    /// The keyboard injections so far, in order.
    pub(crate) fn typed(&self) -> Vec<Typed> {
        self.0.lock().typed.clone()
    }
    pub(crate) fn scrolls(&self) -> Vec<(i32, i32, bool)> {
        self.0.lock().scrolls.clone()
    }
    pub(crate) fn released(&self) -> Vec<Pressed> {
        self.0.lock().released.clone()
    }
}

impl<const PUSH: bool, const HIRES: bool> Platform for Synthetic<PUSH, HIRES> {
    const OS: HostOs = HostOs::Linux;
    type Grant = Probe;
    type Desktop = SynDesktop;
    type Video = SynVideo<PUSH>;
    type Input = SynInput<HIRES>;
    type Cursor = SynCursor;
    type Modes = SynModes;
    type Still = SynStill;

    fn support() -> HostSupport {
        ExhaustiveHostSupport {
            host: true,
            viewer: true,
            secure_desktop: false,
            os: Some(Self::OS),
            reason: None,
            permissions: None,
        }
        .into()
    }
    fn displays() -> Result<Vec<Display>> {
        Ok(vec![Probe::display(), Probe::second()])
    }
    fn acquire(_: &DisplaySelection) -> impl Future<Output = Result<(Probe, Display)>> + Send {
        std::future::ready(Ok((Probe::default(), Probe::display())))
    }
    fn open(probe: &Probe, display: &Display) -> Result<Parts<Self>> {
        probe.0.lock().shown = display.id;
        Ok(Parts {
            input: SynInput(probe.clone()),
            cursor: SynCursor {
                probe: probe.clone(),
                shaped: 0,
            },
            modes: SynModes(probe.clone()),
            still: SynStill,
            desktop: SynDesktop(probe.clone()),
        })
    }
    fn default_state_dir() -> Option<PathBuf> {
        None
    }
    fn recover(_: &Path) -> Result<usize> {
        Ok(0)
    }
}

pub(crate) struct SynDesktop(Probe);
impl Desktop for SynDesktop {
    type Scope = ();
    fn scope(&self) {}
    fn prepare(&mut self, _: impl FnOnce()) -> Result<()> {
        Ok(())
    }
    fn display(&mut self) -> Result<Display> {
        // Only `Probe::display` is ever unplugged.
        let lost = {
            let state = self.0.0.lock();
            state.lost && state.shown != Probe::second().id
        };
        if lost {
            return Err(BackendError::new(FailureKind::DisplayLost, "display unplugged").into());
        }
        Ok(self.0.current())
    }
}

/// Modes the test lists, and the size each change leaves the display at.
pub(crate) struct SynModes(Probe);
impl DisplayModes for SynModes {
    const SUPPORTED: bool = true;
    /// The first display's alone.
    fn available(&mut self, device: &str) -> bool {
        device == Probe::display().name && !self.0.0.lock().modes.is_empty()
    }
    fn list(&mut self, _: &str) -> Result<Vec<Mode>> {
        Ok(self.0.0.lock().modes.clone())
    }
    /// As a real platform's: an unplugged display's mode cannot be read.
    fn current(&mut self, device: &str) -> Result<Setting> {
        if device == Probe::display().name && self.0.0.lock().lost {
            return Err(BackendError::new(FailureKind::DisplayLost, "display unplugged").into());
        }
        let display = self.0.current();
        Ok(setting(Mode {
            width: display.width,
            height: display.height,
        }))
    }
    fn target(&mut self, _: &str, mode: Mode) -> Result<Setting> {
        Ok(setting(mode))
    }
    fn apply(&mut self, _: &str, setting: &Setting) -> Result<()> {
        let mut state = self.0.0.lock();
        state.size = Some(setting.size());
        state.applied.push(setting.size());
        Ok(())
    }
    fn reset(&mut self, _: &str, original: &Setting) -> Result<()> {
        let mut state = self.0.0.lock();
        state.size = Some(original.size());
        state.resets += 1;
        Ok(())
    }
    fn scope(&mut self, _: &str) -> Result<String> {
        Ok("synthetic".into())
    }
}
fn setting(mode: Mode) -> Setting {
    Setting {
        width: mode.width,
        height: mode.height,
        hz: 60,
        bpp: 32,
        scale: 0,
    }
}

/// Units in flight, in submit order, each with the time it became ready
/// once it is.
type Flight = Arc<Mutex<VecDeque<Option<(Instant, EncodedFrame)>>>>;

pub(crate) struct SynVideo<const PUSH: bool> {
    probe: Probe,
    codec: VideoCodec,
    limits: VideoLimits,
    waker: Waker,
    flight: Flight,
    frames: u64,
}
impl<const PUSH: bool> VideoSource for SynVideo<PUSH> {
    type Grant = Probe;
    const DRAIN: Option<Duration> = if PUSH { None } else { Some(DRAIN_POLL) };
    fn encodes(_: &Display, codec: VideoCodec) -> bool {
        codec == VideoCodec::H264
    }
    fn open(
        probe: &Probe,
        _: &Display,
        codec: VideoCodec,
        limits: VideoLimits,
        _: VideoRate,
        waker: &Waker,
    ) -> Result<Self> {
        Ok(Self {
            probe: probe.clone(),
            codec,
            limits,
            waker: waker.clone(),
            flight: Flight::default(),
            frames: 0,
        })
    }
    /// Serves new limits of the same size as it is; a size change rebuilds.
    fn retune(&mut self, _: &Display, limits: VideoLimits) -> Result<bool> {
        let same_size = (limits.max_width, limits.max_height)
            == (self.limits.max_width, self.limits.max_height);
        if same_size {
            self.limits = limits;
        }
        Ok(same_size)
    }
    fn codec(&self) -> VideoCodec {
        self.codec
    }
    fn set_rate(&mut self, _: VideoRate) -> Result<()> {
        Ok(())
    }
    /// Pulled, a unit is ready at the next poll; pushed, a millisecond later
    /// on the encoder's own thread, while thread C waits, which it wakes. The
    /// millisecond is waited as thread C waits, on a timer the platform does
    /// not coalesce.
    fn submit(&mut self, keyframe: bool) -> Result<bool> {
        self.frames += 1;
        let display = self.probe.current();
        let frame = EncodedFrame {
            format: VideoFormat {
                codec: self.codec,
                width: display.width,
                height: display.height,
                keyframe,
                pts_us: self.frames * 16_667,
                ..VideoFormat::default()
            },
            bytes: vec![1; 64],
        };
        let mut flight = self.flight.lock();
        if !PUSH {
            flight.push_back(Some((Instant::now(), frame)));
            return Ok(true);
        }
        flight.push_back(None);
        drop(flight);
        let (flight, waker) = (self.flight.clone(), self.waker.clone());
        let wake = crate::scheduler::Wake::new();
        let encoder = crate::scheduler::Waiter::new(&wake)?;
        std::thread::spawn(move || {
            let ready = Instant::now() + Duration::from_millis(1);
            while Instant::now() < ready {
                if encoder.wait(ready).is_err() {
                    break;
                }
            }
            if let Some(slot) = flight.lock().iter_mut().find(|unit| unit.is_none()) {
                *slot = Some((Instant::now(), frame));
            }
            waker.wake();
        });
        Ok(true)
    }
    fn drain(&mut self) -> Result<Option<EncodedFrame>> {
        let mut flight = self.flight.lock();
        if flight.front().is_none_or(Option::is_none) {
            return Ok(None);
        }
        let Some(Some((ready, frame))) = flight.pop_front() else {
            return Ok(None);
        };
        self.probe.0.lock().latencies.push(ready.elapsed());
        Ok(Some(frame))
    }
    fn pending(&self) -> usize {
        self.flight.lock().len()
    }
}

pub(crate) struct SynInput<const HIRES: bool>(Probe);
impl<const HIRES: bool> Injector for SynInput<HIRES> {
    const LOCK: bool = false;
    const PHYSICAL_KEYS: bool = true;
    const HIRES_WHEEL: bool = HIRES;
    fn pointer(&mut self, x: i32, y: i32) -> Result<()> {
        self.0.0.lock().pointer = Some((x, y));
        Ok(())
    }
    fn button(&mut self, _: Button, _: bool) -> Result<()> {
        Ok(())
    }
    fn wheel(&mut self, _: i32, _: i32) -> Result<()> {
        Ok(())
    }
    fn key(&mut self, key: Key, down: bool) -> Result<()> {
        let mut state = self.0.0.lock();
        if down {
            state.down.push(key);
        } else {
            state.down.retain(|held| *held != key);
        }
        state.typed.push(Typed::Key(key, down));
        Ok(())
    }
    fn text(&mut self, text: &str) -> Result<()> {
        self.0.0.lock().typed.push(Typed::Text(text.to_owned()));
        Ok(())
    }
    fn physical_key(&mut self, usage: u16, down: bool) -> Result<()> {
        self.0.0.lock().typed.push(Typed::Physical(usage, down));
        Ok(())
    }
    fn scroll(&mut self, horizontal: i32, vertical: i32, continuous: bool) -> Result<()> {
        self.0
            .0
            .lock()
            .scrolls
            .push((horizontal, vertical, continuous));
        Ok(())
    }
    fn lock(&mut self) -> Result<()> {
        Err(BackendError::new(FailureKind::Unsupported, "lock").into())
    }
    fn release(&mut self, pressed: Pressed) -> Result<()> {
        self.0.0.lock().released.push(pressed);
        Ok(())
    }
}

/// The pointer the test steers, and its shape, which it sets as an OS sets
/// a new cursor handle.
pub(crate) struct SynCursor {
    probe: Probe,
    /// The handle whose shape `shape` last reported.
    shaped: u64,
}
impl CursorSource for SynCursor {
    const MODE: CursorMode = CursorMode::Separate;
    const SHAPES: bool = true;
    fn read(&mut self) -> Result<Option<(i32, i32, bool)>> {
        Ok(self.probe.0.lock().pointer.map(|(x, y)| (x, y, true)))
    }
    fn shape(&mut self) -> Result<Option<CursorShape>> {
        let state = self.probe.0.lock();
        match &state.shape {
            Some((handle, shape)) if *handle != self.shaped => {
                self.shaped = *handle;
                Ok(Some(shape.clone()))
            }
            _ => Ok(None),
        }
    }
}

pub(crate) struct SynStill;
impl StillCapture for SynStill {
    fn independent(&self) -> impl FnOnce() -> Option<Self> + Send + 'static {
        || Some(Self)
    }
    fn jpeg(&mut self, _: &Display) -> Result<Vec<u8>> {
        Ok(vec![0xff, 0xd8, 0xff, 0xd9])
    }
}

#[cfg(test)]
mod tests;
