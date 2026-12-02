//! Receipts: what the receipt-rate controller reads of them, and the cuts
//! and raises of bits per frame it asks for.
use super::*;

/// What the encoder spent per non-IDR frame over the newest ticks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Spending {
    pub(super) bits: f64,
    /// Above its budget and not falling toward it: an encoder at its content
    /// floor, or one that budgets per second at a reduced pace.
    pub(super) outspends: bool,
}

impl Qos {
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
    pub(super) fn receipt_inputs(&self, blocked: bool, now: Instant) -> Inputs {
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
    pub(super) fn spending(&self) -> Option<Spending> {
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
    pub(super) fn cut_to(&mut self, target: f64, now: Instant) {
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
    pub(super) fn raise_to(&mut self, lift: Lift, expected: f64, now: Instant) {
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
}
