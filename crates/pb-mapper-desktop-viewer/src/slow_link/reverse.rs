//! A queue on the viewer-to-host path is not congestion of the video.
use super::*;

/// The standing queue a busy uplink gives the viewer's side of the link (a
/// cloud backup, a photo sync, a video call), on top of `SHORT_PATH_MS`.
const REVERSE_QUEUE_MS: u64 = 300;

/// Seconds of a clean link, of the queue, and after it is lifted.
const REVERSE_CLEAN: u64 = 6;

const REVERSE_HELD: u64 = 15;

const REVERSE_LIFTED: u64 = 5;

/// What one run of a reverse-queue case saw.
struct ReverseRun {
    status: ViewerStatus,
    /// The host's last interval before the queue.
    before: Interval,
    /// The host's intervals that cover only time under the queue.
    held: Vec<Interval>,
    /// The viewer's received fps, sampled once a second under the queue
    /// until it is lifted, from the first sample that cannot cover its first
    /// second: the viewer rolls the figure up once a second on a clock of its
    /// own, so a sample 2 s in may still be that second's, the round trip in
    /// which no receipt comes back and the window has yet to learn why.
    received: Vec<f32>,
}

/// A short path both ways, then for `REVERSE_HELD` s `REVERSE_QUEUE_MS` more
/// on the viewer's uplink only, with the link toward the viewer limited to
/// `down_rate` bytes a second unless that is 0, then both lifted. Prints, as
/// `case`, the host's every interval and the viewer's received fps.
async fn reverse_queue(trace: &Trace, case: &str, down_rate: u64) -> ReverseRun {
    let (up, down) = (Arc::new(Shape::default()), Arc::new(Shape::default()));
    for shape in [&up, &down] {
        shape.delay_ms.store(SHORT_PATH_MS, Ordering::Relaxed);
    }
    let rig = Rig::each_way(case, up.clone(), down.clone(), TYPICAL).await;
    let _decoder = Decoder::start(&rig.viewer, Duration::ZERO);
    let started = Instant::now();
    let (mut queued, mut lifted) = (None, None);
    let mut samples = Vec::new();
    for second in 0..REVERSE_CLEAN + REVERSE_HELD + REVERSE_LIFTED {
        if second == REVERSE_CLEAN {
            up.delay_ms
                .store(SHORT_PATH_MS + REVERSE_QUEUE_MS, Ordering::Relaxed);
            down.rate.store(down_rate, Ordering::Relaxed);
            queued = Some(Instant::now());
        } else if second == REVERSE_CLEAN + REVERSE_HELD {
            up.delay_ms.store(SHORT_PATH_MS, Ordering::Relaxed);
            down.rate.store(0, Ordering::Relaxed);
            lifted = Some(Instant::now());
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        samples.push((Instant::now(), rig.viewer.status().stats.received_fps));
    }
    let status = rig.viewer.status();
    rig.stop().await;
    let (queued, lifted) = (queued.unwrap(), lifted.unwrap());
    let phase = |at: Instant| match at {
        at if at < queued => "clean",
        at if at < lifted => "queued",
        _ => "lifted",
    };
    for interval in trace.between(started, Instant::now()) {
        interval.print(case, started, phase(interval.at));
    }
    let received: Vec<(&str, f32)> = samples
        .iter()
        .map(|(at, fps)| (phase(*at), (fps * 10.0).round() / 10.0))
        .collect();
    println!(
        "{case} up_queue_ms={REVERSE_QUEUE_MS} down_rate={down_rate} received_fps={received:?} state={:?}",
        status.state
    );
    let before = trace
        .between(started, queued)
        .last()
        .copied()
        .unwrap_or_else(|| trace.last());
    ReverseRun {
        status,
        before,
        held: trace.between(
            queued + protocol::STATS_INTERVAL,
            lifted + Duration::from_millis(1),
        ),
        received: samples
            .iter()
            .filter(|(at, _)| (queued + Duration::from_secs(3)..lifted).contains(at))
            .map(|(_, fps)| *fps)
            .collect(),
    }
}

/// A queue on the viewer's uplink only is no congestion of the video toward
/// it: the pace holds at the ceiling, bits per frame hold, and the window is
/// never clamped to the delivery rate, while the viewer keeps receiving the
/// ceiling's frames.
#[test]
#[ignore = "explicit ~27-second reverse-path queue acceptance"]
fn reverse_path_queue_is_not_congestion() {
    traced(|trace| async move {
        let ReverseRun {
            status,
            before,
            held,
            received,
        } = reverse_queue(&trace, "reverse_queue", 0).await;
        assert_eq!(status.state, ViewerState::Streaming, "{}", status.message);
        assert_eq!(before.pace_fps, CEILING_FPS, "{before:?}");
        assert!(!held.is_empty());
        for interval in &held {
            assert!(interval.pace_fps >= 55, "the pace fell: {interval:?}");
            assert!(!interval.window_clamped, "the window clamped: {interval:?}");
            assert!(
                interval.encoder_bitrate * 10 >= before.encoder_bitrate * 9,
                "bits per frame fell from {}: {interval:?}",
                before.encoder_bitrate
            );
        }
        assert!(
            received.iter().all(|fps| *fps >= 55.0),
            "the viewer received less: {received:?}"
        );
        trace.assert_never_latched();
    });
}

/// The same uplink queue while the link toward the viewer is limited to
/// 3 Mbit/s, below what the session sends: that is congestion, and the
/// controller still cuts.
#[test]
#[ignore = "explicit ~27-second reverse-path queue with a forward limit acceptance"]
fn reverse_queue_with_forward_limit_still_cuts() {
    traced(|trace| async move {
        let ReverseRun {
            status,
            before,
            held,
            ..
        } = reverse_queue(&trace, "reverse_queue_forward_limit", 375_000).await;
        assert_eq!(status.state, ViewerState::Streaming, "{}", status.message);
        let lowest = |value: fn(&Interval) -> u64| held.iter().map(value).min().unwrap();
        assert!(
            lowest(|interval| interval.pace_fps) < CEILING_FPS
                || lowest(|interval| interval.encoder_bitrate) < before.encoder_bitrate,
            "a forward limit must cut: before {before:?}, then {held:?}"
        );
    });
}
