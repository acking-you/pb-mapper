//! The rate-model latch: when an encoder is taken to budget per second.
use super::*;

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
