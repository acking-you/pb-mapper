//! The start rate a closing session leaves the next one.
use super::*;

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
