//! Delay-based QoS for one host session. Transport receipts drive the rate
//! (`receipt_rate`, after airhand's `flow.rs`): a standing queue cuts bits
//! per frame within a round trip and keeps the frame rate, which falls only
//! once bits per frame reach the preset's floor, and then to what the
//! delivery rate carries at what a frame costs there: the floor, or what the
//! host measured the encoder spending on its frames, which is less for a
//! light picture and more at an encoder's content floor; the QoS tick raises
//! them again while the receipts show no queue. A probe written in stream
//! order and echoed by the viewer's network task measures downstream
//! queueing, after RustDesk's `video_qos.rs`: fps follows each sample,
//! yielding to the receipts below `SEVERE_DELAY` while they own the queue,
//! and bits per frame follow each 3 s window in which no receipt came (a
//! JPEG session, a still picture). Resolution never adapts, and no fps,
//! bitrate or preset change rebuilds the encoder: the encoder runs at the
//! session's nominal fps, and capture skips ticks to the pace published here.
//! An encoder found to budget per second over the last 2 s of ticks latches
//! the session to the timestamp rate model. A session starts at its preset's
//! bits per frame, or lower where the last session its transport ended, of
//! the same preset and within `START_MEMORY`, had ended lower (`ClosingRate`);
//! it then climbs back to that start on a clear link until a queue cuts it.
//!
//! This reverses decision D5 and CONTRACT-perf R13 of the overhaul plan, in
//! which the probe owned fps and bitrate and receipts only clamped the byte
//! window (`docs/remote-desktop-overhaul/plan/DECISIONS.md`).
//!
//! Unlike RustDesk, one stalled probe moves nothing: Wi-Fi holds a packet for
//! hundreds of milliseconds now and then without any queue behind it. The
//! delay is the median of the last three samples, a cut needs the receipts to
//! show a standing queue too unless two probes in a row saw one, and a cut
//! the receipts alone confirm at most halves fps.
//!
//! A viewer that stamps its echoes and receipts with arrival times
//! (`arrival_time`) turns the delay one-way: each probe's queue toward the
//! viewer (`oneway`) takes the place of its round trip above the baseline,
//! and the receipts' witness is their own queue toward it. A queue on the
//! viewer's uplink then moves nothing, while one toward it cuts as before.
//! The round trip still sets the baseline the credit window is sized from
//! and the short path.
//!
//! A rebase (two receipt cuts that left the queue where it was: a longer
//! route) moves the probes' baseline up by as much, at most `CUT_DELAY`,
//! until their own 60 s minimum catches up, so both controllers read one
//! baseline.

mod receipt_rate;
#[cfg(test)]
mod sim;

use self::receipt_rate::{Inputs, Lift, ReceiptRate, ReceiptRateView, Verdict};
pub mod credit;
pub mod oneway;
pub mod outgoing;

use crate::{
    credit::{ACK_QUEUE_LIMIT, CreditView, Receipt},
    outgoing::ProducedSnapshot,
};
use pb_mapper_desktop_proto::{
    QualityPreset, VideoCodec, VideoLimits,
    protocol::{self, Adaptation, IO_TIMEOUT, RateModel},
    video,
};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

pub const PROBE_INTERVAL: Duration = Duration::from_secs(1);
/// The probe interval on a short path, where recovery may be quick.
pub const FAST_PROBE_INTERVAL: Duration = Duration::from_millis(250);
/// A base RTT below this is a short path.
pub const FAST_PATH_RTT: Duration = Duration::from_millis(100);
/// A delay from which fps falls ...
const CUT_DELAY: u32 = 150;
/// ... and from which it falls even while the receipts own the queue.
const SEVERE_DELAY: u32 = 600;
/// The most a rebase adds to the probes' baseline.
const REBASE_MAX: Duration = Duration::from_millis(CUT_DELAY as u64);
/// A rebase smaller than this moves nothing.
const REBASE_MIN: Duration = Duration::from_millis(10);
/// A change the controller made is reported this long before a probe that
/// changes nothing may report `Steady` over it.
const ADAPTATION_HOLD: Duration = Duration::from_secs(1);
/// A probe or receipt owed this long marks the viewer unresponsive.
pub const UNRESPONSIVE_AFTER: Duration = Duration::from_secs(2);
/// The output pace while the viewer is unresponsive.
pub const UNRESPONSIVE_FPS: u32 = 2;
pub const DELAY_FLOOR: Duration = Duration::from_millis(10);
/// Untainted samples whose median is the delay.
pub const DELAY_HISTORY: usize = 3;
/// How long a sample counts toward the RTT baseline, its minimum.
pub const RTT_WINDOW: Duration = Duration::from_secs(60);
pub const QOS_TICK: Duration = Duration::from_millis(250);
/// The bits-per-frame window.
pub const RATIO_INTERVAL: Duration = Duration::from_secs(3);
/// Unique frames a window needs before bits per frame may rise, and the
/// latch's span before it may latch.
pub const DYNAMIC_UNIQUE_FRAMES: u64 = 6;
/// The span the rate-model latch reads: the last ticks covering it.
pub const LATCH_SPAN: Duration = Duration::from_secs(2);
const LATCH_TICKS: usize = (LATCH_SPAN.as_nanos() / QOS_TICK.as_nanos()) as usize;
/// Non-IDR bits above this multiple of the bits expected for them are an
/// overshoot ...
pub const LATCH_OVERSHOOT: f64 = 1.3;
/// ... and, at a reduced pace, above this share of `nominal / mean pace` too,
/// up to `LATCH_FLOOR_MAX`: an encoder that budgets per second overshoots by
/// that ratio when its pictures fill the budget, while one that budgets per
/// frame overshoots only at its content floor, where the moving picture alone
/// sets the size of each frame.
pub const LATCH_PACE_SHARE: f64 = 0.6;
/// The most the pace term asks for: at a reduced pace, a session whose encoder
/// sends more than this multiple of the bits expected for its frames latches
/// whatever the pace, so a per-second encoder whose pictures fill only part of
/// its budget is still found.
pub const LATCH_FLOOR_MAX: f64 = 2.0;
/// The highest measured content floor of a per-frame encoder, as a multiple
/// of its budget: NVIDIA's H.264 MFT at pace 5 of a nominal 120 and 4 Mbit/s
/// (`docs/remote-desktop.md`, "Encoder rate model per GPU").
pub const MEASURED_CONTENT_FLOOR: f64 = 1.79;
/// The latch looks only at ticks paced at most this share of nominal.
pub const LATCH_PACE_RATIO: f64 = 0.75;
/// What the encoder spends per frame is read from the newest this many
/// ticks at the budget in force, each with at least `SPENDING_FRAMES`
/// non-IDR frames ...
const SPENDING_TICKS: usize = 2;
const SPENDING_FRAMES: u64 = 2;
/// ... and it outspends its budget above this multiple of it in each, unless
/// its excess fell to this share of the tick before's or less: a VBV that
/// still follows a cut.
const OUTSPEND: f64 = 1.25;
const CONVERGING: f64 = 0.8;
/// The startup pace cap after `Accepted` and after `Resume`.
pub const STARTUP_HOLD: Duration = Duration::from_secs(1);
pub const JPEG_MAX_FPS: u32 = 8;
/// The encoder bitrate's bounds, which the encoder and the helper check too.
pub const ENCODER_BITRATE_MIN: u32 = 256_000;
pub const ENCODER_BITRATE_MAX: u32 = 80_000_000;
/// Preset bits per frame are given at 1080p. Another encoded size scales them
/// by its pixels relative to 1080p to this power, within these bounds: a
/// picture's bits grow slower than its pixels.
const FULL_HD_PIXELS: f64 = 1920.0 * 1080.0;
const PIXEL_SCALE_EXPONENT: f64 = 0.75;
const PIXEL_SCALE_MIN: f64 = 0.4;
const PIXEL_SCALE_MAX: f64 = 3.0;
/// The most one window may raise the expected bitrate, in bit/s.
const BPF_RAISE_MAX_BPS: f64 = 150_000.0;
/// How long after a session its transport ended the bits per frame it ended
/// at may start another (`ClosingRate`).
pub const START_MEMORY: Duration = Duration::from_secs(120);
/// A start such a record lowered climbs back to the preset's (`restoring`)
/// only once the pace has run this long past the startup cap: a link that
/// carries half the pace says nothing of the full one, and one that cannot
/// carry the full pace has queued by then, so its first cut ends the climb
/// before it begins.
const RESTORE_HOLD: Duration = Duration::from_millis(500);

const _: () = assert!(
    ENCODER_BITRATE_MIN <= ENCODER_BITRATE_MAX,
    "targets clamps the encoder bitrate between them"
);
const _: () = assert!(
    PIXEL_SCALE_MIN <= PIXEL_SCALE_MAX,
    "pixel_scale clamps between them"
);
const _: () = assert!(
    FAST_PROBE_INTERVAL.as_nanos() < PROBE_INTERVAL.as_nanos(),
    "a short path is probed more often"
);
const _: () = assert!(DELAY_HISTORY >= 1, "the delay is the median of the history");
const _: () = assert!(
    SEVERE_DELAY > CUT_DELAY,
    "the receipts own a band of delays above the cut"
);
const _: () = assert!(
    REBASE_MIN.as_nanos() < REBASE_MAX.as_nanos(),
    "a rebase between them offsets the probes' baseline"
);
const _: () = assert!(
    LATCH_TICKS >= 1 && LATCH_TICKS as u128 * QOS_TICK.as_nanos() == LATCH_SPAN.as_nanos(),
    "the latch's span is whole ticks"
);
const _: () = assert!(
    SPENDING_TICKS == 2 && SPENDING_TICKS <= LATCH_TICKS && SPENDING_FRAMES >= 1,
    "spending compares the newest tick with the one before, both in the span"
);
const _: () = assert!(
    OUTSPEND > 1.0 && CONVERGING < 1.0,
    "an encoder outspends above its budget, and a falling excess converges"
);
const _: () = assert!(
    LATCH_PACE_SHARE < 1.0,
    "a per-second budget, which overshoots by nominal / pace, must pass the latch"
);
const _: () = assert!(
    LATCH_OVERSHOOT <= LATCH_FLOOR_MAX,
    "the pace term only ever raises the latch's threshold"
);
const _: () = assert!(
    MEASURED_CONTENT_FLOOR < LATCH_FLOOR_MAX,
    "a per-frame encoder at its measured content floor must not latch"
);

/// A preset's fps and bits per frame (at 1080p).
struct Preset {
    min_fps: u32,
    normal_fps: u32,
    ceiling_fps: u32,
    bpf_start: f64,
    bpf_max: f64,
    bpf_floor: f64,
    /// Where a receipt cut stops lowering bits per frame and lowers the pace
    /// instead, down to `min_fps`; only below that do bits per frame fall to
    /// `bpf_floor`. Quality keeps half its start, for sharpness.
    cut_floor: f64,
}
const QUALITY: Preset = Preset {
    min_fps: 8,
    normal_fps: 24,
    ceiling_fps: 30,
    bpf_start: 200_000.0,
    bpf_max: 400_000.0,
    bpf_floor: 50_000.0,
    cut_floor: 100_000.0,
};
const BALANCED: Preset = Preset {
    min_fps: 10,
    normal_fps: 45,
    ceiling_fps: 60,
    bpf_start: 66_667.0,
    bpf_max: 133_333.0,
    bpf_floor: 16_667.0,
    cut_floor: 16_667.0,
};
const SMOOTH: Preset = Preset {
    min_fps: 12,
    normal_fps: 50,
    ceiling_fps: 120,
    bpf_start: 50_000.0,
    bpf_max: 100_000.0,
    bpf_floor: 12_500.0,
    cut_floor: 12_500.0,
};
/// A preset's fps and bits per frame are each in order, floor to max, and a
/// receipt cut turns to the pace between its floor and its start.
const fn ordered(p: &Preset) -> bool {
    p.min_fps <= p.normal_fps
        && p.normal_fps <= p.ceiling_fps
        && p.bpf_floor <= p.bpf_start
        && p.bpf_start <= p.bpf_max
        && p.bpf_floor <= p.cut_floor
        && p.cut_floor <= p.bpf_start
}
const _: () = assert!(
    ordered(&QUALITY) && ordered(&BALANCED) && ordered(&SMOOTH),
    "clamp_bpf clamps between a preset's floor and max"
);
fn preset(quality: QualityPreset) -> &'static Preset {
    match quality {
        QualityPreset::Quality => &QUALITY,
        QualityPreset::Balanced => &BALANCED,
        QualityPreset::Smooth => &SMOOTH,
    }
}

/// A preset's fps ceiling, before the viewer's `limits.max_fps`, which
/// replaces it when the viewer lists `fps_override`. The viewer's fps cap is
/// bounded by it too.
pub fn ceiling_fps(quality: QualityPreset) -> u32 {
    preset(quality).ceiling_fps
}

/// Bits per frame at `width` × `height` relative to 1080p.
fn pixel_scale(width: u32, height: u32) -> f64 {
    (f64::from(width) * f64::from(height) / FULL_HD_PIXELS)
        .powf(PIXEL_SCALE_EXPONENT)
        .clamp(PIXEL_SCALE_MIN, PIXEL_SCALE_MAX)
}

/// The size the hardware encoder makes of a `width` × `height` display for a
/// viewer's bounds: fitted inside them, keeping its aspect ratio, never
/// upscaled, and even, as NV12 needs. A session's bits per frame start from it.
pub fn scaled_size(width: u32, height: u32, max_width: u32, max_height: u32) -> (u32, u32) {
    // Integer arithmetic avoids rounding beyond the renderer's bounds; at most
    // one source edge pixel is lost to rounding. A degenerate display a
    // backend reports must not divide by zero.
    let (width, height) = (width.max(1), height.max(1));
    let target_width = width.min(max_width);
    let target_height = height.min(max_height);
    let (width, height) = if u64::from(target_width) * u64::from(height)
        <= u64::from(target_height) * u64::from(width)
    {
        (
            target_width,
            (u64::from(height) * u64::from(target_width) / u64::from(width)) as u32,
        )
    } else {
        (
            (u64::from(width) * u64::from(target_height) / u64::from(height)) as u32,
            target_height,
        )
    };
    ((width & !1).max(2), (height & !1).max(2))
}

/// Where an H.264 or H.265 session that its transport ended left its rate:
/// its bits per frame relative to 1080p, under its preset, and when it ended.
/// A session of the same preset and such a codec accepted within
/// `START_MEMORY` of that starts no higher (`Qos::new`): a viewer
/// reconnecting over the link that just ended its session meets it at the
/// rate the link last carried.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClosingRate {
    pub preset: QualityPreset,
    /// Bits per frame at 1080p: the encoded size's divided by its pixel
    /// scale, so a session of another size starts from its own share.
    pub bpf: f64,
    pub ended: Instant,
    /// The wall clock at the end, in Unix milliseconds: a Mac's `Instant`
    /// stands still while it sleeps, so a sleep within `START_MEMORY` of the
    /// end would otherwise keep the record for as long as it lasted.
    pub ended_unix_ms: u64,
}
impl ClosingRate {
    /// The bits per frame at 1080p this record starts a session of `preset`
    /// accepted at `now`, `unix_ms` on the wall clock, from, if it applies:
    /// the same preset, within `START_MEMORY` of the end on both clocks.
    fn start(&self, preset: QualityPreset, now: Instant, unix_ms: u64) -> Option<f64> {
        let memory = START_MEMORY.as_millis();
        (self.preset == preset
            && now.saturating_duration_since(self.ended) <= START_MEMORY
            && u128::from(unix_ms.saturating_sub(self.ended_unix_ms)) <= memory)
            .then_some(self.bpf)
    }
}

/// What thread C is asked for, published after every change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TargetValues {
    /// The pace before the encoder's cap (`Qos::set_encoder_cap`), which
    /// thread C applies itself and lifts once the cap reaches this.
    pub pace_fps: u32,
    /// At the pace within the encoder's cap, under the timestamp model.
    pub encoder_bps: u32,
    /// The preset's least pace, below which thread C never caps.
    pub min_fps: u32,
    pub paused: bool,
}

/// The controller's state for the stats and the trace.
#[derive(Clone, Copy, Debug)]
pub struct QosView {
    pub fps: u32,
    /// The capture pace, within the encoder's cap.
    pub pace_fps: u32,
    pub viewer_cap: Option<u32>,
    /// Thread C's cap at its encoder's throughput, as this controller last
    /// read it.
    pub encoder_cap: Option<u32>,
    pub paused: bool,
    pub unresponsive: bool,
    pub bpf: u32,
    pub expected_bps: u64,
    pub encoder_bps: u32,
    pub rate_model: RateModel,
    pub rtt: Option<Duration>,
    pub base_rtt: Option<Duration>,
    pub delay_ms: Option<u32>,
    /// The last probe was written behind an IDR in flight.
    pub tainted: bool,
    pub adaptation: Adaptation,
    /// The pace cap the receipts set from the delivery rate.
    pub rate_fps: Option<u32>,
    /// What a rebase added to the probes' baseline.
    pub rebase: Option<Duration>,
}

/// A rebase of the probes' baseline: `offset` above it, until their own base
/// reaches `level` (round trips) or their samples fall below half the offset.
#[derive(Clone, Copy, Debug)]
struct Rebase {
    offset: Duration,
    level: Duration,
}

struct Probe {
    nonce: u64,
    sent: Instant,
    tainted: bool,
}

/// One bits-per-frame window: the worst untainted delay, the worst tainted
/// one, and the production counters it started from.
struct RatioWindow {
    started: Instant,
    max_delay: Option<u32>,
    max_tainted: Option<u32>,
    produced: ProducedSnapshot,
}
impl RatioWindow {
    fn new(started: Instant, produced: ProducedSnapshot) -> Self {
        Self {
            started,
            max_delay: None,
            max_tainted: None,
            produced,
        }
    }
}

/// One QoS tick's production, as the rate-model latch reads it.
#[derive(Clone, Copy, Debug, Default)]
struct TickBucket {
    elapsed: Duration,
    frames: u64,
    unique: u64,
    non_idr_frames: u64,
    non_idr_bits: u64,
    /// The tick's non-IDR frames × the highest per-frame budget the encoder
    /// was given during the tick: a cut never makes the frames encoded before
    /// it look like an overshoot.
    expected_bits: f64,
    /// The tick's time × the encoder bitrate at its end, × the non-IDR share
    /// of its frames: what an encoder that budgets per second spends on them.
    rate_bits: f64,
    /// The pace at both ends of the tick was at most `LATCH_PACE_RATIO` ×
    /// nominal. A slot no tick has filled yet is not.
    paced_low: bool,
}
impl TickBucket {
    fn add(mut self, other: &Self) -> Self {
        let Self {
            elapsed,
            frames,
            unique,
            non_idr_frames,
            non_idr_bits,
            expected_bits,
            rate_bits,
            paced_low,
        } = *other;
        self.elapsed += elapsed;
        self.frames += frames;
        self.unique += unique;
        self.non_idr_frames += non_idr_frames;
        self.non_idr_bits = self.non_idr_bits.saturating_add(non_idr_bits);
        self.expected_bits += expected_bits;
        self.rate_bits += rate_bits;
        self.paced_low &= paced_low;
        self
    }
}

/// The last `LATCH_TICKS` ticks' production, in a fixed ring, and where the
/// tick under way began.
struct LatchSpan {
    buckets: [TickBucket; LATCH_TICKS],
    /// The slot the next tick's bucket replaces.
    next: usize,
    since: Instant,
    produced: ProducedSnapshot,
    pace: u32,
    /// The highest per-frame budget in force since the tick under way began:
    /// every change of bits per frame raises it (`Qos::set_bpf`).
    peak_budget: f64,
}
impl LatchSpan {
    fn new(since: Instant, pace: u32, budget: f64) -> Self {
        Self {
            buckets: [TickBucket::default(); LATCH_TICKS],
            next: 0,
            since,
            produced: ProducedSnapshot::default(),
            pace,
            peak_budget: budget,
        }
    }

    fn push(&mut self, bucket: TickBucket) {
        if let Some(slot) = self.buckets.get_mut(self.next) {
            *slot = bucket;
        }
        self.next = (self.next + 1) % LATCH_TICKS;
    }

    /// The buckets, newest first.
    fn newest(&self) -> impl Iterator<Item = &TickBucket> {
        // The slots before `next` were filled last, those from it before them.
        let (recent, earlier) = self.buckets.split_at(self.next.min(LATCH_TICKS));
        earlier.iter().chain(recent).rev()
    }

    /// The span's totals.
    fn total(&self) -> TickBucket {
        let start = TickBucket {
            paced_low: true,
            ..TickBucket::default()
        };
        self.buckets.iter().fold(start, TickBucket::add)
    }
}

/// What the encoder spent per non-IDR frame over the newest ticks.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Spending {
    bits: f64,
    /// Above its budget and not falling toward it: an encoder at its content
    /// floor, or one that budgets per second at a reduced pace.
    outspends: bool,
}

/// What a frame costs on the wire at a budget: the budget, unless the
/// encoder was measured spending less (a light picture), or outspending it,
/// which a lower budget does not change.
#[derive(Clone, Copy, Debug)]
struct FrameCost(Option<Spending>);
impl FrameCost {
    fn at(self, budget: f64) -> f64 {
        let cost = match self.0 {
            Some(Spending {
                bits,
                outspends: true,
            }) => bits.max(budget),
            Some(Spending {
                bits,
                outspends: false,
            }) => bits.min(budget),
            None => budget,
        };
        cost.max(1.0)
    }
}

pub struct Qos {
    limits: VideoLimits,
    codec: VideoCodec,
    /// `limits.max_fps` is every preset's ceiling: the viewer's user chose it.
    fps_override: bool,
    preset: QualityPreset,
    min_fps: u32,
    normal_fps: u32,
    ceiling_fps: u32,
    /// `ceiling / 30`, at least 1: the fps steps grow with the ceiling.
    scale: f64,
    pixel_scale: f64,
    fps: u32,
    quick: u32,
    increase: u32,
    last_delay: Option<u32>,
    /// The last untainted sample's own delay, before the median.
    last_raw: Option<u32>,
    /// Balanced may jump to its ceiling at the next untainted sample.
    start_high: bool,
    /// Bits per frame at the encoded size.
    bpf: f64,
    rate_model: RateModel,
    /// The newest ticks' production: what the rate-model latch reads while
    /// the model is `Nominal`, and what the encoder spends (`spending`).
    span: LatchSpan,
    window: RatioWindow,
    /// An untainted sample was seen this session.
    sampled: bool,
    next_nonce: u64,
    outstanding: Option<Probe>,
    last_probe: Option<Instant>,
    /// `(echoed at, rtt)` over the last `RTT_WINDOW`.
    rtt: VecDeque<(Instant, Duration)>,
    last_rtt: Option<Duration>,
    /// The newest untainted samples: round trips, or with arrival times,
    /// queues toward the viewer.
    history: VecDeque<Duration>,
    /// The viewer stamps arrival times: the delay is one-way.
    one_way: bool,
    tainted: bool,
    viewer_cap: Option<u32>,
    /// Thread C's cap at its encoder's throughput (`set_encoder_cap`).
    encoder_cap: Option<u32>,
    paused: bool,
    unresponsive: bool,
    startup_until: Instant,
    adaptation: Adaptation,
    /// Until when `adaptation` is held against `Steady`.
    adaptation_until: Option<Instant>,
    /// The receipt-driven controller.
    receipts: ReceiptRate,
    /// The pace cap a receipt cut set below the preset's cut floor, from
    /// the delivery rate.
    rate_fps: Option<u32>,
    /// A closed session's rate (`ClosingRate`) lowered this one's start, and
    /// nothing of this session's own link has moved its rate since: what it
    /// would leave is that record again, so it leaves none
    /// (`closing_rate`), and an echo never renews one.
    inherited: bool,
    /// A closed session's rate lowered this one's start, and no queue has
    /// cut it since: on a clear link the receipts raise bits per frame back
    /// to the preset's start at the recovery's rate, a light picture's too
    /// (`Inputs::restore_bps`).
    restoring: bool,
    /// What a receipt rebase added to the probes' baseline.
    rebase: Option<Rebase>,
    /// Counts the changes of `rebase`'s offset, so the credit ledger takes
    /// only the newest (`CreditLedger::set_rebase`).
    rebase_generation: u64,
}
impl Qos {
    /// Bits per frame start at the viewer's bounds, until `set_video_size`
    /// says what the encoder produces: the host's expectation before the first
    /// unit, then each unit's own size. They start at the preset's start, or
    /// lower where the last session its transport ended (`previous`) ended
    /// lower, of the same preset and within `START_MEMORY`; the frame rate
    /// starts as the preset's always does. The rate model starts at the
    /// backend's (`BackendCaps::rate_model`).
    pub fn new(
        limits: VideoLimits,
        codec: VideoCodec,
        quality: QualityPreset,
        fps_override: bool,
        rate_model: RateModel,
        previous: Option<ClosingRate>,
        now: Instant,
    ) -> Self {
        let mut qos = Self {
            limits,
            codec,
            fps_override,
            preset: quality,
            min_fps: 1,
            normal_fps: 1,
            ceiling_fps: 1,
            scale: 1.0,
            pixel_scale: pixel_scale(limits.max_width, limits.max_height),
            fps: 1,
            quick: 0,
            increase: 0,
            last_delay: None,
            last_raw: None,
            start_high: false,
            bpf: 0.0,
            rate_model,
            span: LatchSpan::new(now, 0, 0.0),
            window: RatioWindow::new(now, ProducedSnapshot::default()),
            sampled: false,
            next_nonce: 1,
            outstanding: None,
            last_probe: None,
            rtt: VecDeque::new(),
            last_rtt: None,
            history: VecDeque::with_capacity(DELAY_HISTORY),
            one_way: false,
            tainted: false,
            viewer_cap: None,
            encoder_cap: None,
            paused: false,
            unresponsive: false,
            startup_until: now + STARTUP_HOLD,
            adaptation: Adaptation::Steady,
            adaptation_until: None,
            receipts: ReceiptRate::new(),
            rate_fps: None,
            inherited: false,
            restoring: false,
            rebase: None,
            rebase_generation: 0,
        };
        qos.apply_preset(quality);
        // A JPEG session's bits per frame size no picture: it neither takes
        // nor leaves a record.
        if let Some(previous) = previous
            && codec != VideoCodec::Jpeg
            && let Some(start) = previous.start(quality, now, pb_mapper_core::time::unix_millis())
        {
            let bpf = qos.clamp_bpf(start * qos.pixel_scale);
            if bpf < qos.bpf {
                qos.set_bpf(bpf);
                qos.inherited = true;
                qos.restoring = true;
                tracing::info!(
                    target: "pb_mapper_desktop::feedback",
                    event = "desktop_start_rate_remembered",
                    preset = ?quality,
                    bpf_1080p = start as u32,
                    preset_start_1080p = preset(quality).bpf_start as u32,
                    ended_ms_ago = millis(now.saturating_duration_since(previous.ended)),
                );
            }
        }
        // Built after bits per frame are set, so the first tick's budget is
        // the one the session starts at.
        qos.span = LatchSpan::new(now, qos.pace(now), qos.nominal_budget());
        qos
    }

    /// Where this session's rate stands at `now`, as a record for the next
    /// session should its transport end it now. `None` for JPEG, and for a
    /// session a record lowered whose own link has moved nothing since: the
    /// record it would leave is the one it started from, which the host keeps
    /// with its own end, or a newer one.
    pub fn closing_rate(&self, now: Instant) -> Option<ClosingRate> {
        (self.codec != VideoCodec::Jpeg && !self.inherited).then(|| ClosingRate {
            preset: self.preset,
            bpf: self.bpf / self.pixel_scale,
            ended: now,
            ended_unix_ms: pb_mapper_core::time::unix_millis(),
        })
    }

    /// This session's own link showed a queue: a record no longer lowers
    /// anything here, and the rate it closes at is news of the link.
    fn congested(&mut self) {
        self.inherited = false;
        self.restoring = false;
    }

    /// The fps and bits per frame a preset starts from. Balanced H.264 and
    /// H.265 start at the ceiling instead at the next untainted probe, on any
    /// path: the receipts cut within a round trip if it cannot carry that.
    fn apply_preset(&mut self, quality: QualityPreset) {
        let p = preset(quality);
        self.preset = quality;
        self.ceiling_fps = if self.fps_override {
            self.limits.max_fps
        } else {
            p.ceiling_fps.min(self.limits.max_fps)
        };
        self.normal_fps = p.normal_fps.min(self.ceiling_fps);
        self.min_fps = p.min_fps;
        self.scale = (f64::from(self.ceiling_fps) / 30.0).max(1.0);
        self.fps = self.normal_fps;
        self.start_high = quality == QualityPreset::Balanced && self.codec != VideoCodec::Jpeg;
        self.set_bpf(p.bpf_start * self.pixel_scale);
    }

    /// A live preset change: fps and bits per frame restart from the preset,
    /// the receipts' controller and the rebase start again, the rate model is
    /// kept, and nothing rebuilds the encoder. A record no longer applies.
    pub fn set_preset(&mut self, quality: QualityPreset, now: Instant, produced: ProducedSnapshot) {
        self.apply_preset(quality);
        self.inherited = false;
        self.restoring = false;
        self.quick = 0;
        self.increase = 0;
        self.window = RatioWindow::new(now, produced);
        self.receipts.reset();
        self.rate_fps = None;
        self.set_rebase(None);
    }

    /// The viewer's runtime fps cap; a cap at or above `limits.max_fps` clears it.
    pub fn set_viewer_cap(&mut self, fps: u32) {
        self.viewer_cap = (fps < self.limits.max_fps).then_some(fps);
    }

    /// Thread C's cap at its encoder's measured throughput, which it paces
    /// within itself (`worker::throughput`): the pace this controller
    /// expects, cuts from and reports takes it in as it does the viewer's
    /// cap, while thread C is still asked for the pace without it
    /// (`TargetValues::pace_fps`), so that it can tell when its cap no
    /// longer holds anything back.
    pub fn set_encoder_cap(&mut self, cap: Option<u32>) {
        self.encoder_cap = cap;
    }

    pub fn set_paused(&mut self) {
        self.paused = true;
        self.unresponsive = false;
    }

    /// Back through the startup cap, with a fresh delay and receipt history,
    /// no episode or hold, and no rebase.
    pub fn resume(&mut self, now: Instant) {
        self.paused = false;
        self.unresponsive = false;
        self.startup_until = now + STARTUP_HOLD;
        self.history.clear();
        self.last_raw = None;
        self.receipts.restart();
        self.set_rebase(None);
    }

    /// A new viewer path: the old baseline, the receipts, their capacity and
    /// the rebase mean nothing. fps and bits per frame are kept.
    pub fn reset_baseline(&mut self) {
        self.rtt.clear();
        self.history.clear();
        self.last_raw = None;
        self.receipts.reset();
        self.set_rebase(None);
    }

    /// The viewer stamps arrival times: from now on the delay, the witness
    /// and the receipts' controller read queues toward it, which the credit
    /// ledger's one-way minima give (`CreditLedger::probe_queue`).
    pub fn use_one_way(&mut self) {
        self.one_way = true;
        self.history.clear();
        self.last_raw = None;
        self.receipts.use_one_way();
        self.set_rebase(None);
    }

    /// A new encoded size: bits per frame keep their 1080p-relative level.
    pub fn set_video_size(&mut self, width: u32, height: u32) {
        let scale = pixel_scale(width, height);
        if scale != self.pixel_scale {
            let bpf = self.bpf * (scale / self.pixel_scale);
            self.pixel_scale = scale;
            self.set_bpf(self.clamp_bpf(bpf));
        }
    }

    /// A transport receipt arrived: the viewer is alive. A new one, not a
    /// duplicate, of H.264 or H.265 video that is not paused also feeds the
    /// receipts' controller, which with arrival times takes only receipts
    /// whose stamp was a sample, and may cut the rate or rebase. `blocked`:
    /// a clamped window refused a unit since the last receipt.
    pub fn on_receipt(&mut self, receipt: Option<Receipt>, blocked: bool, now: Instant) {
        self.unresponsive = false;
        if let Some(receipt) = receipt
            && self.codec != VideoCodec::Jpeg
            && !self.paused
        {
            let inputs = self.receipt_inputs(blocked, now);
            match self.receipts.on_receipt(receipt, now, inputs) {
                Verdict::None | Verdict::Hold => {}
                Verdict::Cut(target) => self.cut_to(target, now),
                Verdict::Rebased(least) => self.rebase_to(least),
            }
        }
    }

    /// What the receipts' controller is told: the pace and expected rate,
    /// and what the encoder sends at that pace and at the preset's floor, as
    /// the host measured its frames (`spending`).
    fn receipt_inputs(&self, blocked: bool, now: Instant) -> Inputs {
        let pace = f64::from(self.pace(now));
        let cost = FrameCost(self.spending());
        let floor = preset(self.preset).bpf_floor * self.pixel_scale;
        let least_pace = self.min_fps.min(self.steady_pace());
        Inputs {
            base: self.base_rtt(),
            pace: self.pace(now),
            expected_bps: self.bpf * pace,
            sent_bps: cost.at(self.bpf) * pace,
            floor_bps: cost.at(floor) * f64::from(least_pace),
            rtt: self.last_rtt,
            blocked,
            capped: self.rate_fps.is_some(),
            restore_bps: (self.restoring && now >= self.startup_until + RESTORE_HOLD)
                .then(|| preset(self.preset).bpf_start * self.pixel_scale * pace),
        }
    }

    /// What the encoder spent per non-IDR frame over the newest
    /// `SPENDING_TICKS` ticks, each with `SPENDING_FRAMES` or more, and
    /// whether it outspends its budget; `None` when one of them had too few
    /// frames, or was encoded at a higher budget than now and spent more than
    /// the budget now: the frames from before a cut, which the encoder no
    /// longer makes. A light picture's frames, under either budget, stand.
    ///
    /// An encoder outspends when, in both ticks, its frames cost more than
    /// `OUTSPEND` × their budget, and its excess is not falling as a VBV's
    /// does. An encoder that budgets per second makes larger frames whenever
    /// fewer are captured than the pace (the window holding captures back),
    /// though its bits per second are what it is asked for: under the
    /// timestamp model, which the latch chose for such an encoder, one
    /// outspends only if its bits also exceed `OUTSPEND` × what its bitrate
    /// gives the ticks' time. The nominal model takes the encoder to budget
    /// per frame; one that budgets per second instead sheds none of its bits
    /// through the pace until the latch finds it.
    fn spending(&self) -> Option<Spending> {
        let budget = self.nominal_budget();
        let mut excess = [0.0; SPENDING_TICKS];
        let mut per_second = false;
        let (mut bits, mut frames) = (0u64, 0u64);
        let mut ticks = 0;
        for (slot, bucket) in excess.iter_mut().zip(self.span.newest()) {
            let at_budget = budget * bucket.non_idr_frames as f64;
            let stale =
                bucket.expected_bits > at_budget * 1.001 && bucket.non_idr_bits as f64 > at_budget;
            if bucket.non_idr_frames < SPENDING_FRAMES || stale {
                return None;
            }
            *slot = bucket.non_idr_bits as f64 / at_budget - 1.0;
            per_second |= (bucket.non_idr_bits as f64) < OUTSPEND * bucket.rate_bits;
            bits = bits.saturating_add(bucket.non_idr_bits);
            frames += bucket.non_idr_frames;
            ticks += 1;
        }
        if ticks < SPENDING_TICKS {
            return None;
        }
        let [newest, before] = excess;
        let outspends = newest >= OUTSPEND - 1.0
            && before >= OUTSPEND - 1.0
            && newest > CONVERGING * before
            && !(per_second && self.rate_model == RateModel::Timestamp);
        Some(Spending {
            bits: bits as f64 / frames as f64,
            outspends,
        })
    }

    /// The receipts' controller's values for the once-a-second trace.
    pub fn receipt_view(&self, now: Instant) -> ReceiptRateView {
        self.receipts.view(now, self.base_rtt(), self.pace(now))
    }

    /// The delivery rate the byte window follows while a receipt episode
    /// lasts; `None` otherwise, for JPEG, and while paused.
    pub fn clamp_rate(&self, now: Instant) -> Option<u64> {
        (self.codec != VideoCodec::Jpeg && !self.paused)
            .then(|| self.receipts.clamp_rate(now))
            .flatten()
    }

    /// A receipt cut to `target` bit/s at the pace before the startup cap:
    /// bits per frame first, down to the preset's cut floor; then the pace,
    /// from the delivery rate at what a frame then costs, down to the
    /// preset's minimum; below that bits per frame again, down to the
    /// preset's floor. For every preset but Quality the two floors are one.
    /// A frame costs its budget, unless the host measured the encoder
    /// spending less (a light picture) or outspending it (a content floor,
    /// where a lower budget sheds nothing): the pace then carries what it
    /// costs. A cut never raises either.
    fn cut_to(&mut self, target: f64, now: Instant) {
        self.congested();
        let pace = self.steady_pace();
        let cut_floor = preset(self.preset).cut_floor * self.pixel_scale;
        let floor = preset(self.preset).bpf_floor * self.pixel_scale;
        let min_fps = self.min_fps.min(pace);
        let cost = FrameCost(self.spending());
        let mut bpf = self.bpf.min((target / f64::from(pace)).max(cut_floor));
        let mut fps = pace;
        // A hair over, so a budget of exactly `target / pace` carries the pace.
        let mut carried = (target / cost.at(bpf) * (1.0 + 1e-9)) as u32;
        // Frames that cost more than their budget at most halve the pace a
        // cut: one that budgets per second makes them too while the window
        // holds captures back, and a lower pace sheds none of its bits.
        if cost.at(bpf) > bpf {
            carried = carried.max(pace.div_ceil(2));
        }
        if carried < pace {
            if carried >= min_fps {
                fps = carried;
            } else {
                fps = min_fps;
                bpf = bpf.min((target / f64::from(min_fps)).max(floor));
            }
        }
        let lowered_fps = fps < pace;
        if lowered_fps {
            self.rate_fps = Some(fps);
        }
        let lowered_bpf = bpf < self.bpf;
        if lowered_bpf {
            self.set_bpf(bpf);
        }
        if lowered_fps {
            self.adapt(Adaptation::LoweringFps, now);
        } else if lowered_bpf {
            self.adapt(Adaptation::LoweringBitrate, now);
        }
    }

    /// A receipt raise from `expected`: the receipts' pace cap first, so the
    /// frame rate comes back before bits per frame (for Quality, bits per
    /// frame below its cut floor before that), then bits per frame, up to the
    /// preset's maximum. A light picture's raise lifts the pace cap alone.
    fn raise_to(&mut self, lift: Lift, expected: f64, now: Instant) {
        let factor = lift.to / expected.max(1.0);
        let (bpf, rate_fps) = (self.bpf, self.rate_fps);
        let cut_floor = preset(self.preset).cut_floor * self.pixel_scale;
        match self.rate_fps {
            Some(_) if self.bpf < cut_floor && !lift.pace_only => {
                self.set_bpf((self.bpf * factor).min(cut_floor));
            }
            Some(cap) => {
                let fps = (f64::from(cap) * factor).ceil() as u32;
                self.rate_fps = (fps < self.natural_pace()).then_some(fps.max(cap));
            }
            None if lift.pace_only => {}
            None => self.set_bpf(self.clamp_bpf(self.bpf * factor).max(self.bpf)),
        }
        if self.bpf > bpf || self.rate_fps != rate_fps {
            self.inherited = false;
            self.adapt(Adaptation::Raising, now);
        }
        // Back at the preset's start: a raise past it needs the picture to
        // use what it is given, as any session's does.
        let start = preset(self.preset).bpf_start * self.pixel_scale;
        if self.bpf >= start * (1.0 - 1e-9) {
            self.restoring = false;
        }
    }

    /// Two receipt cuts left the queue where it was: the route is longer. The
    /// probes' baseline moves up by as much as the receipts' did, at most
    /// `REBASE_MAX`.
    fn rebase_to(&mut self, least: Duration) {
        let base = if self.one_way {
            self.floor_gap()
        } else {
            self.base_rtt().unwrap_or(Duration::ZERO)
        };
        let offset = least.saturating_sub(base).min(REBASE_MAX);
        self.set_rebase((offset >= REBASE_MIN).then_some(Rebase {
            offset,
            level: base + offset,
        }));
    }

    /// Every change of the rebase goes through here, so a change of its
    /// offset counts a generation.
    fn set_rebase(&mut self, rebase: Option<Rebase>) {
        let offset = |rebase: Option<Rebase>| rebase.map(|rebase| rebase.offset);
        if offset(rebase) != offset(self.rebase) {
            self.rebase_generation += 1;
        }
        self.rebase = rebase;
    }

    /// What a rebase adds to the probes' baseline.
    pub fn rebase_offset(&self) -> Duration {
        self.rebase.map_or(Duration::ZERO, |rebase| rebase.offset)
    }

    /// The rebase's offset and the count of its changes, which the credit
    /// ledger reads too (`CreditLedger::set_rebase`): of two writes that race
    /// there, the older generation is ignored.
    pub fn rebase_state(&self) -> (u64, Duration) {
        (self.rebase_generation, self.rebase_offset())
    }

    /// Report `adaptation`; a probe or window that changes nothing reports
    /// `Steady` only once the last change has been reported for
    /// `ADAPTATION_HOLD`.
    fn adapt(&mut self, adaptation: Adaptation, now: Instant) {
        if adaptation == Adaptation::Steady {
            if self.adaptation_until.is_some_and(|until| now < until) {
                return;
            }
            self.adaptation_until = None;
        } else {
            self.adaptation_until = Some(now + ADAPTATION_HOLD);
        }
        self.adaptation = adaptation;
    }

    /// The nonce of the probe to write now, if one is due.
    pub fn probe_due(&self, now: Instant) -> Option<u64> {
        let interval = self.probe_interval();
        (self.outstanding.is_none()
            && self
                .last_probe
                .is_none_or(|last| now.saturating_duration_since(last) >= interval))
        .then_some(self.next_nonce)
    }

    /// When the next probe is due; `None` while one is outstanding.
    pub fn probe_due_at(&self, now: Instant) -> Option<Instant> {
        self.outstanding.is_none().then(|| {
            self.last_probe
                .map_or(now, |last| last + self.probe_interval())
        })
    }

    /// A short path is probed four times as often, so fps recovers in about
    /// a second after a cut rather than in ten.
    fn probe_interval(&self) -> Duration {
        if self.short_path() {
            FAST_PROBE_INTERVAL
        } else {
            PROBE_INTERVAL
        }
    }

    fn short_path(&self) -> bool {
        self.base_rtt().is_some_and(|base| base < FAST_PATH_RTT)
    }

    /// `tainted`: the probe went out behind an IDR in flight, so its RTT
    /// includes that IDR's transfer and must not drive the fps controller.
    pub fn probe_sent(&mut self, nonce: u64, now: Instant, tainted: bool) {
        self.outstanding = Some(Probe {
            nonce,
            sent: now,
            tainted,
        });
        self.last_probe = Some(now);
        self.next_nonce = nonce + 1;
    }

    /// When the outstanding probe went out, if `nonce` is its.
    pub fn probe_sent_at(&self, nonce: u64) -> Option<Instant> {
        self.outstanding
            .as_ref()
            .filter(|probe| probe.nonce == nonce)
            .map(|probe| probe.sent)
    }

    /// An echo of the outstanding probe; any other nonce is ignored.
    /// `forward` is the probe's queue toward a viewer that stamps arrival
    /// times, `None` when it stamped none or the stamp was no sample, in
    /// which case its round trip still counts toward the baseline but moves
    /// no decision. A round trip over `IO_TIMEOUT` is no sample of the path,
    /// but its queue toward such a viewer still is: a queue on the viewer's
    /// uplink lengthens the one and not the other. `ack_queue` is the
    /// receipts' queue delay at the echo, the witness a cut needs unless the
    /// probes' own delay persists.
    pub fn on_probe_echo(
        &mut self,
        nonce: u64,
        now: Instant,
        forward: Option<Duration>,
        ack_queue: Option<Duration>,
    ) {
        let Some(probe) = self.outstanding.take_if(|probe| probe.nonce == nonce) else {
            return;
        };
        self.unresponsive = false;
        let elapsed = now.saturating_duration_since(probe.sent);
        let timely = elapsed <= IO_TIMEOUT;
        if !timely && !(self.one_way && forward.is_some()) {
            return;
        }
        let rtt = elapsed.max(DELAY_FLOOR);
        if timely {
            self.last_rtt = Some(rtt);
            while self
                .rtt
                .front()
                .is_some_and(|(at, _)| now.saturating_duration_since(*at) > RTT_WINDOW)
            {
                self.rtt.pop_front();
            }
            // Kept unfloored, so the one-way delay can hide what the floor
            // hides.
            self.rtt.push_back((now, elapsed));
        }
        self.tainted = probe.tainted;
        let Some(base) = self.base_rtt() else {
            return;
        };
        // This probe's own sample: its queue toward the viewer, less what the
        // floor hides of a round trip on a path shorter than it, or its round
        // trip, whose excess over the baseline is its delay.
        let (sample, above) = match (self.one_way, forward) {
            (true, Some(forward)) => {
                let forward = forward.saturating_sub(self.floor_gap());
                (forward, forward)
            }
            (true, None) => return,
            (false, _) => (rtt, rtt.saturating_sub(base)),
        };
        // A rebase ends once the probes' own base has risen to it, or their
        // samples show the longer route gone.
        if self.rebase.is_some_and(|rebase| {
            above < rebase.offset / 2 || (!self.one_way && base >= rebase.level)
        }) {
            self.set_rebase(None);
        }
        let raw = millis(above.saturating_sub(self.rebase_offset()));
        if probe.tainted {
            // Kept apart, for a window that has nothing else to go on.
            let max = &mut self.window.max_tainted;
            *max = Some(max.map_or(raw, |max| max.max(raw)));
            return;
        }
        if self.history.len() == DELAY_HISTORY {
            self.history.pop_front();
        }
        self.history.push_back(sample);
        let Some(delay) = self.delay_ms() else {
            return;
        };
        if std::mem::take(&mut self.start_high) {
            self.fps = self.ceiling_fps;
        }
        let witnessed = ack_queue.is_some_and(|queue| queue >= ACK_QUEUE_LIMIT);
        let owned = self.receipts.owns(now);
        self.control_fps(delay, raw, witnessed, owned, now);
        if !self.sampled {
            // As RustDesk: the first delay also sets bits per frame at once,
            // which can only lower them.
            self.sampled = true;
            self.step_bpf(delay, false, now);
        }
    }

    /// The rate-model latch, unresponsiveness, the bits-per-frame window when
    /// it is due, and the receipts' raise.
    pub fn tick(&mut self, now: Instant, credit: &CreditView, produced: ProducedSnapshot) {
        if self.record_tick(now, produced) && self.rate_model == RateModel::Nominal {
            self.latch();
        }
        if !self.paused {
            let probe_late = self.outstanding.as_ref().is_some_and(|probe| {
                now.saturating_duration_since(probe.sent) > UNRESPONSIVE_AFTER
            });
            let receipt_late = credit
                .owed_since
                .is_some_and(|since| now.saturating_duration_since(since) > UNRESPONSIVE_AFTER);
            if probe_late || receipt_late {
                self.unresponsive = true;
            }
        }
        if now.saturating_duration_since(self.window.started) >= RATIO_INTERVAL {
            self.close_window(now, produced);
        }
        if !self.paused && self.codec != VideoCodec::Jpeg {
            let inputs = self.receipt_inputs(false, now);
            if let Some(lift) = self.receipts.raise(now, inputs) {
                self.raise_to(lift, inputs.expected_bps, now);
            }
        }
    }

    pub fn targets(&self, now: Instant) -> TargetValues {
        let bps = match self.rate_model {
            RateModel::Nominal => self.bpf * f64::from(self.limits.max_fps),
            RateModel::Timestamp => self.bpf * f64::from(self.pace(now)),
        };
        TargetValues {
            pace_fps: self.clamp_output(self.probed_pace().min(self.rate_cap()), now),
            encoder_bps: encoder_bitrate(bps),
            min_fps: self.min_fps,
            paused: self.paused,
        }
    }

    /// The capture pace, within the encoder's cap: what the credit window
    /// expects frames at.
    pub fn pace_fps(&self, now: Instant) -> u32 {
        self.pace(now)
    }

    /// The per-frame budget the nominal model hands the encoder: its bitrate
    /// over the nominal rate, which is bits per frame unless the encoder
    /// bitrate's bounds clamp it.
    fn nominal_budget(&self) -> f64 {
        let nominal = f64::from(self.limits.max_fps.max(1));
        f64::from(encoder_bitrate(self.bpf * nominal)) / nominal
    }

    /// What the viewer is expected to receive: bits per frame at the pace.
    pub fn expected_bps(&self, now: Instant) -> u64 {
        (self.bpf * f64::from(self.pace(now))) as u64
    }

    /// The least round trip over the last `RTT_WINDOW`, never below
    /// `DELAY_FLOOR`.
    pub fn base_rtt(&self) -> Option<Duration> {
        self.rtt
            .iter()
            .map(|(_, rtt)| *rtt)
            .min()
            .map(|least| least.max(DELAY_FLOOR))
    }

    /// How much of a queue the floor hides from a round trip: a path whose
    /// least round trip is under `DELAY_FLOOR` shows only the part of a queue
    /// above the difference. The one-way delay hides as much, so a queue
    /// toward the viewer cuts exactly as the round trip's did.
    pub fn floor_gap(&self) -> Duration {
        self.rtt
            .iter()
            .map(|(_, rtt)| *rtt)
            .min()
            .map_or(Duration::ZERO, |least| DELAY_FLOOR.saturating_sub(least))
    }

    pub fn preset(&self) -> QualityPreset {
        self.preset
    }

    pub fn view(&self, now: Instant) -> QosView {
        let targets = self.targets(now);
        QosView {
            fps: self.fps,
            pace_fps: self.pace(now),
            viewer_cap: self.viewer_cap,
            encoder_cap: self.encoder_cap,
            paused: self.paused,
            unresponsive: self.unresponsive,
            bpf: self.bpf as u32,
            expected_bps: self.expected_bps(now),
            encoder_bps: targets.encoder_bps,
            rate_model: self.rate_model,
            rtt: self.last_rtt,
            base_rtt: self.base_rtt(),
            delay_ms: self.delay_ms(),
            tainted: self.tainted,
            adaptation: if self.paused {
                Adaptation::Paused
            } else if self.unresponsive {
                Adaptation::Unresponsive
            } else if now < self.startup_until {
                Adaptation::Startup
            } else {
                self.adaptation
            },
            rate_fps: self.rate_fps,
            rebase: self.rebase.map(|rebase| rebase.offset),
        }
    }

    /// The probes' fps within the ceiling and the viewer's cap.
    fn probed_pace(&self) -> u32 {
        self.fps
            .min(self.ceiling_fps)
            .min(self.viewer_cap.unwrap_or(u32::MAX))
            .min(self.limits.max_fps)
            .max(1)
    }

    /// The pace before the receipts' cap and the output clamps: the probes'
    /// fps within the ceiling, the viewer's cap and the encoder's.
    fn natural_pace(&self) -> u32 {
        self.probed_pace()
            .min(self.encoder_cap.unwrap_or(u32::MAX))
            .max(1)
    }

    /// The receipts' cap, `u32::MAX` for none.
    fn rate_cap(&self) -> u32 {
        self.rate_fps.unwrap_or(u32::MAX)
    }

    /// The pace before the startup, unresponsive and JPEG clamps: the natural
    /// pace within the receipts' cap.
    fn steady_pace(&self) -> u32 {
        self.natural_pace().min(self.rate_cap()).max(1)
    }

    /// The capture pace. The fps state is never changed by the startup cap,
    /// the viewer cap, the encoder's, the receipts' cap, pause or
    /// unresponsiveness: those clamp only the output.
    fn pace(&self, now: Instant) -> u32 {
        self.clamp_output(self.steady_pace(), now)
    }

    /// `steady` within the startup, unresponsive and JPEG clamps; 0 while
    /// paused.
    fn clamp_output(&self, steady: u32, now: Instant) -> u32 {
        if self.paused {
            return 0;
        }
        let mut pace = steady;
        if now < self.startup_until {
            pace = pace.min(self.normal_fps.min((15.0 * self.scale).round() as u32));
        }
        if self.unresponsive {
            pace = pace.min(UNRESPONSIVE_FPS);
        }
        if self.codec == VideoCodec::Jpeg {
            pace = pace.min(JPEG_MAX_FPS);
        }
        pace.max(1)
    }

    /// The median of the recent untainted RTTs above the baseline, or with
    /// arrival times of their queues toward the viewer; of two, the lower.
    /// One stalled probe among them moves it not at all. A rebase raises the
    /// baseline.
    fn delay_ms(&self) -> Option<u32> {
        let base = if self.one_way {
            Duration::ZERO
        } else {
            self.base_rtt()?
        } + self.rebase_offset();
        let mut recent = [Duration::ZERO; DELAY_HISTORY];
        for (slot, rtt) in recent.iter_mut().zip(&self.history) {
            *slot = *rtt;
        }
        let recent = recent.get_mut(..self.history.len())?;
        recent.sort_unstable();
        let median = recent.get(recent.len().checked_sub(1)? / 2)?;
        Some(millis(median.saturating_sub(base)))
    }

    /// RustDesk's `user_network_delay` on the median delay, with its steps
    /// scaled to the ceiling. A cut needs the receipts to witness a standing
    /// queue, or this probe and the one before to have seen one (`raw` is
    /// this probe's own delay); until the probes persist it at most halves
    /// fps. While the receipts own the queue (`owned`), they cut, and fps
    /// holds below `SEVERE_DELAY`. A short path takes the quick step at every
    /// sample.
    fn control_fps(&mut self, delay: u32, raw: u32, witnessed: bool, owned: bool, now: Instant) {
        let small = (self.scale.round() as u32).max(1);
        let quick_step = (5.0 * self.scale).round() as u32;
        let persisted = raw >= CUT_DELAY && self.last_raw.is_some_and(|last| last >= CUT_DELAY);
        let (min_fps, before) = (self.min_fps, self.fps);
        let mut fps = self.fps;
        match delay {
            0..50 => {
                self.quick += 1;
                let mut step = if fps < self.normal_fps { small } else { 0 };
                if self.quick >= 3 || self.short_path() {
                    self.quick = 0;
                    step = quick_step;
                }
                fps = min_fps.max(fps + step);
            }
            50..100 => {
                if self.last_delay.is_some_and(|last| delay < last) && fps < self.normal_fps {
                    fps += small;
                }
            }
            100..CUT_DELAY => fps = min_fps.max(fps),
            // The receipts cut bits per frame, and the pace from the
            // delivery rate, for this queue.
            _ if owned && delay < SEVERE_DELAY => {}
            // Only the probes saw it, and not twice in a row: a stall on
            // their way, not a queue.
            _ if !persisted && !witnessed => {}
            _ => {
                let divided = (fps * 150).div_ceil(delay);
                let target = match delay {
                    150..200 => min_fps.max(divided),
                    200..300 => min_fps.min(divided),
                    300..600 => 150 * min_fps / delay,
                    _ => (150 * min_fps / delay).min(divided),
                };
                fps = if persisted {
                    target
                } else {
                    target.max(fps.div_ceil(2))
                };
            }
        }
        if delay < CUT_DELAY {
            self.increase += 1;
            if self.increase >= 3 {
                self.increase = 0;
                fps += small;
            }
        } else {
            self.increase = 0;
        }
        if delay > 50 {
            self.quick = 0;
        }
        self.fps = fps.clamp(1, self.ceiling_fps);
        if self.fps < before {
            self.congested();
        }
        self.last_delay = Some(delay);
        self.last_raw = Some(raw);
        self.window.max_delay = Some(self.window.max_delay.map_or(delay, |max| max.max(delay)));
        let adaptation = match self.fps.cmp(&before) {
            std::cmp::Ordering::Greater => Adaptation::Raising,
            std::cmp::Ordering::Less => Adaptation::LoweringFps,
            std::cmp::Ordering::Equal => Adaptation::Steady,
        };
        self.adapt(adaptation, now);
    }

    /// Close the tick's bucket, whatever the rate model; `false` when the
    /// tick was too short to read a pace from, which the next takes in. The
    /// expected bits are integrated tick by tick at the highest per-frame
    /// budget the encoder was given during each, so a cut never compares the
    /// frames encoded before it with the budget after it.
    fn record_tick(&mut self, now: Instant, produced: ProducedSnapshot) -> bool {
        let elapsed = now.saturating_duration_since(self.span.since);
        if elapsed < QOS_TICK / 2 {
            return false;
        }
        let nominal = f64::from(self.limits.max_fps);
        let low = |pace: u32| f64::from(pace) <= LATCH_PACE_RATIO * nominal;
        let (pace, start) = (self.pace(now), self.span.produced);
        let non_idr_frames = produced.non_idr_frames.saturating_sub(start.non_idr_frames);
        let frames = produced.frames.saturating_sub(start.frames);
        let non_idr_share = non_idr_frames as f64 / frames.max(1) as f64;
        self.span.push(TickBucket {
            elapsed,
            frames,
            unique: produced.unique.saturating_sub(start.unique),
            non_idr_frames,
            non_idr_bits: produced
                .non_idr_bytes
                .saturating_sub(start.non_idr_bytes)
                .saturating_mul(8),
            expected_bits: self.span.peak_budget * non_idr_frames as f64,
            rate_bits: elapsed.as_secs_f64()
                * f64::from(self.targets(now).encoder_bps)
                * non_idr_share,
            paced_low: low(self.span.pace) && low(pace),
        });
        self.span.since = now;
        self.span.produced = produced;
        self.span.pace = pace;
        // The next tick starts from the budget now, before the 3 s window's
        // step later in this tick: a raise there lifts it through `set_bpf`,
        // and after a cut it keeps the budget frames still in the encoder were
        // given.
        self.span.peak_budget = self.nominal_budget();
        true
    }

    /// Latch the timestamp model for good when the last `LATCH_SPAN` shows
    /// an encoder that budgets per second: every tick paced at most
    /// `LATCH_PACE_RATIO` × nominal at both its ends, moving content, and
    /// non-IDR bits above `max(LATCH_OVERSHOOT, min(LATCH_PACE_SHARE ×
    /// nominal / mean pace, LATCH_FLOOR_MAX))` × the bits expected for them,
    /// where the mean pace is the frames produced over the span's time.
    fn latch(&mut self) {
        let nominal = f64::from(self.limits.max_fps);
        let span = self.span.total();
        if !span.paced_low || span.unique < DYNAMIC_UNIQUE_FRAMES || span.frames == 0 {
            return;
        }
        // At least half a tick a bucket, so never zero.
        let mean_pace = span.frames as f64 / span.elapsed.as_secs_f64();
        let threshold =
            LATCH_OVERSHOOT.max((LATCH_PACE_SHARE * nominal / mean_pace).min(LATCH_FLOOR_MAX));
        if span.non_idr_bits as f64 > threshold * span.expected_bits {
            self.rate_model = RateModel::Timestamp;
            tracing::info!(
                target: "pb_mapper_desktop::feedback",
                event = "desktop_rate_model_latched",
                frames = span.non_idr_frames,
                bits = span.non_idr_bits,
                expected_bits = span.expected_bits as u64,
                mean_pace_fps = mean_pace,
                threshold,
                bpf = self.bpf as u32,
            );
        }
    }

    /// Close a 3 s window: the bits-per-frame step, unless receipts measured
    /// the queue in it, which then own bits per frame. A JPEG session, a slow
    /// cap whose receipts cannot form a standing window, and a window in which
    /// a still picture or a pause sent nothing keep the step.
    fn close_window(&mut self, now: Instant, produced: ProducedSnapshot) {
        let start = self.window.produced;
        let dynamic = produced.unique.saturating_sub(start.unique) >= DYNAMIC_UNIQUE_FRAMES;
        let receipted =
            self.codec != VideoCodec::Jpeg && self.receipts.sampled_since(self.window.started);
        match (receipted, self.window.max_delay, self.window.max_tainted) {
            (true, _, _) => {}
            (false, Some(max_delay), _) => self.step_bpf(max_delay, dynamic, now),
            // Only probes behind IDRs: their delay is mostly the IDRs' own
            // transfer. It may lower bits per frame, which shrinks the IDRs,
            // but never raise them; otherwise a link where every IDR takes
            // seconds would freeze the controller.
            (false, None, Some(tainted)) => self.step_bpf(tainted, false, now),
            // No sample in the window: hold.
            (false, None, None) => {}
        }
        self.window = RatioWindow::new(now, produced);
    }

    /// One bits-per-frame step from the window's worst delay. Rises need moving
    /// content and are capped at +150 kbit/s.
    fn step_bpf(&mut self, max_delay: u32, dynamic: bool, now: Instant) {
        let factor = match max_delay {
            0..50 => dynamic.then_some(1.15),
            50..100 => dynamic.then_some(1.10),
            100..150 => dynamic.then_some(1.05),
            150..200 => Some(0.95),
            200..300 => Some(0.90),
            300..500 => Some(0.85),
            _ => Some(0.80),
        };
        let Some(factor) = factor else {
            return;
        };
        if factor < 1.0 {
            self.congested();
        }
        let mut bpf = self.bpf * factor;
        if factor > 1.0 {
            bpf = bpf.min(self.bpf + BPF_RAISE_MAX_BPS / f64::from(self.pace(now).max(1)));
        }
        let bpf = self.clamp_bpf(bpf);
        let adaptation = if bpf > self.bpf {
            self.inherited = false;
            Adaptation::Raising
        } else if bpf < self.bpf {
            Adaptation::LoweringBitrate
        } else {
            Adaptation::Steady
        };
        self.adapt(adaptation, now);
        self.set_bpf(bpf);
    }

    fn clamp_bpf(&self, bpf: f64) -> f64 {
        let p = preset(self.preset);
        bpf.clamp(p.bpf_floor * self.pixel_scale, p.bpf_max * self.pixel_scale)
    }

    /// Every change of bits per frame goes through here, so the latch knows
    /// the highest budget the encoder was given during each tick.
    fn set_bpf(&mut self, bpf: f64) {
        self.bpf = bpf;
        self.span.peak_budget = self.span.peak_budget.max(self.nominal_budget());
    }
}

/// The encoder bitrate for `bps`, within its bounds.
fn encoder_bitrate(bps: f64) -> u32 {
    (bps as u32).clamp(ENCODER_BITRATE_MIN, ENCODER_BITRATE_MAX)
}

fn millis(duration: Duration) -> u32 {
    duration.as_millis().min(u128::from(u32::MAX)) as u32
}

#[cfg(test)]
mod tests;
