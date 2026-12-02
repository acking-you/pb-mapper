//! The delay controller: what the probes say of the queue, and how the pace answers.
use super::*;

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
