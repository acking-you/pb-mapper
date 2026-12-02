use super::*;
use crate::{
    Display, KeyframeReason,
    outgoing::HostUnit,
    protocol::{HostMessage, NoticeCode, SessionState, VideoSize},
    shared::{CursorReport, CursorUpdate, EngineState},
};
use tokio::io::{AsyncReadExt, DuplexStream, ReadHalf, WriteHalf};

fn streaming(generation: u64) -> EngineState {
    let mut engine = EngineState::connecting(true);
    engine.record = StateRecord {
        state: SessionState::Streaming,
        generation,
        display: Some(Display {
            id: 1,
            name: "test".into(),
            x: 0,
            y: 0,
            width: 64,
            height: 64,
        }),
        video: Some(VideoSize {
            width: 64,
            height: 64,
        }),
        ..engine.record
    };
    engine.encoder_dwell = Some(Duration::from_millis(3));
    engine
}

fn unit(generation: u64, frame_id: u64, keyframe: bool) -> HostUnit {
    HostUnit {
        generation,
        frame_id,
        codec: VideoCodec::H264,
        width: 64,
        height: 64,
        keyframe,
        duplicate: false,
        pts_us: frame_id * 16_667,
        encode_us: 0,
        ready_at: Instant::now(),
        bytes: crate::outgoing::FrameBytes::Owned(vec![frame_id as u8; 100]),
    }
}

/// A scripted viewer over an in-memory stream.
struct Viewer {
    read: ReadHalf<DuplexStream>,
    write: WriteHalf<DuplexStream>,
}
impl Viewer {
    async fn send(&mut self, message: ViewerMessage) {
        wire::write_message(&mut self.write, &message, None)
            .await
            .unwrap();
    }

    /// The next message other than a probe or stats, with its payload.
    async fn next(&mut self) -> (HostMessage, Option<bytes::Bytes>) {
        loop {
            let message = wire::read_header(&mut self.read, Duration::from_secs(5))
                .await
                .unwrap()
                .unwrap();
            match message {
                HostMessage::Probe { .. } | HostMessage::Stats { .. } => {}
                HostMessage::Video { .. } | HostMessage::CursorShape(_) => {
                    let payload = wire::read_payload(&mut self.read).await.unwrap();
                    return (message, Some(payload));
                }
                message => return (message, None),
            }
        }
    }

    /// The next `Stats`, skipping everything else.
    async fn stats(&mut self) -> HostMessage {
        loop {
            let message = wire::read_header(&mut self.read, Duration::from_secs(5))
                .await
                .unwrap()
                .unwrap();
            match message {
                HostMessage::Stats { .. } => return message,
                HostMessage::Video { .. } => {
                    wire::read_payload(&mut self.read).await.unwrap();
                }
                _ => {}
            }
        }
    }
}

fn video(message: &HostMessage) -> (u64, u64, u64) {
    match message {
        HostMessage::Video {
            seq,
            generation,
            frame_id,
            ..
        } => (*seq, *generation, *frame_id),
        other => panic!("expected video, got {other:?}"),
    }
}

fn state_generation(message: &HostMessage) -> u64 {
    match message {
        HostMessage::State(record) => record.generation,
        other => panic!("expected state, got {other:?}"),
    }
}

#[tokio::test]
async fn stale_generation_units_are_dropped_before_admission() {
    let (viewer, host) = tokio::io::duplex(1 << 20);
    let (read, write) = tokio::io::split(viewer);
    let mut viewer = Viewer { read, write };
    let session = Session::new(
        Arc::new(Policy::new(true)),
        CancellationToken::new(),
        VideoCodec::H264,
        VideoLimits::for_viewer(60.0),
        QualityPreset::Balanced,
        &[],
        &[],
    );
    let shared = session.shared.clone();
    shared.state.send_replace(streaming(1));
    let cancel = shared.cancel.clone();
    let running = tokio::spawn(run(session.clone(), host, async move {
        cancel.cancelled().await;
        WorkerExit::Cancelled
    }));

    assert_eq!(state_generation(&viewer.next().await.0), 1);
    shared.outgoing.push(unit(1, 1, true));
    let (first, payload) = viewer.next().await;
    assert_eq!(video(&first), (1, 1, 1));
    assert_eq!(payload.unwrap()[..], [1; 100]);

    // A control grant invalidates generation 1 while two of its units
    // wait in the hand-off: they are dropped without a seq. The new
    // generation's cursor waits for its `State`.
    let report = |serial| {
        Some(CursorReport {
            serial,
            cursor: CursorUpdate {
                generation: 2,
                x: 5,
                y: 6,
                visible: true,
                shape: 0,
            },
            input_sequence: 0,
            shape: None,
        })
    };
    let cursor = |message: &HostMessage| {
        matches!(
            message,
            HostMessage::Cursor {
                generation: 2,
                x: 5,
                y: 6,
                visible: true,
                ..
            }
        )
    };
    shared.outgoing.push(unit(1, 2, false));
    shared.outgoing.push(unit(1, 3, false));
    shared.cursor.send_replace(report(1));
    shared.state.send_replace(streaming(2));
    shared.outgoing.push(unit(2, 4, true));
    assert_eq!(state_generation(&viewer.next().await.0), 2);
    assert!(cursor(&viewer.next().await.0));
    assert_eq!(video(&viewer.next().await.0), (2, 2, 4));

    // The session continues, and the seq stays contiguous. Each report
    // goes out once, even at a position written before.
    viewer
        .send(ViewerMessage::Received {
            seq: 2,
            at_us: None,
        })
        .await;
    shared.cursor.send_replace(report(2));
    shared.outgoing.push(unit(2, 5, false));
    assert!(cursor(&viewer.next().await.0));
    assert_eq!(video(&viewer.next().await.0), (3, 2, 5));
    let HostMessage::Stats(stats) = viewer.stats().await else {
        unreachable!()
    };
    assert_eq!((stats.dropped_frames, stats.frames), (2, 3));
    // A viewer that did not list `encoder_dwell` would reject the field, and
    // one that did not list `arrival_time` the one-way queues.
    assert_eq!(stats.encoder_dwell_ms, None);
    assert_eq!(
        (stats.forward_queue_ms, stats.reverse_queue_ms),
        (None, None)
    );

    // A receipt for video never sent is a protocol error, and the viewer
    // hears so before the close.
    viewer
        .send(ViewerMessage::Received {
            seq: 9,
            at_us: None,
        })
        .await;
    let (stopped, _) = viewer.next().await;
    assert!(
        matches!(
            stopped,
            HostMessage::Stopped {
                reason: StopReason::ProtocolError,
                ..
            }
        ),
        "{stopped:?}"
    );
    let mut rest = vec![];
    viewer.read.read_to_end(&mut rest).await.unwrap();
    assert!(rest.is_empty());
    drop(viewer);
    running.await.unwrap();
}

/// A viewer that listed `keyframe_seq` asks for an IDR having read seq 2,
/// after the session's first IDR: the predicted units C makes before the
/// next IDR are dropped without a seq, and only an IDR clears the skip; one
/// slow to come is asked for again. One that listed `arrival_time` reads its
/// one-way queues in `Stats`. A request after a seq never sent is a protocol
/// error.
#[tokio::test]
async fn a_keyframe_request_after_a_seq_skips_predicted_units_until_the_idr() {
    let (viewer, host) = tokio::io::duplex(1 << 20);
    let (read, write) = tokio::io::split(viewer);
    let mut viewer = Viewer { read, write };
    let listed = [
        CAPABILITY_ARRIVAL_TIME.to_owned(),
        CAPABILITY_KEYFRAME_SEQ.to_owned(),
    ];
    let session = Session::new(
        Arc::new(Policy::new(true)),
        CancellationToken::new(),
        VideoCodec::H264,
        VideoLimits::for_viewer(60.0),
        QualityPreset::Balanced,
        &listed,
        &listed,
    );
    let shared = session.shared.clone();
    shared.state.send_replace(streaming(1));
    let cancel = shared.cancel.clone();
    let running = tokio::spawn(run(session.clone(), host, async move {
        cancel.cancelled().await;
        WorkerExit::Cancelled
    }));

    assert_eq!(state_generation(&viewer.next().await.0), 1);
    shared.outgoing.push(unit(1, 1, true));
    shared.outgoing.push(unit(1, 2, false));
    let (first, payload) = viewer.next().await;
    assert_eq!(video(&first), (1, 1, 1));
    assert_eq!(payload.unwrap()[..], [1; 100]);
    assert_eq!(video(&viewer.next().await.0), (2, 1, 2));
    for seq in 1..=2 {
        viewer
            .send(ViewerMessage::Received {
                seq,
                at_us: Some(10_000 * seq),
            })
            .await;
    }
    viewer
        .send(ViewerMessage::Keyframe {
            reason: KeyframeReason::Gap,
            after_seq: Some(2),
        })
        .await;
    crate::test_util::until_within(Duration::from_secs(5), || {
        shared.idr.lock().take_due(Instant::now())
    })
    .await;
    shared.outgoing.push(unit(1, 3, false));
    shared.outgoing.push(unit(1, 4, false));
    shared.outgoing.push(unit(1, 5, true));
    shared.outgoing.push(unit(1, 6, false));
    assert_eq!(video(&viewer.next().await.0), (3, 1, 5));
    assert_eq!(video(&viewer.next().await.0), (4, 1, 6));
    let HostMessage::Stats(stats) = viewer.stats().await else {
        unreachable!()
    };
    assert_eq!((stats.dropped_frames, stats.frames), (2, 4));
    assert_eq!(stats.forward_queue_ms, Some(0));

    // A skip never ends but at an IDR: one slow to come is asked for again,
    // here at the next predicted unit, as by a skip `SKIP_ASK_AGAIN` old.
    shared.idr.lock().answered(Instant::now());
    assert_eq!(shared.idr.lock().due_at(Instant::now()), None);
    let waited = Instant::now() - crate::credit::SKIP_ASK_AGAIN;
    assert!(session.credit.lock().skip_to_keyframe(4, waited).unwrap());
    shared.outgoing.push(unit(1, 7, false));
    crate::test_util::until_within(Duration::from_secs(5), || {
        shared.idr.lock().due_at(Instant::now()).is_some()
    })
    .await;
    shared.outgoing.push(unit(1, 8, false));
    shared.outgoing.push(unit(1, 9, true));
    assert_eq!(video(&viewer.next().await.0), (5, 1, 9));

    viewer
        .send(ViewerMessage::Keyframe {
            reason: KeyframeReason::Gap,
            after_seq: Some(6),
        })
        .await;
    let (stopped, _) = viewer.next().await;
    assert!(
        matches!(
            stopped,
            HostMessage::Stopped {
                reason: StopReason::ProtocolError,
                ..
            }
        ),
        "{stopped:?}"
    );
    drop(viewer);
    running.await.unwrap();
}

/// A session whose viewer, like the host, listed `listed`.
fn session_listing(listed: &[&str]) -> Arc<Session> {
    let listed: Vec<String> = listed.iter().map(|value| (*value).to_owned()).collect();
    Session::new(
        Arc::new(Policy::new(true)),
        CancellationToken::new(),
        VideoCodec::H264,
        VideoLimits::for_viewer(60.0),
        QualityPreset::Balanced,
        &listed,
        &listed,
    )
}

/// `rounds` probes every 500 ms from `from` ms after `t0`, each written with
/// a 5 KiB unit booked: the viewer reads both `read` ms after they went out,
/// stamping them on its own clock (7 s off the host's), and its receipt and
/// echo reach B-recv `back` ms after that. Returns when the last came.
fn answer(session: &Session, t0: Instant, from: u64, rounds: u64, read: u64, back: u64) -> Instant {
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    let mut answered = at(from);
    for round in 0..rounds {
        let sent = from + round * 500;
        let at_us = Some(7_000_000 + (sent + read) * 1_000);
        answered = at(sent + read + back);
        session.qos.lock().probe_sent(sent, at(sent), false);
        let seq = session.credit.lock().book(5 * 1024, false, at(sent));
        session
            .handle(ViewerMessage::Received { seq, at_us }, answered)
            .unwrap();
        session
            .handle(ViewerMessage::ProbeEcho { nonce: sent, at_us }, answered)
            .unwrap();
    }
    answered
}

/// What the controller and the ledger read: the queue delay, the ack queue,
/// and with arrival times the median queue on the way back.
fn read_queues(session: &Session, now: Instant) -> (Option<u32>, Duration, Option<Duration>) {
    let (delay, base) = {
        let qos = session.qos.lock();
        (qos.view(now).delay_ms, qos.base_rtt().unwrap_or_default())
    };
    let mut credit = session.credit.lock();
    let reverse = credit.one_way_queues(now).and_then(|(_, reverse)| reverse);
    (delay, credit.ack_queue(base, now), reverse)
}

/// A clamped window that refuses a unit, with no IDR in flight, marks the
/// session blocked; the next receipt hands that to the controller and clears
/// it. A window that is only full, unclamped, marks nothing.
#[test]
fn a_clamped_window_that_refuses_a_unit_blocks_until_the_next_receipt() {
    let session = session_listing(&[]);
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    const UNIT: usize = 5 * 1024;
    // A 20 ms base.
    session.qos.lock().probe_sent(1, t0, false);
    session
        .handle(
            ViewerMessage::ProbeEcho {
                nonce: 1,
                at_us: None,
            },
            at(20),
        )
        .unwrap();
    // A full window, unclamped: nothing is blocked.
    let mut booked = Vec::new();
    while session.admissible(UNIT, false, at(30)) {
        booked.push(session.credit.lock().book(UNIT, false, at(30)));
    }
    assert!(!booked.is_empty());
    assert!(!session.blocked.load(Ordering::Acquire));
    for seq in booked.drain(..) {
        session
            .handle(ViewerMessage::Received { seq, at_us: None }, at(50))
            .unwrap();
    }
    // Receipts 170 ms after their units for longer than a delivery window:
    // a 150 ms ack queue, and a window that follows the delivery rate.
    let mut last = at(50);
    for n in 0..30 {
        let sent = 100 + n * 20;
        let seq = session.credit.lock().book(UNIT, false, at(sent));
        last = at(sent + 170);
        session
            .handle(ViewerMessage::Received { seq, at_us: None }, last)
            .unwrap();
    }
    while session.admissible(UNIT, false, last) {
        booked.push(session.credit.lock().book(UNIT, false, last));
    }
    assert!(session.blocked.load(Ordering::Acquire));
    // The next receipt takes it.
    let seq = booked.first().copied().unwrap();
    session
        .handle(ViewerMessage::Received { seq, at_us: None }, last)
        .unwrap();
    assert!(!session.blocked.load(Ordering::Acquire));
    // Waiting behind an IDR in flight is not congestion.
    let idr = session.credit.lock().book(64 * UNIT, true, last);
    while session.admissible(UNIT, false, last) {
        session.credit.lock().book(UNIT, false, last);
    }
    assert!(!session.blocked.load(Ordering::Acquire));
    assert!(idr > seq);
}
/// B-recv hands `blocked` to the receipts' controller with each receipt: a
/// standing queue of about 20 ms, under `QUEUE_HIGH`, cuts only when a
/// clamped window refused a unit since the last receipt.
#[test]
fn a_blocked_window_makes_a_small_queue_cut() {
    let cuts = |blocked: bool| {
        let session = session_listing(&[]);
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        // A 20 ms base, past the startup cap: Balanced at 60.
        session.qos.lock().probe_sent(1, at(1100), false);
        session
            .handle(
                ViewerMessage::ProbeEcho {
                    nonce: 1,
                    at_us: None,
                },
                at(1120),
            )
            .unwrap();
        // 4250 bytes every 17 ms, each 57 ms from its write to its receipt:
        // 2 Mbit/s, and 20 ms of queue once its own transfer is taken off.
        let mut last = at(1200);
        for n in 0..40 {
            let sent = 1200 + 17 * n;
            let seq = session.credit.lock().book(4250, false, at(sent));
            session.blocked.store(blocked, Ordering::Release);
            last = at(sent + 57);
            session
                .handle(ViewerMessage::Received { seq, at_us: None }, last)
                .unwrap();
        }
        session.qos.lock().receipt_view(last).cuts
    };
    assert_eq!(cuts(false), 0);
    assert_eq!(cuts(true), 1);
}

/// Thread C's cap at its encoder's throughput reaches the controller at its
/// next update, the QoS tick's included: the pace it expects, reports and
/// sizes the credit window by takes it, while the pace thread C is asked
/// for, and the preset's least pace below which C never caps, are published
/// as before.
#[test]
fn the_encoder_cap_reaches_the_controller_at_its_next_update() {
    let session = session_listing(&[]);
    let now = Instant::now() + crate::qos::STARTUP_HOLD + Duration::from_millis(100);
    session.tick(now);
    let targets = &session.shared.targets;
    // Balanced at 60 starts at 45, and goes no lower than 10.
    assert_eq!(targets.pace_fps.load(Ordering::Acquire), 45);
    assert_eq!(targets.min_fps.load(Ordering::Acquire), 10);
    session.shared.encoder_cap.store(30, Ordering::Release);
    assert_eq!(session.qos.lock().pace_fps(now), 45);
    session.tick(now);
    let view = session.qos.lock().view(now);
    assert_eq!((view.pace_fps, view.encoder_cap), (30, Some(30)));
    assert_eq!(targets.pace_fps.load(Ordering::Acquire), 45);
    session.shared.encoder_cap.store(0, Ordering::Release);
    session.tick(now);
    assert_eq!(session.qos.lock().pace_fps(now), 45);
}

/// Only a session its transport ended leaves its rate for the next: not one
/// still running, and not one the host ended, though its transport closes
/// after the host's decision. The record is the session's bits per frame at
/// 1080p under its preset, the preset it ended on.
#[test]
fn only_a_transport_end_leaves_a_closing_rate() {
    let t0 = Instant::now();
    let closed = session_listing(&[]);
    assert_eq!(closed.closing_rate(t0), None);
    closed.update_qos(t0, |qos| {
        qos.set_preset(QualityPreset::Smooth, t0, Default::default());
    });
    closed.close();
    let record = closed.closing_rate(t0).unwrap();
    assert_eq!(
        (record.preset, record.ended),
        (QualityPreset::Smooth, t0),
        "{record:?}"
    );
    // Smooth's start, at the viewer's 4K bounds and back.
    assert!((record.bpf - 50_000.0).abs() < 1e-6, "{record:?}");
    let ended = session_listing(&[]);
    ended.end(StopReason::HostEnded, stop_message(StopReason::HostEnded));
    ended.close();
    assert_eq!(ended.closing_rate(t0), None);
}

/// A rebase the receipts made reaches the credit ledger through B-recv: the
/// longer route is no ack queue, and the window's time covers it.
#[test]
fn a_rebase_reaches_the_credit_ledger() {
    let session = session_listing(&[]);
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    let base = Duration::from_millis(20);
    session.qos.lock().probe_sent(1, at(1100), false);
    session
        .handle(
            ViewerMessage::ProbeEcho {
                nonce: 1,
                at_us: None,
            },
            at(1120),
        )
        .unwrap();
    // Every unit 120 ms later than the base, sized as the controller asks:
    // the cuts change nothing, and the receipts rebase.
    let mut last = at(1200);
    for n in 0..400 {
        let sent = at(1200 + 17 * n);
        let bytes = (session.qos.lock().expected_bps(sent) / 60 / 8) as usize;
        let seq = session.credit.lock().book(bytes, false, sent);
        last = sent + Duration::from_millis(140);
        session
            .handle(ViewerMessage::Received { seq, at_us: None }, last)
            .unwrap();
        if session.qos.lock().rebase_offset() > Duration::ZERO {
            break;
        }
    }
    let rebase = session.qos.lock().rebase_offset();
    assert!(rebase >= Duration::from_millis(80), "{rebase:?}");
    assert_eq!(
        session.credit.lock().ack_queue(base, last),
        Duration::from_millis(120) - rebase
    );
}

/// B-recv hands a viewer's arrival times to the controller and the ledger
/// when both ends listed `arrival_time`: 300 ms held on the viewer's uplink
/// lengthens every round trip, which a session without them reads as a
/// 300 ms queue, and moves neither the delay nor the ack queue, while the
/// way back shows it. A new path, and a resume, forget the one-way minima.
#[test]
fn arrival_times_reach_the_controller_and_a_new_path_forgets_them() {
    let one_way = session_listing(&[CAPABILITY_ARRIVAL_TIME]);
    let rtt = session_listing(&[]);
    // After the sessions began: the host times its sends from then.
    let t0 = Instant::now();
    let ms = Duration::from_millis;
    let mut now = t0;
    for session in [&one_way, &rtt] {
        answer(session, t0, 0, 6, 10, 10);
        now = answer(session, t0, 3_000, 6, 10, 310);
    }
    assert_eq!(read_queues(&rtt, now), (Some(300), ms(300), None));
    assert_eq!(read_queues(&one_way, now), (Some(0), ms(0), Some(ms(300))));

    // A new path: the queue the uplink still holds is the new least.
    one_way
        .handle(
            ViewerMessage::Path {
                route: Route::Direct,
            },
            now,
        )
        .unwrap();
    assert_eq!(read_queues(&one_way, now).2, None);
    let now = answer(&one_way, t0, 6_000, 3, 10, 310);
    assert_eq!(read_queues(&one_way, now).2, Some(ms(0)));
    // It drains, then queues again; a resume forgets that too.
    answer(&one_way, t0, 7_500, 3, 10, 10);
    let now = answer(&one_way, t0, 9_000, 3, 10, 310);
    assert_eq!(read_queues(&one_way, now).2, Some(ms(300)));
    one_way.handle(ViewerMessage::Resume {}, now).unwrap();
    assert_eq!(read_queues(&one_way, now).2, None);

    // On a 2 ms path, shorter than the RTT floor, 154 ms queued toward the
    // viewer reads as the round trip read it: the floor hides as much of it
    // from the arrival times.
    let one_way = session_listing(&[CAPABILITY_ARRIVAL_TIME]);
    let rtt = session_listing(&[]);
    let t0 = Instant::now();
    let mut now = t0;
    for session in [&one_way, &rtt] {
        answer(session, t0, 0, 6, 1, 1);
        now = answer(session, t0, 3_000, 6, 155, 1);
    }
    assert_eq!(read_queues(&rtt, now), (Some(146), ms(146), None));
    assert_eq!(
        read_queues(&one_way, now),
        (Some(146), ms(146), Some(ms(0)))
    );
}

/// C publishes `streaming` and its first unit while B-send is in the
/// middle of a pass that already wrote `connecting`. The unit still
/// follows its own `State`: a viewer that saw it behind `connecting`
/// would wait for another IDR, its decoder recovering.
#[tokio::test]
async fn a_unit_follows_the_state_it_was_published_with() {
    // A stream this small makes every write wait for the viewer's read,
    // so the pass stops in its cursor, between its `State` and its video.
    let (viewer, host) = tokio::io::duplex(16);
    let (read, write) = tokio::io::split(viewer);
    let mut viewer = Viewer { read, write };
    let session = Session::new(
        Arc::new(Policy::new(true)),
        CancellationToken::new(),
        VideoCodec::H264,
        VideoLimits::for_viewer(60.0),
        QualityPreset::Balanced,
        &[],
        &[],
    );
    let shared = session.shared.clone();
    shared.cursor.send_replace(Some(CursorReport {
        serial: 1,
        cursor: CursorUpdate {
            generation: 1,
            x: 5,
            y: 6,
            visible: true,
            shape: 0,
        },
        input_sequence: 0,
        shape: None,
    }));
    let cancel = shared.cancel.clone();
    let running = tokio::spawn(run(session.clone(), host, async move {
        cancel.cancelled().await;
        WorkerExit::Cancelled
    }));
    let state = |message: HostMessage| match message {
        HostMessage::State(record) => record.state,
        other => panic!("expected state, got {other:?}"),
    };

    assert_eq!(state(viewer.next().await.0), SessionState::Connecting);
    shared.state.send_replace(streaming(1));
    shared.outgoing.push(unit(1, 1, true));
    assert!(matches!(
        viewer.next().await.0,
        HostMessage::Cursor { generation: 1, .. }
    ));
    assert_eq!(state(viewer.next().await.0), SessionState::Streaming);
    assert_eq!(video(&viewer.next().await.0), (1, 1, 1));

    shared.cancel.cancel();
    drop(viewer);
    running.await.unwrap();
}

/// A cursor report carries the input watermark only to a viewer that listed
/// `cursor_sequence`, and its shape only when both ends listed
/// `cursor_shape`: any other viewer reads the bytes a 0.11.0 host wrote,
/// since an older one rejects a field or message it does not know. A shape
/// is defined once, ahead of the first report that names its slot.
#[tokio::test]
async fn cursor_extras_go_only_to_a_viewer_that_reads_them() {
    use crate::{CursorKind, CursorShape, protocol::CAPABILITY_CURSOR_SHAPE};
    use tokio::io::AsyncReadExt;
    let ibeam = CursorShape::new(CursorKind::Ibeam, 2, 3, (1, 2), vec![7; 24]).unwrap();
    let report = |serial| CursorReport {
        serial,
        cursor: CursorUpdate {
            generation: 1,
            x: 5,
            y: 6,
            visible: true,
            shape: 1,
        },
        input_sequence: 9,
        shape: Some(ibeam.clone()),
    };
    let shapes = [CAPABILITY_CURSOR_SHAPE.to_owned()];
    // (viewer lists them, host lists `cursor_shape`)
    for (listed, offered) in [(false, true), (true, false), (true, true)] {
        let (viewer, host) = tokio::io::duplex(1 << 20);
        let (read, write) = tokio::io::split(viewer);
        let mut viewer = Viewer { read, write };
        let capabilities = if listed {
            vec![
                CAPABILITY_CURSOR_SEQUENCE.to_owned(),
                CAPABILITY_CURSOR_SHAPE.to_owned(),
            ]
        } else {
            vec![]
        };
        let session = Session::new(
            Arc::new(Policy::new(true)),
            CancellationToken::new(),
            VideoCodec::H264,
            VideoLimits::for_viewer(60.0),
            QualityPreset::Balanced,
            &capabilities,
            if offered { &shapes } else { &[] },
        );
        let shared = session.shared.clone();
        shared.state.send_replace(streaming(1));
        shared.cursor.send_replace(Some(report(1)));
        let cancel = shared.cancel.clone();
        let running = tokio::spawn(run(session, host, async move {
            cancel.cancelled().await;
            WorkerExit::Cancelled
        }));
        assert_eq!(state_generation(&viewer.next().await.0), 1);
        if !listed {
            // The record itself, as an older viewer reads it.
            let record = loop {
                let len = viewer.read.read_u32().await.unwrap();
                let mut record = vec![0; len as usize];
                viewer.read.read_exact(&mut record).await.unwrap();
                let record = String::from_utf8(record).unwrap();
                if !record.starts_with(r#"{"t":"probe""#) && !record.starts_with(r#"{"t":"stats""#)
                {
                    break record;
                }
            };
            assert_eq!(
                record,
                r#"{"t":"cursor","generation":1,"x":5,"y":6,"visible":true}"#
            );
        } else if !offered {
            let (cursor, _) = viewer.next().await;
            assert!(
                matches!(
                    cursor,
                    HostMessage::Cursor {
                        input_sequence: Some(9),
                        shape: None,
                        ..
                    }
                ),
                "{cursor:?}"
            );
        } else {
            let (defined, rgba) = viewer.next().await;
            let HostMessage::CursorShape(record) = defined else {
                panic!("expected a shape, got {defined:?}");
            };
            assert_eq!(record.shape(&rgba.unwrap()).unwrap(), ibeam);
            for serial in [1, 2] {
                if serial == 2 {
                    shared.cursor.send_replace(Some(report(serial)));
                }
                let (cursor, _) = viewer.next().await;
                assert!(
                    matches!(
                        cursor,
                        HostMessage::Cursor { input_sequence: Some(9), shape: Some(slot), .. }
                            if slot == record.id
                    ),
                    "{cursor:?}"
                );
            }
        }
        drop(viewer);
        running.await.unwrap();
    }
}

/// A viewer that did not list `display_mode` gets a `State` a stage6
/// viewer's strict record parses (no modes; a display still changing is
/// the capture failure it is) and never the display mode notice; a
/// request it sends anyway breaks the protocol. One that listed it gets
/// all of it, and its request reaches thread C.
#[tokio::test]
async fn display_modes_reach_only_a_viewer_that_listed_them() {
    /// What a stage6 viewer accepted as a `State`, as strictly.
    #[derive(Debug, serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    #[expect(
        dead_code,
        reason = "it mirrors what a stage6 viewer required; the test reads only `reason`"
    )]
    struct Stage6Record {
        t: String,
        state: SessionState,
        #[serde(default)]
        reason: Option<Stage6Reason>,
        message: String,
        control_allowed: bool,
        controlling: bool,
        generation: u64,
        #[serde(default)]
        display: Option<Display>,
        desktop: crate::DesktopKind,
        #[serde(default)]
        video: Option<VideoSize>,
    }
    #[derive(Debug, PartialEq, serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Stage6Reason {
        SecureDesktop,
        HelperUnavailable,
        CaptureFailed,
        InputFailed,
        ControlDenied,
        InputCongestion,
        StalePresentation,
        DisplayLost,
    }
    let mode = |width, height| Mode { width, height };
    for listed in [false, true] {
        let (viewer, host) = tokio::io::duplex(1 << 20);
        let (mut read, mut write) = tokio::io::split(viewer);
        let capabilities = if listed {
            vec![CAPABILITY_DISPLAY_MODE.to_owned()]
        } else {
            vec![]
        };
        let session = Session::new(
            Arc::new(Policy::new(true)),
            CancellationToken::new(),
            VideoCodec::H264,
            VideoLimits::for_viewer(60.0),
            QualityPreset::Balanced,
            &capabilities,
            &[CAPABILITY_DISPLAY_MODE.to_owned()],
        );
        let shared = session.shared.clone();
        let mut engine = streaming(1);
        engine.record.state = SessionState::CaptureUnavailable;
        engine.record.reason = Some(StateReason::DisplayChanging);
        engine.record.modes = Some(crate::ModeList {
            current: mode(1920, 1080),
            original: mode(2560, 1440),
            supported: vec![mode(2560, 1440), mode(1920, 1080)],
        });
        engine.notice = Some((NoticeCode::DisplayModeFailed, "still changing".into(), 1));
        shared.state.send_replace(engine);
        let cancel = shared.cancel.clone();
        let running = tokio::spawn(run(session, host, async move {
            cancel.cancelled().await;
            WorkerExit::Cancelled
        }));
        // Everything up to the first `Stats`, as JSON.
        let mut seen = Vec::new();
        loop {
            let message: serde_json::Value = wire::read_header(&mut read, Duration::from_secs(5))
                .await
                .unwrap()
                .unwrap();
            if message["t"] == "stats" {
                break;
            }
            seen.push(message);
        }
        let state = seen.iter().find(|m| m["t"] == "state").unwrap();
        let notice = seen.iter().any(|m| m["t"] == "notice");
        if listed {
            assert_eq!(state["reason"], "display_changing");
            assert_eq!(state["modes"]["original"]["width"], 2560);
            assert!(notice);
        } else {
            let stage6: Stage6Record = serde_json::from_value(state.clone()).unwrap();
            assert_eq!(stage6.reason, Some(Stage6Reason::CaptureFailed));
            assert!(!notice);
        }

        let request = ViewerMessage::DisplayMode {
            width: 1920,
            height: 1080,
        };
        wire::write_message(&mut write, &request, None)
            .await
            .unwrap();
        if listed {
            tokio::time::timeout(Duration::from_secs(5), async {
                let mut drained = std::collections::VecDeque::new();
                loop {
                    shared.lane.drain_into(&mut drained);
                    if drained.iter().any(|(command, _)| {
                        matches!(
                            command,
                            LaneCommand::DisplayMode(ModeCommand::Set(set)) if *set == mode(1920, 1080)
                        )
                    }) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            shared.cancel.cancel();
        } else {
            let stopped = loop {
                let message: HostMessage = wire::read_header(&mut read, Duration::from_secs(5))
                    .await
                    .unwrap()
                    .unwrap();
                if let HostMessage::Stopped { reason, .. } = message {
                    break reason;
                }
                if let HostMessage::Video { .. } = message {
                    wire::read_payload(&mut read).await.unwrap();
                }
            };
            assert_eq!(stopped, StopReason::ProtocolError);
        }
        drop((read, write));
        running.await.unwrap();
    }
}

/// A viewer that did not list `display_switch` gets a `State` without the
/// host's displays, and never the switch's notice; a switch it sends anyway
/// breaks the protocol. One that listed it gets both, and its switch
/// reaches thread C.
#[tokio::test]
async fn the_hosts_displays_reach_only_a_viewer_that_listed_them() {
    let display = |id: u32| Display {
        id,
        name: format!("display-{id}"),
        x: 64 * i32::try_from(id).unwrap(),
        y: 0,
        width: 64,
        height: 64,
    };
    for listed in [false, true] {
        let (viewer, host) = tokio::io::duplex(1 << 20);
        let (mut read, mut write) = tokio::io::split(viewer);
        let capabilities = if listed {
            vec![CAPABILITY_DISPLAY_SWITCH.to_owned()]
        } else {
            vec![]
        };
        let session = Session::new(
            Arc::new(Policy::new(true)),
            CancellationToken::new(),
            VideoCodec::H264,
            VideoLimits::for_viewer(60.0),
            QualityPreset::Balanced,
            &capabilities,
            &[CAPABILITY_DISPLAY_SWITCH.to_owned()],
        );
        let shared = session.shared.clone();
        let mut engine = streaming(1);
        engine.record.displays = crate::protocol::DisplayList::listed(vec![display(1), display(2)]);
        engine.notice = Some((NoticeCode::DisplaySwitchFailed, "unplugged".into(), 1));
        shared.state.send_replace(engine);
        let cancel = shared.cancel.clone();
        let running = tokio::spawn(run(session, host, async move {
            cancel.cancelled().await;
            WorkerExit::Cancelled
        }));
        // Everything up to the first `Stats`, as JSON.
        let mut seen = Vec::new();
        loop {
            let message: serde_json::Value = wire::read_header(&mut read, Duration::from_secs(5))
                .await
                .unwrap()
                .unwrap();
            if message["t"] == "stats" {
                break;
            }
            seen.push(message);
        }
        let state = seen.iter().find(|m| m["t"] == "state").unwrap();
        let notice = seen.iter().any(|m| m["t"] == "notice");
        if listed {
            assert_eq!(state["displays"][1]["id"], 2);
            assert!(notice);
        } else {
            assert!(state.get("displays").is_none(), "{state}");
            assert!(!notice);
        }

        wire::write_message(&mut write, &ViewerMessage::SelectDisplay { id: 2 }, None)
            .await
            .unwrap();
        if listed {
            tokio::time::timeout(Duration::from_secs(5), async {
                let mut drained = std::collections::VecDeque::new();
                loop {
                    shared.lane.drain_into(&mut drained);
                    if drained
                        .iter()
                        .any(|(command, _)| matches!(command, LaneCommand::SelectDisplay(2)))
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            shared.cancel.cancel();
        } else {
            let stopped = loop {
                let message: HostMessage = wire::read_header(&mut read, Duration::from_secs(5))
                    .await
                    .unwrap()
                    .unwrap();
                if let HostMessage::Stopped { reason, .. } = message {
                    break reason;
                }
                if let HostMessage::Video { .. } = message {
                    wire::read_payload(&mut read).await.unwrap();
                }
            };
            assert_eq!(stopped, StopReason::ProtocolError);
        }
        drop((read, write));
        running.await.unwrap();
    }
}

/// A viewer still writing when the host stops it hears why. Input that
/// reaches a closed socket resets the connection, and the reset discards
/// a `Stopped` the viewer has not read yet; so the host reads on until the
/// viewer closes.
#[tokio::test]
async fn stopped_survives_input_sent_after_the_stop() {
    use tokio::net::{TcpListener, TcpStream};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut viewer = TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let (host, _) = listener.accept().await.unwrap();
    let session = Session::new(
        Arc::new(Policy::new(false)),
        CancellationToken::new(),
        VideoCodec::Jpeg,
        VideoLimits::for_viewer(60.0),
        QualityPreset::Balanced,
        &[],
        &[],
    );
    let cancel = session.shared.cancel.clone();
    let running = tokio::spawn(run(session.clone(), host, async move {
        cancel.cancelled().await;
        WorkerExit::Cancelled
    }));
    session.end(StopReason::Revoked, stop_message(StopReason::Revoked));
    tokio::time::sleep(Duration::from_millis(50)).await;
    let _ = wire::write_message(&mut viewer, &ViewerMessage::Ping {}, None).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    loop {
        match wire::read_header(&mut viewer, Duration::from_secs(1)).await {
            Ok(Some(HostMessage::Stopped { reason, .. })) => {
                assert_eq!(reason, StopReason::Revoked);
                break;
            }
            Ok(Some(_)) => {}
            other => panic!("closed without Stopped: {other:?}"),
        }
    }
    drop(viewer);
    running.await.unwrap();
}
