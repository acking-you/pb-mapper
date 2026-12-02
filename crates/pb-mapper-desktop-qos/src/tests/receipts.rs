//! Receipt-rate cuts: bits per frame first, then the pace, and the lift back.
use super::*;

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
