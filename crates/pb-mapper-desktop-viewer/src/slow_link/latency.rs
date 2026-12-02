//! Round trips, encoder latency and an isolated stall: the pace holds.
use super::*;

/// A short fixed delay, as on a LAN or a nearby direct path: the pace reaches
/// the ceiling within 8 s, and the viewer then receives at least 58 fps.
/// Reports, over 30 s, when bits per frame reached Balanced's maximum.
#[test]
#[ignore = "explicit ~30-second short-path acceptance"]
fn lan_rtt_keeps_60() {
    traced(|trace| async move {
        let shape = Arc::new(Shape::default());
        shape.delay_ms.store(SHORT_PATH_MS, Ordering::Relaxed);
        let rig = Rig::start("lan-rtt", Some(shape), TYPICAL).await;
        let _decoder = Decoder::start(&rig.viewer, Duration::ZERO);
        let started = Instant::now();
        tokio::time::sleep(Duration::from_secs(8)).await;
        let ceiling = trace
            .between(started, Instant::now())
            .into_iter()
            .find(|interval| interval.pace_fps == CEILING_FPS)
            .map(|interval| interval.at - started);
        let received = received_fps(&rig.viewer, 10).await;
        let status = rig.viewer.status();
        let bpf_max = first_after(&trace, started, Duration::from_secs(30), |interval| {
            interval.bpf >= BPF_MAX
        })
        .await;
        let last = trace.last();
        rig.stop().await;
        println!(
            "lan_rtt one_way_ms={SHORT_PATH_MS} ceiling_after_ms={:?} received_fps_mean={:.1} received_fps={received:?} presented_fps={:.1} rtt_ms={:?} bpf_max_after_ms={:?} last_bpf={} cuts={} state={:?}",
            ceiling.map(|after| after.as_millis()),
            mean(&received),
            status.stats.presented_fps,
            status.stats.rtt_ms,
            bpf_max.map(|after| after.as_millis()),
            last.bpf,
            last.cuts,
            status.state
        );
        assert_eq!(status.state, ViewerState::Streaming, "{}", status.message);
        assert!(
            ceiling.is_some(),
            "the pace must reach the ceiling within 8 s"
        );
        assert!(mean(&received) >= 58.0, "{received:?}");
        trace.assert_never_latched();
    });
}

/// Wi-Fi stalls of about 600 ms on a short path, 6 s apart: each delays the
/// probes in flight, and none may collapse the frame rate. The pace never
/// falls below half its value before a stall, and is at 55 or more again
/// within 4 s of the stall ending. Three stalls, so that at least one delays a
/// probe even when they come only once a second. A stall is no congestion:
/// the receipts never cut the rate for one.
#[test]
#[ignore = "explicit ~26-second isolated stall acceptance"]
fn isolated_stall_does_not_collapse_fps() {
    const STALL: Duration = Duration::from_millis(600);
    const SPACING: Duration = Duration::from_secs(6);
    const RECOVERY: Duration = Duration::from_secs(4);
    traced(|trace| async move {
        let shape = Arc::new(Shape::default());
        shape.delay_ms.store(SHORT_PATH_MS, Ordering::Relaxed);
        let rig = Rig::start("stall", Some(shape.clone()), TYPICAL).await;
        let _decoder = Decoder::start(&rig.viewer, Duration::ZERO);
        tokio::time::sleep(Duration::from_secs(8)).await;
        let first = trace.last();
        let mut stalls = Vec::new();
        let mut encoder = Vec::new();
        for _ in 0..3 {
            let before = trace.last().pace_fps;
            let before_encoder = trace.last().encoder_bitrate;
            // Every byte read from now on waits behind one held for the stall.
            shape
                .delay_ms
                .store(SHORT_PATH_MS + STALL.as_millis() as u64, Ordering::Relaxed);
            tokio::time::sleep(STALL).await;
            shape.delay_ms.store(SHORT_PATH_MS, Ordering::Relaxed);
            let ended = Instant::now();
            tokio::time::sleep(SPACING - STALL).await;
            let after = trace.between(ended - STALL, Instant::now());
            let lowest = after
                .iter()
                .map(|interval| interval.pace_fps)
                .min()
                .unwrap();
            // From the first interval after which the pace stays at 55 or more.
            let recovered = after
                .iter()
                .rposition(|interval| interval.pace_fps < 55)
                .map_or(Duration::ZERO, |low| {
                    after
                        .get(low + 1)
                        .map_or(SPACING, |back| back.at.saturating_duration_since(ended))
                });
            stalls.push((before, lowest, recovered));
            let lowest_encoder = after
                .iter()
                .map(|interval| interval.encoder_bitrate)
                .min()
                .unwrap();
            encoder.push((before_encoder, lowest_encoder));
        }
        let last = trace.last();
        let status = rig.viewer.status();
        rig.stop().await;
        println!(
            "isolated_stall one_way_ms={SHORT_PATH_MS} stall_ms={} (pace_before, lowest_pace, back_at_55_after)={stalls:?} (encoder_bitrate_before, lowest_encoder_bitrate)={encoder:?} cuts={} received_fps={:.1} state={:?}",
            STALL.as_millis(),
            last.cuts - first.cuts,
            status.stats.received_fps,
            status.state
        );
        assert_eq!(status.state, ViewerState::Streaming, "{}", status.message);
        for (before, lowest, recovered) in stalls {
            assert!(lowest * 2 >= before, "{lowest} is below half of {before}");
            assert!(recovered <= RECOVERY, "back at 55 only after {recovered:?}");
        }
        assert_eq!(last.cuts, first.cuts, "a stall is no congestion to cut for");
        // Nor does a 3 s window step bits per frame down for it: the
        // receipts own them.
        for (before, lowest) in encoder {
            assert!(
                lowest >= before,
                "the encoder bitrate fell to {lowest} from {before}"
            );
        }
        trace.assert_never_latched();
    });
}

/// An encoder, or a helper, that holds each picture for 45 ms: nearly three
/// periods at 60 fps. The capture gate must not halve the delivered rate.
#[test]
#[ignore = "explicit ~18-second slow encoder acceptance"]
fn encoder_latency_of_45ms_keeps_60() {
    traced(|trace| async move {
        let latency = Duration::from_millis(45);
        let rig = Rig::with_encoder("slow-encoder", None, TYPICAL, latency).await;
        let _decoder = Decoder::start(&rig.viewer, Duration::ZERO);
        tokio::time::sleep(Duration::from_secs(8)).await;
        let received = received_fps(&rig.viewer, 10).await;
        let status = rig.viewer.status();
        let last = trace.last();
        rig.stop().await;
        println!(
            "slow_encoder latency_ms={} received_fps_mean={:.1} received_fps={received:?} pace_fps={} capture_fps={:.1} skipped_ticks={} expired_encoder_outputs={} state={:?}",
            latency.as_millis(),
            mean(&received),
            last.pace_fps,
            status.stats.capture_fps,
            last.skipped_ticks,
            rig.expired(),
            status.state
        );
        assert_eq!(status.state, ViewerState::Streaming, "{}", status.message);
        assert!(mean(&received) >= 58.0, "{received:?}");
        assert_eq!(rig.expired(), 0);
        trace.assert_never_latched();
    });
}

/// A 120 fps session on a short path (the user's own rate, so every preset's
/// ceiling) whose encoder cannot keep up with 120: first one that serves a
/// picture each 11 ms, one at a time, while it takes up to thread C's four,
/// as a Media Foundation encoder slower than the pace does; then one that
/// keeps each picture 45 ms but takes many at once. Reports for each, from
/// 8 s to 48 s (past the serial encoder's first probe, about 30 s after its
/// cap, and the pipelined one's second cap, 30 s after the first), the
/// encoder's dwell, the received fps, the pace and the skipped ticks a
/// second, then every change of the host's cap at the encoder's throughput
/// (`desktop_encoder_cap`). Once both have run, the serial encoder's units
/// must wait no more than about two service times (25 ms, with thread C's
/// 2 ms drain poll) at the median and in all but 5 of the 40 seconds, at
/// 75 fps or more received; the pipelined one, whose cap the guard lifts,
/// keeps 75 or more.
#[test]
#[ignore = "explicit ~100-second 120 fps slow encoder measurement"]
fn lan_rtt_keeps_120() {
    /// What one encoder's run left for the assertions.
    struct Outcome {
        serial: bool,
        state: ViewerState,
        message: String,
        dwell_p50: u32,
        dwell: Vec<u32>,
        received: Vec<f32>,
    }
    let outcomes = Mutex::new(Vec::new());
    for (case, latency, serial) in [
        ("serial_11ms", Duration::from_millis(11), true),
        ("pipelined_45ms", Duration::from_millis(45), false),
    ] {
        let outcomes = &outcomes;
        traced(|trace| async move {
            let shape = Arc::new(Shape::default());
            shape.delay_ms.store(SHORT_PATH_MS, Ordering::Relaxed);
            let name = format!("lan-120-{case}");
            let rig = Rig::with_serial(&name, Some(shape), latency, serial, 120).await;
            let _decoder = Decoder::start(&rig.viewer, Duration::ZERO);
            let started = Instant::now();
            tokio::time::sleep(Duration::from_secs(8)).await;
            let (mut received, mut dwell, mut pace, mut skipped) =
                (Vec::new(), Vec::new(), Vec::new(), Vec::new());
            for _ in 0..40 {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let stats = rig.viewer.status().stats;
                received.push(stats.received_fps);
                dwell.push(stats.encoder_dwell_ms.unwrap_or(0));
                pace.push(stats.pace_fps);
                skipped.push(stats.skipped_per_s);
            }
            let status = rig.viewer.status();
            let caps = trace.caps.lock().unwrap().clone();
            rig.stop().await;
            let mut sorted = dwell.clone();
            sorted.sort_unstable();
            let dwell_p50 = sorted[sorted.len() / 2];
            let over = dwell.iter().filter(|&&ms| ms > 25).count();
            println!(
                "lan_rtt_keeps_120 encoder={case} one_way_ms={SHORT_PATH_MS} seconds=8..48 received_fps_mean={:.1} encoder_dwell_ms_p50={dwell_p50} encoder_dwell_ms_mean={:.1} seconds_over_25ms={over} skipped_per_s_mean={:.1} encoder_dwell_ms={dwell:?} received_fps={received:?} pace_fps={pace:?} skipped_per_s={skipped:?} expired_encoder_outputs={} state={:?}",
                mean(&received),
                dwell.iter().map(|&ms| f64::from(ms)).sum::<f64>() / dwell.len() as f64,
                mean(&skipped),
                rig.expired(),
                status.state
            );
            for change in &caps {
                println!(
                    "lan_rtt_keeps_120 encoder={case} desktop_encoder_cap {}",
                    change.line(started)
                );
            }
            outcomes.lock().unwrap().push(Outcome {
                serial,
                state: status.state,
                message: status.message,
                dwell_p50,
                dwell,
                received,
            });
        });
    }
    for outcome in outcomes.into_inner().unwrap() {
        let Outcome {
            serial,
            state,
            message,
            dwell_p50,
            dwell,
            received,
        } = outcome;
        assert_eq!(state, ViewerState::Streaming, "{message}");
        if serial {
            assert!(dwell_p50 <= 25, "{dwell:?}");
            assert!(
                dwell.iter().filter(|&&ms| ms > 25).count() <= 5,
                "{dwell:?}"
            );
            assert!(mean(&received) >= 75.0, "{received:?}");
        } else {
            assert!(mean(&received) >= 75.0, "{received:?}");
        }
    }
}

/// A fixed propagation delay is not congestion: the delay controller climbs
/// to the ceiling, bits per frame never fall, and nothing rebuilds the
/// encoder or changes its size.
#[test]
#[ignore = "explicit ~20-second 350 ms WAN acceptance over a real relay and TLS"]
fn fixed_wan_keeps_full_rate_at_fixed_resolution() {
    traced(|trace| async move {
        let shape = Arc::new(Shape::default());
        shape.delay_ms.store(175, Ordering::Relaxed);
        let rig = Rig::start("fixed-wan", Some(shape), TYPICAL).await;
        let decoder = Decoder::start(&rig.viewer, Duration::ZERO);
        let started = Instant::now();
        tokio::time::sleep(Duration::from_secs(20)).await;
        let status = rig.viewer.status();
        let last = trace.last();
        rig.stop().await;
        let ceiling = trace
            .between(started, Instant::now())
            .into_iter()
            .find(|interval| interval.pace_fps == CEILING_FPS)
            .map(|interval| interval.at - started);
        let sizes = decoder.sizes();
        let configured = rig.probe.configured.load(Ordering::Relaxed);
        println!(
            "fixed_wan roundtrip_ms=350 ceiling_after_ms={:?} cuts={} pace_fps={} bitrate={} encoder_bitrate={} presented_fps={:.1} received_fps={:.1} rtt_ms={:?} keyframes={} sizes={sizes:?} configured={configured} expired_encoder_outputs={} state={:?}",
            ceiling.map(|after| after.as_millis()),
            last.cuts,
            last.pace_fps,
            last.bitrate,
            last.encoder_bitrate,
            status.stats.presented_fps,
            status.stats.received_fps,
            status.stats.rtt_ms,
            status.stats.keyframes,
            rig.expired(),
            status.state
        );
        assert_eq!(status.state, ViewerState::Streaming, "{}", status.message);
        assert_eq!(
            last.pace_fps, CEILING_FPS,
            "a fixed delay is not congestion"
        );
        assert!(last.bitrate >= START_BPS, "{last:?}");
        assert_eq!(sizes, [(1920, 1080)]);
        assert_eq!(configured, 1, "the encoder is never rebuilt");
        assert_eq!(rig.expired(), 0);
        trace.assert_never_latched();
    });
}
