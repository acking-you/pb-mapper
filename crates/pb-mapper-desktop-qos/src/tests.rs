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

#[test]
fn balanced_paces_at_its_ceiling_after_its_first_probe_on_any_path() {
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    let mut qos = balanced(t0);
    // Balanced at 60: 45 fps, capped at 15 × 2 for the first second.
    assert_eq!((qos.fps, qos.pace(t0)), (45, 30));
    // A flat 20 ms link: the first echo lifts fps to the ceiling, which
    // the startup cap still holds back for its second.
    let fps = probes(&mut qos, t0, &[(20, 0); 8]);
    assert!(fps.iter().all(|fps| *fps == 60), "{fps:?}");
    assert_eq!(qos.pace(at(999)), 30);
    assert_eq!(qos.pace(at(1000)), 60);
    // Such a path is probed every 250 ms.
    assert_eq!(qos.probe_due_at(at(1800)), Some(at(2000)));

    // A long path starts at the ceiling too, since the receipts cut
    // within a round trip if it cannot carry it; it is probed once a
    // second.
    let mut far = balanced(t0);
    sample(&mut far, t0, 350, false);
    assert_eq!(far.fps, 60);
    assert_eq!(far.probe_due_at(at(500)), Some(at(1000)));
    // A JPEG session never starts high: it paces at 8 at most anyway.
    let mut jpeg = Qos::new(
        limits(60),
        VideoCodec::Jpeg,
        QualityPreset::Balanced,
        false,
        RateModel::Nominal,
        None,
        t0,
    );
    sample(&mut jpeg, t0, 20, false);
    assert!(jpeg.fps < 60, "{}", jpeg.fps);
}

/// Thread C's cap at its encoder's throughput: the pace the controller
/// expects, reports, cuts from and budgets a timestamp encoder at takes
/// it, as it does the viewer's cap, while the pace thread C is asked for
/// does not, so that thread C can tell when its cap holds nothing back.
#[test]
fn the_encoder_cap_holds_the_expected_pace_but_not_the_asked_one() {
    let t0 = Instant::now();
    let mut qos = Qos::new(
        limits(120),
        VideoCodec::H264,
        QualityPreset::Balanced,
        true,
        RateModel::Timestamp,
        None,
        t0,
    );
    sample(&mut qos, t0, 20, false);
    let now = t0 + STARTUP_HOLD;
    assert_eq!(qos.targets(now).pace_fps, 120);
    qos.set_encoder_cap(Some(86));
    let (targets, view) = (qos.targets(now), qos.view(now));
    assert_eq!((targets.pace_fps, targets.min_fps), (120, 10));
    assert_eq!((view.pace_fps, view.encoder_cap), (86, Some(86)));
    assert_eq!(qos.pace_fps(now), 86);
    assert_eq!(qos.expected_bps(now), (qos.bpf * 86.0) as u64);
    assert_eq!(targets.encoder_bps, encoder_bitrate(qos.bpf * 86.0));
    // A cut to 85% of what the capped pace carries takes 15% of bits
    // per frame, not 39% as at the pace without the cap.
    let bpf = qos.bpf;
    qos.cut_to(0.85 * bpf * 86.0, now);
    assert!((qos.bpf - 0.85 * bpf).abs() < 1.0, "{} of {bpf}", qos.bpf);
    assert_eq!((qos.rate_fps, qos.pace(now)), (None, 86));
    qos.set_encoder_cap(None);
    assert_eq!((qos.pace(now), qos.targets(now).pace_fps), (120, 120));
}

#[test]
fn a_stalled_probe_never_more_than_halves_fps() {
    let t0 = Instant::now();
    let mut qos = balanced(t0);
    // A 600 ms stall that delays the receipts as well as the probe ...
    let stall = (600, 580);
    let mut script: Vec<_> = calm(8).collect();
    let single = script.len();
    script.push(stall);
    script.extend(calm(4));
    // ... and two of them one probe apart.
    let pair = script.len();
    script.extend([stall, (30, 0), stall]);
    let after = script.len();
    script.extend(calm(12));
    let fps = probes(&mut qos, t0, &script);

    assert_eq!(fps[single - 1], 60);
    // One moves nothing, though the receipts queued behind it.
    assert!(fps[single..pair].iter().all(|fps| *fps == 60), "{fps:?}");
    // Two move it, by half at most ...
    assert!(fps[pair..after].contains(&30), "{fps:?}");
    assert!(fps[pair..].iter().all(|fps| *fps >= 30), "{fps:?}");
    // ... and fps is back at the ceiling within 3 s.
    let back = fps[after..].iter().position(|fps| *fps == 60).unwrap();
    assert!(
        FAST_PROBE_INTERVAL * back as u32 <= Duration::from_secs(3),
        "{fps:?}"
    );
}

#[test]
fn a_sustained_queue_reaches_the_floor_within_two_samples() {
    let t0 = Instant::now();
    let mut qos = balanced(t0);
    let fps = probes(&mut qos, t0, &[(20, 0); 8]);
    assert_eq!(fps.last(), Some(&60));
    // 250 ms of queueing that no receipt reports: two probes in a row
    // are evidence enough, and the second is at Balanced's floor ...
    let start = t0 + FAST_PROBE_INTERVAL * 8;
    let fps = probes(&mut qos, start, &[(270, 0), (270, 0)]);
    assert_eq!(fps, [60, 10]);
    // ... and 600 ms takes it below, as RustDesk's steps do.
    let fps = probes(
        &mut qos,
        start + FAST_PROBE_INTERVAL * 2,
        &[(620, 0), (620, 0)],
    );
    assert_eq!(fps, [6, 2]);
}

#[test]
fn tainted_probes_unresponsiveness_baseline_and_output_clamps() {
    let t0 = Instant::now();
    let s = |n: u64| t0 + Duration::from_secs(n);
    let mut qos = balanced(t0);
    sample(&mut qos, s(1), 20, false);
    qos.fps = 40;

    // Tainted samples move the RTT window, never the controller.
    let history = qos.history.clone();
    sample(&mut qos, s(8), 900, true);
    assert_eq!((qos.fps, qos.history.clone()), (40, history));
    assert!(qos.view(s(8)).tainted);

    // Unresponsive: 2 fps output, the fps state untouched, and recovery
    // on the next receipt.
    let nonce = qos.next_nonce;
    qos.probe_sent(nonce, s(9), false);
    qos.tick(
        s(9) + Duration::from_millis(2100),
        &idle(),
        ProducedSnapshot::default(),
    );
    assert_eq!((qos.pace(s(12)), qos.fps), (UNRESPONSIVE_FPS, 40));
    qos.on_receipt(None, false, s(12));
    assert_eq!(qos.pace(s(12)), 40);
    // A late echo of the outstanding probe recovers it too, but its stale
    // RTT is not a sample.
    qos.tick(s(13), &idle(), ProducedSnapshot::default());
    assert!(qos.unresponsive);
    let samples = qos.rtt.len();
    qos.on_probe_echo(nonce, s(13), None, None);
    assert!(!qos.unresponsive && qos.rtt.len() == samples);
    // Receipts owed for 2 s count too; a receipt owed briefly does not.
    let owed = |since| CreditView {
        outstanding_frames: 1,
        owed_since: Some(since),
        ..idle()
    };
    qos.tick(s(14), &owed(s(13)), ProducedSnapshot::default());
    assert!(!qos.unresponsive);
    qos.tick(s(14), &owed(s(11)), ProducedSnapshot::default());
    assert!(qos.unresponsive);
    // A nonce that is not outstanding is ignored.
    qos.on_probe_echo(99, s(14), None, None);
    assert!(qos.unresponsive);

    // The baseline is the minimum over the last 60 s, and a new path
    // resets it.
    let mut qos = balanced(t0);
    sample(&mut qos, s(1), 5, false);
    assert_eq!(qos.base_rtt(), Some(DELAY_FLOOR));
    for n in 0..RTT_WINDOW.as_secs() {
        sample(&mut qos, s(2 + n), 40, false);
    }
    assert_eq!(qos.base_rtt(), Some(Duration::from_millis(40)));
    assert_eq!(qos.delay_ms(), Some(0));
    qos.reset_baseline();
    assert_eq!((qos.base_rtt(), qos.delay_ms()), (None, None));
    sample(&mut qos, s(70), 90, false);
    assert_eq!(
        (qos.base_rtt(), qos.delay_ms()),
        (Some(Duration::from_millis(90)), Some(0))
    );

    // The viewer cap and pause clamp the pace; resume restarts the
    // startup cap.
    qos.set_viewer_cap(24);
    assert_eq!(qos.pace(s(71)), 24);
    qos.set_viewer_cap(60);
    assert_eq!(qos.viewer_cap, None);
    qos.set_paused();
    assert_eq!(qos.targets(s(71)).pace_fps, 0);
    assert!(qos.targets(s(71)).paused);
    qos.resume(s(72));
    assert_eq!(qos.pace(s(72)), 30);
    assert_eq!(qos.pace(s(73)), qos.fps);

    // A JPEG session never paces above 8 fps.
    let jpeg = Qos::new(
        limits(60),
        VideoCodec::Jpeg,
        QualityPreset::Smooth,
        false,
        RateModel::Nominal,
        None,
        t0,
    );
    assert_eq!(jpeg.pace(s(2)), JPEG_MAX_FPS);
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

#[test]
fn receipts_cut_bits_per_frame_within_a_round_trip_and_keep_the_pace() {
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    let mut qos = balanced(t0);
    let fps = probes(&mut qos, t0, &[(20, 0); 8]);
    assert_eq!(fps.last(), Some(&60));
    assert_eq!(qos.targets(at(2000)).encoder_bps, 4_000_020);
    // 2 Mbit/s with 100 ms of queue above a 20 ms base: the first
    // receipts that show the busy rate cut to 85% of it, 1.7 Mbit/s, in
    // bits per frame at the pace of 60 ...
    receipts(&mut qos, t0, 2000, 10, 17, 120);
    let cut = 1_700_000.0 / 60.0;
    assert!((qos.bpf - cut).abs() < 1.0, "{}", qos.bpf);
    assert_eq!((qos.fps, qos.pace(at(2200)), qos.rate_fps), (60, 60, None));
    assert_eq!(qos.targets(at(2200)).encoder_bps, (cut * 60.0) as u32);
    assert_eq!(qos.adaptation, Adaptation::LoweringBitrate);
    let view = qos.receipt_view(at(2153));
    assert_eq!((view.cuts, view.episode), (1, true));
    // ... the byte window follows the busy rate while the episode lasts,
    // and the probe controller yields its fps cuts to the receipts.
    assert_eq!(qos.clamp_rate(at(2153)), Some(2_000_000));
    assert!(qos.receipts.owns(at(2153)));
    // The cut holds while the link still delivers what came before it:
    // nothing more in the next second's receipts at that rate.
    receipts(&mut qos, t0, 2170, 50, 17, 120);
    assert_eq!(qos.receipt_view(at(3000)).cuts, 1);
    // A JPEG session's receipts cut nothing.
    let mut jpeg = Qos::new(
        limits(60),
        VideoCodec::Jpeg,
        QualityPreset::Balanced,
        false,
        RateModel::Nominal,
        None,
        t0,
    );
    probes(&mut jpeg, t0, &[(20, 0); 8]);
    let before = jpeg.bpf;
    receipts(&mut jpeg, t0, 2000, 60, 17, 120);
    assert_eq!(
        (
            jpeg.bpf,
            jpeg.receipt_view(at(3000)).cuts,
            jpeg.clamp_rate(at(3000))
        ),
        (before, 0, None)
    );
    // A path change forgets the receipts, but not the session's cuts.
    qos.reset_baseline();
    assert_eq!(
        qos.receipt_view(at(3000)),
        ReceiptRateView {
            cuts: 1,
            ..ReceiptRateView::default()
        }
    );
}

/// A receipt raise to `to` bit/s, of bits per frame too.
fn lift(to: f64) -> Lift {
    Lift {
        to,
        pace_only: false,
    }
}

/// Balanced on a 20 ms path at its ceiling of 60, past the startup cap.
fn settled(t0: Instant) -> Qos {
    let mut qos = balanced(t0);
    probes(&mut qos, t0, &[(20, 0); 8]);
    qos
}

#[test]
fn a_cut_below_the_floor_caps_the_pace_from_the_delivery_rate_and_raises_lift_it_first() {
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    let mut qos = settled(t0);
    // 0.75 Mbit/s at 60: below Balanced's floor of 16 667 bits a frame,
    // which carries 45 FPS of it.
    qos.cut_to(45.0 * 16_667.0, at(2000));
    assert_eq!((qos.bpf, qos.rate_fps), (16_667.0, Some(45)));
    assert_eq!((qos.pace(at(2000)), qos.fps), (45, 60));
    assert_eq!(qos.adaptation, Adaptation::LoweringFps);
    // The encoder keeps its per-frame budget at the nominal rate.
    assert_eq!(qos.targets(at(2000)).encoder_bps, 1_000_020);
    // Below the preset's minimum the pace stays at it, and the probe
    // controller's RustDesk steps take over from there.
    qos.cut_to(100_000.0, at(2100));
    assert_eq!((qos.bpf, qos.rate_fps), (16_667.0, Some(10)));
    // A cut never raises the pace, nor bits per frame.
    qos.cut_to(900_000.0, at(2200));
    assert_eq!((qos.bpf, qos.rate_fps), (16_667.0, Some(10)));
    // Raises lift the pace first: 20% of 10 FPS is 12 ...
    qos.raise_to(lift(1.2 * qos.bpf * 10.0), qos.bpf * 10.0, at(2300));
    assert_eq!((qos.bpf, qos.rate_fps), (16_667.0, Some(12)));
    assert_eq!(qos.adaptation, Adaptation::Raising);
    // ... until it reaches the probes' fps, which clears the cap ...
    qos.raise_to(lift(6.0 * 12.0 * qos.bpf), 12.0 * qos.bpf, at(2400));
    assert_eq!(qos.rate_fps, None);
    assert_eq!(qos.bpf, 16_667.0);
    // ... and only then bits per frame, up to the preset's maximum.
    qos.raise_to(lift(2.0 * 60.0 * qos.bpf), 60.0 * qos.bpf, at(2500));
    assert!((qos.bpf - 33_334.0).abs() < 1.0, "{}", qos.bpf);
    qos.raise_to(lift(1e9), 60.0 * qos.bpf, at(2600));
    assert_eq!(qos.bpf, 133_333.0);
    // A new preset starts again without the cap.
    qos.cut_to(750_000.0, at(2700));
    qos.set_preset(QualityPreset::Smooth, at(2800), ProducedSnapshot::default());
    assert_eq!(qos.rate_fps, None);
}

#[test]
fn quality_cuts_bits_per_frame_to_half_its_start_then_the_pace_then_its_floor() {
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    let mut qos = Qos::new(
        limits(60),
        VideoCodec::H264,
        QualityPreset::Quality,
        false,
        RateModel::Nominal,
        None,
        t0,
    );
    probes(&mut qos, t0, &[(20, 0); 8]);
    // Quality at 30: 200 000 bits a frame, 6 Mbit/s.
    assert_eq!((qos.steady_pace(), qos.bpf), (30, 200_000.0));
    qos.cut_to(4_500_000.0, at(2000));
    assert_eq!((qos.bpf, qos.rate_fps), (150_000.0, None));
    // Half its start carries 20 FPS of 2 Mbit/s.
    qos.cut_to(2_000_000.0, at(2100));
    assert_eq!((qos.bpf, qos.rate_fps), (100_000.0, Some(20)));
    // Under its minimum of 8 FPS, bits per frame fall to the floor.
    qos.cut_to(600_000.0, at(2200));
    assert_eq!((qos.bpf, qos.rate_fps), (75_000.0, Some(8)));
    qos.cut_to(100_000.0, at(2300));
    assert_eq!((qos.bpf, qos.rate_fps), (50_000.0, Some(8)));
    // Raises take the same steps back: bits per frame to half the start
    // first, at the minimum pace ...
    qos.raise_to(lift(1e9), 8.0 * qos.bpf, at(2400));
    assert_eq!((qos.bpf, qos.rate_fps), (100_000.0, Some(8)));
    // ... then the pace.
    qos.raise_to(lift(2.0 * 8.0 * qos.bpf), 8.0 * qos.bpf, at(2500));
    assert_eq!((qos.bpf, qos.rate_fps), (100_000.0, Some(16)));
}

#[test]
fn the_probes_yield_fps_to_the_receipts_below_600_ms_while_they_own_the_queue() {
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    // Owned: two probes at 270 ms hold the frame rate ...
    let mut qos = settled(t0);
    qos.control_fps(270, 270, true, true, at(2000));
    qos.control_fps(270, 270, true, true, at(2250));
    assert_eq!(qos.fps, 60);
    // ... but at 600 ms or more the RustDesk steps cut whoever owns it.
    qos.control_fps(620, 620, true, true, at(2500));
    assert!(qos.fps < 60, "{}", qos.fps);
    // Not owned: the same two probes cut, as before.
    let mut qos = settled(t0);
    qos.control_fps(270, 270, true, false, at(2000));
    qos.control_fps(270, 270, true, false, at(2250));
    assert_eq!(qos.fps, 10);
    // A receipt cut owns the queue for 2 s, while receipts come.
    let mut qos = settled(t0);
    receipts(&mut qos, t0, 2000, 10, 17, 120);
    assert!(qos.receipts.owns(at(2170)));
    let fps = probes(&mut qos, at(2170), &[(270, 300), (270, 300)]);
    assert_eq!(fps, [60, 60]);
}

#[test]
fn a_rebase_moves_the_probes_baseline_until_their_own_catches_up() {
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    let mut qos = settled(t0);
    assert_eq!(qos.base_rtt(), Some(Duration::from_millis(20)));
    // The receipts rebased onto 140 ms: a route 120 ms longer.
    qos.rebase_to(Duration::from_millis(140));
    assert_eq!(qos.rebase_offset(), Duration::from_millis(120));
    // Its probes read no delay, so the frame rate climbs and holds.
    let fps = probes(&mut qos, at(2000), &[(140, 0); 4]);
    assert_eq!(fps, [60; 4]);
    assert_eq!(qos.delay_ms(), Some(0));
    assert_eq!(qos.view(at(3000)).rebase, Some(Duration::from_millis(120)));
    // A queue above the new baseline still shows.
    probes(&mut qos, at(3000), &[(240, 0); 3]);
    assert_eq!(qos.delay_ms(), Some(100));
    // A rebase is never more than `CUT_DELAY`.
    qos.rebase_to(Duration::from_millis(400));
    assert_eq!(qos.rebase_offset(), REBASE_MAX);
    // Probes back at the old base: the longer route is gone.
    probes(&mut qos, at(4000), &[(20, 0)]);
    assert!(qos.rebase.is_none());
    // The probes' own base rising to the rebased level ends it too.
    qos.rebase_to(Duration::from_millis(140));
    qos.rtt.clear();
    probes(&mut qos, at(5000), &[(140, 0)]);
    assert!(qos.rebase.is_none());
    // A path change, a resume and a new preset each end it.
    for reset in [0, 1, 2] {
        let mut qos = settled(t0);
        qos.rebase_to(Duration::from_millis(140));
        match reset {
            0 => qos.reset_baseline(),
            1 => qos.resume(at(3000)),
            _ => qos.set_preset(
                QualityPreset::Balanced,
                at(3000),
                ProducedSnapshot::default(),
            ),
        }
        assert!(qos.rebase.is_none(), "{reset}");
    }
}

#[test]
fn the_3s_window_leaves_bits_per_frame_to_the_receipts_while_they_come() {
    let t0 = Instant::now();
    let s = |n: u64| t0 + Duration::from_secs(n);
    let produced = |unique: u64| ProducedSnapshot {
        frames: unique,
        unique,
        ..ProducedSnapshot::default()
    };
    // A window with 250 ms of probe delay and measured receipts in it: no
    // step; a window whose receipts never span a standing window still
    // steps (`sparse_receipts_keep_probe_bitrate_cuts_active`).
    let mut qos = settled(t0);
    let before = qos.bpf;
    qos.control_fps(250, 250, true, false, s(2));
    receipts(&mut qos, t0, 2100, 3, 100, 22);
    qos.tick(s(3), &idle(), produced(100));
    assert_eq!(qos.bpf, before);
    // The next window has none: the step comes as before.
    qos.control_fps(250, 250, true, false, s(5));
    qos.tick(s(6), &idle(), produced(200));
    assert!((qos.bpf - 0.9 * before).abs() < 1.0, "{}", qos.bpf);
}

/// Balanced settled at the full pace and its floor of 16 667 bits a
/// frame, after three ticks in which the encoder made frames of `bits`
/// each: the first, which began at the budget before the cut, and two at
/// the floor.
fn at_the_floor(t0: Instant, bits: [f64; 3]) -> Qos {
    let mut qos = settled(t0);
    let now = t0 + Duration::from_millis(2000);
    qos.cut_to(60.0 * 16_667.0, now);
    assert_eq!((qos.bpf, qos.rate_fps), (16_667.0, None));
    let mut ticks = Ticks::new(now);
    for bits in bits {
        ticks.produce(15, 15, bits);
        ticks.advance(&mut qos);
    }
    qos
}

#[test]
fn a_cut_sizes_the_pace_by_what_the_host_measured_its_frames_cost() {
    let t0 = Instant::now();
    let now = t0 + Duration::from_secs(3);
    // An encoder that follows its budget: the pace carries the cut at
    // the floor, as without a measure.
    let mut qos = at_the_floor(t0, [16_667.0; 3]);
    qos.cut_to(30.0 * 16_667.0, now);
    assert_eq!(qos.rate_fps, Some(30));
    // One at its content floor, 1.8 × the budget in each tick: a lower
    // budget sheds nothing, so the pace carries what its frames cost, and
    // the receipts are told what it sends.
    let mut qos = at_the_floor(t0, [30_000.0; 3]);
    let inputs = qos.receipt_inputs(false, now);
    assert_eq!(inputs.sent_bps, 60.0 * 30_000.0);
    assert_eq!(inputs.floor_bps, 10.0 * 30_000.0);
    qos.cut_to(1_000_000.0, now);
    assert_eq!((qos.bpf, qos.rate_fps), (16_667.0, Some(33)));
    // Such a measure at most halves the pace a cut: frames three times
    // their budget would carry 20 FPS of 1 Mbit/s.
    let mut qos = at_the_floor(t0, [50_000.0; 3]);
    qos.cut_to(1_000_000.0, now);
    assert_eq!(qos.rate_fps, Some(30));
    // A VBV whose excess falls toward its budget is still following it:
    // its frames are taken at the budget.
    let mut qos = at_the_floor(t0, [60_000.0, 50_000.0, 33_000.0]);
    assert_eq!(qos.receipt_inputs(false, now).sent_bps, 60.0 * 16_667.0);
    qos.cut_to(30.0 * 16_667.0, now);
    assert_eq!(qos.rate_fps, Some(30));
    // A light picture's frames cost far less than the budget: a cut of
    // 15% of what it sends takes 15% of its pace, not most of it.
    let mut qos = at_the_floor(t0, [2400.0; 3]);
    assert_eq!(qos.receipt_inputs(false, now).sent_bps, 60.0 * 2400.0);
    qos.cut_to(0.85 * 60.0 * 2400.0, now);
    assert_eq!(qos.rate_fps, Some(51));
    // Frames from before a cut, above the budget now, are no measure.
    let mut qos = settled(t0);
    let mut ticks = Ticks::new(t0 + Duration::from_millis(2000));
    for _ in 0..2 {
        ticks.produce(15, 15, 66_667.0);
        ticks.advance(&mut qos);
    }
    qos.cut_to(60.0 * 16_667.0, ticks.now);
    assert_eq!(qos.spending(), None);
    qos.cut_to(30.0 * 16_667.0, ticks.now);
    assert_eq!(qos.rate_fps, Some(30));
}

#[test]
fn a_light_pictures_raise_lifts_only_the_pace_cap() {
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    let light = |to: f64| Lift {
        to,
        pace_only: true,
    };
    let mut qos = settled(t0);
    qos.cut_to(30.0 * 16_667.0, at(2000));
    assert_eq!((qos.bpf, qos.rate_fps), (16_667.0, Some(30)));
    qos.raise_to(light(2.0 * 30.0 * qos.bpf), 30.0 * qos.bpf, at(2100));
    assert_eq!((qos.bpf, qos.rate_fps), (16_667.0, None));
    qos.raise_to(light(1e9), 60.0 * qos.bpf, at(2200));
    assert_eq!(qos.bpf, 16_667.0);
    // Quality below its cut floor lifts the cap before bits per frame.
    let mut qos = Qos::new(
        limits(60),
        VideoCodec::H264,
        QualityPreset::Quality,
        false,
        RateModel::Nominal,
        None,
        t0,
    );
    probes(&mut qos, t0, &[(20, 0); 8]);
    qos.cut_to(100_000.0, at(2000));
    assert_eq!((qos.bpf, qos.rate_fps), (50_000.0, Some(8)));
    qos.raise_to(light(2.0 * 8.0 * qos.bpf), 8.0 * qos.bpf, at(2100));
    assert_eq!((qos.bpf, qos.rate_fps), (50_000.0, Some(16)));
}

#[test]
fn a_rebase_counts_a_generation_only_when_its_offset_changes() {
    let t0 = Instant::now();
    let mut qos = settled(t0);
    assert_eq!(qos.rebase_state(), (0, Duration::ZERO));
    qos.rebase_to(Duration::from_millis(140));
    assert_eq!(qos.rebase_state(), (1, Duration::from_millis(120)));
    qos.rebase_to(Duration::from_millis(140));
    assert_eq!(qos.rebase_state().0, 1);
    qos.reset_baseline();
    assert_eq!(qos.rebase_state(), (2, Duration::ZERO));
    qos.reset_baseline();
    assert_eq!(qos.rebase_state().0, 2);
}

#[test]
fn a_change_is_reported_for_a_second_before_a_probe_reports_steady() {
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    let mut qos = settled(t0);
    qos.cut_to(2_000_000.0, at(2000));
    assert_eq!(qos.adaptation, Adaptation::LoweringBitrate);
    // A probe that changes nothing does not hide the cut ...
    qos.control_fps(60, 60, false, false, at(2500));
    assert_eq!(qos.view(at(2500)).adaptation, Adaptation::LoweringBitrate);
    // ... until it has been reported for a second.
    qos.control_fps(60, 60, false, false, at(3001));
    assert_eq!(qos.view(at(3001)).adaptation, Adaptation::Steady);
}
/// A round trip under `DELAY_FLOOR` counts as the floor, which hides
/// the first part of any queue on such a path; the one-way delay hides
/// as much, so a queue toward the viewer moves the controller alike.
#[test]
fn a_path_under_the_floor_hides_as_much_of_a_queue_one_way() {
    let t0 = Instant::now();
    let mut rtt = balanced(t0);
    let mut one_way = balanced(t0);
    one_way.use_one_way();
    // A 2 ms path, then 154 ms queued toward the viewer, twice.
    probes(&mut rtt, t0, &[(2, 0), (2, 0), (156, 0), (156, 0)]);
    one_way_probes(
        &mut one_way,
        t0,
        &[(2, 0, 0), (2, 0, 0), (156, 154, 0), (156, 154, 0)],
    );
    assert_eq!(rtt.floor_gap(), Duration::from_millis(8));
    assert_eq!(rtt.delay_ms(), Some(146));
    assert_eq!(one_way.delay_ms(), rtt.delay_ms());
    assert_eq!(one_way.fps, rtt.fps);
    assert_eq!(rtt.base_rtt(), Some(DELAY_FLOOR));
}

/// With arrival times, a queue on the viewer's uplink alone (the round
/// trip 300 ms longer, nothing queued toward the viewer) never cuts, and
/// one toward it cuts as a round trip's did.
#[test]
fn a_reverse_only_delay_never_cuts_and_a_forward_one_does() {
    let t0 = Instant::now();
    let mut qos = balanced(t0);
    qos.use_one_way();
    let fps = one_way_probes(&mut qos, t0, &[(20, 0, 0); 8]);
    assert_eq!(fps.last(), Some(&60));
    let start = t0 + FAST_PROBE_INTERVAL * 8;
    let fps = one_way_probes(&mut qos, start, &[(330, 2, 0); 12]);
    assert!(fps.iter().all(|fps| *fps == 60), "{fps:?}");
    assert_eq!(qos.delay_ms(), Some(2));
    assert_eq!(qos.base_rtt(), Some(Duration::from_millis(20)));
    assert_eq!(qos.last_rtt, Some(Duration::from_millis(330)));
    // 250 ms toward the viewer, twice: Balanced's floor, as the round
    // trip took it there (`a_sustained_queue_reaches_the_floor_...`).
    let start = start + FAST_PROBE_INTERVAL * 12;
    let fps = one_way_probes(&mut qos, start, &[(580, 250, 0), (580, 250, 0)]);
    assert_eq!(fps, [60, 10]);
    // A stamp that was no sample moves nothing, but the echo counts.
    let at = start + FAST_PROBE_INTERVAL * 2;
    let nonce = qos.next_nonce;
    qos.probe_sent(nonce, at, false);
    qos.on_probe_echo(nonce, at + Duration::from_millis(20), None, None);
    assert_eq!((qos.fps, qos.delay_ms()), (10, Some(250)));
    assert!(qos.outstanding.is_none());

    // A queue on the uplink past `IO_TIMEOUT` makes every round trip too
    // long to sample, while the way toward the viewer is still timed: a
    // queue there still cuts, and the baseline stays as it was.
    let mut qos = balanced(t0);
    qos.use_one_way();
    one_way_probes(&mut qos, t0, &[(20, 0, 0); 8]);
    let samples = qos.rtt.len();
    let start = t0 + FAST_PROBE_INTERVAL * 8;
    let fps = one_way_probes(&mut qos, start, &[(3_520, 2, 0); 4]);
    assert!(fps.iter().all(|fps| *fps == 60), "{fps:?}");
    let start = start + FAST_PROBE_INTERVAL * 4;
    let fps = one_way_probes(&mut qos, start, &[(3_770, 250, 0), (3_770, 250, 0)]);
    assert_eq!(fps, [60, 10]);
    assert_eq!(qos.rtt.len(), samples);
    assert_eq!(qos.last_rtt, Some(Duration::from_millis(20)));
    // Timed by round trips alone, those echoes are no samples at all.
    let mut rtt = balanced(t0);
    probes(&mut rtt, t0, &[(20, 0); 8]);
    let fps = probes(&mut rtt, start, &[(3_770, 0); 2]);
    assert_eq!(fps, [60, 60]);

    // The receipts' controller reads the same queues, on the viewer's
    // clock: receipts the uplink bunches and holds 300 ms, of units that
    // waited for nothing toward the viewer, cut nothing ...
    let mut qos = balanced(t0);
    qos.use_one_way();
    one_way_probes(&mut qos, t0, &[(20, 0, 0); 8]);
    let start = qos.bpf;
    let receipt = |arrived_ms: u64, forward_ms: u64| Receipt {
        delay: Duration::from_millis(330),
        bytes: 4250,
        behind_idr: false,
        arrival: Some(crate::credit::Arrival {
            at: Duration::from_millis(arrived_ms),
            forward_queue: Duration::from_millis(forward_ms),
        }),
    };
    let host = |n: u64| t0 + Duration::from_millis(2000 + 51 * (n / 3) + n % 3);
    for n in 0..60 {
        qos.on_receipt(Some(receipt(5_000 + 17 * n, 0)), false, host(n));
    }
    let view = qos.receipt_view(host(59));
    assert_eq!(
        (view.standing, view.cuts),
        (Some(Duration::ZERO), 0),
        "{view:?}"
    );
    assert_eq!(qos.bpf, start);
    // ... while 2 Mbit/s with 100 ms of queue toward the viewer does.
    for n in 60..120 {
        qos.on_receipt(Some(receipt(5_000 + 17 * n, 100)), false, host(n));
    }
    let view = qos.receipt_view(host(119));
    assert_eq!(view.busy_bps, Some(2_000_000), "{view:?}");
    assert_eq!(view.cuts, 1, "{view:?}");
    assert!(qos.bpf < start, "{}", qos.bpf);
    // A receipt whose stamp was no sample is left out.
    qos.on_receipt(
        Some(Receipt {
            arrival: None,
            ..receipt(0, 0)
        }),
        false,
        host(120),
    );
    assert_eq!(qos.receipt_view(host(120)), view);
}

/// A Balanced H.264 session at 1080p60 accepted at `now`, after the
/// session its transport ended last left `previous`.
fn balanced_after(previous: ClosingRate, now: Instant) -> Qos {
    Qos::new(
        limits(60),
        VideoCodec::H264,
        QualityPreset::Balanced,
        false,
        RateModel::Nominal,
        Some(previous),
        now,
    )
}

/// A session its transport ended starts the next of its preset no higher
/// than the bits per frame it ended at, relative to 1080p, for 2 min after
/// it ended on both clocks: never above the preset's start, never for
/// another preset or JPEG, and with the frame rate the preset always
/// starts at.
#[test]
fn a_closing_rate_only_lowers_its_presets_start_for_two_minutes() {
    let t0 = Instant::now();
    let after = |elapsed: Duration| t0 + elapsed;
    let uhd = VideoLimits {
        max_width: 3840,
        max_height: 2160,
        max_fps: 60,
    };
    let scale = 4f64.powf(0.75);
    // A 4K session at Balanced's floor ends: it leaves the floor at 1080p.
    let mut ended = Qos::new(
        uhd,
        VideoCodec::H264,
        QualityPreset::Balanced,
        false,
        RateModel::Nominal,
        None,
        t0,
    );
    ended.set_bpf(ended.clamp_bpf(16_667.0 * scale));
    let record = ended.closing_rate(t0).unwrap();
    assert_eq!(record.preset, QualityPreset::Balanced);
    assert!((record.bpf - 16_667.0).abs() < 1e-6, "{}", record.bpf);
    // 2 min on the wall clock too, which a Mac's `Instant` is not while
    // it sleeps.
    let wall = |ms: u64| record.start(QualityPreset::Balanced, t0, record.ended_unix_ms + ms);
    assert_eq!(wall(120_000), Some(record.bpf));
    assert_eq!(wall(120_001), None);
    let slept = ClosingRate {
        ended_unix_ms: pb_mapper_core::time::unix_millis() - 121_000,
        ..record
    };
    assert_eq!(balanced_after(slept, t0).bpf, 66_667.0);

    // Up to 2 min later a 1080p session of that preset starts there; its
    // encoder is asked for the floor's 1 Mbit/s, its first tick weighs
    // frames at that budget, and its frame rate starts as Balanced's does.
    for elapsed in [Duration::ZERO, Duration::from_secs(60), START_MEMORY] {
        let qos = balanced_after(record, after(elapsed));
        assert!(
            (qos.bpf - 16_667.0).abs() < 1e-6,
            "{elapsed:?}: {}",
            qos.bpf
        );
        assert_eq!(qos.targets(after(elapsed)).encoder_bps, 1_000_020);
        assert_eq!(qos.span.peak_budget, qos.nominal_budget());
        assert_eq!((qos.fps, qos.start_high), (45, true));
    }
    // A 4K session starts at 4K's share of it, which the size the encoder
    // makes rescales as it does any start.
    let mut native = Qos::new(
        uhd,
        VideoCodec::H264,
        QualityPreset::Balanced,
        false,
        RateModel::Nominal,
        Some(record),
        t0,
    );
    assert!(
        (native.bpf - 16_667.0 * scale).abs() < 1e-6,
        "{}",
        native.bpf
    );
    native.set_video_size(1920, 1080);
    assert!((native.bpf - 16_667.0).abs() < 1e-6, "{}", native.bpf);

    // Later than that, or for another preset, the preset's start stands.
    let late = balanced_after(record, after(START_MEMORY + Duration::from_millis(1)));
    assert_eq!(late.bpf, 66_667.0);
    let quality = Qos::new(
        limits(60),
        VideoCodec::H264,
        QualityPreset::Quality,
        false,
        RateModel::Nominal,
        Some(record),
        t0,
    );
    assert_eq!(quality.bpf, 200_000.0);
    // A session that ended above the start never raises it, and one just
    // below lowers it only as far as it ended.
    let high = ClosingRate {
        bpf: 133_333.0,
        ..record
    };
    assert_eq!(balanced_after(high, t0).bpf, 66_667.0);
    let near = ClosingRate {
        bpf: 60_000.0,
        ..record
    };
    assert_eq!(balanced_after(near, t0).bpf, 60_000.0);
    // A JPEG session's bits per frame size none of its pictures: it
    // neither takes a record nor leaves one.
    let jpeg = Qos::new(
        limits(60),
        VideoCodec::Jpeg,
        QualityPreset::Balanced,
        false,
        RateModel::Nominal,
        Some(record),
        t0,
    );
    assert_eq!((jpeg.bpf, jpeg.closing_rate(t0)), (66_667.0, None));
}

/// A start a record lowered climbs back to the preset's start through
/// the receipts until the first queue, and the session leaves no record
/// until its own link moves its rate: an echo never renews the end of
/// the one it started from.
#[test]
fn a_lowered_start_climbs_back_and_leaves_no_echo() {
    let t0 = Instant::now();
    let record = ClosingRate {
        preset: QualityPreset::Balanced,
        bpf: 16_667.0,
        ended: t0,
        ended_unix_ms: pb_mapper_core::time::unix_millis(),
    };
    let late = t0 + STARTUP_HOLD + RESTORE_HOLD;
    let restore = |qos: &Qos| qos.receipt_inputs(false, late).restore_bps;
    // Without a record, nothing to climb back to, and the session's rate
    // is its own from the start.
    let fresh = balanced(t0);
    assert_eq!(restore(&fresh), None);
    assert!(fresh.closing_rate(t0).is_some());
    // With one, the receipts climb toward Balanced's start at the pace,
    // once the pace has run uncapped for `RESTORE_HOLD`.
    let mut qos = balanced_after(record, t0);
    assert_eq!(qos.receipt_inputs(false, late - QOS_TICK).restore_bps, None);
    assert_eq!(restore(&qos), Some(66_667.0 * 45.0));
    assert_eq!(qos.closing_rate(t0 + START_MEMORY), None);
    // A raise is the session's own: it closes at what it reached.
    qos.raise_to(
        Lift {
            to: 20_000.0 * 30.0,
            pace_only: false,
        },
        16_667.0 * 30.0,
        t0,
    );
    let raised = qos.closing_rate(t0).unwrap();
    assert!((raised.bpf - 20_000.0).abs() < 1e-6, "{raised:?}");
    assert!(restore(&qos).is_some());
    // Back at the start, it climbs as any session does.
    qos.raise_to(
        Lift {
            to: 66_667.0 * 30.0,
            pace_only: false,
        },
        20_000.0 * 30.0,
        t0,
    );
    assert_eq!(restore(&qos), None);
    // A queue ends the climb, even one at the floor that cuts nothing,
    // and makes the rate it closes at its own.
    let mut cut = balanced_after(record, t0);
    cut.cut_to(1_000_000.0, t0);
    assert_eq!(restore(&cut), None);
    assert!(
        cut.closing_rate(t0)
            .is_some_and(|rate| (rate.bpf - 16_667.0).abs() < 1e-6)
    );
    // So does a probes' step down, and a preset change.
    let mut stepped = balanced_after(record, t0);
    stepped.step_bpf(200, false, t0);
    assert_eq!(restore(&stepped), None);
    assert!(stepped.closing_rate(t0).is_some());
    let mut changed = balanced_after(record, t0);
    changed.set_preset(QualityPreset::Smooth, t0, ProducedSnapshot::default());
    assert_eq!(restore(&changed), None);
    assert!(changed.closing_rate(t0).is_some());
}

#[test]
fn gpu_output_dimensions_fit_renderer_without_upscaling() {
    assert_eq!(scaled_size(2560, 1440, 1920, 1080), (1920, 1080));
    assert_eq!(scaled_size(1280, 720, 1920, 1080), (1280, 720));
    assert_eq!(scaled_size(3440, 1440, 1920, 1080), (1920, 802));
    assert_eq!(scaled_size(1080, 1920, 1920, 1080), (606, 1080));
}

#[test]
fn bits_per_frame_steps_and_one_way_latch() {
    let t0 = Instant::now();
    let s = |n: u64| t0 + Duration::from_secs(n);
    let mut qos = balanced(t0);
    // 4 Mbit/s at 60 fps; the per-frame-budget encoder gets bpf × nominal.
    assert_eq!(qos.bpf, 66_667.0);
    assert_eq!(qos.targets(s(2)).encoder_bps, 4_000_020);
    // Bits per frame follow the encoded pixels to the power 0.75, within
    // 0.4 and 3: a 4K picture gets 2.83 times 1080p's. Quality at a frame
    // rate the user chose has that rate for its ceiling, and its encoder
    // gets more than the 40 Mbit/s an encoder was once clamped at.
    let uhd = VideoLimits {
        max_width: 3840,
        max_height: 2160,
        max_fps: 120,
    };
    let chosen = Qos::new(
        uhd,
        VideoCodec::H265,
        QualityPreset::Quality,
        true,
        RateModel::Nominal,
        None,
        t0,
    );
    assert!((chosen.bpf - 200_000.0 * 4f64.powf(0.75)).abs() < 1.0);
    assert_eq!(chosen.ceiling_fps, 120);
    assert!(chosen.targets(s(2)).encoder_bps > 67_000_000);
    let auto = Qos::new(
        uhd,
        VideoCodec::H265,
        QualityPreset::Quality,
        false,
        RateModel::Nominal,
        None,
        t0,
    );
    assert_eq!(auto.ceiling_fps, 30);
    assert_eq!((pixel_scale(7680, 4320), pixel_scale(640, 360)), (3.0, 0.4));
    // The same bounds on a 1080p display encode 1080p: told so before the
    // first unit, the first IDR is budgeted for that, not for the bounds,
    // and a first unit of another size still corrects the budget.
    let mut native = Qos::new(
        VideoLimits { max_fps: 60, ..uhd },
        VideoCodec::H264,
        QualityPreset::Balanced,
        false,
        RateModel::Nominal,
        None,
        t0,
    );
    let (width, height) = scaled_size(1920, 1080, uhd.max_width, uhd.max_height);
    native.set_video_size(width, height);
    assert!((native.bpf - 66_667.0).abs() < 1.0);
    native.set_video_size(3840, 2160);
    assert!((native.bpf - 66_667.0 * 4f64.powf(0.75)).abs() < 1.0);
    let produced = |unique: u64, non_idr_frames: u64, non_idr_bytes: u64| ProducedSnapshot {
        frames: unique,
        unique,
        keyframes: 0,
        non_idr_frames,
        non_idr_bytes,
    };

    // The first untainted sample steps at once; a quiet link changes
    // nothing without moving content.
    sample(&mut qos, s(0), 20, false);
    assert_eq!(qos.bpf, 66_667.0);
    // A window with moving content and a quiet link rises by at most
    // 150 kbit/s at the current pace.
    sample(&mut qos, s(1), 20, false);
    qos.tick(s(3), &idle(), produced(100, 0, 0));
    let pace = f64::from(qos.pace(s(3)));
    assert!(
        (qos.bpf - (66_667.0 + 150_000.0 / pace)).abs() < 1e-6,
        "{}",
        qos.bpf
    );
    // A static window holds.
    let held = qos.bpf;
    sample(&mut qos, s(4), 20, false);
    qos.tick(s(6), &idle(), produced(103, 0, 0));
    assert_eq!(qos.bpf, held);
    // A window without an untainted sample holds too.
    qos.tick(s(9), &idle(), produced(200, 0, 0));
    assert_eq!(qos.bpf, held);
    // 250 ms of queueing: ×0.90, moving content or not.
    sample(&mut qos, s(10), 20, false);
    qos.control_fps(250, 250, true, false, s(10));
    qos.tick(s(12), &idle(), produced(200, 0, 0));
    assert!((qos.bpf - held * 0.90).abs() < 1e-6);
    // Only probes behind IDRs: a quick IDR holds, even with moving
    // content ...
    let lowered = qos.bpf;
    sample(&mut qos, s(12), 60, true);
    qos.tick(s(15), &idle(), produced(300, 0, 0));
    assert_eq!(qos.bpf, lowered);
    // ... and IDRs that take over a second to cross step bits per frame
    // down, which shrinks them.
    sample(&mut qos, s(15), 1220, true);
    qos.tick(s(18), &idle(), produced(400, 0, 0));
    assert!((qos.bpf - lowered * 0.80).abs() < 1e-6, "{}", qos.bpf);
    // The preset floor and max bound every step.
    for n in 0..40 {
        qos.control_fps(900, 900, true, false, s(21 + 3 * n));
        qos.tick(s(21 + 3 * n), &idle(), produced(400, 0, 0));
    }
    assert_eq!(qos.bpf, 16_667.0);
    let mut unique = 400;
    for n in 0..400 {
        unique += 100;
        qos.control_fps(0, 0, false, false, s(200 + 3 * n));
        qos.tick(s(200 + 3 * n), &idle(), produced(unique, 0, 0));
    }
    assert_eq!(qos.bpf, 133_333.0);

    // A preset switch restarts fps and bits per frame from the preset and
    // keeps the rate model.
    qos.rate_model = RateModel::Timestamp;
    qos.set_preset(QualityPreset::Quality, s(2000), produced(unique, 0, 0));
    assert_eq!(
        (qos.fps, qos.bpf, qos.rate_model),
        (24, 200_000.0, RateModel::Timestamp)
    );
    assert!(qos.window.max_delay.is_none());

    // The latch: at full pace an overshoot is no evidence ...
    let mut qos = balanced(t0);
    let bpf = qos.bpf;
    // A short path lifts Balanced to its ceiling.
    sample(&mut qos, t0, 20, false);
    let mut ticks = Ticks::new(t0);
    ticks.run(&mut qos, Budget::Fixed(2.0 * bpf), 40);
    assert_eq!(qos.rate_model, RateModel::Nominal);
    // ... nor is a per-frame budget at a lower pace ...
    qos.set_viewer_cap(30);
    ticks.run(&mut qos, Budget::PerFrame, 40);
    assert_eq!(qos.rate_model, RateModel::Nominal);
    // ... but a per-second budget at pace 30, twice the budget per frame,
    // latches the timestamp model, and the encoder bitrate then follows
    // pace.
    assert!(ticks.latched(&mut qos, PER_SECOND, 12).is_some());
    assert_eq!(qos.targets(ticks.now).encoder_bps, (qos.bpf * 30.0) as u32);
    // It never flips back.
    qos.set_viewer_cap(60);
    ticks.run(&mut qos, Budget::PerFrame, 40);
    assert_eq!(qos.rate_model, RateModel::Timestamp);

    // A backend that budgets per second starts there: from the start its
    // encoder gets bits per frame × the pace, and no window moves it.
    let mut qos = Qos::new(
        limits(60),
        VideoCodec::H264,
        QualityPreset::Balanced,
        false,
        RateModel::Timestamp,
        None,
        t0,
    );
    // A short path lifts Balanced to its ceiling.
    sample(&mut qos, s(0), 20, false);
    for pace in [60, 30, 10] {
        qos.set_viewer_cap(pace);
        let targets = qos.targets(s(2));
        assert_eq!(targets.pace_fps, pace);
        assert_eq!(targets.encoder_bps, (bpf * f64::from(pace)) as u32);
    }
    Ticks::new(t0).run(&mut qos, Budget::Fixed(4.0 * bpf), 40);
    assert_eq!(qos.view(s(10)).rate_model, RateModel::Timestamp);
}

/// A Balanced session on a short path, at its ceiling of 60.
fn short_path(t0: Instant) -> Qos {
    let mut qos = balanced(t0);
    sample(&mut qos, t0, 20, false);
    qos
}

/// An encoder that budgets per second, which the nominal model gives
/// `bits per frame × nominal`: at a quarter of the pace each frame gets four
/// budgets. The latch must find it within 2.5 s of the pace falling, not
/// after two 3 s windows.
#[test]
fn a_per_second_budget_latches_within_two_and_a_half_seconds() {
    let t0 = Instant::now();
    let mut qos = short_path(t0);
    let mut ticks = Ticks::new(t0);
    // At full pace both budgets agree: 10 s of it latch nothing.
    ticks.run(&mut qos, PER_SECOND, 40);
    assert_eq!(qos.rate_model, RateModel::Nominal);
    assert_eq!(qos.targets(ticks.now).pace_fps, 60);
    qos.set_viewer_cap(15);
    let capped = ticks.now;
    let latched = ticks.latched(&mut qos, PER_SECOND, 40);
    let after = latched.map(|latched| latched - capped);
    assert!(
        after.is_some_and(|after| after <= Duration::from_millis(2500)),
        "{after:?}"
    );
    // From then on the encoder gets bits per frame × the pace.
    assert_eq!(qos.targets(ticks.now).encoder_bps, (qos.bpf * 15.0) as u32);
}

/// A per-second encoder whose pictures fill only part of its budget still
/// sends that share of `nominal / pace` times what is expected. It latches
/// within 2.5 s above `LATCH_PACE_SHARE` of that ratio, and above
/// `LATCH_FLOOR_MAX` however low the pace.
#[test]
fn a_per_second_budget_part_filled_still_latches() {
    let t0 = Instant::now();
    // 1.5, 2.4, 3 and 3 times what is expected.
    for (cap, share) in [(30, 0.75), (15, 0.6), (10, 0.5), (5, 0.25)] {
        let mut qos = short_path(t0);
        let mut ticks = Ticks::new(t0);
        ticks.run(&mut qos, Budget::PerSecond(share), 40);
        qos.set_viewer_cap(cap);
        let capped = ticks.now;
        let after = ticks
            .latched(&mut qos, Budget::PerSecond(share), 40)
            .map(|latched| latched - capped);
        assert!(
            after.is_some_and(|after| after <= Duration::from_millis(2500)),
            "cap {cap}, share {share}: {after:?}"
        );
    }
}

/// A per-frame budget whose bits per frame are cut in the middle of each
/// 3 s window, as a controller that cuts on receipts moves them, and
/// raised at its end. Its frames before each cut, at the higher budget,
/// are no overshoot of the lower one.
#[test]
fn bits_per_frame_cuts_within_a_window_never_latch_a_per_frame_budget() {
    let t0 = Instant::now();
    let mut qos = short_path(t0);
    qos.set_viewer_cap(30);
    let mut ticks = Ticks::new(t0);
    let high = qos.bpf;
    for _ in 0..10 {
        ticks.run(&mut qos, Budget::PerFrame, 6);
        qos.set_bpf(qos.clamp_bpf(high / 2.0));
        ticks.run(&mut qos, Budget::PerFrame, 6);
        qos.set_bpf(high);
    }
    assert_eq!(qos.rate_model, RateModel::Nominal);
    // Cut at every tick to the floor, then raised again: never either.
    for _ in 0..10 {
        for _ in 0..8 {
            qos.set_bpf(qos.clamp_bpf(qos.bpf * 0.8));
            ticks.tick(&mut qos, Budget::PerFrame);
        }
        qos.set_bpf(high);
    }
    assert_eq!(qos.rate_model, RateModel::Nominal);
}

/// Bits per frame raised as a tick ends, as the 3 s window raises them,
/// and halved part-way through the next tick, as a cut on receipts would:
/// each tick holds frames from both sides of a cut. They are measured
/// against the higher budget, so a per-frame encoder never latches, though
/// both of the tick's ends saw only the lower one.
#[test]
fn a_cut_part_way_through_a_tick_never_latches_a_per_frame_budget() {
    let t0 = Instant::now();
    let mut qos = short_path(t0);
    qos.set_viewer_cap(30);
    let mut ticks = Ticks::new(t0);
    let high = qos.bpf;
    for _ in 0..40 {
        qos.set_bpf(high);
        let bits = Budget::PerFrame.bits(&qos, ticks.now, 30.0);
        ticks.produce(4, 4, bits);
        qos.set_bpf(qos.clamp_bpf(high / 2.0));
        let bits = Budget::PerFrame.bits(&qos, ticks.now, 30.0);
        ticks.produce(4, 4, bits);
        ticks.advance(&mut qos);
    }
    assert_eq!(qos.rate_model, RateModel::Nominal);
}

/// A viewer's cap set part-way through a tick: the frames before it came
/// at the full pace, so that tick is not paced low, and the latch needs
/// `LATCH_TICKS` ticks wholly at the lower pace after it. A cap lifted
/// part-way through a tick does not let that tick count either.
#[test]
fn a_tick_at_full_pace_at_either_end_never_counts_toward_the_latch() {
    let t0 = Instant::now();
    let mut qos = short_path(t0);
    let mut ticks = Ticks::new(t0);
    ticks.run(&mut qos, PER_SECOND, 40);
    assert_eq!(qos.targets(ticks.now).pace_fps, 60);
    let bits = PER_SECOND.bits(&qos, ticks.now, 60.0);
    ticks.produce(8, 8, bits);
    qos.set_viewer_cap(15);
    let bits = PER_SECOND.bits(&qos, ticks.now, 15.0);
    ticks.produce(2, 2, bits);
    ticks.advance(&mut qos);
    let mixed = ticks.now;
    let after = ticks
        .latched(&mut qos, PER_SECOND, 40)
        .map(|latched| latched - mixed);
    assert_eq!(after, Some(QOS_TICK * LATCH_TICKS as u32));

    let mut qos = short_path(t0);
    let mut ticks = Ticks::new(t0);
    ticks.run(&mut qos, PER_SECOND, 40);
    qos.set_viewer_cap(15);
    // The tick the cap came in, at 60 at its start, and seven wholly at
    // the lower pace ...
    ticks.run(&mut qos, PER_SECOND, LATCH_TICKS);
    assert_eq!(qos.rate_model, RateModel::Nominal);
    // ... then half a tick at it, the cap lifted, and half at 60.
    let bits = PER_SECOND.bits(&qos, ticks.now, 15.0);
    ticks.produce(2, 2, bits);
    qos.set_viewer_cap(60);
    let bits = PER_SECOND.bits(&qos, ticks.now, 60.0);
    ticks.produce(8, 8, bits);
    ticks.advance(&mut qos);
    ticks.run(&mut qos, PER_SECOND, 40);
    assert_eq!(qos.rate_model, RateModel::Nominal);
}

/// Pictures that come slower than the pace, as a screen that changes now
/// and then gives them, each span more motion: the mean pace is the
/// frames produced, so a per-frame encoder whose sparse frames sit at
/// 1.5 times their budget does not latch at a pace of 45. A per-second
/// encoder, whose frames then carry a third of a second each, does.
#[test]
fn sparse_pictures_are_held_to_their_own_rate() {
    let t0 = Instant::now();
    let session = |t0| {
        let mut qos = short_path(t0);
        qos.set_viewer_cap(45);
        qos
    };
    let mut qos = session(t0);
    let floor = 1.5 * qos.nominal_budget();
    let mut ticks = Ticks::new(t0);
    ticks.rate = Some(20.0);
    ticks.run(&mut qos, Budget::Fixed(floor), 40);
    assert_eq!(qos.rate_model, RateModel::Nominal);

    let mut qos = session(t0);
    let mut ticks = Ticks::new(t0);
    ticks.rate = Some(20.0);
    assert!(ticks.latched(&mut qos, PER_SECOND, 12).is_some());
}

/// A still picture, repeated, says nothing of how the encoder budgets:
/// fewer than six unique frames in the span latch nothing, however many
/// bits they carry. Here a change every other tick carries a per-second
/// budget's half second, and the repeats almost nothing.
#[test]
fn fewer_than_six_unique_frames_never_latch() {
    let t0 = Instant::now();
    let mut qos = short_path(t0);
    qos.set_viewer_cap(15);
    let mut ticks = Ticks::new(t0);
    for n in 0..40 {
        let budget = qos.nominal_budget();
        if n % 2 == 0 {
            ticks.produce(1, 1, 30.0 * budget);
            ticks.produce(3, 0, 0.05 * budget);
        } else {
            ticks.produce(4, 0, 0.05 * budget);
        }
        ticks.advance(&mut qos);
    }
    assert_eq!(qos.rate_model, RateModel::Nominal);
    // Once the picture moves, the same encoder latches.
    assert!(ticks.latched(&mut qos, PER_SECOND, 12).is_some());
}

/// A session tick can follow the last one early, after a late one: one
/// less than half a QoS tick after the last is folded into the next, so
/// the span still covers 2 s and a per-second budget latches no sooner.
#[test]
fn an_early_tick_is_folded_into_the_next() {
    let t0 = Instant::now();
    let mut qos = short_path(t0);
    let mut ticks = Ticks::new(t0);
    ticks.run(&mut qos, PER_SECOND, 40);
    qos.set_viewer_cap(15);
    let capped = ticks.now;
    let latched = (0..40).find_map(|_| {
        ticks.tick(&mut qos, PER_SECOND);
        let early = ticks.now + Duration::from_millis(10);
        qos.tick(early, &idle(), ticks.produced);
        (qos.rate_model == RateModel::Timestamp).then_some(ticks.now)
    });
    let after = latched.map(|latched| latched - capped);
    assert!(
        after.is_some_and(|after| after > LATCH_SPAN && after <= Duration::from_millis(2500)),
        "{after:?}"
    );
}

/// Bits per frame at the preset floor of a small picture ask for less than
/// the encoder bitrate's lower bound, which then gives each frame more: a
/// per-frame encoder that spends that budget is no overshoot.
#[test]
fn a_per_frame_budget_the_bitrate_bound_raised_never_latches() {
    let t0 = Instant::now();
    let mut qos = Qos::new(
        limits(30),
        VideoCodec::H264,
        QualityPreset::Smooth,
        false,
        RateModel::Nominal,
        None,
        t0,
    );
    qos.set_video_size(960, 540);
    qos.set_bpf(qos.clamp_bpf(0.0));
    assert_eq!(qos.targets(t0).encoder_bps, ENCODER_BITRATE_MIN);
    assert!(qos.nominal_budget() > 1.7 * qos.bpf, "{}", qos.bpf);
    qos.set_viewer_cap(15);
    Ticks::new(t0).run(&mut qos, Budget::PerFrame, 40);
    assert_eq!(qos.rate_model, RateModel::Nominal);
}

/// NVIDIA's H.264 MFT budgets per frame, but at a nominal 120 FPS and
/// 4 Mbit/s its pattern's frames at pace 5 reached 1.79 times their budget:
/// the moving picture's floor, not a per-second budget. Such an encoder
/// never latches, while one that budgets per second at the same pace,
/// 24 times over, still does.
#[test]
fn a_per_frame_encoder_at_its_content_floor_never_latches() {
    let t0 = Instant::now();
    let smooth = |t0| {
        let mut qos = Qos::new(
            limits(120),
            VideoCodec::H264,
            QualityPreset::Smooth,
            false,
            RateModel::Nominal,
            None,
            t0,
        );
        qos.set_viewer_cap(5);
        qos
    };
    let mut qos = smooth(t0);
    let floor = MEASURED_CONTENT_FLOOR * qos.nominal_budget();
    Ticks::new(t0).run(&mut qos, Budget::Fixed(floor), 120);
    assert_eq!(qos.rate_model, RateModel::Nominal);

    let mut qos = smooth(t0);
    assert!(Ticks::new(t0).latched(&mut qos, PER_SECOND, 12).is_some());
}

/// At a 1 fps viewer cap, receipts arrive too far apart to form a 1 s
/// standing window of three samples, so probe-driven bitrate cuts stay
/// active when the link queues.
#[test]
fn sparse_receipts_keep_probe_bitrate_cuts_active() {
    let t0 = Instant::now();
    let mut qos = balanced(t0);
    sample(&mut qos, t0, 20, false);
    qos.set_viewer_cap(1);
    let before = qos.bpf;
    let mut ticks = Ticks::new(t0);
    for second in 1..=4 {
        let at = t0 + Duration::from_secs(second);
        sample(&mut qos, at, 320, false);
        qos.on_receipt(
            Some(Receipt {
                delay: Duration::from_millis(320),
                bytes: 8_000,
                behind_idr: false,
                arrival: None,
            }),
            false,
            at,
        );
        for _ in 0..4 {
            ticks.tick(&mut qos, Budget::PerFrame);
        }
    }
    assert!(qos.bpf < before, "{} vs {before}", qos.bpf);
}
