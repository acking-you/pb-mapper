//! IDRs on a slow link: asked for, followed, and not replaced by another.
use super::*;

/// A 1 Mbit/s link from the start, with IDRs twenty times a P-frame: each
/// takes over a second to cross. The P-frames behind the session's first IDR
/// wait for it rather than age out into another, the viewer does not ask for
/// it again, and bits per frame fall as on any slow link.
#[test]
#[ignore = "explicit ~15-second slow IDR acceptance"]
fn idr_slower_than_a_second_is_followed_not_replaced() {
    traced(|trace| async move {
        let shape = Arc::new(Shape::default());
        shape.rate.store(125_000, Ordering::Relaxed);
        let rig = Rig::start("slow-idr", Some(shape), Sizes::Budget { idr: 20 }).await;
        let _decoder = Decoder::start(&rig.viewer, Duration::ZERO);
        let started = Instant::now();
        tokio::time::sleep(Duration::from_secs(15)).await;
        let status = rig.viewer.status();
        let intervals = trace.between(started, Instant::now());
        rig.stop().await;
        let last = *intervals.last().unwrap();
        let lowest_encoder = intervals
            .iter()
            .map(|interval| interval.encoder_bitrate)
            .min()
            .unwrap();
        println!(
            "slow_idr link_mbps=1 idr_kib={} keyframes={} received_keyframes={} keyframes_requested={} lowest_encoder_bitrate={lowest_encoder} final_pace={} received_fps={:.1} presented_fps={:.1} state={:?}",
            20 * START_BPS / CEILING_FPS / 8 / 1024,
            last.keyframes,
            status.stats.keyframes,
            status.stats.keyframes_requested,
            last.pace_fps,
            status.stats.received_fps,
            status.stats.presented_fps,
            status.state
        );
        assert_eq!(status.state, ViewerState::Streaming, "{}", status.message);
        // The IDR's header lands well inside the viewer's 1 s hold and
        // answers it, so nothing asks for another; the P-frames behind it
        // must not age out into one either.
        assert_eq!(
            status.stats.keyframes_requested, 0,
            "the IDR in flight answers the hold"
        );
        assert_eq!(
            last.keyframes, 1,
            "the IDR in flight is the resync; the P-frames behind it must not age out into another: {last:?}"
        );
        assert!(lowest_encoder < START_BPS, "bits per frame must fall");
        assert!(
            status.stats.received_fps >= 2.0,
            "P-frames must follow the IDR: {:.1} fps",
            status.stats.received_fps
        );
        trace.assert_never_latched();
    });
}

/// The link of the resync cases, and an encoder that holds each picture for
/// 45 ms, as an asynchronous one may: P-frames wait for credit in the host's
/// hand-off when an IDR joins it.
const RESYNC_LINK_BYTES_PER_SECOND: u64 = 125_000;

const RESYNC_ENCODER: Duration = Duration::from_millis(45);

/// How long a resync case lets the controllers settle on the link first.
const RESYNC_SETTLE: Duration = Duration::from_secs(6);

/// What a resync case reports: each round's wait and the P-frames that came
/// first, and over the rounds, the viewer's keyframe requests, the host's
/// IDRs, the frames the host dropped for this viewer and those its sink
/// discarded.
fn report_resyncs(case: &str, resyncs: &[Resync], before: &Counters, after: &Counters) {
    let mut waited: Vec<u128> = resyncs
        .iter()
        .map(|resync| resync.waited.as_millis())
        .collect();
    let rounds = format!("{waited:?}");
    waited.sort_unstable();
    let frames_first: Vec<u32> = resyncs.iter().map(|resync| resync.frames_first).collect();
    let held = resyncs.iter().filter(|resync| resync.held).count();
    let delta = |value: fn(&ViewerStats) -> u64| {
        value(&after.status.stats).saturating_sub(value(&before.status.stats))
    };
    println!(
        "{case} link_mbps=1 encoder_ms={} rounds={RESYNC_ROUNDS} answered={} waited_ms={rounds} waited_ms_median={:?} waited_ms_max={:?} frames_first={frames_first:?} frames_first_total={} held={held} keyframes_requested={} host_keyframes={} host_dropped_frames={} sink_discarded={} received_fps={:.1} state={:?}",
        RESYNC_ENCODER.as_millis(),
        resyncs.len(),
        waited.get(waited.len() / 2),
        waited.last(),
        frames_first.iter().sum::<u32>(),
        delta(|stats| stats.keyframes_requested),
        delta(|stats| stats.keyframes),
        after.drops.0.saturating_sub(before.drops.0),
        after.drops.1.saturating_sub(before.drops.1),
        after.status.stats.received_fps,
        after.status.state,
    );
}

/// A 1 Mbit/s link: every 2 s the decoder asks for an IDR, as one missing a
/// reference does, and discards the predicted frames that arrive before it.
/// Reports how long each IDR took to arrive whole and how many P-frames came
/// first, the requests the viewer sent (any beyond one a round are repeats),
/// its sink's discards, and the host's dropped frames and IDRs: a before and
/// after measurement of the host's hand-off, asserting only that the session
/// stayed up and every request was answered.
#[test]
#[ignore = "explicit ~30-second requested IDR measurement on a 1 Mbit/s link"]
fn requested_idr_on_a_slow_link() {
    traced(|trace| async move {
        let shape = Arc::new(Shape::default());
        shape
            .rate
            .store(RESYNC_LINK_BYTES_PER_SECOND, Ordering::Relaxed);
        let rig = Rig::with_encoder("resync", Some(shape), TYPICAL, RESYNC_ENCODER).await;
        let decoder = Resyncing::start(&rig.viewer, true);
        tokio::time::sleep(RESYNC_SETTLE).await;
        let before = Counters::read(&rig.viewer);
        let resyncs = decoder.run(|| {}).await;
        let after = Counters::read(&rig.viewer);
        drop(decoder);
        rig.stop().await;
        report_resyncs("requested_idr", &resyncs, &before, &after);
        let status = after.status;
        assert_eq!(status.state, ViewerState::Streaming, "{}", status.message);
        assert_eq!(resyncs.len(), RESYNC_ROUNDS, "every request is answered");
        trace.assert_never_latched();
    });
}

/// The same link for one viewer of a room of two, while the other, on an
/// unlimited link, asks for an IDR every 2 s, as a refresh does; a join or a
/// control change brings one as well. Reports, for the viewer on the slow
/// link, how long each IDR took to arrive whole after the other asked and the
/// P-frames it presented first, its sink's discards, and the host's dropped
/// frames and IDRs for it.
#[test]
#[ignore = "explicit ~30-second measurement of a room's IDR on a 1 Mbit/s link"]
fn idr_another_viewer_asked_for_on_a_slow_link() {
    traced(|trace| async move {
        let shape = Arc::new(Shape::default());
        shape
            .rate
            .store(RESYNC_LINK_BYTES_PER_SECOND, Ordering::Relaxed);
        let rig = Rig::with_encoder("resync-room", Some(shape), TYPICAL, RESYNC_ENCODER).await;
        let decoder = Resyncing::start(&rig.viewer, false);
        let other = rig.second_viewer().await;
        let other_decoder = Decoder::start(&other, Duration::ZERO);
        tokio::time::sleep(RESYNC_SETTLE).await;
        let before = Counters::read(&rig.viewer);
        let resyncs = decoder
            .run(|| {
                other.request_keyframe(KeyframeReason::User);
            })
            .await;
        let after = Counters::read(&rig.viewer);
        let other_status = other.status();
        drop((decoder, other_decoder));
        other.stop().await.unwrap();
        rig.stop().await;
        report_resyncs("room_idr", &resyncs, &before, &after);
        println!(
            "room_idr other_received_fps={:.1} other_state={:?}",
            other_status.stats.received_fps, other_status.state
        );
        for status in [after.status, other_status] {
            assert_eq!(status.state, ViewerState::Streaming, "{}", status.message);
        }
        assert_eq!(
            resyncs.len(),
            RESYNC_ROUNDS,
            "every IDR reaches the viewer on the slow link"
        );
        trace.assert_never_latched();
    });
}
