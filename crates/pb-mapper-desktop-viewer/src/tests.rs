use super::*;
use crate::{
    Display, Key, VideoLimits,
    protocol::{
        CAPABILITY_ARRIVAL_TIME, CAPABILITY_CURSOR_SEQUENCE, CAPABILITY_CURSOR_SHAPE,
        CAPABILITY_ENCODER_DWELL, CAPABILITY_KEYFRAME_SEQ, CAPABILITY_PEER_CURSORS,
        CAPABILITY_STANDBY, HostMessage, RejectReason, StopReason, ViewerMessage,
    },
    wire,
};
use tokio::io::DuplexStream;

const TOKEN: &str = "0123456789012345678901234567890123456789012";

fn config() -> ViewerConfig {
    ViewerConfig {
        codecs: vec![VideoCodec::H264],
        limits: VideoLimits::for_viewer(60.0),
        fps_override: false,
        quality: QualityPreset::Balanced,
        progress: None,
    }
}

async fn send(host: &mut DuplexStream, message: HostMessage, payload: Option<&[u8]>) {
    wire::write_message(host, &message, payload).await.unwrap();
}

/// The viewer's next message other than a ping.
async fn receive(host: &mut DuplexStream) -> ViewerMessage {
    loop {
        match wire::read_header(host, Duration::from_secs(5))
            .await
            .unwrap()
        {
            Some(ViewerMessage::Ping {}) => {}
            Some(message) => return message,
            None => panic!("the viewer closed the stream"),
        }
    }
}

/// Read until a message matches, returning it.
async fn until(
    host: &mut DuplexStream,
    mut matches: impl FnMut(&ViewerMessage) -> bool,
) -> ViewerMessage {
    loop {
        let message = receive(host).await;
        if matches(&message) {
            return message;
        }
    }
}

fn state(generation: u64, controlling: bool) -> HostMessage {
    HostMessage::State(StateRecord {
        room: None,
        access: None,
        state: SessionState::Streaming,
        reason: None,
        message: String::new(),
        control_allowed: true,
        controlling,
        generation,
        display: Some(Display {
            id: 1,
            name: "scripted".into(),
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        }),
        desktop: DesktopKind::Ordinary,
        video: Some(VideoSize {
            width: 1920,
            height: 1080,
        }),
        modes: None,
        displays: None,
    })
}

fn video(seq: u64, generation: u64, frame_id: u64, keyframe: bool) -> HostMessage {
    HostMessage::Video {
        seq,
        generation,
        frame_id,
        keyframe,
        duplicate: false,
        width: 1920,
        height: 1080,
        pts_us: 0,
        host_us: 2_000,
    }
}

async fn pull(consumer: &crate::VideoConsumer) -> VideoUnit {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match consumer.next(Duration::ZERO, 1 << 20) {
                Pull::Unit(unit) => return unit,
                Pull::Timeout => tokio::time::sleep(Duration::from_millis(5)).await,
                other => panic!("expected a unit, got {other:?}"),
            }
        }
    })
    .await
    .unwrap()
}

/// Poll `condition` for up to 5 s.
async fn eventually(condition: impl FnMut() -> bool) {
    crate::test_support::until_within(Duration::from_secs(5), condition).await;
}

fn accepted() -> HostMessage {
    accepted_with(VideoCodec::H264)
}

fn accepted_with(codec: VideoCodec) -> HostMessage {
    HostMessage::Accepted {
        codec,
        limits: VideoLimits::for_viewer(60.0),
        nominal_fps: 60,
        quality: QualityPreset::Balanced,
        capabilities: vec!["lock".into()],
        ticket: None,
    }
}

/// Connect over a duplex stream; the host side answers `answer`.
async fn connect(
    answer: HostMessage,
) -> (
    std::result::Result<Viewer, ConnectError>,
    DuplexStream,
    ViewerMessage,
) {
    connect_with(config(), answer).await
}

async fn connect_with(
    config: ViewerConfig,
    answer: HostMessage,
) -> (
    std::result::Result<Viewer, ConnectError>,
    DuplexStream,
    ViewerMessage,
) {
    let (viewer, mut host) = tokio::io::duplex(1 << 20);
    let connecting = tokio::spawn(Viewer::start(viewer, TOKEN.into(), config, None, None));
    let authenticate = receive(&mut host).await;
    send(&mut host, answer, None).await;
    (connecting.await.unwrap(), host, authenticate)
}

#[tokio::test]
async fn scripted_host_session_acknowledges_first_and_authorises_input_by_presentation() {
    let rejected = async |reason| connect(HostMessage::Rejected { reason }).await.0.err();
    assert!(matches!(
        rejected(RejectReason::Busy).await,
        Some(ConnectError::Busy)
    ));
    assert!(matches!(
        rejected(RejectReason::Denied).await,
        Some(ConnectError::Denied)
    ));
    assert!(matches!(
        rejected(RejectReason::InvalidRequest).await,
        Some(ConnectError::InvalidRequest)
    ));

    // A legacy v2 host rejects an empty video offer before renegotiating
    // the room. A still request cannot silently replace its active video.
    let (mut stream, mut old) = tokio::io::duplex(1 << 14);
    let still = ViewerConfig::new(vec![VideoCodec::Jpeg]);
    let (declined, ()) = tokio::join!(
        crate::session::handshake(&mut stream, TOKEN.into(), &still, None, true),
        async {
            let ViewerMessage::Authenticate {
                codecs,
                capabilities,
                ..
            } = receive(&mut old).await
            else {
                panic!("expected Authenticate");
            };
            assert!(codecs.is_empty());
            assert!(
                capabilities
                    .iter()
                    .any(|c| c == crate::protocol::CAPABILITY_STILLS)
            );
            send(
                &mut old,
                HostMessage::Rejected {
                    reason: RejectReason::InvalidRequest,
                },
                None,
            )
            .await;
        }
    );
    assert!(matches!(declined, Err(ConnectError::InvalidRequest)));

    let (viewer, mut host, authenticate) = connect(accepted()).await;
    let viewer = viewer.unwrap();
    let ViewerMessage::Authenticate {
        token,
        codecs,
        capabilities,
        ..
    } = authenticate
    else {
        panic!("expected Authenticate first");
    };
    assert_eq!(token, TOKEN);
    assert_eq!(codecs, [VideoCodec::H264]);
    assert_eq!(
        capabilities,
        [
            crate::protocol::CAPABILITY_ACTIVITY,
            crate::protocol::CAPABILITY_ROOM,
            crate::protocol::CAPABILITY_OPERATORS,
            crate::protocol::CAPABILITY_SHARED,
            CAPABILITY_ENCODER_DWELL,
            CAPABILITY_CURSOR_SEQUENCE,
            CAPABILITY_DISPLAY_MODE,
            CAPABILITY_CURSOR_SHAPE,
            CAPABILITY_PEER_CURSORS,
            CAPABILITY_ARRIVAL_TIME,
            CAPABILITY_KEYFRAME_SEQ,
            CAPABILITY_STANDBY,
            crate::protocol::CAPABILITY_UNLOCK,
            CAPABILITY_DISPLAY_SWITCH,
        ]
    );

    // Receipts and probe echoes need no consumer at all. A host that did not
    // list `arrival_time` gets no arrival time, which it would reject.
    send(&mut host, state(1, false), None).await;
    send(&mut host, HostMessage::Probe { nonce: 7 }, None).await;
    send(&mut host, video(1, 1, 1, true), Some(&[1; 64])).await;
    let (mut echoed, mut received) = (false, false);
    while !(echoed && received) {
        match receive(&mut host).await {
            ViewerMessage::ProbeEcho {
                nonce: 7,
                at_us: None,
            } => echoed = true,
            ViewerMessage::Received {
                seq: 1,
                at_us: None,
            } => received = true,
            other => panic!("unexpected {other:?}"),
        }
    }

    // Input waits for a presented frame and for control.
    let shift = [Input::Key {
        key: Key::Shift,
        down: true,
    }];
    assert!(matches!(viewer.input(1, &shift), Err(InputError::NotFresh)));
    let consumer = viewer.video_sink().attach().unwrap();
    let unit = pull(&consumer).await;
    assert!(unit.keyframe && unit.discontinuity);
    assert!(consumer.presented(1, 1));
    until(&mut host, |m| {
        matches!(
            m,
            ViewerMessage::Presented {
                generation: 1,
                frame_id: 1
            }
        )
    })
    .await;
    assert!(viewer.status().fresh);
    assert!(matches!(
        viewer.input(1, &shift),
        Err(InputError::NotControlling)
    ));
    viewer.request_control(true).unwrap();
    until(&mut host, |m| {
        matches!(m, ViewerMessage::Control { enabled: true })
    })
    .await;
    send(&mut host, state(1, true), None).await;
    eventually(|| viewer.status().controlling).await;
    assert!(matches!(viewer.input(2, &shift), Err(InputError::NotFresh)));
    // A physical key goes only to a host that listed `physical_keys`, as a
    // 0.11 host did not: the whole batch stays here.
    let physical = [
        shift[0].clone(),
        Input::PhysicalKey {
            usage: 0x04,
            down: true,
        },
    ];
    assert!(matches!(
        viewer.input(1, &physical),
        Err(InputError::NotOffered)
    ));
    // So does a scroll in 1/120 of a notch, to a host that listed
    // `wheel_hires`, as a 0.12 host did not.
    let scroll = [
        shift[0].clone(),
        Input::Scroll {
            horizontal: 0,
            vertical: 120,
            continuous: false,
        },
    ];
    assert!(matches!(
        viewer.input(1, &scroll),
        Err(InputError::NotOffered)
    ));
    viewer.input(1, &shift).unwrap();
    let ViewerMessage::Input { event } = receive(&mut host).await else {
        panic!("expected the input");
    };
    assert_eq!(
        (event.generation, event.frame_id, event.sequence),
        (1, 1, 1)
    );

    // A unit of an older generation is acknowledged and never shown.
    send(&mut host, state(2, false), None).await;
    send(&mut host, video(2, 1, 2, false), Some(&[2; 64])).await;
    until(&mut host, |m| {
        matches!(m, ViewerMessage::Received { seq: 2, .. })
    })
    .await;
    assert!(matches!(
        consumer.next(Duration::from_millis(20), 1 << 20),
        Pull::Timeout
    ));
    let status = viewer.status();
    assert!(!status.fresh && !status.controlling && status.generation == 2);

    // The host's own reason ends the session, and the consumer exits.
    send(
        &mut host,
        HostMessage::Stopped {
            reason: StopReason::HostEnded,
            message: "ended by the host".into(),
        },
        None,
    )
    .await;
    eventually(|| viewer.status().state == ViewerState::Stopped).await;
    let status = viewer.status();
    assert_eq!(status.reason, Some(ViewerReason::HostEnded));
    assert_eq!(status.message, "ended by the host");
    assert!(matches!(
        consumer.next(Duration::ZERO, 1 << 20),
        Pull::Closed
    ));
    assert!(matches!(viewer.input(2, &shift), Err(InputError::Closed)));
    viewer.stop().await.unwrap();
}

mod stills;
