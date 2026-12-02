//! Slow presenters, decoders and readers: the fps cap, not the host's backpressure, holds them.
use super::*;

/// A decoder that takes 67 ms per frame: the viewer's fps cap brings the host
/// down to just below what it decodes, while the host's own controller, its
/// bits per frame and its rate model stay where the network puts them. Once
/// the cap has found the decoder, after the first 10 s, it holds the pace at
/// 13 to 15 without a backlog episode or a keyframe request.
#[test]
#[ignore = "explicit ~60-second slow presenter acceptance"]
fn slow_presenter_is_capped_by_fps_cap_not_host_backpressure() {
    traced(|trace| async move {
        let run = slow_presenter(&trace, "slow_presenter", TYPICAL).await;
        let last = *run.steady.last().unwrap();
        assert_eq!(last.fps, CEILING_FPS, "the network is not congested");
        assert!(
            last.encoder_bitrate >= START_BPS && !last.timestamp_model,
            "a slow presenter must not lower the host's bitrate: {last:?}"
        );
        trace.assert_never_latched();
    });
}

/// The same presenter on an encoder that budgets per second: at the nominal
/// model it spends the nominal bitrate whatever the fps cap, so the latch must
/// find it within `LATCH_WITHIN` of the pace falling, and from then on the
/// host sends about what it expects.
#[test]
#[ignore = "explicit ~60-second per-second encoder acceptance under an fps cap"]
fn per_second_encoder_latches_under_an_fps_cap() {
    traced(|trace| async move {
        let run = slow_presenter(&trace, "per_second_presenter", PER_SECOND).await;
        let last = *run.steady.last().unwrap();
        assert!(last.timestamp_model, "{last:?}");
        assert!(
            run.rate_model
                .latched_in_stretch
                .is_some_and(|after| after <= LATCH_WITHIN),
            "the latch must follow the pace within {LATCH_WITHIN:?}: {}",
            run.rate_model
        );
        assert!(
            run.rate_model
                .after
                .is_some_and(|ratio| (0.75..=1.25).contains(&ratio)),
            "after the latch the host sends what it expects: {}",
            run.rate_model
        );
    });
}

/// A decoder that takes 67 ms per frame for 20 s, then 5 ms: the fps cap
/// that held the host down to the slow decoder must go once it is fast.
/// Reports how long after the speed-up the host's trace showed no cap, which
/// must be no longer than before the cap remembered capacities.
#[test]
#[ignore = "explicit ~45-second decoder speed-up measurement"]
fn slow_decoder_speeds_up() {
    traced(|trace| async move {
        let rig = Rig::start("speeds-up", None, TYPICAL).await;
        let pace = Pace::new(Duration::from_millis(67));
        let _decoder = Decoder::paced(&rig.viewer, pace.clone());
        tokio::time::sleep(Duration::from_secs(20)).await;
        pace.set(Duration::from_millis(5));
        let faster = Instant::now();
        let removed = first_after(&trace, faster, Duration::from_secs(40), |interval| {
            interval.viewer_cap.is_none()
        })
        .await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        let status = rig.viewer.status();
        rig.stop().await;
        println!(
            "slow_decoder_speeds_up decode_ms=67->5 at_s=20 cap_removed_after_ms={:?} caps_slow={:?} caps_fast={:?} backlog_drops={} keyframes_requested={} received_fps={:.1} state={:?}",
            removed.map(|after| after.as_millis()),
            caps(&trace.between(faster - Duration::from_secs(10), faster)),
            caps(&trace.between(faster, Instant::now())),
            status.stats.backlog_drops,
            status.stats.keyframes_requested,
            status.stats.received_fps,
            status.state
        );
        assert_eq!(status.state, ViewerState::Streaming, "{}", status.message);
        // The slowest of three runs before the cap remembered the decoder's
        // capacity (docs/benchmarks/2026-11-24-viewer-fps-cap).
        assert!(
            removed.is_some_and(|after| after <= Duration::from_secs(12)),
            "the cap must go within 12 s of the decoder getting fast: {removed:?}"
        );
    });
}

/// What one run of the slow-presenter case saw.
struct PresenterRun {
    /// The trace intervals after the first 10 s.
    steady: Vec<Interval>,
    rate_model: RateModelRun,
}

/// A decoder that takes 67 ms per frame, for 60 s, on an encoder of `sizes`;
/// printed as `case`. Asserts what holds for any encoder: once the viewer's
/// fps cap has found the decoder, after the first 10 s, it holds the pace at
/// 13 to 15 without a backlog episode or a keyframe request, and the session
/// stays healthy.
async fn slow_presenter(trace: &Trace, case: &str, sizes: Sizes) -> PresenterRun {
    let rig = Rig::start(case, None, sizes).await;
    let _decoder = Decoder::start(&rig.viewer, Duration::from_millis(67));
    tokio::time::sleep(Duration::from_secs(10)).await;
    let settled = (Instant::now(), rig.viewer.status());
    tokio::time::sleep(Duration::from_secs(50)).await;
    let measured = Instant::now();
    let status = rig.viewer.status();
    rig.stop().await;
    // The startup cap and then the viewer's fps cap hold the pace at or
    // below `LATCH_PACE` from the first capture on.
    let first_capture = rig.probe.paces.lock().unwrap().first().map(|(at, _)| *at);
    let rate_model = RateModelRun::read(
        trace,
        &rig.probe,
        first_capture.unwrap_or(measured),
        measured,
    );
    let steady = trace.between(settled.0, measured);
    let mean_pace = mean_pace(&steady);
    let last = *steady.last().unwrap();
    let backlog_drops = status.stats.backlog_drops - settled.1.stats.backlog_drops;
    let keyframes_requested =
        status.stats.keyframes_requested - settled.1.stats.keyframes_requested;
    println!(
        "{case} decode_ms=67 seconds=10..60 mean_pace_fps={mean_pace:.1} caps={:?} fps={} encoder_bitrate={} presented_fps={:.1} backlog_drops={backlog_drops} keyframes_requested={keyframes_requested} first_10s_backlog_drops={} first_10s_keyframes_requested={} expired_encoder_outputs={} {rate_model} state={:?}",
        caps(&steady),
        last.fps,
        last.encoder_bitrate,
        status.stats.presented_fps,
        settled.1.stats.backlog_drops,
        settled.1.stats.keyframes_requested,
        rig.expired(),
        status.state
    );
    assert_eq!(status.state, ViewerState::Streaming, "{}", status.message);
    assert!(
        steady.iter().all(|interval| interval.viewer_cap.is_some()),
        "the fps cap must hold the host down"
    );
    assert!((13.0..=15.0).contains(&mean_pace), "{mean_pace}");
    assert_eq!(
        (backlog_drops, keyframes_requested),
        (0, 0),
        "the cap stays below the decoder after the first 10 s"
    );
    assert!(steady.iter().all(|interval| !interval.unresponsive));
    assert_eq!(rig.expired(), 0);
    PresenterRun { steady, rate_model }
}

/// A decoder that queues up to four units inside itself, as the Linux
/// runner's GStreamer pipeline does, and decodes each in 67 ms: what it
/// holds is lag the sink's queue does not see. Once the cap has found it,
/// after the first 10 s, no backlog episode comes. Reports the pace, the caps
/// and the 95th percentile from receipt to presentation.
#[test]
#[ignore = "explicit ~30-second pipelined slow consumer acceptance"]
fn pipelined_slow_consumer() {
    traced_views(|trace| async move {
        let rig = Rig::start("pipelined", None, TYPICAL).await;
        let _decoder = Pipelined::start(&rig.viewer, 4, Duration::from_millis(67));
        tokio::time::sleep(Duration::from_secs(10)).await;
        let settled = (Instant::now(), rig.viewer.status());
        tokio::time::sleep(Duration::from_secs(20)).await;
        let measured = Instant::now();
        let status = rig.viewer.status();
        rig.stop().await;
        let steady = trace.between(settled.0, measured);
        let views = trace.views(settled.0, measured);
        let backlog_drops = status.stats.backlog_drops - settled.1.stats.backlog_drops;
        let keyframes_requested =
            status.stats.keyframes_requested - settled.1.stats.keyframes_requested;
        println!(
            "pipelined_slow_consumer depth=4 decode_ms=67 seconds=10..30 mean_pace_fps={:.1} caps={:?} presented={} presented_after_p95_ms={:?} backlog_drops={backlog_drops} keyframes_requested={keyframes_requested} first_10s_backlog_drops={} presented_fps={:.1} state={:?}",
            mean_pace(&steady),
            caps(&steady),
            views.len(),
            p95(views.iter().map(View::presented_after_us).collect()).map(|us| us / 1000),
            settled.1.stats.backlog_drops,
            status.stats.presented_fps,
            status.state
        );
        assert_eq!(status.state, ViewerState::Streaming, "{}", status.message);
        assert_eq!(
            backlog_drops, 0,
            "the cap stays below the decoder after the first 10 s"
        );
    });
}

/// A 120 fps session (the user's own rate, so every preset's ceiling) whose
/// decoder takes 10 ms a unit, just short of the rate. Reports, from 10 s to
/// 30 s, the pace and the caps, the sink's wait (receipt to hand-off) at the
/// 95th percentile, backlog episodes and units the sink discarded.
#[test]
#[ignore = "explicit ~30-second 120 fps near-capacity measurement"]
fn fast_consumer_at_120() {
    traced_views(|trace| async move {
        let rig = Rig::at_fps("fast-120", None, TYPICAL, ENCODE_TIME, 120).await;
        let _decoder = Decoder::start(&rig.viewer, Duration::from_millis(10));
        tokio::time::sleep(Duration::from_secs(10)).await;
        let settled = (Instant::now(), Counters::read(&rig.viewer));
        tokio::time::sleep(Duration::from_secs(20)).await;
        let measured = Instant::now();
        let after = Counters::read(&rig.viewer);
        rig.stop().await;
        let steady = trace.between(settled.0, measured);
        let views = trace.views(settled.0, measured);
        let (before, status) = (&settled.1.status.stats, &after.status.stats);
        println!(
            "fast_consumer_at_120 decode_ms=10 seconds=10..30 mean_pace_fps={:.1} caps={:?} presented={} sink_wait_p95_ms={:?} presented_after_p95_ms={:?} backlog_drops={} keyframes_requested={} sink_discarded={} presented_fps={:.1} state={:?}",
            mean_pace(&steady),
            caps(&steady),
            views.len(),
            p95(views.iter().map(View::sink_wait_us).collect()).map(|us| us as f64 / 1000.0),
            p95(views.iter().map(View::presented_after_us).collect()).map(|us| us as f64 / 1000.0),
            status.backlog_drops - before.backlog_drops,
            status.keyframes_requested - before.keyframes_requested,
            after.drops.1 - settled.1.drops.1,
            status.presented_fps,
            after.status.state
        );
        assert_eq!(
            after.status.state,
            ViewerState::Streaming,
            "{}",
            after.status.message
        );
    });
}

/// What a window moved between displays did to the host's pace.
struct DisplayMove {
    /// From `set_display_refresh` to the first capture paced at the new
    /// rate; `None` where the pace did not change.
    paced_after: Option<Duration>,
    /// The phase's mean host pace, its viewer caps, the viewer's mean
    /// received fps, and the host's mean bits per frame and sent bitrate.
    pace: f64,
    caps: Vec<Option<u64>>,
    received: f32,
    bpf: u64,
    sent_bitrate: u64,
}

impl DisplayMove {
    fn print(&self, case: &str, phase: &str) {
        println!(
            "{case} phase={phase} paced_after_ms={:?} mean_pace_fps={:.1} caps={:?} received_fps={:.1} bpf={} sent_bitrate={} sent_bytes_per_received_frame={:.0}",
            self.paced_after.map(|after| after.as_secs_f64() * 1000.0),
            self.pace,
            self.caps,
            self.received,
            self.bpf,
            self.sent_bitrate,
            self.sent_bitrate as f64 / 8.0 / f64::from(self.received.max(1.0))
        );
    }
}

/// A 1080p session on loopback, its viewer asking for 120 fps as its
/// fastest display's rate, with a decoder taking 1 ms a unit: 10 s to
/// settle, 10 s on that display, 10 s after its window moved to a 60 Hz
/// display (`Viewer::set_display_refresh(60.0)`), 10 s after it moved back
/// to a 144 Hz one. Reports, per phase, how soon a capture was paced at the
/// new rate, the host's pace and caps, the viewer's received fps, and the
/// bits per frame and bitrate sent.
async fn window_display_moves(trace: &Trace, case: &str, quality: QualityPreset) {
    let config = ViewerConfig {
        quality,
        fps_override: false,
        ..viewer_config(120)
    };
    let rig = Rig::with_config(case, config).await;
    let _decoder = Decoder::start(&rig.viewer, Duration::from_millis(1));
    tokio::time::sleep(Duration::from_secs(10)).await;
    let paced = |from: Instant, at: u32| {
        rig.probe
            .paces
            .lock()
            .unwrap()
            .iter()
            .find(|(when, pace)| *when >= from && *pace == at)
            .map(|(when, _)| when.saturating_duration_since(from))
    };
    let phase = |from: Instant, to: Instant, received: &[f32], paced_after| {
        let intervals = trace.between(from + protocol::STATS_INTERVAL, to);
        let mean_of = |value: fn(&Interval) -> u64| {
            intervals
                .iter()
                .map(value)
                .sum::<u64>()
                .checked_div(intervals.len() as u64)
                .unwrap_or(0)
        };
        DisplayMove {
            paced_after,
            pace: mean_pace(&intervals),
            caps: caps(&intervals),
            received: mean(received),
            bpf: mean_of(|interval| interval.bpf),
            sent_bitrate: mean_of(|interval| interval.sent_bitrate),
        }
    };
    let ceiling = qos::ceiling_fps(quality);
    let on_fast = Instant::now();
    let received = received_fps(&rig.viewer, 10).await;
    phase(on_fast, Instant::now(), &received, None).print(case, "120hz");
    let moved = Instant::now();
    rig.viewer.set_display_refresh(60.0);
    let received = received_fps(&rig.viewer, 10).await;
    let slow = phase(
        moved,
        Instant::now(),
        &received,
        paced(moved, 60.min(ceiling)),
    );
    slow.print(case, "60hz");
    let back = Instant::now();
    rig.viewer.set_display_refresh(144.0);
    let received = received_fps(&rig.viewer, 10).await;
    let fast = phase(back, Instant::now(), &received, paced(back, ceiling));
    fast.print(case, "144hz");
    let status = rig.viewer.status();
    rig.stop().await;
    assert_eq!(status.state, ViewerState::Streaming, "{}", status.message);
    // The host's cap: the display's 60 while the window was on it, then gone.
    assert!(
        slow.caps.iter().all(|cap| *cap == Some(60)),
        "{:?}",
        slow.caps
    );
    assert!(fast.caps.iter().all(Option::is_none), "{:?}", fast.caps);
}

/// A Smooth session falls from 120 to 60 fps when its window moves to a
/// 60 Hz display and returns to 120 when it moves back, each without a
/// reconnect.
#[test]
#[ignore = "explicit ~40-second window display measurement at 120 fps"]
fn window_display_moves_at_120() {
    traced(|trace| async move {
        window_display_moves(&trace, "window_display_smooth", QualityPreset::Smooth).await;
    });
}

/// Balanced, whose ceiling is 60, sends as before: the display's 60 caps
/// nothing it would send, but the host holds the limit for a switch to
/// Smooth.
#[test]
#[ignore = "explicit ~40-second window display measurement at Balanced"]
fn window_display_moves_at_balanced() {
    traced(|trace| async move {
        window_display_moves(&trace, "window_display_balanced", QualityPreset::Balanced).await;
    });
}

/// A 120 fps session on a short path whose decoder, otherwise fast, takes
/// 20 ms a unit for one second: the fps cap it brings must go again.
/// Reports how long after that second the viewer received 115 fps or more:
/// under 10 s, with raises scaled to the ceiling.
#[test]
#[ignore = "explicit ~40-second 120 fps backlog recovery measurement"]
fn injected_backlog_at_120_recovers() {
    traced(|trace| async move {
        let shape = Arc::new(Shape::default());
        shape.delay_ms.store(SHORT_PATH_MS, Ordering::Relaxed);
        let rig = Rig::at_fps("backlog-120", Some(shape), TYPICAL, ENCODE_TIME, 120).await;
        let pace = Pace::new(Duration::from_millis(1));
        let _decoder = Decoder::paced(&rig.viewer, pace.clone());
        let started = Instant::now();
        let at_120 = first_after(&trace, started, Duration::from_secs(15), |interval| {
            interval.pace_fps >= 120
        })
        .await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        let before = rig.viewer.status().stats.received_fps;
        pace.set(Duration::from_millis(20));
        tokio::time::sleep(Duration::from_secs(1)).await;
        pace.set(Duration::from_millis(1));
        let ended = Instant::now();
        let recovered = loop {
            tokio::time::sleep(Duration::from_millis(250)).await;
            if rig.viewer.status().stats.received_fps >= 115.0 {
                break Some(ended.elapsed());
            }
            if ended.elapsed() > Duration::from_secs(30) {
                break None;
            }
        };
        let status = rig.viewer.status();
        rig.stop().await;
        println!(
            "injected_backlog_at_120 one_way_ms={SHORT_PATH_MS} decode_ms=1,20_for_1s,1 pace_120_after_ms={:?} received_fps_before={before:.1} received_115_after_ms={:?} caps={:?} backlog_drops={} keyframes_requested={} state={:?}",
            at_120.map(|after| after.as_millis()),
            recovered.map(|after| after.as_millis()),
            caps(&trace.between(ended - Duration::from_secs(1), Instant::now())),
            status.stats.backlog_drops,
            status.stats.keyframes_requested,
            status.state
        );
        assert_eq!(status.state, ViewerState::Streaming, "{}", status.message);
        assert!(at_120.is_some(), "the pace must reach 120 first");
        // Raised by 5 a second, it took 15 s; by 20, it must take under 10.
        assert!(
            recovered.is_some_and(|after| after < Duration::from_secs(10)),
            "received fps must come back to 115 within 10 s: {recovered:?}"
        );
    });
}

/// A 2 ms decoder that stalls once for 400 ms, 10 s into the session, as a
/// decoder thread can behind GPU contention. Reports the time from the
/// stall's end to the first presentation of a unit received after it began,
/// the longest interval between presentations, and the keyframe requests and
/// backlog episodes the stall brought. The decoder drains what queued, so the
/// fresh picture comes within 100 ms of the stall's end, IDR or not.
async fn consumer_stall(trace: Trace, name: &str, link_bytes_per_second: u64) {
    const STALL: Duration = Duration::from_millis(400);
    let shape = Arc::new(Shape::default());
    shape.rate.store(link_bytes_per_second, Ordering::Relaxed);
    let rig = Rig::start(name, Some(shape), TYPICAL).await;
    let pace = Pace::new(Duration::from_millis(2));
    let _decoder = Decoder::paced(&rig.viewer, pace.clone());
    let started = Instant::now();
    tokio::time::sleep(Duration::from_secs(10)).await;
    let before = rig.viewer.status();
    let pace_fps = trace.last().pace_fps;
    pace.stall(STALL);
    tokio::time::sleep(Duration::from_secs(5)).await;
    let status = rig.viewer.status();
    rig.stop().await;
    let stall = pace.stalled();
    let fresh_after = stall
        .ended
        .zip(stall.first_fresh)
        .map(|(ended, fresh)| fresh.saturating_duration_since(ended));
    let intervals = trace.between(started, Instant::now());
    println!(
        "consumer_stall_drains link_kib_s={} stall_ms={} pace_fps={pace_fps} fresh_presented_after_stall_ms={:?} present_interval_max_ms={} keyframes_requested={} backlog_drops={} received_fps={:.1} paces={:?} caps={:?} state={:?}",
        link_bytes_per_second / 1024,
        STALL.as_millis(),
        fresh_after.map(|after| after.as_secs_f64() * 1000.0),
        status.stats.present_interval.max_ms,
        status.stats.keyframes_requested - before.stats.keyframes_requested,
        status.stats.backlog_drops - before.stats.backlog_drops,
        status.stats.received_fps,
        intervals
            .iter()
            .map(|interval| interval.pace_fps)
            .collect::<Vec<_>>(),
        caps(&intervals),
        status.state
    );
    assert_eq!(status.state, ViewerState::Streaming, "{}", status.message);
    assert!(stall.ended.is_some(), "the decoder must have stalled");
    // The decoder drains what queued during its stall instead of waiting for
    // the IDR the stall asked for.
    assert!(
        fresh_after.is_some_and(|after| after < Duration::from_millis(100)),
        "a unit received after the stall began must be presented within 100 ms of its end: {fresh_after:?}"
    );
}

#[test]
#[ignore = "explicit ~15-second consumer stall measurement"]
fn consumer_stall_drains() {
    traced(|trace| consumer_stall(trace, "stall-drains", 0));
}

/// The same on a 1 Mbit/s link, where an IDR takes a while to cross.
#[test]
#[ignore = "explicit ~15-second consumer stall measurement on a 1 Mbit/s link"]
fn consumer_stall_drains_on_a_slow_link() {
    traced(|trace| consumer_stall(trace, "stall-drains-slow", 125_000));
}

/// Poll `condition` for up to one second.
async fn observed(label: &str, mut condition: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(1), async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{label} was not observed within one second"));
}

/// 30 s on a 256 KiB/s link far below the 64 KiB pictures at the pace: the
/// session stays up, capture holds back instead of queueing, control and
/// input never wait behind video, and a local stop is prompt.
#[test]
#[ignore = "explicit 30-second slow TLS transport acceptance; no GPU or real input"]
fn sustained_slow_tls_reader() {
    const FRAME_BYTES: usize = 64 * 1024;
    const LINK_BYTES_PER_SECOND: u64 = 256 * 1024;
    traced(|trace| async move {
        let shape = Arc::new(Shape::default());
        shape.rate.store(LINK_BYTES_PER_SECOND, Ordering::Relaxed);
        let rig = Rig::start("slow-tls", Some(shape), Sizes::Fixed(FRAME_BYTES)).await;
        let _decoder = Decoder::start(&rig.viewer, Duration::ZERO);
        let (host, viewer, probe) = (&rig.host, &rig.viewer, &rig.probe);
        let start = Instant::now();
        let mut tick = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(1),
            Duration::from_secs(1),
        );
        let mut control_ms = 0.0;
        let mut release_ms = 0.0;
        let mut revoke_ms = 0.0;
        let mut halfway = 0;
        for second in 1..=30 {
            tick.tick().await;
            let status = viewer.status();
            assert_eq!(
                (host.status().state, status.state),
                (HostState::Streaming, ViewerState::Streaming),
                "the session must stay up for all 30 seconds: {}",
                status.message
            );
            if second == 15 {
                halfway = probe.captures.load(Ordering::Relaxed);
                assert!(
                    trace.last().skipped_ticks > 0,
                    "the slow link must hold capture back"
                );
                let at = Instant::now();
                viewer.request_control(true).unwrap();
                observed("control enabled", || {
                    host.status()
                        .viewer
                        .is_some_and(|viewer| viewer.controlling)
                })
                .await;
                control_ms = ms(at);
                for revoke in [false, true] {
                    // The synthetic backend injects no OS input.
                    let fresh = tokio::time::timeout(Duration::from_secs(5), async {
                        loop {
                            let status = viewer.status();
                            if status.controlling && status.fresh {
                                return status;
                            }
                            tokio::time::sleep(Duration::from_millis(10)).await;
                        }
                    })
                    .await
                    .unwrap();
                    let press = Input::Button {
                        button: Button::Left,
                        down: true,
                        drag_start: false,
                    };
                    viewer.input(fresh.generation, &[press]).unwrap();
                    observed("synthetic input", || probe.held.load(Ordering::Acquire)).await;
                    let at = Instant::now();
                    if revoke {
                        host.set_control_allowed(false);
                    } else {
                        viewer.release_input().unwrap();
                    }
                    observed("release or revoke", || !probe.held.load(Ordering::Acquire)).await;
                    if revoke {
                        revoke_ms = ms(at);
                    } else {
                        release_ms = ms(at);
                    }
                }
            }
            if second % 10 == 0 {
                let last = trace.last();
                println!(
                    "slow_tls seconds={second} captured={} skipped_ticks={} pace_fps={} received_kbit_s={}",
                    probe.captures.load(Ordering::Relaxed),
                    last.skipped_ticks,
                    last.pace_fps,
                    status.stats.received_bitrate / 1000
                );
            }
        }
        let elapsed = start.elapsed().as_secs_f64();
        let captured = probe.captures.load(Ordering::Relaxed);
        assert!(
            captured > halfway + 30,
            "capture must continue after control revocation"
        );
        assert!(
            host.status()
                .viewer
                .is_some_and(|viewer| !viewer.controlling)
        );
        let stopping = Instant::now();
        tokio::time::timeout(Duration::from_secs(2), host.stop())
            .await
            .unwrap()
            .unwrap();
        let stop_ms = ms(stopping);
        viewer.stop().await.unwrap();
        // Pictures of one size whatever the bitrate: no rate model fits
        // them, so the latch is reported, not asserted.
        let rate_model = RateModelRun::read(&trace, probe, start, Instant::now());
        println!(
            "slow_tls elapsed_s={elapsed:.3} link_kib_s={} frame_bytes={FRAME_BYTES} captured={captured} skipped_ticks={} control_ms={control_ms:.3} release_ms={release_ms:.3} revoke_ms={revoke_ms:.3} stop_ms={stop_ms:.3} {rate_model}",
            LINK_BYTES_PER_SECOND / 1024,
            trace.last().skipped_ticks
        );
    });
}
