use super::*;
use crate::{
    CursorKind, PeerCursorsSlot, Pull, ShapeTable, ViewerStateSlot,
    protocol::{ShapeRecord, ShapeSlot},
    stats::ViewerStatsAcc,
};

/// A live leg retired while awaiting a video or cursor-shape payload drops
/// the completed payload instead of writing its receipt or picture into the
/// promoted session's outbound, sink or shape table.
#[tokio::test]
async fn retiring_a_leg_mid_payload_leaves_the_promoted_session_untouched() {
    for shape_case in [false, true] {
        let now = Instant::now();
        let shared = Arc::new(ViewerShared {
            state: Mutex::new(ViewerStateSlot {
                codec: VideoCodec::H264,
                capabilities: Vec::new(),
                quality: QualityPreset::Balanced,
                host: None,
                route: None,
                link: None,
                paused: false,
                control_requested: false,
                control_wanted: None,
                local_reason: None,
                notice: None,
                stopped: None,
                entered_streaming: now,
            }),
            stats: Mutex::new(ViewerStatsAcc::new(now, 60)),
            cursor: Mutex::new(CursorSlot::default()),
            peer_cursors: Mutex::new(PeerCursorsSlot::default()),
            shapes: Mutex::new(ShapeTable::default()),
            outbound: Outbound::new(None, false),
        });
        let sink = VideoSink::for_session(Arc::downgrade(&shared), 60, false);
        sink.on_state(1, true);
        let consumer = sink.attach().unwrap();
        let leg = Leg::live(None, true);
        let (client, mut host) = tokio::io::duplex(4096);
        let run_shared = shared.clone();
        let run_sink = sink.clone();
        let run_leg = leg.clone();
        let reading = tokio::spawn(async move {
            let mut read = Stamped {
                inner: client,
                leg: &run_leg,
            };
            let mut reader = Reader {
                shared: &run_shared,
                sink: &run_sink,
                leg: &run_leg,
                codec: VideoCodec::H264,
                limits: VideoLimits::for_viewer(60.0),
                cursor_shapes: true,
                peer_cursors: false,
                last_seq: 9,
                generation: 1,
            };
            reader.run(&mut read).await
        });

        let mut framed = Vec::new();
        if shape_case {
            let header = HostMessage::CursorShape(ShapeRecord {
                id: ShapeSlot::new(0).unwrap(),
                kind: CursorKind::Arrow,
                hot_x: 0,
                hot_y: 0,
                width: 2,
                height: 2,
            });
            wire::write_message(&mut framed, &header, Some(&[255; 16]))
                .await
                .unwrap();
        } else {
            let header = HostMessage::Video {
                seq: 10,
                generation: 1,
                frame_id: 10,
                keyframe: true,
                duplicate: false,
                width: 64,
                height: 64,
                pts_us: 0,
                host_us: 1_000,
            };
            wire::write_message(&mut framed, &header, Some(&[7; 32]))
                .await
                .unwrap();
        }
        // Hold back the final payload byte until after the leg retires.
        let split = framed.len() - 1;
        host.write_all(&framed[..split]).await.unwrap();
        host.flush().await.unwrap();
        crate::test_support::until_within(Duration::from_secs(2), || {
            leg.silent_for(Instant::now()) < Duration::from_secs(1)
        })
        .await;
        tokio::task::yield_now().await;

        leg.retire();
        sink.switch();
        shared.outbound.restart(None, false);
        shared.shapes.lock().forget_slots();

        host.write_all(&framed[split..]).await.unwrap();
        drop(host);
        let ended = reading.await.unwrap();
        assert!(matches!(ended, Ended::Transport(..)));

        let check_at = Instant::now();
        assert!(matches!(
            shared.outbound.next(check_at, check_at),
            Next::Send(ViewerMessage::Resume {})
        ));
        assert!(matches!(
            shared.outbound.next(check_at, check_at),
            Next::Idle(_)
        ));
        assert!(matches!(consumer.next(Duration::ZERO, 4096), Pull::Timeout));
        assert!(
            shared
                .shapes
                .lock()
                .number(ShapeSlot::new(0).unwrap())
                .is_none()
        );
    }
}
