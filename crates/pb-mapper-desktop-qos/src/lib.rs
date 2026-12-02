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

pub mod credit;
pub mod oneway;
pub mod outgoing;
mod presets;
mod probes;
mod receipt_rate;
mod receipts;
#[cfg(test)]
mod sim;
mod tick;

pub use self::presets::{ceiling_fps, scaled_size};
use self::{
    presets::*,
    probes::*,
    receipt_rate::{Inputs, Lift, ReceiptRate, ReceiptRateView, Verdict},
    receipts::*,
    tick::*,
};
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

const _: () = assert!(
    ordered(&QUALITY) && ordered(&BALANCED) && ordered(&SMOOTH),
    "clamp_bpf clamps between a preset's floor and max"
);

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
