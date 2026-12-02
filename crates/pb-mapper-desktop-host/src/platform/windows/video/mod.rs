//! Desktop Duplication -> D3D11 video processor -> Media Foundation H.264 or
//! H.265.
//!
//! Raw desktop pixels stay on the GPU. Only complete encoded access units cross
//! into host memory. The GPU's own Media Foundation encoder, rather than
//! application code, implements the codec. Create, use and drop this object on
//! the capture worker's desktop thread.
//!
//! DXGI pushes: a capture thread of the encoder's own (`capture_thread.rs`)
//! holds the duplication and waits for the display's next present while the
//! caller's tick wants a picture, converts it at once, and wakes the caller,
//! which submits it. A new picture is dated by when the display presented it
//! (DXGI's `LastPresentTime`, a performance counter reading), which thread C
//! anchors its pacing on and its sample time follows.
//!
//! The video processor converts a new picture straight from the
//! duplication's surface into the sample it is submitted in, turned upright
//! for a rotated display, while DXGI holds the frame; where it refuses that
//! surface, the picture is copied out first, as before. The last submitted
//! sample is kept, so that a repeat on a still desktop (liveness, a
//! keyframe, a refinement) copies its NV12 picture instead of converting
//! again.
//!
//! Where the encoder earned it by a device run (`REFINE_ENCODERS`), a
//! picture its budget limited is refined once it stands still: a short
//! burst of repeats at the capture pace (`codec::refine`), each of which
//! leaves the caller's tick armed (`Submit::Refined`), before the liveness
//! repeat.
//!
//! The duplication takes FP16 first: a Windows HDR desktop arrives as
//! composed, and each picture is tone mapped to SDR at the display's SDR
//! white level before the video processor converts it (`tonemap.rs`). An
//! SDR desktop still arrives in BGRA8, and so does an HDR desktop whose
//! level Windows does not tell.
//!
//! The encoder's events wake its caller too: each output, and the input
//! request a `Submit::Waiting` waits for (`codec.rs`).

mod capture_thread;
mod codec;
mod converter;
mod drain;
mod gpu_time;
mod open;
mod probe;
mod submit;
mod tonemap;

pub use crate::codec::sps::SpsReorder;
pub use gpu_time::GpuSpan;
pub use probe::h265_available;
#[cfg(feature = "windows-helper")]
pub(crate) use probe::named_adapter;

use super::gpu_priority::GpuPriority;
use crate::{
    BackendError, DRAIN_POLL, Display, FailureKind, Presented, Result, VideoCodec, Waker,
    codec::{
        annexb::codec_name,
        codec_error,
        pipeline::{FIRST_SUBMIT_WAIT, OUTPUT_WAIT, late},
        present_waiter::{Arm, Idle, PresentWaiter},
        refine::Repeats,
    },
    error,
    qos::{ENCODER_BITRATE_MAX, ENCODER_BITRATE_MIN, scaled_size},
    scale::{Rotation, crop_only, downscales},
    scheduler::{Waiter, Wake},
};
use capture_thread::{ACQUIRE_WAIT, DxgiSource, Picture, Shared};
use codec::{Codec, EncoderSettings, attributes, media_type, sample_bytes};
use converter::{Converter, Sample};
use std::{
    collections::VecDeque,
    sync::{Arc, OnceLock},
    thread::ThreadId,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Graphics::{Direct3D11::*, Dxgi::Common::*},
        Media::MediaFoundation::*,
        System::{
            Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize},
            Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
            Variant::VARIANT,
        },
    },
    core::Interface,
};
use windows_capture::{
    dxgi_duplication_api::{DxgiDuplicationApi, DxgiDuplicationFormat},
    monitor::Monitor,
};

/// Thread C's encoder bound decides how deep the pipeline runs; this only
/// keeps a caller without it from queueing more.
const MAX_IN_FLIGHT: usize = crate::worker::ENCODER_DEPTH;
/// The NV12 samples the scaler writes into: allocated up front, and at most.
const SAMPLES: (u32, u32) = (4, 6);
const _: () = assert!(
    MAX_IN_FLIGHT + 2 <= SAMPLES.1 as usize,
    "a sample is taken only with room for one more unit in flight: those units, the last one a repeat copies once it is out, a picture held back or a repeat's copy (never both), and the capture thread's next"
);
/// How long after arming the capture thread (or after it began converting
/// a present it found) a due repeat, or a picture held back, waits for its
/// look's answer before it goes anyway.
const LOOK: Duration = Duration::from_millis(32);
const _: () = assert!(
    LOOK.as_millis() >= 2 * ACQUIRE_WAIT.as_millis(),
    "a look the thread began for an earlier arming ends first, then the new arming's"
);
/// The PCI vendor IDs whose video processor is asked for quality where it
/// scales the picture down (`VpUsage::Auto`): none until a device run shows
/// sharper text there for under 1 ms of processor time.
const QUALITY_DOWNSCALE_VENDORS: [u32; 0] = [];
/// The encoders that refine a still picture in a session (`codec::refine`):
/// a capture adapter's PCI vendor ID, and a fragment of its MFT's friendly
/// name, empty for any of that vendor's. None until a device run shows,
/// per encoder, that repeats of a still picture raise its PSNR and come
/// out under `REFINE_DONE_BYTES` once it converged: one that pads its
/// constant bitrate, or budgets by the sample times (thread C's rate-model
/// latch never reaches the encoder), stays off.
const REFINE_ENCODERS: [(u32, &str); 0] = [];
/// The largest capture, and the largest encoded size.
const MAX_SIZE: (u32, u32) = (7680, 4320);
/// The oldest present that still dates a picture.
const PRESENT_MAX_AGE: Duration = Duration::from_secs(1);
/// `Statistics::pickup`'s buckets: the upper bounds, in microseconds, of all
/// but the last, which holds the rest.
pub const PICKUP_BOUNDS_US: [u32; 7] = [100, 250, 500, 1_000, 2_000, 4_000, 8_000];
pub const PICKUP_BUCKETS: usize = PICKUP_BOUNDS_US.len() + 1;

/// An H.264 profile family to ask the encoder for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum H264Profile {
    /// Baseline: CAVLC, no 8x8 transform.
    Base,
    /// Constrained High, else High (CABAC and the 8x8 transform), where
    /// nothing rules it out; else Baseline.
    #[default]
    High,
}

/// How the hardware encoder is set up beyond its codec, size and rates.
/// A session takes the defaults; `video_bench` varies each, so that a
/// default changes only by measurement.
#[derive(Clone, Copy, Debug, Default)]
pub struct EncoderOptions {
    /// The H.264 profile family to ask for first.
    pub h264_profile: H264Profile,
    /// `CODECAPI_AVEncCommonQualityVsSpeed`, 0 (speed) to 100 (quality).
    pub quality_vs_speed: u32,
    /// Set `CODECAPI_AVScenarioInfo` to display remoting.
    pub display_remoting: bool,
    /// Raise the capture device's GPU thread priority and hold this
    /// process's GPU scheduling class at `HIGH` while the encoder lives
    /// (`gpu_priority.rs`).
    pub gpu_priority: bool,
    /// What the D3D11 video processor is asked to favour.
    pub vp_usage: VpUsage,
    /// Read the encoder's events at each drain rather than have its event
    /// watcher wake the caller (`video_bench --poll-events`, the baseline
    /// of that comparison), as an encoder without `IMFShutdown` has them.
    /// The capture thread wakes the caller either way.
    pub poll_events: bool,
    /// Duplicate the desktop in BGRA8 only, as every encoder did before:
    /// DXGI then converts a Windows HDR desktop itself, expected to leave
    /// the display's SDR white level out, rather than this encoder tone
    /// mapping it (`video_bench --sdr-duplication`, the baseline of that
    /// comparison). A session never does.
    pub sdr_duplication: bool,
    /// Whether a still picture is refined with a burst of repeats
    /// (`video_bench --refine`).
    pub refinement: Refinement,
}

/// Whether an encoder refines a picture its budget limited once it stands
/// still, with a short burst of repeats at the capture pace before the
/// liveness repeat (`codec::refine`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Refinement {
    /// A session's: where the encoder earned it by a device run, which
    /// none has yet.
    #[default]
    Auto,
    /// Always.
    On,
    /// Never: the liveness repeat only, as before.
    Off,
}

/// Whether an encoder named `encoder`, on an adapter of `vendor`, refines
/// still pictures: as `refinement` says, or for `Auto`, where
/// `REFINE_ENCODERS` lists it.
fn refines(refinement: Refinement, vendor: u32, encoder: &str) -> bool {
    match refinement {
        Refinement::Auto => REFINE_ENCODERS
            .iter()
            .any(|&(id, name)| id == vendor && encoder.contains(name)),
        Refinement::On => true,
        Refinement::Off => false,
    }
}

/// What the D3D11 video processor that scales and converts each picture is
/// asked to favour (`D3D11_VIDEO_USAGE`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VpUsage {
    /// A session's: quality where the picture is scaled down on a GPU whose
    /// vendor has earned it by a device run (none yet), else speed.
    #[default]
    Auto,
    /// `D3D11_VIDEO_USAGE_OPTIMAL_QUALITY`, at every size.
    Quality,
    /// `D3D11_VIDEO_USAGE_OPTIMAL_SPEED`, at every size.
    Speed,
}

/// Whether the video processor is asked for quality: as `usage` says, or
/// for `Auto`, where the picture is scaled down (`downscale`) on an adapter
/// of a `vendor` `QUALITY_DOWNSCALE_VENDORS` lists.
fn vp_quality(usage: VpUsage, vendor: u32, downscale: bool) -> bool {
    match usage {
        VpUsage::Auto => downscale && QUALITY_DOWNSCALE_VENDORS.contains(&vendor),
        VpUsage::Quality => true,
        VpUsage::Speed => false,
    }
}

/// The turn that stands a duplication's pictures upright, from its
/// `DXGI_OUTDUPL_DESC::Rotation`: the same angle, clockwise
/// (`ROTATE90` scans the desktop out turned so that the captured top row is
/// the desktop's right column), as Microsoft's Desktop Duplication sample
/// maps it. `UNSPECIFIED` is taken for none.
fn display_rotation(rotation: DXGI_MODE_ROTATION) -> Result<Rotation> {
    match rotation {
        DXGI_MODE_ROTATION_IDENTITY | DXGI_MODE_ROTATION_UNSPECIFIED => Ok(Rotation::Identity),
        DXGI_MODE_ROTATION_ROTATE90 => Ok(Rotation::Cw90),
        DXGI_MODE_ROTATION_ROTATE180 => Ok(Rotation::Cw180),
        DXGI_MODE_ROTATION_ROTATE270 => Ok(Rotation::Cw270),
        other => Err(error(format!("unknown display rotation {}", other.0))),
    }
}

/// The rotation's angle in degrees, for a log line.
fn degrees(rotation: Rotation) -> u32 {
    match rotation {
        Rotation::Identity => 0,
        Rotation::Cw90 => 90,
        Rotation::Cw180 => 180,
        Rotation::Cw270 => 270,
    }
}

/// What a hardware encoder took of its settings, read back as it opened:
/// what `desktop_video_encoder_opened` logs and `Statistics::opened` keeps.
/// `None` where the encoder reads nothing back.
#[derive(Clone, Debug, Default)]
pub struct EncoderOpened {
    /// The capture adapter's PCI vendor ID: 0x10de NVIDIA, 0x8086 Intel,
    /// 0x1002 AMD.
    pub vendor: u32,
    /// `CODECAPI_AVEncCommonRateControlMode`: 0 is CBR, which is asked for.
    pub rate_control: Option<u32>,
    /// `CODECAPI_AVEncCommonQualityVsSpeed`.
    pub quality_vs_speed: Option<u32>,
    /// `CODECAPI_AVScenarioInfo`: 1 is display remoting.
    pub scenario: Option<u32>,
    /// `CODECAPI_AVEncMPVDefaultBPictureCount`; `None` from an encoder that
    /// does not implement it.
    pub b_frames: Option<u32>,
    /// `CODECAPI_AVEncH264CABACEnable`, for H.264.
    pub cabac: Option<bool>,
    /// The output type's `MF_MT_MPEG2_PROFILE`: H.264's 257 (Constrained
    /// High), 100 (High) or 66 (Baseline); H.265's 1 (Main).
    pub profile: u32,
    /// The `profile_idc` of the encoder's H.264 SPS, once it wrote one.
    pub sps_profile: Option<u8>,
    /// What that SPS said about output reordering, and what is sent.
    pub sps_reorder: Option<SpsReorder>,
    /// That SPS NAL unit as the encoder wrote it, before any rewrite: the
    /// one to compare with what is sent. Empty before it wrote one.
    pub sps: Vec<u8>,
}

/// Bytes as lowercase hex, for a log line.
struct Hex<'a>(&'a [u8]);
impl std::fmt::Display for Hex<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

pub struct Encoded {
    pub codec: VideoCodec,
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub keyframe: bool,
    /// False only for a new desktop presentation; a still picture's repeats
    /// (liveness, refinement, a keyframe) do not count towards the
    /// advertised capture/display performance target.
    pub duplicate: bool,
    /// A refinement repeat's unit (`Submit::Refined`).
    pub refined: bool,
    /// The QP the encoder says it coded the unit at
    /// (`MFSampleExtension_VideoEncodeQP`), where it says, and only where
    /// it is read: a refinement repeat's unit, which its burst judges by
    /// it, or every unit after `read_qp`.
    pub qp: Option<u32>,
    /// Monotonic capture timestamp relative to this encoder's creation.
    pub pts_us: u64,
    /// Submit to output, in microseconds.
    pub encode_us: u32,
    /// The encoder's `Statistics::gop`.
    pub gop: u32,
}

impl From<Encoded> for crate::EncodedFrame {
    fn from(image: Encoded) -> Self {
        Self {
            format: crate::VideoFormat {
                codec: image.codec,
                width: image.width,
                height: image.height,
                keyframe: image.keyframe,
                pts_us: image.pts_us,
                duplicate: image.duplicate,
                encode_us: image.encode_us,
                gop: image.gop,
            },
            bytes: image.bytes,
        }
    }
}

/// What one [`Encoder::submit`] did with the caller's tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Submit {
    /// A sample went to the encoder.
    Submitted,
    /// No room: the encoder holds `MAX_IN_FLIGHT`, or has no free sample.
    /// Backpressure, which spends the tick; a requested keyframe stays
    /// requested.
    Full,
    /// Room, but the encoder has not asked for input yet: some MFTs ask
    /// only once they have output the unit before. Nothing was submitted
    /// (the capture thread converts the next present meanwhile), the
    /// caller's tick stays armed, and it asks again at its poll or as the
    /// encoder's request wakes it (`Encoder::idle_until`); a requested
    /// keyframe stays requested.
    Waiting,
    /// Room, and nothing worth sending yet: no new picture, and no repeat
    /// due (a keyframe, a refinement repeat, or the liveness repeat
    /// `LIVENESS_INTERVAL` after the last submit) or one held back until
    /// the capture thread has said that nothing newer waits. The caller's
    /// tick stays armed: the capture thread wakes it for the next picture
    /// or that answer, or it asks again at `Encoder::idle_until`.
    Unchanged,
    /// A refinement repeat of a still picture went to the encoder
    /// (`codec::refine`): a sample, which leaves the caller's tick armed,
    /// and the capture thread with it, so that a present that comes after
    /// it goes at once rather than a tick later. The next one is due at
    /// least a period of the pace later (`Encoder::idle_until`).
    Refined,
}
impl Submit {
    /// Whether the caller's tick is spent: by a sample and by backpressure,
    /// while a tick that waits for the encoder's input request or for the
    /// next present stays armed, and so does one a refinement repeat took.
    pub fn spends_tick(self) -> bool {
        match self {
            Self::Submitted | Self::Full => true,
            Self::Waiting | Self::Unchanged | Self::Refined => false,
        }
    }

    /// Whether a sample went to the encoder.
    pub fn submitted(self) -> bool {
        match self {
            Self::Submitted | Self::Refined => true,
            Self::Full | Self::Waiting | Self::Unchanged => false,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Statistics {
    pub unique_captures: u64,
    pub submitted: u64,
    pub encoded: u64,
    pub unique_encoded: u64,
    pub bytes: u64,
    pub max_in_flight: usize,
    /// Submits that sent the last picture again (a liveness repeat, a
    /// refinement repeat, or a keyframe on a still desktop), copied from
    /// its sample rather than converted.
    pub repeats: u64,
    /// Whether this encoder refines a still picture (`Refinement`).
    pub refine: bool,
    /// The refinement repeats among `repeats` (`Submit::Refined`).
    pub refined: u64,
    /// Whether new pictures are converted straight from the duplication's
    /// surface; false once its video processor refused that surface, after
    /// which each is copied out of it first, and for a desktop that arrives
    /// in FP16 (`tone_mapped`).
    pub direct_capture: bool,
    /// Whether the desktop arrives in FP16 (Windows HDR on), and each new
    /// picture is tone mapped to SDR, into a texture of its own, before the
    /// video processor converts it.
    pub tone_mapped: bool,
    /// The display's SDR white level, in nits, read as the encoder was
    /// built for a desktop the duplication hands out in FP16, where
    /// Windows tells it. Where it tells none, the duplication takes BGRA8
    /// only, and DXGI converts that desktop itself.
    pub sdr_white_nits: Option<f32>,
    /// Whether the video processor was asked for quality
    /// (`D3D11_VIDEO_USAGE_OPTIMAL_QUALITY`) rather than speed.
    pub vp_quality: bool,
    pub encode_time_us: u64,
    /// The GOP size the encoder reads back: a `GOP_CANDIDATES` entry, or what
    /// it clamped them to. 0 when it reports none.
    pub gop: u32,
    /// The presents no submitted picture showed: for each dated new picture
    /// submitted, those it covers beyond one (`Presented::presents - 1`),
    /// which DXGI accumulated into its acquire: the capture thread acquires
    /// only while the caller's tick wants a picture. Thread C's
    /// `coalesced_per_s` counts the same.
    pub coalesced_presents: u64,
    /// This encoder's first acquire, once there was one.
    pub first_acquire: Option<FirstAcquire>,
    /// The capture thread's `AcquireNextFrame` calls, whatever each
    /// returned: a new picture, a frame that only moved the pointer, or
    /// none within its wait (16 ms) while armed.
    pub acquires: u64,
    /// Submits that found room but no input request (`Submit::Waiting`).
    pub waiting: u64,
    /// Whether the encoder's events wake the caller (its event watcher
    /// runs); else they are polled at each drain.
    pub events_pushed: bool,
    /// From each output the event watcher saw announced
    /// (`METransformHaveOutput`) to the start of the drain's call that
    /// collected it (`ProcessOutput` and the sample it fills), so without
    /// the collection itself: how many fell in each bucket of
    /// `PICKUP_BOUNDS_US`, the last holding the rest. Nothing while the
    /// events are polled.
    pub pickup: [u64; PICKUP_BUCKETS],
    /// What the encoder read back as it opened; the SPS's fields from the
    /// first SPS it wrote, when its media type carried none.
    pub opened: EncoderOpened,
}

/// The bucket of `Statistics::pickup` a wait of `wait` falls in.
fn pickup_bucket(wait: Duration) -> usize {
    let us = wait.as_micros();
    PICKUP_BOUNDS_US
        .iter()
        .position(|&bound| us <= u128::from(bound))
        .unwrap_or(PICKUP_BOUNDS_US.len())
}

/// A wake for a caller that drives an [`Encoder`] itself, as `video_bench`
/// does: built with its `waker`, the encoder's capture thread and event
/// watcher wake `wait`.
pub struct EncoderWake {
    waker: Waker,
    waiter: Waiter,
}
impl EncoderWake {
    pub fn new() -> Result<Self> {
        let wake = Wake::new();
        let waiter = Waiter::new(&wake)?;
        Ok(Self {
            waker: Waker(wake),
            waiter,
        })
    }
    pub fn waker(&self) -> &Waker {
        &self.waker
    }
    /// Wait until `deadline` or a wake; true when a wake, sent before or
    /// during the wait, ended it.
    pub fn wait(&self, deadline: Instant) -> Result<bool> {
        self.waiter.wait(deadline)
    }
}

/// What a duplication's first frame reported: whether a still desktop's
/// first frame carries a present, which only a device shows.
#[derive(Clone, Copy, Debug)]
pub struct FirstAcquire {
    /// `LastPresentTime`: 0 when only the pointer changed.
    pub last_present_time: i64,
    /// `AccumulatedFrames`: the desktop updates folded into it.
    pub accumulated_frames: u32,
    /// Whether a desktop image came with it.
    pub resource: bool,
}

struct Runtime {
    thread: ThreadId,
}
impl Runtime {
    /// Every Media Foundation call follows this one. The DLL is delay-loaded,
    /// so without it `MFStartup` would raise rather than fail.
    fn new() -> Result<Self> {
        if !super::mf::media_foundation() {
            return Err(error("Windows Media Foundation is not installed"));
        }
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED)
                .ok()
                .map_err(error)?;
        }
        if let Err(e) = unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) } {
            unsafe {
                CoUninitialize();
            }
            return Err(error(e));
        }
        Ok(Self {
            thread: std::thread::current().id(),
        })
    }
}
impl Drop for Runtime {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
            // The public calls reject moves to another thread. Never balance a
            // COM initialization on an unrelated thread during an erroneous drop.
            if self.thread == std::thread::current().id() {
                CoUninitialize();
            }
        }
    }
}

/// Bounded hardware encoder. The caller paces: `submit` sends at most one
/// capture per call, and `drain` collects finished output. `None` means no
/// access unit is ready yet; callers must continue servicing input/stop while
/// waiting, rather than busy-spinning.
pub struct Encoder {
    /// The capture thread, which holds the duplication and the video
    /// processor: stopped and joined first, before the encoder, the samples
    /// and Media Foundation go.
    capture: PresentWaiter<DxgiSource>,
    /// What this thread shares with the capture thread.
    shared: Arc<Shared>,
    codec: Codec,
    /// The capture device, and its immediate context, on which both threads
    /// queue work.
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    /// The last submitted sample, a new picture or a repeat: what a repeat
    /// copies, and `source_nv12` reads back. One of the pool, released
    /// before the sample allocator.
    last: Option<Sample>,
    /// `video_bench --dump-source`'s read-back of `last`.
    source: Option<Source>,
    allocator: IMFVideoSampleAllocatorEx,
    _manager: IMFDXGIDeviceManager,
    /// The last submit found no free sample, and took nothing.
    starved: bool,
    /// The last submit sent `last` again rather than a new picture.
    repeated: bool,
    /// The last submit's new, dated picture.
    presented: Option<Presented>,
    /// The last sample time, in microseconds since `created`.
    last_pts_us: Option<u64>,
    pending: VecDeque<InFlight>,
    /// When the last picture goes again on its own: refinement bursts
    /// where the encoder earned them, and liveness.
    repeats: Repeats,
    /// Read every output's QP (`Encoded::qp`), as `read_qp` asked; a
    /// refinement repeat's is read anyway.
    read_qp: bool,
    /// When the last output was collected, discarded or not.
    last_output: Option<Instant>,
    width: u32,
    height: u32,
    fps: u32,
    bitrate: u32,
    created: Instant,
    last_submit: Option<Instant>,
    /// When the last submit found no input request (`Submit::Waiting`);
    /// `None` after any other outcome.
    waiting: Option<Instant>,
    force_keyframe: bool,
    wait_independent_output: bool,
    stats: Statistics,
    /// The raised GPU priority (`EncoderOptions::gpu_priority`), given back
    /// as the encoder goes.
    _gpu_priority: Option<GpuPriority>,
    runtime: Runtime,
}

/// `Encoder::source_nv12`'s: whether the last submitted sample is still to
/// be read back, and the texture it is read back through.
#[derive(Default)]
struct Source {
    unread: bool,
    staging: Option<ID3D11Texture2D>,
}

/// A sample the encoder holds: its sample time, when it was submitted, and
/// whether it sent the last picture again, and as a refinement.
struct InFlight {
    pts_us: u64,
    at: Instant,
    duplicate: bool,
    refined: bool,
}

/// A new picture converted into a sample: when the display presented it,
/// where DXGI dates it, and the presents it covers.
struct Fresh {
    at: Option<Instant>,
    presents: u32,
}

/// What a submit with room takes from the capture thread.
enum Taken {
    /// A new picture it published.
    Picture(Picture),
    /// The last picture again, copied into this sample: a refinement repeat
    /// when `refine`, which leaves the thread armed.
    Repeat { sample: Sample, refine: bool },
    /// Nothing yet: it is armed, and may hold back a picture that waited
    /// while it looks past it.
    Unchanged,
    /// No free sample, for a repeat or for the capture thread's next
    /// picture.
    Full,
}

impl Encoder {
    pub fn name(&self) -> &str {
        &self.codec.name
    }
    pub fn codec(&self) -> VideoCodec {
        self.codec.kind
    }
    pub fn statistics(&self) -> Statistics {
        Statistics {
            direct_capture: self.shared.direct(),
            tone_mapped: self.shared.tone_mapped(),
            first_acquire: self.shared.first_acquire(),
            acquires: self.shared.acquires(),
            ..self.stats.clone()
        }
    }
    /// When the display presented the new picture the last `submit`
    /// submitted, and the presents it covers; `None` after a submit that
    /// sent a repeat, an undated picture or nothing.
    pub fn presented(&self) -> Option<Presented> {
        self.presented
    }
    /// When the display presented the new picture the capture thread
    /// published, or the one held back while it looks past it, and the
    /// presents it covers: the picture the next `submit` sends, unless a
    /// newer one replaces it. `None` when there is none, or DXGI did not
    /// date it.
    pub fn published(&self) -> Option<Presented> {
        self.capture
            .peek(|picture| {
                let fresh = &picture.fresh;
                fresh.at.map(|at| Presented::new(at, fresh.presents))
            })
            .flatten()
    }
    /// Whether the last `submit` sent the last picture again (a liveness
    /// repeat, a refinement repeat, or a keyframe on a still desktop),
    /// copied rather than converted.
    pub fn repeated(&self) -> bool {
        self.repeated
    }
    /// How soon the caller drains again if nothing wakes it first:
    /// `DRAIN_POLL` while the events are polled, and while an output they
    /// announced is still uncollected (a drain collects at most one, and
    /// returns none after the encoder changed its output type or for an
    /// output it discards), which no further event will wake the caller
    /// for. `None` otherwise: each output wakes it.
    pub fn drain_poll(&self) -> Option<Duration> {
        (!self.codec.pushes() || self.codec.outputs() > 0).then_some(DRAIN_POLL)
    }
    /// When the caller asks again if nothing wakes it first; `None`: at
    /// its next tick. After a submit that found no input request, `DRAIN_POLL`
    /// after it until the encoder asks (whose request wakes the caller
    /// where its events are pushed), and that submit's own time once it
    /// has, so that a request that came before the caller chose its next
    /// poll is answered at once all the same. Otherwise at the tick while a
    /// picture waits to be taken or the capture thread is not armed, which
    /// the tick arms; and while it is armed, as the capture thread wakes
    /// the caller, at the latest when a repeat is due (a refinement
    /// repeat, the liveness repeat, or `keyframe_due`), or `LOOK` after its
    /// arming while a due repeat, or a picture held back, waits for its
    /// look's answer (`present_waiter::Idle::until`). The caller never
    /// polls DXGI.
    pub fn idle_until(&self, keyframe_due: Option<Instant>) -> Option<Instant> {
        self.idle().until(Instant::now(), keyframe_due)
    }

    /// What decides when the caller needs the encoder again.
    fn idle(&self) -> Idle {
        Idle {
            waiting: self
                .waiting
                .map(|asked| (asked, self.codec.pushes() && self.codec.input_requested())),
            status: self.capture.status(),
            created: self.created,
            last_submit: self.last_submit,
            keyframe: self.force_keyframe,
            look: LOOK,
            repeats: self.repeats,
        }
    }

    /// Every viewer paused: the capture thread stops waiting for presents,
    /// which DXGI folds together until the caller arms it again. A picture
    /// it publishes as it stops waits for the resume, which looks past it
    /// first, as past any picture that waited.
    pub fn paused(&self, paused: bool) {
        if paused {
            self.capture.disarm();
        }
    }

    /// Have `source_nv12` read back the sample each `submit` gives the
    /// encoder (`video_bench --dump-source`), which the encoder keeps
    /// anyway for a repeat. A session never does.
    pub fn keep_source(&mut self) {
        self.source.get_or_insert_with(Source::default);
    }

    /// Read the QP the encoder says it coded each unit at into
    /// `Encoded::qp` (`video_bench`). A session reads it only from a
    /// refinement repeat's unit, by which its burst is judged, and so never
    /// on an encoder that does not refine.
    pub fn read_qp(&mut self) {
        self.read_qp = true;
    }

    /// Time the GPU work of each submitted picture with D3D11 timestamp
    /// queries, which `gpu_times` reads back (`video_bench --gpu-time`).
    /// A session never does.
    pub fn time_gpu(&mut self) {
        self.shared.time_gpu();
    }

    /// Move the spans of GPU work `time_gpu` timed, once the GPU has
    /// finished them, into `out`; never waits.
    pub fn gpu_times(&mut self, out: &mut Vec<GpuSpan>) {
        self.shared.gpu_times(&self.context, out);
    }

    /// Copy each new picture out of the duplication before converting it,
    /// as a video processor that refuses the duplication's surface has it,
    /// and as every picture was before (`video_bench --copy-capture`, the
    /// comparison's baseline). A session never does.
    pub fn copy_captures(&mut self) {
        self.shared.copy_captures();
    }

    /// Read the NV12 picture the last `submit` gave the encoder back from
    /// the GPU into `out`: `height` rows of `width` luma bytes, then
    /// `height / 2` rows of `width` interleaved chroma bytes. Once per
    /// submitted sample: false without `keep_source`, or when no sample was
    /// submitted since the last read. It waits for the GPU to finish the
    /// picture.
    pub fn source_nv12(&mut self, out: &mut Vec<u8>) -> Result<bool> {
        self.check_thread()?;
        let (width, height) = (self.width as usize, self.height as usize);
        let Some(source) = self.source.as_mut() else {
            return Ok(false);
        };
        let Some(last) = self.last.as_ref().filter(|_| source.unread) else {
            return Ok(false);
        };
        source.unread = false;
        let (texture, subresource) = (&last.texture, last.subresource);
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc) };
        // The pool's textures may be taller than the picture: the staging
        // copy takes a whole slice of one, and its chroma starts below all
        // of its rows.
        if source.staging.is_none() {
            let staging = D3D11_TEXTURE2D_DESC {
                MipLevels: 1,
                ArraySize: 1,
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
                ..desc
            };
            let mut created = None;
            unsafe {
                self.device
                    .CreateTexture2D(&staging, None, Some(&mut created))
                    .map_err(error)?;
            }
            source.staging = created;
        }
        let staging = source
            .staging
            .as_ref()
            .ok_or_else(|| error("missing staging texture"))?;
        let context = &self.context;
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            context.CopySubresourceRegion(staging, 0, 0, 0, 0, texture, subresource, None);
            context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(error)?;
        }
        let pitch = mapped.RowPitch as usize;
        let rows = desc.Height as usize;
        // SAFETY: a mapped NV12 staging texture holds `rows` luma rows, then
        // `rows / 2` chroma rows, each `pitch` bytes apart, until `Unmap`.
        let data =
            unsafe { std::slice::from_raw_parts(mapped.pData.cast::<u8>(), pitch * rows * 3 / 2) };
        out.clear();
        let (luma, chroma) = data.split_at(pitch * rows);
        let copied = luma
            .chunks(pitch)
            .take(height)
            .chain(chroma.chunks(pitch).take(height / 2))
            .try_for_each(|row| {
                out.extend_from_slice(row.get(..width)?);
                Some(())
            });
        unsafe { context.Unmap(staging, 0) };
        copied.ok_or_else(|| error("NV12 picture larger than its texture"))?;
        Ok(true)
    }

    /// Apply a QoS rate. Only the mean bitrate reaches the encoder, and only
    /// when it changed. The pace is the caller's own: the media type, nominal
    /// frame rate and GOP never change, so a rate change never rebuilds. The
    /// pace spaces refinement repeats, and the bitrate sizes the budget a
    /// picture's unit is measured against.
    pub fn set_rate(&mut self, rate: crate::VideoRate) -> Result<()> {
        self.check_thread()?;
        if !(ENCODER_BITRATE_MIN..=ENCODER_BITRATE_MAX).contains(&rate.bitrate) {
            return Err(error("video bitrate outside supported bounds"));
        }
        self.repeats.rate(rate.bitrate, self.fps, rate.pace_fps);
        if self.bitrate == rate.bitrate {
            return Ok(());
        }
        self.codec
            .property(
                &CODECAPI_AVEncCommonMeanBitRate,
                &VARIANT::from(rate.bitrate),
            )
            .map_err(|failure| self.codec_failed(failure))?;
        self.bitrate = rate.bitrate;
        Ok(())
    }

    fn check_thread(&self) -> Result<()> {
        if self.runtime.thread != std::thread::current().id() {
            return Err(error("video encoder must remain on its capture thread"));
        }
        Ok(())
    }
}

/// When the display presented at performance counter reading `ticks`
/// (`LastPresentTime`), as an `Instant`, by its age against the counter
/// now. std's `Instant` reads the same counter on Windows, so this is exact
/// but for the moment between the two reads.
fn present_instant(ticks: i64) -> Option<Instant> {
    static FREQUENCY: OnceLock<Option<i64>> = OnceLock::new();
    let frequency = (*FREQUENCY.get_or_init(|| {
        let mut frequency: i64 = 0;
        // SAFETY: an out parameter the call fills.
        unsafe { QueryPerformanceFrequency(&mut frequency) }.ok()?;
        (frequency > 0).then_some(frequency)
    }))?;
    let mut now: i64 = 0;
    // SAFETY: as above.
    unsafe { QueryPerformanceCounter(&mut now) }.ok()?;
    counter_instant(ticks, now, frequency, Instant::now())
}

/// The instant of counter reading `ticks`, given that the counter, at
/// `frequency` a second, read `now` at `at`: a reading a moment ahead of
/// `now` (the order of the reads) is `at`, and one over `PRESENT_MAX_AGE`
/// old is none.
fn counter_instant(ticks: i64, now: i64, frequency: i64, at: Instant) -> Option<Instant> {
    let age = (i128::from(now) - i128::from(ticks)).max(0);
    let nanos = age * 1_000_000_000 / i128::from(frequency.max(1));
    let age = Duration::from_nanos(u64::try_from(nanos).ok()?);
    if age > PRESENT_MAX_AGE {
        return None;
    }
    at.checked_sub(age)
}

#[cfg(test)]
mod tests;
