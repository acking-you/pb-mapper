use super::*;

fn limits(max_fps: u32) -> VideoLimits {
    VideoLimits {
        max_width: 1920,
        max_height: 1080,
        max_fps,
    }
}

/// An H.264 session on Balanced at 1080p60, its preset's own ceiling.
fn balanced(now: Instant) -> Qos {
    Qos::new(
        limits(60),
        VideoCodec::H264,
        QualityPreset::Balanced,
        false,
        RateModel::Nominal,
        None,
        now,
    )
}

/// One probe round trip of `rtt_ms`, sent at `at`, with the receipts'
/// queue at its echo.
fn sample_with(qos: &mut Qos, at: Instant, rtt_ms: u64, tainted: bool, ack_queue_ms: u64) {
    let nonce = qos.probe_due(at).unwrap_or(qos.next_nonce);
    qos.probe_sent(nonce, at, tainted);
    qos.on_probe_echo(
        nonce,
        at + Duration::from_millis(rtt_ms),
        None,
        Some(Duration::from_millis(ack_queue_ms)),
    );
}

/// `(rtt_ms, forward_ms, ack_queue_ms)` probes every 250 ms from `t0`,
/// from a viewer that stamps arrival times: each probe's queue toward
/// it, and the receipts'; fps after each.
fn one_way_probes(qos: &mut Qos, t0: Instant, script: &[(u64, u64, u64)]) -> Vec<u32> {
    let mut at = t0;
    script
        .iter()
        .map(|&(rtt, forward, queue)| {
            let nonce = qos.probe_due(at).unwrap_or(qos.next_nonce);
            qos.probe_sent(nonce, at, false);
            qos.on_probe_echo(
                nonce,
                at + Duration::from_millis(rtt),
                Some(Duration::from_millis(forward)),
                Some(Duration::from_millis(queue)),
            );
            at += FAST_PROBE_INTERVAL;
            qos.fps
        })
        .collect()
}

/// One probe round trip of `rtt_ms`, sent at `at`, with no receipt queue.
fn sample(qos: &mut Qos, at: Instant, rtt_ms: u64, tainted: bool) {
    sample_with(qos, at, rtt_ms, tainted, 0);
}

/// `(rtt_ms, ack_queue_ms)` probes every 250 ms from `t0`; fps after each.
fn probes(qos: &mut Qos, t0: Instant, script: &[(u64, u64)]) -> Vec<u32> {
    let mut at = t0;
    script
        .iter()
        .map(|&(rtt, queue)| {
            sample_with(qos, at, rtt, false, queue);
            at += FAST_PROBE_INTERVAL;
            qos.fps
        })
        .collect()
}

/// A 20 to 40 ms link with no queue, for `count` probes.
fn calm(count: usize) -> impl Iterator<Item = (u64, u64)> {
    (0..count as u64).map(|n| (20 + 5 * (n % 5), 0))
}

fn idle() -> CreditView {
    CreditView {
        outstanding_frames: 0,
        outstanding_bytes: 0,
        idr_inflight: None,
        owed_since: None,
    }
}

/// How a test encoder sizes its frames.
#[derive(Clone, Copy, Debug)]
enum Budget {
    /// The per-frame budget it is given when the frame is encoded: the
    /// encoder bitrate over the nominal rate, as `slow_link`'s `Budget`.
    PerFrame,
    /// The encoder bitrate over the frames of a second, of which its
    /// pictures fill this share.
    PerSecond(f64),
    /// These bits whatever the bitrate: an encoder at its content floor.
    Fixed(f64),
}
/// An encoder that budgets per second and fills its budget.
const PER_SECOND: Budget = Budget::PerSecond(1.0);
impl Budget {
    /// The bits of each frame encoded now, at `rate` frames a second.
    fn bits(self, qos: &Qos, now: Instant, rate: f64) -> f64 {
        let encoder_bps = f64::from(qos.targets(now).encoder_bps);
        match self {
            Budget::PerFrame => encoder_bps / f64::from(qos.limits.max_fps),
            Budget::PerSecond(share) => share * encoder_bps / rate,
            Budget::Fixed(bits) => bits,
        }
    }
}

/// An encoder fed a QoS tick at a time: each tick it makes the frames of
/// the published pace, or of `rate` when set, every one unique and none an
/// IDR, sized by its budget at the targets then, and the controller then
/// ticks.
struct Ticks {
    now: Instant,
    produced: ProducedSnapshot,
    /// The fraction of a frame the next tick owes.
    owed: f64,
    /// Frames a second, when not the pace: pictures that change less often.
    rate: Option<f64>,
}
impl Ticks {
    fn new(now: Instant) -> Self {
        Self {
            now,
            produced: ProducedSnapshot::default(),
            owed: 0.0,
            rate: None,
        }
    }

    /// `frames` frames of `bits` each, `unique` of them unique, none an
    /// IDR, within the tick under way.
    fn produce(&mut self, frames: u64, unique: u64, bits: f64) {
        let produced = &mut self.produced;
        produced.frames += frames;
        produced.unique += unique;
        produced.non_idr_frames += frames;
        produced.non_idr_bytes += (frames as f64 * bits / 8.0) as u64;
    }

    /// The controller's tick, a QoS tick after the last.
    fn advance(&mut self, qos: &mut Qos) {
        self.now += QOS_TICK;
        qos.tick(self.now, &idle(), self.produced);
    }

    fn tick(&mut self, qos: &mut Qos, budget: Budget) {
        let rate = self
            .rate
            .unwrap_or_else(|| f64::from(qos.targets(self.now).pace_fps));
        let due = rate * QOS_TICK.as_secs_f64() + self.owed;
        let frames = due.floor();
        self.owed = due - frames;
        let bits = budget.bits(qos, self.now, rate);
        self.produce(frames as u64, frames as u64, bits);
        self.advance(qos);
    }

    fn run(&mut self, qos: &mut Qos, budget: Budget, ticks: usize) {
        for _ in 0..ticks {
            self.tick(qos, budget);
        }
    }

    /// When the session latched the timestamp model within `ticks`.
    fn latched(&mut self, qos: &mut Qos, budget: Budget, ticks: usize) -> Option<Instant> {
        (0..ticks).find_map(|_| {
            self.tick(qos, budget);
            (qos.rate_model == RateModel::Timestamp).then_some(self.now)
        })
    }
}

/// A receipt for each of `count` units of `bytes`, every `every_ms` from
/// `from_ms`, each delayed `delay_ms` from its write: what a host times.
fn receipts(qos: &mut Qos, t0: Instant, from_ms: u64, count: u64, every_ms: u64, delay_ms: u64) {
    for n in 0..count {
        let receipt = Receipt {
            delay: Duration::from_millis(delay_ms),
            bytes: 4250,
            behind_idr: false,
            arrival: None,
        };
        qos.on_receipt(
            Some(receipt),
            false,
            t0 + Duration::from_millis(from_ms + every_ms * n),
        );
    }
}

/// Balanced on a 20 ms path at its ceiling of 60, past the startup cap.
fn settled(t0: Instant) -> Qos {
    let mut qos = balanced(t0);
    probes(&mut qos, t0, &[(20, 0); 8]);
    qos
}

#[test]
fn gpu_output_dimensions_fit_renderer_without_upscaling() {
    assert_eq!(scaled_size(2560, 1440, 1920, 1080), (1920, 1080));
    assert_eq!(scaled_size(1280, 720, 1920, 1080), (1280, 720));
    assert_eq!(scaled_size(3440, 1440, 1920, 1080), (1920, 802));
    assert_eq!(scaled_size(1080, 1920, 1920, 1080), (606, 1080));
}

mod latch;
mod probes;
mod receipts;
mod start;
