//! Which units a session sends: stale generations, skipped predictions, and the state each follows.
use super::*;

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
