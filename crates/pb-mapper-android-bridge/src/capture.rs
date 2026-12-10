//! The screen-share service's capture and encoder, as a host's video source
//! drives them.
//!
//! The service holds what Android gave the owner's consent to: a
//! `MediaProjection` whose virtual display it draws into a hardware encoder.
//! It attaches a session while that consent lives and pulls commands:
//!
//! - [`Command::Open`] builds an encoder for a codec, a size and a rate;
//!   the host waits for [`Capture::opened`].
//! - [`Command::Submit`] draws the newest picture into the encoder, or the
//!   last one again, with the sample time the host gives it. The host paces
//!   them: nothing is encoded that it did not ask for.
//! - [`Command::Rate`], [`Command::Pause`] and [`Command::Close`] change
//!   and end that encoder; [`Command::Still`] reads one picture back as a
//!   JPEG.
//!
//! Commands that wait for the service are one slot each: a newer submit or
//! rate replaces the one not yet taken, so nothing queues per picture. The
//! service reports back without being asked: each picture the display
//! composed ([`Capture::frame`]), each encoded unit ([`Capture::unit`]), a
//! rotation ([`Capture::geometry`]) and failures. A unit or a picture wakes
//! the host's thread through the wake it gave [`Capture::open`].
//!
//! An encoder is an *epoch*: what the service reports of an older one is
//! dropped. When the owner or Android ends the consent the service
//! detaches, and everything fails [`CaptureErrorKind::Ended`].

use parking_lot::{Condvar, Mutex};
use serde::Deserialize;
use std::collections::VecDeque;
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A host's wake: called from the service's threads when the host's thread
/// has something to collect.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// The largest access unit the service may hand over.
pub const MAX_UNIT: usize = 4 * 1024 * 1024;
/// Units waiting for the host before the encoder counts as failed: the
/// host's thread, woken for each, has stopped collecting.
const MAX_UNITS: usize = 16;
/// How long a session no host claimed stays attached. The owner consented
/// in order to share; a host that never started must not leave the phone
/// showing that it is being captured.
pub const CLAIM_WAIT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    H264,
    H265,
}

/// The display the service mirrors, as Android reports it now: physical
/// pixels in the current rotation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct DisplayGeometry {
    pub width: u32,
    pub height: u32,
    /// `Surface.ROTATION_*`, 0 to 3.
    pub rotation: u32,
    pub density_dpi: u32,
    /// The refresh rate in thousandths of a hertz.
    pub refresh_mhz: u32,
}

/// What this phone encodes a codec with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct EncoderInfo {
    /// A hardware encoder; false for Android's software one.
    pub hardware: bool,
    /// The longer and the shorter side of the largest picture it takes.
    pub max_long: u32,
    pub max_short: u32,
    /// Its picture's sides are multiples of this.
    pub alignment: u32,
}

/// What the service says of the phone when it attaches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct CaptureInfo {
    /// `Build.VERSION.SDK_INT`.
    pub sdk: u32,
    pub display: DisplayGeometry,
    pub h264: Option<EncoderInfo>,
    pub h265: Option<EncoderInfo>,
}

impl CaptureInfo {
    pub fn encoder(&self, codec: Codec) -> Option<EncoderInfo> {
        match codec {
            Codec::H264 => self.h264,
            Codec::H265 => self.h265,
        }
    }
}

/// An encoder to build.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Open {
    pub epoch: u64,
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    pub bitrate: u32,
    /// The frame rate the encoder is told to expect.
    pub fps: u32,
}

/// One picture into the encoder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Submit {
    /// The sample time the unit comes back with.
    pub pts_us: u64,
    /// Encode it as a picture a decoder can start from.
    pub keyframe: bool,
}

/// What a still shows, and how large.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Still {
    /// The part of the display to keep, `[x, y, width, height]` in its
    /// physical pixels.
    pub crop: [u32; 4],
    /// The picture's size.
    pub width: u32,
    pub height: u32,
    /// JPEG quality, 1..=100.
    pub quality: u8,
}

/// One picture read back as a JPEG.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StillRequest {
    pub id: u64,
    pub still: Still,
}

/// What a service's `next` gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// Nothing came within the wait.
    Idle,
    /// The session is no longer attached: the service stops capturing.
    Detached,
    /// Build this encoder in place of any other, then say
    /// [`Capture::opened`].
    Open(Open),
    /// Let go of the encoder, and stop mirroring until the next `Open` or
    /// `Still`.
    Close,
    /// The encoder's bitrate, in bits per second.
    Rate(u32),
    /// Every viewer paused (stop mirroring), or one resumed.
    Pause(bool),
    Submit(Submit),
    /// Then say [`Capture::still_done`].
    Still(StillRequest),
}

/// The encoder the service built.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Opened {
    /// Its name, as `MediaCodec.getName` gives it.
    pub encoder: String,
    pub hardware: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CaptureErrorKind {
    /// No service is attached: the owner has not consented to sharing.
    Off,
    /// The consent ended while this was under way.
    Ended,
    /// The service did not answer in time.
    Timeout,
    /// The encoder could not be built, or failed.
    Encoder,
    /// This phone's encoder takes no picture of that size.
    Size,
    /// The virtual display or drawing into the encoder failed.
    Capture,
    /// The host stopped collecting what the encoder made.
    Overrun,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureError {
    pub kind: CaptureErrorKind,
    message: String,
}

impl CaptureError {
    pub fn new(kind: CaptureErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    fn off() -> Self {
        Self::new(CaptureErrorKind::Off, "the phone's screen is not shared")
    }

    fn ended() -> Self {
        Self::new(
            CaptureErrorKind::Ended,
            "screen sharing was stopped on the phone",
        )
    }
}

impl fmt::Display for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for CaptureError {}

/// One access unit, or the encoder's parameter sets alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unit {
    pub bytes: Vec<u8>,
    pub pts_us: u64,
    /// The encoder's configuration (parameter sets), not a picture.
    pub config: bool,
    /// When the service handed it over.
    pub at: Instant,
}

/// A picture the display composed and no submit has taken yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fresh {
    /// When the newest reached the service.
    pub at: Instant,
    /// Pictures since the last one taken, at least 1.
    pub pictures: u32,
}

struct Encoder {
    epoch: u64,
    opened: Option<Result<Opened, CaptureError>>,
    units: VecDeque<Unit>,
    fresh: Option<Fresh>,
    failed: Option<CaptureError>,
    wake: Wake,
}

struct Session {
    id: u64,
    info: CaptureInfo,
    display: DisplayGeometry,
    attached: Instant,
    claimed: bool,
    // What waits for the service, one slot each.
    open: Option<Open>,
    close: bool,
    rate: Option<u32>,
    pause: Option<bool>,
    submit: Option<Submit>,
    still: Option<StillRequest>,
    /// The encoder the host has open, or is opening.
    encoder: Option<Encoder>,
    still_done: Option<(u64, Result<Vec<u8>, CaptureError>)>,
}

impl Session {
    fn encoder(&mut self, epoch: u64) -> Option<&mut Encoder> {
        self.encoder
            .as_mut()
            .filter(|encoder| encoder.epoch == epoch)
    }
}

#[derive(Default)]
struct State {
    session: Option<Session>,
    sessions: u64,
    epochs: u64,
    stills: u64,
    ended: Option<Wake>,
}

/// The bridge between a host's video source and the screen-share service.
#[derive(Default)]
pub struct Capture {
    state: Mutex<State>,
    changed: Condvar,
}

impl Capture {
    // ---- the host's side ----

    /// Whether a service holding the owner's consent is attached now.
    pub fn attached(&self) -> bool {
        self.state.lock().session.is_some()
    }

    /// The attached session's number, which changes with each consent.
    pub fn session(&self) -> Option<u64> {
        self.state.lock().session.as_ref().map(|session| session.id)
    }

    pub fn info(&self) -> Option<CaptureInfo> {
        let state = self.state.lock();
        state.session.as_ref().map(|session| session.info)
    }

    /// The display as it is now.
    pub fn display(&self) -> Option<DisplayGeometry> {
        let state = self.state.lock();
        state.session.as_ref().map(|session| session.display)
    }

    /// A host takes the attached session: it stays until the host lets go
    /// of it or the consent ends. Its number.
    pub fn claim(&self) -> Result<u64, CaptureError> {
        let mut state = self.state.lock();
        let session = state.session.as_mut().ok_or_else(CaptureError::off)?;
        session.claimed = true;
        Ok(session.id)
    }

    /// The host is done sharing: the service is told to stop, and Android
    /// stops showing that the screen is captured. The ended hook is not
    /// called: the host knows.
    pub fn release(&self) {
        let ended = self.state.lock().session.take();
        self.changed.notify_all();
        if let Some(wake) = ended.and_then(|session| session.encoder).map(|e| e.wake) {
            wake();
        }
    }

    /// Call `hook` whenever the consent ends under a host: the owner or
    /// Android stopped the sharing, or the service died. From the service's
    /// thread, so it must not block.
    pub fn on_ended(&self, hook: Wake) {
        self.state.lock().ended = Some(hook);
    }

    /// Build an encoder, waiting up to `wait` for the service: its epoch,
    /// which every later call names. It replaces the encoder open before.
    /// `wake` is called for each picture and unit.
    #[expect(
        clippy::too_many_arguments,
        reason = "one encoder's whole description, named at its one call"
    )]
    pub fn open(
        &self,
        codec: Codec,
        width: u32,
        height: u32,
        bitrate: u32,
        fps: u32,
        wake: Wake,
        wait: Duration,
    ) -> Result<(u64, Opened), CaptureError> {
        let deadline = Instant::now() + wait;
        let mut state = self.state.lock();
        state.epochs = state.epochs.wrapping_add(1).max(1);
        let epoch = state.epochs;
        let session = state.session.as_mut().ok_or_else(CaptureError::off)?;
        session.open = Some(Open {
            epoch,
            codec,
            width,
            height,
            bitrate,
            fps,
        });
        // The open closes what was open; nothing of it is wanted any more.
        session.close = false;
        session.rate = None;
        session.pause = None;
        session.submit = None;
        session.encoder = Some(Encoder {
            epoch,
            opened: None,
            units: VecDeque::new(),
            fresh: None,
            failed: None,
            wake,
        });
        self.changed.notify_all();
        loop {
            let Some(session) = state.session.as_mut() else {
                return Err(CaptureError::ended());
            };
            let Some(encoder) = session.encoder(epoch) else {
                // Another open or a close took its place.
                return Err(CaptureError::new(
                    CaptureErrorKind::Encoder,
                    "the encoder was replaced while it opened",
                ));
            };
            // A failure the service reported before it answered the open is
            // the open's answer.
            let outcome = encoder
                .opened
                .take()
                .or_else(|| encoder.failed.clone().map(Err));
            match outcome {
                Some(Ok(opened)) => return Ok((epoch, opened)),
                Some(Err(failure)) => {
                    session.encoder = None;
                    return Err(failure);
                }
                None => {}
            }
            if self.changed.wait_until(&mut state, deadline).timed_out() {
                if let Some(session) = state.session.as_mut()
                    && session.encoder(epoch).is_some()
                {
                    session.encoder = None;
                    session.open = None;
                    session.close = true;
                    self.changed.notify_all();
                }
                return Err(CaptureError::new(
                    CaptureErrorKind::Timeout,
                    "the phone's encoder did not open in time",
                ));
            }
        }
    }

    /// Let go of the encoder of `epoch`. Nothing when another took its
    /// place.
    pub fn close(&self, epoch: u64) {
        let mut state = self.state.lock();
        let Some(session) = state.session.as_mut() else {
            return;
        };
        if session.encoder(epoch).is_none() {
            return;
        }
        session.encoder = None;
        session.open = None;
        session.rate = None;
        session.pause = None;
        session.submit = None;
        session.close = true;
        drop(state);
        self.changed.notify_all();
    }

    /// Ask for one picture into the encoder of `epoch`. A submit the
    /// service has not taken yet is replaced, and its keyframe kept.
    pub fn submit(&self, epoch: u64, submit: Submit) -> Result<(), CaptureError> {
        let mut state = self.state.lock();
        let session = state.session.as_mut().ok_or_else(CaptureError::ended)?;
        if session.encoder(epoch).is_none() {
            return Err(CaptureError::new(
                CaptureErrorKind::Encoder,
                "the encoder is closed",
            ));
        }
        let keyframe = submit.keyframe || session.submit.is_some_and(|waiting| waiting.keyframe);
        session.submit = Some(Submit { keyframe, ..submit });
        drop(state);
        self.changed.notify_all();
        Ok(())
    }

    /// The bitrate the encoder of `epoch` should code at from now on.
    pub fn set_rate(&self, epoch: u64, bitrate: u32) {
        let mut state = self.state.lock();
        if let Some(session) = state.session.as_mut()
            && session.encoder(epoch).is_some()
        {
            session.rate = Some(bitrate);
            drop(state);
            self.changed.notify_all();
        }
    }

    /// Every viewer of the encoder of `epoch` paused, or one resumed.
    pub fn pause(&self, epoch: u64, paused: bool) {
        let mut state = self.state.lock();
        if let Some(session) = state.session.as_mut()
            && session.encoder(epoch).is_some()
        {
            session.pause = Some(paused);
            drop(state);
            self.changed.notify_all();
        }
    }

    /// The picture the display composed since the last one taken, which
    /// the next submit draws: taken, so it is new only once.
    pub fn take_fresh(&self, epoch: u64) -> Option<Fresh> {
        let mut state = self.state.lock();
        state.session.as_mut()?.encoder(epoch)?.fresh.take()
    }

    /// Whether a picture waits that no submit has taken.
    pub fn has_fresh(&self, epoch: u64) -> bool {
        let mut state = self.state.lock();
        state
            .session
            .as_mut()
            .and_then(|session| session.encoder(epoch))
            .is_some_and(|encoder| encoder.fresh.is_some())
    }

    /// The next unit of the encoder of `epoch`, or why it makes no more:
    /// its own failure, or the consent's end.
    pub fn take_unit(&self, epoch: u64) -> Result<Option<Unit>, CaptureError> {
        let mut state = self.state.lock();
        let session = state.session.as_mut().ok_or_else(CaptureError::ended)?;
        let Some(encoder) = session.encoder(epoch) else {
            return Ok(None);
        };
        if let Some(failure) = &encoder.failed {
            return Err(failure.clone());
        }
        Ok(encoder.units.pop_front())
    }

    /// Units of the encoder of `epoch` the host has not collected.
    pub fn units(&self, epoch: u64) -> usize {
        let mut state = self.state.lock();
        state
            .session
            .as_mut()
            .and_then(|session| session.encoder(epoch))
            .map_or(0, |encoder| encoder.units.len())
    }

    /// What the display shows now as a JPEG, waiting up to `wait` for the
    /// service.
    pub fn still(&self, still: Still, wait: Duration) -> Result<Vec<u8>, CaptureError> {
        let deadline = Instant::now() + wait;
        let mut state = self.state.lock();
        state.stills = state.stills.wrapping_add(1).max(1);
        let id = state.stills;
        let session = state.session.as_mut().ok_or_else(CaptureError::off)?;
        session.still = Some(StillRequest {
            id,
            still: Still {
                quality: still.quality.clamp(1, 100),
                ..still
            },
        });
        session.still_done = None;
        self.changed.notify_all();
        loop {
            let Some(session) = state.session.as_mut() else {
                return Err(CaptureError::ended());
            };
            if let Some((done, outcome)) = session.still_done.take() {
                if done == id {
                    return outcome;
                }
                // An older still's answer, which nobody waits for.
                continue;
            }
            if self.changed.wait_until(&mut state, deadline).timed_out() {
                if let Some(session) = state.session.as_mut()
                    && session.still.is_some_and(|waiting| waiting.id == id)
                {
                    session.still = None;
                }
                return Err(CaptureError::new(
                    CaptureErrorKind::Timeout,
                    "the phone took no picture in time",
                ));
            }
        }
    }

    // ---- the service's side ----

    /// The service holds the owner's consent: its session, which replaces
    /// any other.
    pub fn attach(&self, info: CaptureInfo) -> u64 {
        let mut state = self.state.lock();
        state.sessions = state.sessions.wrapping_add(1).max(1);
        let id = state.sessions;
        let replaced = state.session.replace(Session {
            id,
            info,
            display: info.display,
            attached: Instant::now(),
            claimed: false,
            open: None,
            close: false,
            rate: None,
            pause: None,
            submit: None,
            still: None,
            encoder: None,
            still_done: None,
        });
        drop(state);
        self.changed.notify_all();
        if let Some(wake) = replaced.and_then(|session| session.encoder).map(|e| e.wake) {
            wake();
        }
        id
    }

    /// The consent of `session` ended, or its service went away: what the
    /// host had open fails, and the ended hook is called. Nothing when
    /// another session replaced it already.
    pub fn detach(&self, session: u64) {
        let (ended, hook) = {
            let mut state = self.state.lock();
            if state.session.as_ref().map(|current| current.id) != Some(session) {
                return;
            }
            let ended = state.session.take();
            let claimed = ended.as_ref().is_some_and(|session| session.claimed);
            (ended, state.ended.clone().filter(|_| claimed))
        };
        self.changed.notify_all();
        if let Some(wake) = ended.and_then(|session| session.encoder).map(|e| e.wake) {
            wake();
        }
        if let Some(hook) = hook {
            hook();
        }
    }

    /// The next command for `session`, waiting up to `wait` for one.
    pub fn next(&self, session: u64, wait: Duration) -> Command {
        let deadline = Instant::now() + wait;
        let mut state = self.state.lock();
        loop {
            let Some(current) = state.session.as_mut().filter(|s| s.id == session) else {
                return Command::Detached;
            };
            let unclaimed = (!current.claimed).then(|| current.attached + CLAIM_WAIT);
            let now = Instant::now();
            if unclaimed.is_some_and(|until| now >= until) {
                state.session = None;
                self.changed.notify_all();
                return Command::Detached;
            }
            if let Some(open) = current.open.take() {
                current.close = false;
                return Command::Open(open);
            }
            if std::mem::take(&mut current.close) {
                return Command::Close;
            }
            if let Some(still) = current.still.take() {
                return Command::Still(still);
            }
            if let Some(paused) = current.pause.take() {
                return Command::Pause(paused);
            }
            if let Some(bitrate) = current.rate.take() {
                return Command::Rate(bitrate);
            }
            if let Some(submit) = current.submit.take() {
                return Command::Submit(submit);
            }
            if now >= deadline {
                return Command::Idle;
            }
            let until = unclaimed.map_or(deadline, |until| until.min(deadline));
            self.changed.wait_until(&mut state, until);
        }
    }

    /// The service built the encoder of `epoch`, or could not.
    pub fn opened(&self, session: u64, epoch: u64, outcome: Result<Opened, CaptureError>) {
        let mut state = self.state.lock();
        if let Some(encoder) = state
            .session
            .as_mut()
            .filter(|current| current.id == session)
            .and_then(|current| current.encoder(epoch))
        {
            encoder.opened = Some(outcome);
            drop(state);
            self.changed.notify_all();
        }
    }

    /// The display composed a picture.
    pub fn frame(&self, session: u64) {
        let wake = {
            let mut state = self.state.lock();
            let Some(encoder) = state
                .session
                .as_mut()
                .filter(|current| current.id == session)
                .and_then(|current| current.encoder.as_mut())
            else {
                return;
            };
            let pictures = encoder.fresh.map_or(0, |fresh| fresh.pictures);
            encoder.fresh = Some(Fresh {
                at: Instant::now(),
                pictures: pictures.saturating_add(1),
            });
            Arc::clone(&encoder.wake)
        };
        wake();
    }

    /// The encoder of `epoch` made a unit; whether it was taken. A unit of
    /// an older encoder is dropped.
    pub fn unit(&self, session: u64, epoch: u64, bytes: &[u8], pts_us: u64, config: bool) -> bool {
        let wake = {
            let mut state = self.state.lock();
            let Some(encoder) = state
                .session
                .as_mut()
                .filter(|current| current.id == session)
                .and_then(|current| current.encoder(epoch))
            else {
                return false;
            };
            if encoder.failed.is_some() {
                return false;
            }
            if bytes.len() > MAX_UNIT {
                encoder.failed = Some(CaptureError::new(
                    CaptureErrorKind::Encoder,
                    "the encoder's access unit exceeds the video limit",
                ));
            } else if encoder.units.len() >= MAX_UNITS {
                encoder.units.clear();
                encoder.failed = Some(CaptureError::new(
                    CaptureErrorKind::Overrun,
                    "the host stopped collecting the encoder's units",
                ));
            } else {
                encoder.units.push_back(Unit {
                    bytes: bytes.to_vec(),
                    pts_us,
                    config,
                    at: Instant::now(),
                });
            }
            Arc::clone(&encoder.wake)
        };
        wake();
        true
    }

    /// The encoder of `epoch`, or the capture feeding it, failed.
    pub fn failed(&self, session: u64, epoch: u64, failure: CaptureError) {
        let wake = {
            let mut state = self.state.lock();
            let Some(encoder) = state
                .session
                .as_mut()
                .filter(|current| current.id == session)
                .and_then(|current| current.encoder(epoch))
            else {
                return;
            };
            encoder.failed.get_or_insert(failure);
            Arc::clone(&encoder.wake)
        };
        // An open still waiting is answered by the failure too.
        self.changed.notify_all();
        wake();
    }

    /// The display rotated or changed size.
    pub fn geometry(&self, session: u64, display: DisplayGeometry) {
        let wake = {
            let mut state = self.state.lock();
            let Some(current) = state.session.as_mut().filter(|s| s.id == session) else {
                return;
            };
            if current.display == display {
                return;
            }
            current.display = display;
            current.encoder.as_ref().map(|e| Arc::clone(&e.wake))
        };
        if let Some(wake) = wake {
            wake();
        }
    }

    /// The service's answer to still `id`.
    pub fn still_done(&self, session: u64, id: u64, outcome: Result<Vec<u8>, CaptureError>) {
        let mut state = self.state.lock();
        if let Some(current) = state.session.as_mut().filter(|s| s.id == session) {
            current.still_done = Some((id, outcome));
            drop(state);
            self.changed.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;

    const WAIT: Duration = Duration::from_secs(5);

    fn phone() -> CaptureInfo {
        CaptureInfo {
            sdk: 34,
            display: DisplayGeometry {
                width: 1080,
                height: 2400,
                rotation: 0,
                density_dpi: 420,
                refresh_mhz: 120_000,
            },
            h264: Some(EncoderInfo {
                hardware: true,
                max_long: 4096,
                max_short: 2304,
                alignment: 2,
            }),
            h265: None,
        }
    }

    fn counter() -> (Wake, Arc<AtomicUsize>) {
        let count = Arc::new(AtomicUsize::new(0));
        let woken = Arc::clone(&count);
        let wake: Wake = Arc::new(move || {
            woken.fetch_add(1, Ordering::SeqCst);
        });
        (wake, count)
    }

    /// A service that opens whatever it is asked and then stops.
    fn opener(capture: &Arc<Capture>, session: u64) -> thread::JoinHandle<Open> {
        let capture = Arc::clone(capture);
        thread::spawn(move || {
            loop {
                match capture.next(session, WAIT) {
                    Command::Open(open) => {
                        let opened = Opened {
                            encoder: "c2.test.avc.encoder".into(),
                            hardware: true,
                        };
                        capture.opened(session, open.epoch, Ok(opened));
                        return open;
                    }
                    Command::Idle => {}
                    other => panic!("unexpected {other:?}"),
                }
            }
        })
    }

    /// The whole display as a picture of `width` x `height`.
    fn still(width: u32, height: u32) -> Still {
        Still {
            crop: [0, 0, 1080, 2400],
            width,
            height,
            quality: 80,
        }
    }

    fn open(capture: &Arc<Capture>, wake: Wake) -> Result<(u64, Opened), CaptureError> {
        capture.open(Codec::H264, 1080, 2400, 4_000_000, 60, wake, WAIT)
    }

    #[test]
    fn info_is_read_from_what_the_service_sends() {
        let info: CaptureInfo = serde_json::from_str(
            r#"{"sdk":34,"display":{"width":1080,"height":2400,"rotation":1,"density_dpi":420,"refresh_mhz":60000},
                "h264":{"hardware":true,"max_long":4096,"max_short":2304,"alignment":2},"later":1}"#,
        )
        .unwrap();
        assert_eq!(info.display.rotation, 1);
        assert_eq!(info.encoder(Codec::H264).map(|e| e.max_long), Some(4096));
        assert_eq!(info.encoder(Codec::H265), None);
    }

    #[test]
    fn an_encoder_is_opened_fed_and_drained_through_its_epoch() {
        let capture = Arc::new(Capture::default());
        let (wake, woken) = counter();
        assert_eq!(
            open(&capture, Arc::clone(&wake)).unwrap_err().kind,
            CaptureErrorKind::Off
        );
        let session = capture.attach(phone());
        assert_eq!(capture.claim(), Ok(session));
        let service = opener(&capture, session);
        let (epoch, opened) = open(&capture, wake).unwrap();
        assert_eq!(service.join().unwrap().epoch, epoch);
        assert!(opened.hardware);

        // A picture wakes the host and is new once.
        assert!(!capture.has_fresh(epoch));
        capture.frame(session);
        capture.frame(session);
        assert_eq!(woken.load(Ordering::SeqCst), 2);
        assert_eq!(
            capture.take_fresh(epoch).map(|fresh| fresh.pictures),
            Some(2)
        );
        assert_eq!(capture.take_fresh(epoch), None);

        // A submit not yet taken is replaced, its keyframe kept; a rate
        // goes before it.
        let submit = |pts_us, keyframe| capture.submit(epoch, Submit { pts_us, keyframe });
        submit(1000, true).unwrap();
        submit(2000, false).unwrap();
        capture.set_rate(epoch, 2_000_000);
        assert_eq!(capture.next(session, WAIT), Command::Rate(2_000_000));
        assert_eq!(
            capture.next(session, WAIT),
            Command::Submit(Submit {
                pts_us: 2000,
                keyframe: true
            })
        );
        assert_eq!(capture.next(session, Duration::ZERO), Command::Idle);

        // Units come back in order; one of another epoch is dropped.
        assert!(capture.unit(session, epoch, &[0, 0, 0, 1, 0x67], 0, true));
        assert!(capture.unit(session, epoch, &[0, 0, 0, 1, 0x65], 2000, false));
        assert!(!capture.unit(session, epoch + 1, &[1], 3000, false));
        assert_eq!(capture.units(epoch), 2);
        let config = capture.take_unit(epoch).unwrap().unwrap();
        assert!(config.config && config.bytes == [0, 0, 0, 1, 0x67]);
        assert_eq!(capture.take_unit(epoch).unwrap().unwrap().pts_us, 2000);
        assert_eq!(capture.take_unit(epoch), Ok(None));

        // Closing tells the service once, and its late reports reach nobody.
        capture.close(epoch);
        capture.close(epoch);
        assert_eq!(capture.next(session, WAIT), Command::Close);
        assert_eq!(capture.next(session, Duration::ZERO), Command::Idle);
        assert!(!capture.unit(session, epoch, &[1], 4000, false));
        assert!(submit(5000, false).is_err());
    }

    #[test]
    fn a_failed_open_and_a_failed_encoder_reach_the_host() {
        let capture = Arc::new(Capture::default());
        let session = capture.attach(phone());
        let refuse = thread::spawn({
            let capture = Arc::clone(&capture);
            move || {
                let Command::Open(open) = capture.next(session, WAIT) else {
                    panic!("no open");
                };
                let failure = CaptureError::new(CaptureErrorKind::Size, "too large");
                capture.opened(session, open.epoch, Err(failure));
            }
        });
        let (wake, woken) = counter();
        let refused = open(&capture, Arc::clone(&wake)).unwrap_err();
        assert_eq!(refused.kind, CaptureErrorKind::Size);
        refuse.join().unwrap();

        // An open nobody answers is withdrawn, and the service told to
        // close whatever it may have built.
        let unanswered = capture.open(
            Codec::H264,
            64,
            64,
            1_000_000,
            30,
            Arc::clone(&wake),
            Duration::from_millis(20),
        );
        assert_eq!(unanswered.unwrap_err().kind, CaptureErrorKind::Timeout);
        assert_eq!(capture.next(session, WAIT), Command::Close);

        let service = opener(&capture, session);
        let (epoch, _) = open(&capture, wake).unwrap();
        service.join().unwrap();
        let failure = CaptureError::new(CaptureErrorKind::Encoder, "codec error");
        capture.failed(session, epoch, failure.clone());
        assert_eq!(woken.load(Ordering::SeqCst), 1);
        assert_eq!(capture.take_unit(epoch), Err(failure));
        // Nothing more is taken from a failed encoder.
        assert!(!capture.unit(session, epoch, &[1], 0, false));
    }

    #[test]
    fn a_host_that_stops_collecting_fails_its_encoder() {
        let capture = Arc::new(Capture::default());
        let session = capture.attach(phone());
        let service = opener(&capture, session);
        let (wake, _) = counter();
        let (epoch, _) = open(&capture, wake).unwrap();
        service.join().unwrap();
        for pts in 0..=MAX_UNITS as u64 {
            assert!(capture.unit(session, epoch, &[1], pts, false));
        }
        assert_eq!(
            capture.take_unit(epoch).unwrap_err().kind,
            CaptureErrorKind::Overrun
        );
        let oversized = vec![0; MAX_UNIT + 1];
        let service = opener(&capture, session);
        let (wake, _) = counter();
        let (epoch, _) = open(&capture, wake).unwrap();
        service.join().unwrap();
        capture.unit(session, epoch, &oversized, 0, false);
        assert_eq!(
            capture.take_unit(epoch).unwrap_err().kind,
            CaptureErrorKind::Encoder
        );
    }

    #[test]
    fn the_end_of_the_consent_fails_everything_and_tells_the_host() {
        let capture = Arc::new(Capture::default());
        let (hook, ended) = counter();
        capture.on_ended(hook);
        // A session no host claimed ends quietly.
        let unclaimed = capture.attach(phone());
        capture.detach(unclaimed);
        assert_eq!(ended.load(Ordering::SeqCst), 0);

        let session = capture.attach(phone());
        capture.claim().unwrap();
        let service = opener(&capture, session);
        let (wake, woken) = counter();
        let (epoch, _) = open(&capture, wake).unwrap();
        service.join().unwrap();
        let waiting = thread::spawn({
            let capture = Arc::clone(&capture);
            move || capture.still(still(64, 64), WAIT)
        });
        // The still is asked for, then the owner stops sharing.
        let Command::Still(asked) = capture.next(session, WAIT) else {
            panic!("no still");
        };
        assert_eq!(asked.still, still(64, 64));
        capture.detach(session);
        assert_eq!(
            waiting.join().unwrap().unwrap_err().kind,
            CaptureErrorKind::Ended
        );
        assert_eq!(ended.load(Ordering::SeqCst), 1);
        assert_eq!(woken.load(Ordering::SeqCst), 1);
        assert!(!capture.attached());
        assert_eq!(
            capture.take_unit(epoch).unwrap_err().kind,
            CaptureErrorKind::Ended
        );
        assert_eq!(capture.next(session, Duration::ZERO), Command::Detached);
        // The old session's late detach does not end a newer one.
        let newer = capture.attach(phone());
        capture.detach(session);
        assert_eq!(capture.session(), Some(newer));
    }

    #[test]
    fn a_host_that_lets_go_stops_the_service_without_the_hook() {
        let capture = Arc::new(Capture::default());
        let (hook, ended) = counter();
        capture.on_ended(hook);
        let session = capture.attach(phone());
        capture.claim().unwrap();
        capture.release();
        assert_eq!(capture.next(session, Duration::ZERO), Command::Detached);
        assert_eq!(ended.load(Ordering::SeqCst), 0);
        assert_eq!(capture.claim().unwrap_err().kind, CaptureErrorKind::Off);
    }

    #[test]
    fn a_still_is_answered_by_its_own_id_and_a_rotation_is_seen() {
        let capture = Arc::new(Capture::default());
        let session = capture.attach(phone());
        let answer = thread::spawn({
            let capture = Arc::clone(&capture);
            move || {
                let Command::Still(still) = capture.next(session, WAIT) else {
                    panic!("no still");
                };
                // A stale answer first: nobody waits for it.
                capture.still_done(session, still.id + 7, Ok(vec![0]));
                capture.still_done(session, still.id, Ok(vec![0xff, 0xd8]));
            }
        });
        assert_eq!(capture.still(still(1080, 2400), WAIT), Ok(vec![0xff, 0xd8]));
        answer.join().unwrap();

        let turned = DisplayGeometry {
            width: 2400,
            height: 1080,
            rotation: 1,
            ..phone().display
        };
        capture.geometry(session, turned);
        assert_eq!(capture.display(), Some(turned));
        assert_eq!(capture.info().map(|info| info.display.rotation), Some(0));
    }
}
