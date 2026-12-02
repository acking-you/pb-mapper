//! Probes: their schedule, their echoes, the one-way delay they show, the
//! baseline it is measured from, and the pace the delay gives.
use super::*;

/// A rebase of the probes' baseline: `offset` above it, until their own base
/// reaches `level` (round trips) or their samples fall below half the offset.
#[derive(Clone, Copy, Debug)]
pub(super) struct Rebase {
    pub(super) offset: Duration,
    pub(super) level: Duration,
}

pub(super) struct Probe {
    pub(super) nonce: u64,
    pub(super) sent: Instant,
    pub(super) tainted: bool,
}

impl Qos {
    /// Two receipt cuts left the queue where it was: the route is longer. The
    /// probes' baseline moves up by as much as the receipts' did, at most
    /// `REBASE_MAX`.
    pub(super) fn rebase_to(&mut self, least: Duration) {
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
    pub(super) fn set_rebase(&mut self, rebase: Option<Rebase>) {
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
    pub(super) fn adapt(&mut self, adaptation: Adaptation, now: Instant) {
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
    pub(super) fn probe_interval(&self) -> Duration {
        if self.short_path() {
            FAST_PROBE_INTERVAL
        } else {
            PROBE_INTERVAL
        }
    }

    pub(super) fn short_path(&self) -> bool {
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

    /// The median of the recent untainted RTTs above the baseline, or with
    /// arrival times of their queues toward the viewer; of two, the lower.
    /// One stalled probe among them moves it not at all. A rebase raises the
    /// baseline.
    pub(super) fn delay_ms(&self) -> Option<u32> {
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
    pub(super) fn control_fps(
        &mut self,
        delay: u32,
        raw: u32,
        witnessed: bool,
        owned: bool,
        now: Instant,
    ) {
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
}
