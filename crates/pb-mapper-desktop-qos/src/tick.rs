//! The tick: the frames it records, the window it closes, the rate-model
//! latch, and the step of bits per frame.
use super::*;

/// One bits-per-frame window: the worst untainted delay, the worst tainted
/// one, and the production counters it started from.
pub(super) struct RatioWindow {
    pub(super) started: Instant,
    pub(super) max_delay: Option<u32>,
    pub(super) max_tainted: Option<u32>,
    pub(super) produced: ProducedSnapshot,
}

impl RatioWindow {
    pub(super) fn new(started: Instant, produced: ProducedSnapshot) -> Self {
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
pub(super) struct TickBucket {
    pub(super) elapsed: Duration,
    pub(super) frames: u64,
    pub(super) unique: u64,
    pub(super) non_idr_frames: u64,
    pub(super) non_idr_bits: u64,
    /// The tick's non-IDR frames × the highest per-frame budget the encoder
    /// was given during the tick: a cut never makes the frames encoded before
    /// it look like an overshoot.
    pub(super) expected_bits: f64,
    /// The tick's time × the encoder bitrate at its end, × the non-IDR share
    /// of its frames: what an encoder that budgets per second spends on them.
    pub(super) rate_bits: f64,
    /// The pace at both ends of the tick was at most `LATCH_PACE_RATIO` ×
    /// nominal. A slot no tick has filled yet is not.
    pub(super) paced_low: bool,
}

impl TickBucket {
    pub(super) fn add(mut self, other: &Self) -> Self {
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
pub(super) struct LatchSpan {
    pub(super) buckets: [TickBucket; LATCH_TICKS],
    /// The slot the next tick's bucket replaces.
    pub(super) next: usize,
    pub(super) since: Instant,
    pub(super) produced: ProducedSnapshot,
    pub(super) pace: u32,
    /// The highest per-frame budget in force since the tick under way began:
    /// every change of bits per frame raises it (`Qos::set_bpf`).
    pub(super) peak_budget: f64,
}

impl LatchSpan {
    pub(super) fn new(since: Instant, pace: u32, budget: f64) -> Self {
        Self {
            buckets: [TickBucket::default(); LATCH_TICKS],
            next: 0,
            since,
            produced: ProducedSnapshot::default(),
            pace,
            peak_budget: budget,
        }
    }

    pub(super) fn push(&mut self, bucket: TickBucket) {
        if let Some(slot) = self.buckets.get_mut(self.next) {
            *slot = bucket;
        }
        self.next = (self.next + 1) % LATCH_TICKS;
    }

    /// The buckets, newest first.
    pub(super) fn newest(&self) -> impl Iterator<Item = &TickBucket> {
        // The slots before `next` were filled last, those from it before them.
        let (recent, earlier) = self.buckets.split_at(self.next.min(LATCH_TICKS));
        earlier.iter().chain(recent).rev()
    }

    /// The span's totals.
    pub(super) fn total(&self) -> TickBucket {
        let start = TickBucket {
            paced_low: true,
            ..TickBucket::default()
        };
        self.buckets.iter().fold(start, TickBucket::add)
    }
}

impl Qos {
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

    /// Close the tick's bucket, whatever the rate model; `false` when the
    /// tick was too short to read a pace from, which the next takes in. The
    /// expected bits are integrated tick by tick at the highest per-frame
    /// budget the encoder was given during each, so a cut never compares the
    /// frames encoded before it with the budget after it.
    pub(super) fn record_tick(&mut self, now: Instant, produced: ProducedSnapshot) -> bool {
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
    pub(super) fn latch(&mut self) {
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
    pub(super) fn close_window(&mut self, now: Instant, produced: ProducedSnapshot) {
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
    pub(super) fn step_bpf(&mut self, max_delay: u32, dynamic: bool, now: Instant) {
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

    pub(super) fn clamp_bpf(&self, bpf: f64) -> f64 {
        let p = preset(self.preset);
        bpf.clamp(p.bpf_floor * self.pixel_scale, p.bpf_max * self.pixel_scale)
    }

    /// Every change of bits per frame goes through here, so the latch knows
    /// the highest budget the encoder was given during each tick.
    pub(super) fn set_bpf(&mut self, bpf: f64) {
        self.bpf = bpf;
        self.span.peak_budget = self.span.peak_budget.max(self.nominal_budget());
    }
}
