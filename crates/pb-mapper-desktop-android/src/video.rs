//! Capture and encode fused, as thread C sees them on a phone. The app's
//! screen-share service mirrors the display into a texture and draws it
//! into a hardware encoder's input surface, on the GPU, one picture for
//! each submit (`pb-mapper-android-bridge`'s `capture`). Thread C paces:
//! each submit encodes the newest picture the display composed, or the last
//! one again for a keyframe, for a unit the encoder kept back, or every
//! `LIVENESS_INTERVAL` while the screen stands still. Nothing is encoded
//! that thread C did not ask for, so a QoS pace below the display's refresh
//! costs no encoder restart and no keyframe.
//!
//! The source pushes (`DRAIN = None`): the service's threads hand over each
//! picture's arrival and each unit and wake thread C. A new picture is
//! dated by when it reached the service, which thread C anchors its pacing
//! on.
//!
//! A unit comes back with the sample time its submit gave it. Units that
//! never come back were dropped by the encoder's rate control, or merged
//! by a service that fell behind: a later unit shows it, and a picture
//! that only a dropped unit carried is the viewer's first sight of it when
//! a repeat carries it out, not a duplicate. An encoder that keeps its
//! newest unit back until the next one comes (some do, by one frame) would
//! hold a still screen's last picture until the liveness repeat; so a
//! picture whose unit has not come out [`NUDGE_PERIODS`] frames later is
//! submitted once more, which pushes it out. What such an encoder then
//! keeps back is that repeat, which the next liveness repeat pushes out in
//! turn: a unit is late by how long it took after the newest submit, not
//! after its own, or every one of those would be late.
//!
//! The encoded size is the display fitted inside the viewer's limits and
//! the encoder's largest picture, its sides multiples of what the encoder
//! takes; where the encoder refuses a size it listed, smaller ones are
//! tried (`sizes`). A rotation changes the display, so thread C builds a
//! new source for it.

use super::Grant;
use pb_mapper_android_bridge::capture::{
    Capture, CaptureError, CaptureErrorKind, Codec, EncoderInfo, Submit, Wake,
};
use pb_mapper_desktop_codec::{
    annexb::{AccessUnit, ParameterSets},
    pipeline::{FIRST_SUBMIT_WAIT, LIVENESS_INTERVAL, OUTPUT_WAIT, late},
};
use pb_mapper_desktop_platform::{
    BackendError, FailureKind, Presented, Result, VideoSource, Waker, codec_error, error,
};
use pb_mapper_desktop_proto::{
    Display, EncodedFrame, VideoCodec, VideoFormat, VideoLimits, VideoRate,
};
use pb_mapper_desktop_qos::{ENCODER_BITRATE_MAX, ENCODER_BITRATE_MIN, scaled_size};
use std::{
    collections::VecDeque,
    sync::Arc,
    time::{Duration, Instant},
};

/// How long the service is given to build an encoder. Thread C waits for
/// it, as it waits for an encoder it builds itself elsewhere.
const OPEN_WAIT: Duration = Duration::from_secs(3);
/// A picture whose unit has not come out this many frame periods after its
/// submit, with nothing submitted since, is submitted once more.
const NUDGE_PERIODS: u32 = 2;
/// And no sooner than this, whatever the pace.
const NUDGE_MIN: Duration = Duration::from_millis(30);
const _: () = assert!(
    NUDGE_MIN.as_millis() < LIVENESS_INTERVAL.as_millis(),
    "a kept-back unit is pushed out before the liveness repeat would"
);
/// The smallest side asked of an encoder.
const MIN_SIDE: u32 = 64;
/// The long sides tried, in turn, after the encoder refused the size its
/// own limits allow.
const SMALLER_LONG_SIDES: [u32; 2] = [1920, 1280];

const SESSION_TARGET: &str = "pb_mapper_desktop::session";

/// A unit handed to the encoder and not yet out.
struct InFlight {
    pts_us: u64,
    at: Instant,
    /// The number of the picture it carries.
    picture: u64,
    /// It was asked to be a keyframe.
    keyframe: bool,
}

pub struct AndroidVideo {
    capture: Arc<Capture>,
    epoch: u64,
    codec: VideoCodec,
    /// The encoded size.
    size: (u32, u32),
    sets: ParameterSets,
    nal_units: Vec<(usize, usize)>,
    bitrate: u32,
    pace_fps: u32,
    created: Instant,
    last_submit: Option<Instant>,
    last_output: Option<Instant>,
    /// Oldest first.
    flight: VecDeque<InFlight>,
    last_pts: u64,
    /// New pictures submitted: the newest's number.
    newest: u64,
    /// The newest picture a unit carried out.
    kept: u64,
    /// The newest picture was submitted once more already.
    nudged: bool,
    /// Asked for and not yet submitted.
    keyframe: bool,
    /// A late unit was discarded: nothing goes out before a keyframe.
    resync: bool,
    presented: Option<Presented>,
    paused: bool,
}

fn rate_bounds(bitrate: u32) -> Result<()> {
    if (ENCODER_BITRATE_MIN..=ENCODER_BITRATE_MAX).contains(&bitrate) {
        Ok(())
    } else {
        Err(error("video bitrate outside supported bounds"))
    }
}

fn bridge_codec(codec: VideoCodec) -> Option<Codec> {
    match codec {
        VideoCodec::H264 => Some(Codec::H264),
        VideoCodec::H265 => Some(Codec::H265),
        VideoCodec::Jpeg => None,
    }
}

/// The owner or Android stopped the screen share.
pub(super) fn revoked() -> std::io::Error {
    BackendError::new(
        FailureKind::ConsentRevoked,
        "screen sharing was stopped on the phone",
    )
    .into()
}

/// A failure of the screen share as thread C acts on it: the end of the
/// owner's consent ends the session; the encoder's own is the codec's (an
/// H.265 one turns H.265 off); the capture's is retried.
pub(super) fn failed(codec: VideoCodec, failure: CaptureError) -> std::io::Error {
    match failure.kind {
        CaptureErrorKind::Off | CaptureErrorKind::Ended => revoked(),
        CaptureErrorKind::Encoder | CaptureErrorKind::Size | CaptureErrorKind::Timeout => {
            codec_error(codec, error(failure))
        }
        CaptureErrorKind::Capture => {
            BackendError::new(FailureKind::CaptureFailed, failure.to_string()).into()
        }
        // The host's own doing: it stopped collecting, or asked for more
        // stills at once than wait in turn.
        CaptureErrorKind::Overrun => error(failure),
    }
}

/// `side` as the encoder takes it: a multiple of its alignment, an even one
/// for 4:2:0, and no smaller than it codes.
fn aligned(side: u32, alignment: u32) -> u32 {
    let alignment = alignment.max(2).next_multiple_of(2);
    (side - side % alignment).max(MIN_SIDE.next_multiple_of(alignment))
}

/// The display inside `limits` and inside a picture of `long` by `short`,
/// turned as the display is, its aspect kept and never upscaled.
fn fitted(
    display: (u32, u32),
    limits: VideoLimits,
    long: u32,
    short: u32,
    alignment: u32,
) -> (u32, u32) {
    let (width, height) = scaled_size(display.0, display.1, limits.max_width, limits.max_height);
    let (max_width, max_height) = if width >= height {
        (long, short)
    } else {
        (short, long)
    };
    let (width, height) = scaled_size(width, height, max_width.max(1), max_height.max(1));
    (aligned(width, alignment), aligned(height, alignment))
}

/// The sizes to ask the encoder for, largest first: the display inside the
/// viewer's limits and the encoder's largest picture, then inside smaller
/// long sides, for an encoder that refuses a size it listed (its limits
/// are per side, and some also bound the picture's area or its rate).
pub(super) fn sizes(
    display: (u32, u32),
    limits: VideoLimits,
    encoder: EncoderInfo,
) -> impl Iterator<Item = (u32, u32)> {
    let unbounded = |side: u32| if side == 0 { u32::MAX } else { side };
    let (long, short) = (unbounded(encoder.max_long), unbounded(encoder.max_short));
    let first = fitted(display, limits, long, short, encoder.alignment);
    let smaller = SMALLER_LONG_SIDES.into_iter().map(move |cap| {
        fitted(
            display,
            limits,
            long.min(cap),
            short.min(cap),
            encoder.alignment,
        )
    });
    let mut last = None;
    std::iter::once(first).chain(smaller).filter(move |size| {
        let new = last != Some(*size);
        last = Some(*size);
        new
    })
}

impl AndroidVideo {
    fn period(&self) -> Duration {
        Duration::from_secs(1) / self.pace_fps.max(1)
    }

    /// When the newest picture, submitted and not out yet, goes once more.
    fn nudge_at(&self) -> Option<Instant> {
        if self.nudged || self.flight.is_empty() {
            return None;
        }
        let wait = (self.period() * NUDGE_PERIODS).max(NUDGE_MIN);
        self.last_submit.map(|submitted| submitted + wait)
    }

    /// The unit's bytes as sent, and whether it is a keyframe: the
    /// encoder's parameter sets are kept as they come, alone or in band,
    /// and go in front of a keyframe that comes without them; an H.264 SPS
    /// that leaves reordering open goes out rewritten (`ParameterSets`).
    fn annex_b(&mut self, bytes: Vec<u8>) -> Result<(Vec<u8>, bool)> {
        let unit = AccessUnit::parse(&bytes, &mut self.nal_units)?;
        self.sets.observe(&unit)?;
        let keyframe = unit.keyframe(self.codec);
        if !keyframe || self.sets.carried(&unit) {
            let restated = self.sets.restate(&unit)?;
            return Ok((restated.unwrap_or(bytes), keyframe));
        }
        Ok((self.sets.prepend(&unit)?, true))
    }

    fn fail(&self, failure: CaptureError) -> std::io::Error {
        failed(self.codec, failure)
    }

    /// Never waits: one command into the service's slot. A new picture, or
    /// the last again for a keyframe, a kept-back unit or liveness; a still
    /// screen inside the liveness interval submits nothing. A display that
    /// composed nothing since the source opened fails after
    /// `FIRST_SUBMIT_WAIT`, and thread C builds another.
    pub(super) fn submit_at(&mut self, keyframe: bool, now: Instant) -> Result<bool> {
        self.presented = None;
        self.keyframe |= keyframe;
        let fresh = self.capture.take_fresh(self.epoch);
        if fresh.is_none() {
            let Some(last) = self.last_submit else {
                if now >= self.created + FIRST_SUBMIT_WAIT {
                    return Err(BackendError::new(
                        FailureKind::CaptureFailed,
                        "the phone's display gave the screen share no picture",
                    )
                    .into());
                }
                return Ok(false);
            };
            let nudge = self.nudge_at().is_some_and(|at| now >= at);
            if !self.keyframe && !nudge && now < last + LIVENESS_INTERVAL {
                return Ok(false);
            }
            self.nudged |= nudge;
        }
        // Strictly increasing, so a unit names its submit.
        let elapsed = now.saturating_duration_since(self.created).as_micros();
        let pts_us = u64::try_from(elapsed)
            .unwrap_or(u64::MAX)
            .max(self.last_pts + 1);
        self.capture
            .submit(
                self.epoch,
                Submit {
                    pts_us,
                    keyframe: self.keyframe,
                },
            )
            .map_err(|failure| self.fail(failure))?;
        if let Some(fresh) = fresh {
            self.newest += 1;
            self.nudged = false;
            self.presented = Some(Presented::new(fresh.at, fresh.pictures));
        }
        self.flight.push_back(InFlight {
            pts_us,
            at: now,
            picture: self.newest,
            keyframe: self.keyframe,
        });
        self.last_pts = pts_us;
        self.keyframe = false;
        self.last_submit = Some(now);
        Ok(true)
    }

    /// The next unit to send, if one is out; the encoder's parameter sets
    /// are kept on the way, and a unit that took too long is discarded and
    /// answered with a keyframe. An encoder that took a later unit and still
    /// holds an earlier one `OUTPUT_WAIT` after is stuck.
    pub(super) fn drain_at(&mut self, now: Instant) -> Result<Option<EncodedFrame>> {
        while let Some(unit) = self
            .capture
            .take_unit(self.epoch)
            .map_err(|failure| self.fail(failure))?
        {
            if unit.config {
                let sets = AccessUnit::parse(&unit.bytes, &mut self.nal_units)?;
                self.sets.observe(&sets)?;
                continue;
            }
            let Some(position) = self
                .flight
                .iter()
                .position(|flight| flight.pts_us == unit.pts_us)
            else {
                return Err(codec_error(
                    self.codec,
                    error("the encoder returned a unit that was never submitted"),
                ));
            };
            // What was submitted before it and never came out. A keyframe
            // among them is asked for again unless this unit is one: an
            // encoder that drops a picture may make the next the keyframe,
            // and a service that fell behind makes one unit of two
            // submits, a keyframe when either asked.
            let mut owed = false;
            for dropped in self.flight.drain(..position) {
                owed |= dropped.keyframe;
            }
            let Some(flight) = self.flight.pop_front() else {
                continue;
            };
            let (bytes, keyframe) = self.annex_b(unit.bytes)?;
            self.keyframe |= owed && !keyframe;
            let previous = self.last_output.replace(now);
            // A unit an encoder kept back waited for the submit that pushed
            // it out, not on the encoder.
            let pushed = self
                .last_submit
                .map_or(flight.at, |last| last.max(flight.at));
            if late(pushed, previous, now) {
                // Not a newly captured picture any more: output resumes at
                // an IDR.
                self.resync = true;
                self.keyframe = true;
                continue;
            }
            if self.resync && !keyframe {
                self.keyframe = true;
                continue;
            }
            self.resync = false;
            // A unit before it carried this picture out already.
            let duplicate = flight.picture <= self.kept;
            self.kept = self.kept.max(flight.picture);
            let encode_us = now.saturating_duration_since(flight.at).as_micros();
            return Ok(Some(EncodedFrame {
                format: VideoFormat {
                    codec: self.codec,
                    width: self.size.0,
                    height: self.size.1,
                    keyframe,
                    pts_us: flight.pts_us,
                    duplicate,
                    encode_us: u32::try_from(encode_us).unwrap_or(u32::MAX),
                    gop: 0,
                },
                bytes,
            }));
        }
        // Judged by the unit after the oldest: an encoder that keeps one
        // unit back until the next comes holds a still screen's last one
        // for as long as nothing is submitted, and is not stuck.
        if !self.paused
            && self
                .flight
                .get(1)
                .is_some_and(|later| now.saturating_duration_since(later.at) > OUTPUT_WAIT)
        {
            return Err(codec_error(
                self.codec,
                error("the phone's video encoder stalled"),
            ));
        }
        Ok(None)
    }
}

impl VideoSource for AndroidVideo {
    type Grant = Grant;
    const DRAIN: Option<Duration> = None;

    /// What the service found when it attached: a hardware H.265 encoder
    /// for H.265, any encoder for H.264.
    fn encodes(_: &Display, codec: VideoCodec) -> bool {
        let Some(info) = pb_mapper_android_bridge::shared().capture.info() else {
            return false;
        };
        match codec {
            VideoCodec::H264 => info.h264.is_some(),
            VideoCodec::H265 => info.h265.is_some_and(|encoder| encoder.hardware),
            VideoCodec::Jpeg => false,
        }
    }

    fn open(
        grant: &Grant,
        display: &Display,
        codec: VideoCodec,
        limits: VideoLimits,
        rate: VideoRate,
        waker: &Waker,
    ) -> Result<Self> {
        rate_bounds(rate.bitrate)?;
        let capture = Arc::clone(&grant.capture);
        let wanted = bridge_codec(codec).ok_or_else(|| error("JPEG has no video encoder"))?;
        let info = capture.info().ok_or_else(revoked)?;
        let encoder = info
            .encoder(wanted)
            .ok_or_else(|| codec_error(codec, error("this phone has no encoder for the codec")))?;
        let wake: Wake = {
            let waker = waker.clone();
            Arc::new(move || waker.wake())
        };
        let mut refused = None;
        for (width, height) in sizes((display.width, display.height), limits, encoder) {
            let opened = capture.open(
                wanted,
                width,
                height,
                rate.bitrate,
                limits.max_fps,
                Arc::clone(&wake),
                OPEN_WAIT,
            );
            let (epoch, opened) = match opened {
                Ok(opened) => opened,
                Err(failure) if failure.kind == CaptureErrorKind::Size => {
                    refused = Some(failure);
                    continue;
                }
                Err(failure) => return Err(failed(codec, failure)),
            };
            // Bound outside the macro, where `display` is tracing's own.
            let (display_width, display_height) = (display.width, display.height);
            tracing::info!(
                target: SESSION_TARGET,
                event = "android_capture_opened",
                ?codec,
                encoder = %opened.encoder,
                hardware = opened.hardware,
                width,
                height,
                display_width,
                display_height,
                max_fps = limits.max_fps,
            );
            return Ok(Self {
                capture,
                epoch,
                codec,
                size: (width, height),
                sets: ParameterSets::new(codec),
                nal_units: Vec::new(),
                bitrate: rate.bitrate,
                pace_fps: rate.pace_fps.min(limits.max_fps).max(1),
                created: Instant::now(),
                last_submit: None,
                last_output: None,
                flight: VecDeque::new(),
                last_pts: 0,
                newest: 0,
                kept: 0,
                nudged: false,
                keyframe: true,
                resync: false,
                presented: None,
                paused: false,
            });
        }
        let refused = refused.unwrap_or_else(|| {
            CaptureError::new(CaptureErrorKind::Size, "the encoder takes no size")
        });
        Err(failed(codec, refused))
    }

    fn codec(&self) -> VideoCodec {
        self.codec
    }

    /// The bitrate, live, when it changes; the pace is thread C's own.
    fn set_rate(&mut self, rate: VideoRate) -> Result<()> {
        rate_bounds(rate.bitrate)?;
        self.pace_fps = rate.pace_fps.max(1);
        if rate.bitrate != self.bitrate {
            self.bitrate = rate.bitrate;
            self.capture.set_rate(self.epoch, rate.bitrate);
        }
        Ok(())
    }

    fn submit(&mut self, keyframe: bool) -> Result<bool> {
        self.submit_at(keyframe, Instant::now())
    }

    fn presented(&self) -> Option<Presented> {
        self.presented
    }

    fn idle_until(&self, keyframe_due: Option<Instant>) -> Option<Instant> {
        if self.capture.has_fresh(self.epoch) {
            return None;
        }
        let Some(last) = self.last_submit else {
            return Some(self.created + FIRST_SUBMIT_WAIT);
        };
        if self.keyframe {
            return None;
        }
        let liveness = last + LIVENESS_INTERVAL;
        let until = self
            .nudge_at()
            .map_or(liveness, |nudge| nudge.min(liveness));
        Some(keyframe_due.map_or(until, |due| due.min(until)))
    }

    fn drain(&mut self) -> Result<Option<EncodedFrame>> {
        self.drain_at(Instant::now())
    }

    fn pending(&self) -> usize {
        self.flight.len() + self.capture.units(self.epoch)
    }

    /// Every viewer paused: the service stops mirroring the display, which
    /// costs the phone nothing meanwhile. A resume mirrors it again, and
    /// thread C's keyframe follows.
    fn paused(&mut self, paused: bool) {
        self.paused = paused;
        self.capture.pause(self.epoch, paused);
        if !paused {
            // What the encoder still holds was not stalled while nothing
            // was submitted.
            let now = Instant::now();
            for flight in &mut self.flight {
                flight.at = now;
            }
        }
    }

    /// New limits of the same encoded size keep the encoder: thread C paces
    /// the submits, so a frame-rate limit needs nothing of it.
    fn retune(&mut self, display: &Display, limits: VideoLimits) -> Result<bool> {
        let Some(wanted) = bridge_codec(self.codec) else {
            return Ok(false);
        };
        let Some(encoder) = self.capture.info().and_then(|info| info.encoder(wanted)) else {
            return Ok(false);
        };
        let first = sizes((display.width, display.height), limits, encoder).next();
        Ok(first == Some(self.size))
    }
}

impl Drop for AndroidVideo {
    fn drop(&mut self) {
        self.capture.close(self.epoch);
    }
}
