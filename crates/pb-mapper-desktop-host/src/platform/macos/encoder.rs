//! VideoToolbox: a real-time hardware H.264 or H.265 session, no frame
//! reordering, an unbounded GOP (an IDR only when asked), its bitrate set
//! live. It reads the capture's IOSurface in place. Its output callback, on
//! VideoToolbox's thread, turns each length-prefixed sample into Annex B,
//! a keyframe's parameter sets in front, queues it and wakes thread C.
//! Low-latency rate control may use QP up to 51, so that it codes a picture
//! coarser rather than drop it; a picture it drops anyway is counted, and
//! when it was the newest handed over, thread C is woken to submit it again
//! (`codec::resubmit`).
//!
//! A session codes its frame's coded size (`frame.rs`): where that is the
//! content's rounded up to 16, a keyframe's SPS goes out cropped to the
//! content (`codec::sps::crop_sets`), read once for each format
//! VideoToolbox writes and kept with it, so nothing more runs per unit. An
//! SPS that will not crop spends the session as a capture failure, not the
//! codec's, and turns padding off for the process (`pads`): thread C's retry
//! opens one at the content's own size.
//!
//! Once the session is prepared, every call on it is made by the encoder's
//! own submit thread, one at a time: thread C only hands it a picture, a
//! bitrate or an expected frame rate (a new frame-rate limit the stream
//! serves without a rebuild), through a one-slot mailbox and goes back to
//! its input lane. A
//! picture whose buffer covers a multiple of 16 both ways (an aligned size,
//! a padded frame) is encoded inside
//! `VTCompressionSessionEncodeFrame`, which calls back before it returns, so
//! the call took as long as the encode, and input queued on thread C waited
//! it out. The submit thread wakes thread C when it finishes a call that a
//! submit found it busy with, and when a call fails.

use super::{cf, frame::Frame};
use crate::{
    BackendError, EncodedFrame, FailureKind, Result, VideoCodec, VideoFormat, Waker,
    codec::{
        avcc::annex_b,
        codec_error,
        pipeline::{LATE_OUTPUT, OUTPUT_WAIT, late},
        resubmit::{Resubmit, Unit},
        sps::crop_sets,
    },
    error,
};
use objc2_core_foundation::{CFArray, CFDictionary, CFNumber, CFRetained, CFString, CFType, Type};
use objc2_core_media::{
    CMFormatDescription, CMSampleBuffer, CMTime, CMVideoCodecType,
    CMVideoFormatDescriptionGetH264ParameterSetAtIndex,
    CMVideoFormatDescriptionGetHEVCParameterSetAtIndex, kCMSampleAttachmentKey_NotSync,
    kCMTimeInvalid, kCMVideoCodecType_H264, kCMVideoCodecType_HEVC,
};
use objc2_core_video::{
    CVPixelBuffer, kCVImageBufferColorPrimaries_ITU_R_709_2,
    kCVImageBufferTransferFunction_ITU_R_709_2, kCVImageBufferYCbCrMatrix_ITU_R_709_2,
};
use objc2_video_toolbox::{
    VTCompressionSession, VTEncodeInfoFlags, VTSessionCopyProperty, VTSessionSetProperty,
    kVTCompressionPropertyKey_AllowFrameReordering, kVTCompressionPropertyKey_AverageBitRate,
    kVTCompressionPropertyKey_ColorPrimaries, kVTCompressionPropertyKey_DataRateLimits,
    kVTCompressionPropertyKey_ExpectedFrameRate, kVTCompressionPropertyKey_MaxKeyFrameInterval,
    kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration, kVTCompressionPropertyKey_ProfileLevel,
    kVTCompressionPropertyKey_RealTime, kVTCompressionPropertyKey_TransferFunction,
    kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder,
    kVTCompressionPropertyKey_YCbCrMatrix, kVTEncodeFrameOptionKey_ForceKeyFrame,
    kVTProfileLevel_H264_High_AutoLevel, kVTProfileLevel_HEVC_Main_AutoLevel,
    kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder,
    kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder,
};
use parking_lot::{Condvar, Mutex, MutexGuard};
use std::{
    collections::VecDeque,
    ffi::{c_int, c_void},
    ptr::NonNull,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

mod session;
pub(crate) use session::encodes;
use session::*;

mod submit;
use submit::*;

mod output;
use output::*;

/// A padded session's SPS would not crop, in this process: later sessions
/// code the content's own size.
static UNPADDED: AtomicBool = AtomicBool::new(false);

/// Whether a session may code a padded frame: until one's SPS would not
/// crop.
pub(crate) fn pads() -> bool {
    !UNPADDED.load(Ordering::Acquire)
}

/// What spent a session.
#[derive(Debug)]
enum Failure {
    /// The codec's own, or the output callback's: `drain` returns it as the
    /// codec's (`codec_error`).
    Codec(String),
    /// A padded frame's SPS would not crop to its content: the padding's,
    /// which a session at the content's own size does without.
    Crop,
}

/// A padded frame's parameter sets as they go out, its SPS cropped: those
/// of `format`, which is retained, so that no other format takes its
/// address while they are kept.
struct Cropped {
    format: CFRetained<CMFormatDescription>,
    sets: Vec<Vec<u8>>,
    /// The session's crops so far, this one included.
    #[cfg(test)]
    reads: CropReads,
}

/// A padded session's SPS crops so far, and the formats VideoToolbox wrote
/// that they were for: equal while the cache holds.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct CropReads {
    pub crops: usize,
    pub formats: usize,
}

/// A unit submitted and not yet output.
struct Pending {
    token: u64,
    at: Instant,
    /// The picture it carries (`Resubmit::submitted`).
    picture: u64,
    keyframe: bool,
    pts_us: u64,
}

#[derive(Default)]
struct State {
    pending: VecDeque<Pending>,
    ready: VecDeque<EncodedFrame>,
    /// The first failure the callback or the submit thread saw; the session
    /// is spent.
    failure: Option<Failure>,
    /// A padded frame's parameter sets, for the last format VideoToolbox
    /// wrote.
    cropped: Option<Cropped>,
    /// When the last output was collected, discarded or not.
    last_output: Option<Instant>,
    /// A late unit was discarded: output resumes at the next keyframe.
    wait_independent: bool,
    /// The next submit must be a keyframe: one asked for was dropped or
    /// discarded.
    keyframe_due: bool,
    /// Outputs VideoToolbox flagged `FrameDropped`, ever.
    dropped: u64,
    /// Which picture each unit carries and which the encoder kept, and
    /// whether the last is due again: the newest unit was dropped.
    resubmit: Resubmit,
    /// What the output callback converts into, reused.
    sample: Vec<u8>,
    /// The picture handed over and not yet taken by the submit thread; its
    /// `Pending` is already queued.
    job: Option<Job>,
    /// The bitrate the submit thread sets before its next encode, or at once
    /// when idle: the latest asked for.
    rate: Option<u32>,
    /// The expected frame rate the submit thread sets as `rate`, a hint it
    /// sets best effort.
    fps: Option<u32>,
    /// The submit thread is inside a call on the session.
    in_call: bool,
    /// A submit found the submit thread busy: thread C waits for its wake.
    c_waiting: bool,
    /// The encoder is going: the submit thread makes no further call.
    stop: bool,
    /// The submit thread invalidated the session and is ending.
    exited: bool,
    /// Thread C's side of `macos_encoder_load`, since its last line.
    gate: GateCounts,
    /// The submit thread takes nothing while set: a test's way to keep a
    /// picture in the mailbox.
    #[cfg(test)]
    held: bool,
    /// The submit thread tears the session down before its next call: a
    /// test's way to have VideoToolbox refuse an encode.
    #[cfg(test)]
    tear_down: bool,
    /// The submit thread stays in its next call once VideoToolbox returns,
    /// while set: a test's way to keep it busy after any output came.
    #[cfg(test)]
    park: bool,
    /// The submit thread stays in its call (`park`).
    #[cfg(test)]
    parked: bool,
    /// What a measurement reads back.
    #[cfg(test)]
    probe: Probe,
}

/// What a measurement reads back from an encoder: each kept unit's luma
/// error, and how long each encode call took.
#[cfg(test)]
#[derive(Default)]
pub(super) struct Probe {
    /// Each kept unit's presentation time and luma mean squared error, where
    /// the session was built to measure it.
    pub quality: VecDeque<(u64, f64)>,
    /// Each encode call's duration on the submit thread, in microseconds.
    pub calls: Vec<u32>,
}
impl State {
    /// Units handed over and not yet out: in VideoToolbox, or in the
    /// mailbox, whose `Pending` is queued with it. A finished unit waiting
    /// to be drained, and a failure, are not in flight.
    fn in_flight(&self) -> usize {
        self.pending.len()
    }

    /// The submit thread holds a picture or is inside a call.
    fn busy(&self) -> bool {
        self.job.is_some() || self.in_call
    }

    /// Queue unit `token`, a `unit`, with the job: its dwell, lateness and
    /// stall count from `now`, and a synchronous encoder outputs inside the
    /// thread's call. It replaces any unit dropped before it.
    fn hand(&mut self, token: u64, now: Instant, unit: Unit, keyframe: bool, pts_us: u64) {
        let picture = self.resubmit.submitted(unit);
        self.pending.push_back(Pending {
            token,
            at: now,
            picture,
            keyframe,
            pts_us,
        });
    }

    /// Forget unit `token`, which never reached VideoToolbox or which it
    /// refused.
    fn forget(&mut self, token: u64) {
        if let Some(index) = self
            .pending
            .iter()
            .rposition(|pending| pending.token == token)
        {
            self.pending.remove(index);
        }
    }
}

/// What thread C's submits found, for `macos_encoder_load`.
#[derive(Clone, Copy, Default)]
struct GateCounts {
    /// Due ticks that found the limit's worth of units in flight
    /// (`Encoder::full`, `Admit::Full`).
    full: u32,
    /// Submits that found the submit thread busy and left their tick armed
    /// (`Admit::Busy`).
    busy: u32,
    /// The most units in flight at a hand-off.
    peak_in_flight: usize,
}

/// A picture for the submit thread to encode.
struct Job {
    picture: CFRetained<CVPixelBuffer>,
    pts_us: u64,
    keyframe: bool,
    token: u64,
}
// SAFETY: a pixel buffer is reference counted atomically; the job only
// carries it to the submit thread, which hands it to VideoToolbox to read,
// and nothing writes the picture while it is held.
unsafe impl Send for Job {}

struct Shared {
    state: Mutex<State>,
    /// Wakes the submit thread for a job, a bitrate or the stop, and the
    /// encoder's drop once the submit thread has ended.
    signal: Condvar,
    waker: Waker,
    codec: VideoCodec,
    /// The session codes `coded`; its units say `content`.
    frame: Frame,
    gop: u32,
    /// DataRateLimits caps the mean bitrate: always, but in a measurement
    /// that leaves it off.
    #[cfg(test)]
    capped: bool,
    /// VideoToolbox measures each unit's luma error.
    #[cfg(test)]
    quality: bool,
}

/// What a session is built with, and in a test the measurement's knobs.
#[derive(Clone, Copy, Debug)]
pub(super) struct Options {
    /// Low-latency rate control.
    pub low_latency: bool,
    /// DataRateLimits caps the mean: always, but in a measurement that
    /// leaves it off.
    #[cfg(test)]
    pub capped: bool,
    /// VideoToolbox measures each unit's luma error (`Probe::quality`).
    #[cfg(test)]
    pub quality: bool,
    /// A low-latency session takes `MAX_QP`: always, but in a measurement's
    /// before arm.
    #[cfg(test)]
    pub max_qp: bool,
}
impl Options {
    fn new(low_latency: bool) -> Self {
        Self {
            low_latency,
            #[cfg(test)]
            capped: true,
            #[cfg(test)]
            quality: false,
            #[cfg(test)]
            max_qp: true,
        }
    }
}

/// What the submit thread owns: the session and the keyframe option.
struct SendSession {
    session: CFRetained<VTCompressionSession>,
    /// `{ForceKeyFrame: true}`, made once.
    keyframe: CFRetained<CFDictionary>,
}
// SAFETY: CF objects are retained and released atomically, and from the
// moment this moves to the submit thread every VideoToolbox call on the
// session is made there, one at a time, until that thread invalidates it.
unsafe impl Send for SendSession {}

/// Whether thread C may hand the encoder a picture now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Admit {
    /// The limit's worth of units is in flight: backpressure, which spends
    /// the tick (thread C asks `full` first and skips it).
    Full,
    /// The submit thread holds a picture or is inside a call: the tick stays
    /// armed, and the thread wakes thread C once it is free.
    Busy,
    /// `encode` hands the picture over at once.
    Free,
}

/// A running compression session, and the thread that calls it.
pub(crate) struct Encoder {
    shared: Arc<Shared>,
    bitrate: u32,
    /// The expected frame rate last asked for.
    fps: u32,
    created: Instant,
    /// `State::dropped` at the last `macos_encoder_dropped` line, and when.
    dropped_traced: (u64, Instant),
    /// The last presentation time, which only grows.
    pts_us: u64,
    next_token: u64,
    /// The submit thread, joined on drop.
    submit: Option<JoinHandle<()>>,
    /// The session, for a test to read back while the submit thread idles.
    #[cfg(test)]
    session: CFRetained<VTCompressionSession>,
    /// VideoToolbox refused the QP bound.
    #[cfg(test)]
    qp_refused: bool,
}

/// How often thread C traces `macos_encoder_dropped` at most.
const DROPPED_TRACE: Duration = Duration::from_secs(1);

impl Encoder {
    /// A session of `codec` coding `frame`, at nominally `fps` and
    /// `bitrate`, waking `waker` with each unit.
    pub(crate) fn new(
        codec: VideoCodec,
        frame: Frame,
        fps: u32,
        bitrate: u32,
        waker: &Waker,
    ) -> Result<Self> {
        // Low-latency rate control (macOS 11.3) first; a session that refuses
        // it, or a property under it, is made again without.
        let low_latency = matches!(codec, VideoCodec::H264 | VideoCodec::H265)
            && cf::symbol(LOW_LATENCY).is_some();
        let build =
            |low_latency| Self::build(codec, frame, fps, bitrate, waker, Options::new(low_latency));
        let built = if low_latency {
            build(true).or_else(|failure| {
                tracing::info!(
                    target: "pb_mapper_desktop::session",
                    event = "macos_encoder_low_latency_refused",
                    detail = %failure,
                );
                build(false)
            })
        } else {
            build(false)
        };
        built.map_err(|failure| codec_error(codec, failure))
    }

    /// `new` with low-latency rate control on or off as asked, never
    /// retried the other way: the measurement compares the two.
    #[cfg(test)]
    pub(super) fn with_low_latency(
        codec: VideoCodec,
        frame: Frame,
        fps: u32,
        bitrate: u32,
        waker: &Waker,
        low_latency: bool,
    ) -> Result<Self> {
        Self::tuned(codec, frame, fps, bitrate, waker, Options::new(low_latency))
    }

    /// `with_low_latency` with a measurement's knobs.
    #[cfg(test)]
    pub(super) fn tuned(
        codec: VideoCodec,
        frame: Frame,
        fps: u32,
        bitrate: u32,
        waker: &Waker,
        options: Options,
    ) -> Result<Self> {
        if options.low_latency && cf::symbol(LOW_LATENCY).is_none() {
            return Err(error("low-latency rate control needs macOS 11.3"));
        }
        Self::build(codec, frame, fps, bitrate, waker, options)
    }

    fn build(
        codec: VideoCodec,
        frame: Frame,
        fps: u32,
        bitrate: u32,
        waker: &Waker,
        options: Options,
    ) -> Result<Self> {
        let low_latency = options.low_latency;
        // The GOP the session reads back is known once it exists; the
        // callback reads `shared`, which therefore exists first.
        let mut shared = Arc::new(Shared {
            state: Mutex::new(State::default()),
            signal: Condvar::new(),
            waker: waker.clone(),
            codec,
            frame,
            gop: 0,
            #[cfg(test)]
            capped: options.capped,
            #[cfg(test)]
            quality: options.quality,
        });
        let (width, height) = frame.coded;
        let session = create(codec, width, height, low_latency, Arc::as_ptr(&shared))?;
        // Whether the session took the data-rate cap and the QP bound, for
        // the log.
        let (mut capped, mut max_qp) = (false, false);
        #[cfg(test)]
        let (cap, bound_qp) = (options.capped, options.max_qp);
        #[cfg(not(test))]
        let (cap, bound_qp) = (true, true);
        // Whether VideoToolbox refused the QP bound, which a test tells from
        // a session that never asked for it.
        #[cfg(test)]
        let mut qp_refused = false;
        let configured = (|| {
            // SAFETY: VideoToolbox's and Core Video's static keys and values.
            unsafe {
                set(
                    &session,
                    kVTCompressionPropertyKey_RealTime,
                    cf::boolean(true),
                )?;
                set(
                    &session,
                    kVTCompressionPropertyKey_AllowFrameReordering,
                    cf::boolean(false),
                )?;
                // Low latency takes H.264's constrained profiles only.
                let profile = match codec {
                    VideoCodec::H265 => kVTProfileLevel_HEVC_Main_AutoLevel,
                    VideoCodec::H264 | VideoCodec::Jpeg if low_latency => {
                        cf::symbol(CONSTRAINED_HIGH).unwrap_or(kVTProfileLevel_H264_High_AutoLevel)
                    }
                    VideoCodec::H264 | VideoCodec::Jpeg => kVTProfileLevel_H264_High_AutoLevel,
                };
                set(&session, kVTCompressionPropertyKey_ProfileLevel, profile)?;
                set(
                    &session,
                    kVTCompressionPropertyKey_MaxKeyFrameInterval,
                    &cf::number(i64::from(i32::MAX)),
                )?;
                set(
                    &session,
                    kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration,
                    &cf::float(0.0),
                )?;
                set(
                    &session,
                    kVTCompressionPropertyKey_ExpectedFrameRate,
                    &cf::number(i64::from(fps)),
                )?;
                set(
                    &session,
                    kVTCompressionPropertyKey_AverageBitRate,
                    &cf::number(i64::from(bitrate)),
                )?;
                // A cap the session may not take; the mean still holds.
                capped = cap
                    && set(
                        &session,
                        kVTCompressionPropertyKey_DataRateLimits,
                        &data_rate_limits(bitrate),
                    )
                    .is_ok();
                // Low latency only, which drops a picture it cannot fit;
                // an encoder that refuses it keeps its own.
                max_qp = low_latency
                    && bound_qp
                    && cf::symbol(MAX_QP).is_some_and(|key| {
                        let taken = set(&session, key, &cf::number(MAX_QP_VALUE)).is_ok();
                        #[cfg(test)]
                        {
                            qp_refused = !taken;
                        }
                        taken
                    });
                #[cfg(test)]
                if options.quality {
                    let key = cf::symbol(c"kVTCompressionPropertyKey_CalculateMeanSquaredError")
                        .ok_or_else(|| error("no luma error on this macOS"))?;
                    set(&session, key, cf::boolean(true))?;
                }
                set(
                    &session,
                    kVTCompressionPropertyKey_ColorPrimaries,
                    kCVImageBufferColorPrimaries_ITU_R_709_2,
                )?;
                set(
                    &session,
                    kVTCompressionPropertyKey_TransferFunction,
                    kCVImageBufferTransferFunction_ITU_R_709_2,
                )?;
                set(
                    &session,
                    kVTCompressionPropertyKey_YCbCrMatrix,
                    kCVImageBufferYCbCrMatrix_ITU_R_709_2,
                )?;
                cf::check(
                    "preparing the hardware video encoder",
                    session.prepare_to_encode_frames(),
                )
            }
        })();
        if let Err(failure) = configured {
            // SAFETY: invalidated once, before `shared` can go.
            unsafe { session.invalidate() };
            return Err(failure);
        }
        // SAFETY: a static key.
        let gop = get::<CFNumber>(&session, unsafe {
            kVTCompressionPropertyKey_MaxKeyFrameInterval
        })
        .and_then(|interval| interval.as_i64())
        .and_then(|interval| u32::try_from(interval).ok())
        .unwrap_or(0);
        // SAFETY: a static key.
        let hardware = get::<objc2_core_foundation::CFBoolean>(&session, unsafe {
            kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder
        })
        .is_some_and(|hardware| hardware.as_bool());
        // Nothing was encoded yet, so nothing else holds `shared`.
        if let Some(shared) = Arc::get_mut(&mut shared) {
            shared.gop = gop;
        }
        tracing::info!(
            target: "pb_mapper_desktop::session",
            event = "macos_encoder_opened",
            codec = ?codec,
            low_latency,
            width = frame.content.0,
            height = frame.content.1,
            coded_width = width,
            coded_height = height,
            fps,
            hardware,
            gop,
            data_rate_limits = capped,
            max_qp,
        );
        // SAFETY: a static key.
        let keyframe = unsafe {
            cf::dictionary(&[(kVTEncodeFrameOptionKey_ForceKeyFrame, cf::boolean(true))])
        };
        // From here on the submit thread makes every call on the session.
        // It runs at the default QoS class, as thread C does: on macOS a new
        // thread does not take its creator's class, and neither sets one.
        let owned = SendSession {
            session: session.clone(),
            keyframe,
        };
        let spawned = std::thread::Builder::new()
            .name("pb-mapper-vt-submit".into())
            .spawn({
                let shared = Arc::clone(&shared);
                move || serve(owned, &shared)
            });
        let submit = match spawned {
            Ok(submit) => submit,
            Err(failure) => {
                // SAFETY: invalidated once, before `shared` can go: the
                // thread never ran.
                unsafe { session.invalidate() };
                return Err(failure);
            }
        };
        let created = Instant::now();
        Ok(Self {
            shared,
            bitrate,
            fps,
            created,
            dropped_traced: (0, created),
            pts_us: 0,
            next_token: 0,
            submit: Some(submit),
            #[cfg(test)]
            session,
            #[cfg(test)]
            qp_refused,
        })
    }

    pub(crate) fn codec(&self) -> VideoCodec {
        self.shared.codec
    }

    /// The mean bitrate, live; nothing else changes, nothing rebuilds. The
    /// submit thread sets it before its next encode, or at once when idle,
    /// and a refusal reaches `drain` as the codec's failure.
    pub(crate) fn set_bitrate(&mut self, bitrate: u32) {
        if bitrate == self.bitrate {
            return;
        }
        self.shared.state.lock().rate = Some(bitrate);
        self.shared.signal.notify_all();
        self.bitrate = bitrate;
    }

    /// The frame rate the session expects (`ExpectedFrameRate`), live, as
    /// the bitrate is: a hint to its rate control, which the submit thread
    /// sets best effort, so a refusal changes nothing.
    pub(crate) fn set_expected_fps(&mut self, fps: u32) {
        if fps == self.fps {
            return;
        }
        self.shared.state.lock().fps = Some(fps);
        self.shared.signal.notify_all();
        self.fps = fps;
    }

    /// Units submitted and not yet drained (the mailbox's among them), or a
    /// failure waiting for `drain` to surface.
    pub(crate) fn pending(&self) -> usize {
        let state = self.shared.state.lock();
        state.pending.len() + state.ready.len() + usize::from(state.failure.is_some())
    }

    /// Whether `limit` units are in flight, for a due tick, which thread C
    /// then skips: counted as a gate tick.
    pub(crate) fn full(&self, limit: usize) -> bool {
        let mut state = self.shared.state.lock();
        let full = state.in_flight() >= limit;
        state.gate.full += u32::from(full);
        full
    }

    /// Whether a picture may be handed over now: not while `limit` units
    /// are in flight, which spends the tick, nor while the submit thread is
    /// busy, which leaves it armed until the thread wakes thread C.
    pub(crate) fn admit(&self, limit: usize) -> Admit {
        let mut state = self.shared.state.lock();
        if state.in_flight() >= limit {
            state.gate.full += 1;
            Admit::Full
        } else if state.busy() {
            state.c_waiting = true;
            state.gate.busy += 1;
            Admit::Busy
        } else {
            Admit::Free
        }
    }

    /// A submit found the submit thread busy, which has yet to wake thread
    /// C: until it does, nothing can be handed over.
    pub(crate) fn waiting(&self) -> bool {
        self.shared.state.lock().c_waiting
    }

    /// A keyframe was asked for and lost: the next submit carries one.
    pub(crate) fn keyframe_due(&self) -> bool {
        std::mem::take(&mut self.shared.state.lock().keyframe_due)
    }

    pub(crate) fn wants_keyframe(&self) -> bool {
        self.shared.state.lock().keyframe_due
    }

    /// The newest unit was dropped, and its picture never kept: the next
    /// submit sends the last picture again, as a new one, unless a new
    /// picture came.
    pub(crate) fn take_resubmit(&self) -> bool {
        self.shared.state.lock().resubmit.take()
    }

    pub(crate) fn wants_resubmit(&self) -> bool {
        self.shared.state.lock().resubmit.due()
    }

    /// Hand `picture`, a `unit`, to the submit thread to encode. Never
    /// waits; a picture the thread has yet to take refuses it (`admit` says
    /// `Busy` first). A failure of the encode itself reaches `drain`.
    pub(crate) fn encode(
        &mut self,
        picture: &CVPixelBuffer,
        keyframe: bool,
        unit: Unit,
    ) -> Result<()> {
        let now = Instant::now();
        let mut state = self.shared.state.lock();
        if state.job.is_some() {
            return Err(error("the hardware video encoder holds a picture already"));
        }
        let pts_us = (now.duration_since(self.created).as_micros() as u64).max(self.pts_us + 1);
        self.pts_us = pts_us;
        self.next_token += 1;
        let token = self.next_token;
        state.hand(token, now, unit, keyframe, pts_us);
        state.gate.peak_in_flight = state.gate.peak_in_flight.max(state.in_flight());
        state.job = Some(Job {
            picture: picture.retain(),
            pts_us,
            keyframe,
            token,
        });
        drop(state);
        self.shared.signal.notify_all();
        Ok(())
    }

    /// The next unit, if one is out. A failure the callback or the submit
    /// thread saw, or a unit held too long, is the codec's. Traces the
    /// pictures VideoToolbox dropped since the last line, at most once a
    /// second.
    pub(crate) fn drain(&mut self) -> Result<Option<EncodedFrame>> {
        let now = Instant::now();
        let mut state = self.shared.state.lock();
        match &state.failure {
            Some(Failure::Codec(failure)) => {
                return Err(codec_error(self.shared.codec, error(failure.clone())));
            }
            Some(Failure::Crop) => {
                drop(state);
                let Frame { coded, content } = self.shared.frame;
                tracing::warn!(
                    target: "pb_mapper_desktop::session",
                    event = "macos_encoder_crop_failed",
                    codec = ?self.shared.codec,
                    width = content.0,
                    height = content.1,
                    coded_width = coded.0,
                    coded_height = coded.1,
                );
                return Err(BackendError::new(
                    FailureKind::CaptureFailed,
                    "the hardware video encoder's parameter sets would not crop its padded picture",
                )
                .into());
            }
            None => {}
        }
        if state
            .pending
            .front()
            .is_some_and(|pending| now.saturating_duration_since(pending.at) > OUTPUT_WAIT)
        {
            return Err(codec_error(
                self.shared.codec,
                error("hardware video encoder stalled"),
            ));
        }
        let unit = state.ready.pop_front();
        let dropped = state.dropped;
        drop(state);
        let (traced, at) = self.dropped_traced;
        if dropped != traced && now >= at + DROPPED_TRACE {
            self.dropped_traced = (dropped, now);
            tracing::debug!(
                target: "pb_mapper_desktop::session",
                event = "macos_encoder_dropped",
                dropped = dropped - traced,
                seconds = now.saturating_duration_since(at).as_secs_f64(),
                total = dropped,
            );
        }
        Ok(unit)
    }

    /// Keep the submit thread from taking anything, or let it.
    #[cfg(test)]
    pub(super) fn hold(&self, held: bool) {
        self.shared.state.lock().held = held;
        self.shared.signal.notify_all();
    }

    /// Have the submit thread tear the session down before its next call,
    /// as VideoToolbox does to a session whose media server went away.
    #[cfg(test)]
    pub(super) fn tear_down(&self) {
        self.shared.state.lock().tear_down = true;
    }

    /// Keep the submit thread in its next call once VideoToolbox returns
    /// (`parked` says it is there), or let it finish.
    #[cfg(test)]
    pub(super) fn park(&self, park: bool) {
        self.shared.state.lock().park = park;
        self.shared.signal.notify_all();
    }

    /// The submit thread stays in a call that VideoToolbox returned from.
    #[cfg(test)]
    pub(super) fn parked(&self) -> bool {
        self.shared.state.lock().parked
    }

    /// The submit thread is inside a call on the session.
    #[cfg(test)]
    pub(super) fn in_call(&self) -> bool {
        self.shared.state.lock().in_call
    }

    /// The submit thread holds nothing: no picture, no bitrate, no frame
    /// rate, no call.
    #[cfg(test)]
    pub(super) fn idle(&self) -> bool {
        let state = self.shared.state.lock();
        !state.busy() && state.rate.is_none() && state.fps.is_none()
    }

    /// Whether anything still holds what the callback reads.
    #[cfg(test)]
    pub(super) fn alive(&self) -> impl Fn() -> bool + use<> {
        let shared = Arc::downgrade(&self.shared);
        move || shared.strong_count() > 0
    }

    /// Whether the session says it encodes in software, as a virtual
    /// Mac's H.264 may. A low-latency session says neither.
    #[cfg(test)]
    pub(super) fn software(&self) -> bool {
        // SAFETY: a static key.
        get::<objc2_core_foundation::CFBoolean>(&self.session, unsafe {
            kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder
        })
        .is_some_and(|hardware| !hardware.as_bool())
    }

    /// The session's mean bitrate, read back while the submit thread idles.
    #[cfg(test)]
    pub(super) fn average_bitrate(&self) -> Option<i64> {
        // SAFETY: a static key.
        get::<CFNumber>(&self.session, unsafe {
            kVTCompressionPropertyKey_AverageBitRate
        })
        .and_then(|bitrate| bitrate.as_i64())
    }

    /// The session's expected frame rate, read back while the submit thread
    /// idles.
    #[cfg(test)]
    pub(super) fn expected_fps(&self) -> Option<f64> {
        // SAFETY: a static key.
        get::<CFNumber>(&self.session, unsafe {
            kVTCompressionPropertyKey_ExpectedFrameRate
        })
        .and_then(|fps| fps.as_f64())
    }

    /// The highest QP the session's rate control may give a picture, read
    /// back while the submit thread idles; `None` where it reads back none.
    #[cfg(test)]
    pub(super) fn max_qp(&self) -> Option<i64> {
        get::<CFNumber>(&self.session, cf::symbol(MAX_QP)?).and_then(|qp| qp.as_i64())
    }

    /// VideoToolbox refused the QP bound, which this encoder then runs
    /// without.
    #[cfg(test)]
    pub(super) fn qp_refused(&self) -> bool {
        self.qp_refused
    }

    /// The crops a padded session ran, and the formats they were for.
    #[cfg(test)]
    pub(super) fn crop_reads(&self) -> CropReads {
        let state = self.shared.state.lock();
        state
            .cropped
            .as_ref()
            .map_or(CropReads::default(), |cropped| cropped.reads)
    }

    /// Outputs VideoToolbox dropped, ever.
    #[cfg(test)]
    pub(super) fn dropped(&self) -> u64 {
        self.shared.state.lock().dropped
    }

    /// What a measurement reads back, taken through `read`.
    #[cfg(test)]
    pub(super) fn probe<T>(&self, read: impl FnOnce(&mut Probe) -> T) -> T {
        read(&mut self.shared.state.lock().probe)
    }

    /// The presentation time of the last picture handed over.
    #[cfg(test)]
    pub(super) fn last_pts(&self) -> u64 {
        self.pts_us
    }
}

impl Drop for Encoder {
    /// The submit thread finishes the call it is in, drops a picture still
    /// in the mailbox, invalidates the session and ends: no callback runs
    /// once this returns, and what was in flight is dropped. A thread still
    /// inside a call after `LATE_OUTPUT` is left to finish on its own; it
    /// holds the session and `Shared`, which outlive its callbacks.
    fn drop(&mut self) {
        let Some(submit) = self.submit.take() else {
            return;
        };
        let deadline = Instant::now() + LATE_OUTPUT;
        let mut state = self.shared.state.lock();
        state.stop = true;
        self.shared.signal.notify_all();
        while !state.exited {
            if self
                .shared
                .signal
                .wait_until(&mut state, deadline)
                .timed_out()
            {
                break;
            }
        }
        let exited = state.exited;
        drop(state);
        if exited {
            // It has only to return.
            let _ = submit.join();
        } else {
            tracing::warn!(
                target: "pb_mapper_desktop::session",
                event = "macos_encoder_left_running",
                waited_ms = LATE_OUTPUT.as_millis() as u64,
            );
        }
    }
}

#[cfg(test)]
mod tests;
