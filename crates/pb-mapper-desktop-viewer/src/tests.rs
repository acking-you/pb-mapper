use super::{session::VIEWER_TICK, *};
use crate::{
    Display, Key, VideoLimits,
    protocol::{
        CAPABILITY_ARRIVAL_TIME, CAPABILITY_CURSOR_SEQUENCE, CAPABILITY_CURSOR_SHAPE,
        CAPABILITY_ENCODER_DWELL, CAPABILITY_FPS_OVERRIDE, CAPABILITY_H265,
        CAPABILITY_KEYFRAME_SEQ, CAPABILITY_PEER_CURSORS, CAPABILITY_STANDBY, CAPABILITY_UNLOCK,
        HostMessage, PeerColor, PeerSlot, RejectReason, StopReason, ViewerMessage,
    },
    wire,
};
use std::{
    pin::Pin,
    sync::atomic::{AtomicBool, Ordering},
    task::{Context, Poll},
};
use tokio::io::{AsyncWriteExt, DuplexStream, ReadBuf};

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

/// H.265 and a chosen frame rate are capabilities, so an older host sees
/// only H.264 and values it ignores; H.265 is taken only when offered.
#[tokio::test]
async fn h265_is_offered_as_a_capability_and_accepted_only_when_offered() {
    let h265 = || ViewerConfig {
        codecs: vec![VideoCodec::H265, VideoCodec::H264],
        fps_override: true,
        ..config()
    };
    let (viewer, mut host, authenticate) =
        connect_with(h265(), accepted_with(VideoCodec::H265)).await;
    let viewer = viewer.unwrap();
    let ViewerMessage::Authenticate {
        codecs,
        capabilities,
        ..
    } = authenticate
    else {
        panic!("expected Authenticate first");
    };
    assert_eq!(codecs, [VideoCodec::H264]);
    assert_eq!(
        capabilities,
        [
            CAPABILITY_ENCODER_DWELL,
            CAPABILITY_CURSOR_SEQUENCE,
            CAPABILITY_DISPLAY_MODE,
            CAPABILITY_CURSOR_SHAPE,
            CAPABILITY_PEER_CURSORS,
            CAPABILITY_ARRIVAL_TIME,
            CAPABILITY_KEYFRAME_SEQ,
            CAPABILITY_STANDBY,
            CAPABILITY_UNLOCK,
            CAPABILITY_DISPLAY_SWITCH,
            CAPABILITY_H265,
            CAPABILITY_FPS_OVERRIDE
        ]
    );
    assert_eq!(viewer.status().stats.codec, VideoCodec::H265);
    send(&mut host, state(1, false), None).await;
    send(&mut host, video(1, 1, 1, true), Some(&[1; 64])).await;
    let consumer = viewer.video_sink().attach().unwrap();
    assert_eq!(pull(&consumer).await.codec, VideoCodec::H265);
    drop(host);
    viewer.stop().await.unwrap();

    let (unasked, _, _) = connect(accepted_with(VideoCodec::H265)).await;
    assert!(matches!(unasked, Err(ConnectError::Protocol(_))));
    // H.265 alone would leave an older host no codec it knows.
    let alone = ViewerConfig {
        codecs: vec![VideoCodec::H265],
        ..config()
    };
    let (stream, _host) = tokio::io::duplex(64);
    assert!(matches!(
        Viewer::over_stream_for_test(stream, TOKEN.into(), alone).await,
        Err(ConnectError::InvalidRequest)
    ));
}

/// The offer follows the decoders, and the limits the one the host picks
/// first: a phone whose H.265 decoder stops at 1080p, probed upright,
/// keeps H.265 at the default size. Without a decoder, JPEG.
#[test]
fn the_offer_and_limits_follow_the_decoders() {
    let native =
        |decoders| ViewerConfig::for_decoders(decoders, crate::Resolution::default(), 60.0, None);
    let phone = native(Decoders {
        h264: Some((3840, 2160)),
        h265: Some((1080, 1920)),
    });
    assert_eq!(phone.codecs, [VideoCodec::H265, VideoCodec::H264]);
    let bounds = |config: &ViewerConfig| (config.limits.max_width, config.limits.max_height);
    assert_eq!(bounds(&phone), (1920, 1080));
    let none = native(Decoders::default());
    assert!(
        none.capabilities()
            .contains(&CAPABILITY_DISPLAY_MODE.to_owned())
    );
    assert_eq!(
        (none.codecs.as_slice(), bounds(&none)),
        (&[VideoCodec::Jpeg][..], (3840, 2160))
    );
}

/// A host that did not list `display_mode` is never asked for a mode,
/// even one whose state carries modes; one that did is asked, live, and
/// only while this viewer controls it.
#[tokio::test]
async fn display_modes_are_asked_only_of_a_host_that_offers_them() {
    let mode = |width, height| Mode { width, height };
    for offered in [false, true] {
        let mut answer = accepted();
        if let HostMessage::Accepted { capabilities, .. } = &mut answer
            && offered
        {
            capabilities.push(CAPABILITY_DISPLAY_MODE.into());
        }
        let (viewer, mut host, _) = connect(answer).await;
        let viewer = viewer.unwrap();
        let with_modes = |controlling| {
            let HostMessage::State(mut record) = state(1, controlling) else {
                unreachable!()
            };
            record.modes = Some(ModeList {
                current: mode(1920, 1080),
                original: mode(1920, 1080),
                supported: vec![mode(1920, 1080), mode(1280, 720)],
            });
            HostMessage::State(record)
        };
        send(&mut host, with_modes(false), None).await;
        eventually(|| viewer.status().generation == 1).await;
        assert_eq!(viewer.status().modes.is_some(), offered);
        let smaller = ModeTarget::Size(mode(1280, 720));
        if !offered {
            assert_eq!(
                viewer.set_display_mode(smaller),
                Err(DisplayModeError::NotOffered)
            );
            continue;
        }
        assert_eq!(
            viewer.set_display_mode(smaller),
            Err(DisplayModeError::NotControlling)
        );
        viewer.request_control(true).unwrap();
        send(&mut host, with_modes(true), None).await;
        eventually(|| viewer.status().controlling).await;
        assert_eq!(
            viewer.set_display_mode(ModeTarget::Size(mode(800, 600))),
            Err(DisplayModeError::NotListed)
        );
        assert_eq!(viewer.set_display_mode(smaller), Ok(mode(1280, 720)));
        until(&mut host, |message| {
            matches!(
                message,
                ViewerMessage::DisplayMode {
                    width: 1280,
                    height: 720
                }
            )
        })
        .await;
        viewer.stop().await.unwrap();
    }
}

/// A host that did not list `display_switch` is never asked to switch,
/// even one whose state lists displays; one that did is asked, live, only
/// while this viewer controls it, for a display it listed. The display it
/// shares is asked for too, so that a choice back to it wins over a switch
/// already sent.
#[tokio::test]
async fn a_display_switch_is_asked_only_of_a_host_that_offers_it() {
    let display = |id: u32, x: i32| Display {
        id,
        name: "scripted".into(),
        x,
        y: 0,
        width: 1920,
        height: 1080,
    };
    let displays = vec![display(1, 0), display(2, 1920)];
    for offered in [false, true] {
        let mut answer = accepted();
        if let HostMessage::Accepted { capabilities, .. } = &mut answer
            && offered
        {
            capabilities.push(CAPABILITY_DISPLAY_SWITCH.into());
        }
        let (viewer, mut host, _) = connect(answer).await;
        let viewer = viewer.unwrap();
        let with_displays = |controlling| {
            let HostMessage::State(mut record) = state(1, controlling) else {
                unreachable!()
            };
            record.displays = DisplayList::listed(displays.clone());
            HostMessage::State(record)
        };
        send(&mut host, with_displays(false), None).await;
        eventually(|| viewer.status().generation == 1).await;
        if !offered {
            assert_eq!(viewer.status().displays, None);
            assert_eq!(
                viewer.select_display(2),
                Err(DisplaySwitchError::NotOffered)
            );
            continue;
        }
        assert_eq!(viewer.status().displays.as_ref(), Some(&displays));
        assert_eq!(
            viewer.select_display(2),
            Err(DisplaySwitchError::NotControlling)
        );
        viewer.request_control(true).unwrap();
        send(&mut host, with_displays(true), None).await;
        eventually(|| viewer.status().controlling).await;
        assert_eq!(viewer.select_display(3), Err(DisplaySwitchError::NotListed));
        assert_eq!(viewer.select_display(2), Ok(()));
        let asked = until(&mut host, |message| {
            matches!(message, ViewerMessage::SelectDisplay { .. })
        })
        .await;
        assert!(matches!(asked, ViewerMessage::SelectDisplay { id: 2 }));
        // Back to the display shared now, before the host answered.
        assert_eq!(viewer.select_display(1), Ok(()));
        let asked = until(&mut host, |message| {
            matches!(message, ViewerMessage::SelectDisplay { .. })
        })
        .await;
        assert!(matches!(asked, ViewerMessage::SelectDisplay { id: 1 }));
        viewer.stop().await.unwrap();
    }
}

/// A report the host sampled before it took this viewer's last move is set
/// aside while this viewer controls: the host never reports that move's
/// echo, so the cursor would stay where the host's pointer is not. One at
/// or after the move is taken, and so is any once control is given up.
#[tokio::test]
async fn a_cursor_report_older_than_the_last_move_is_set_aside_while_controlling() {
    let (viewer, mut host, _) = connect(accepted()).await;
    let viewer = viewer.unwrap();
    send(&mut host, state(1, false), None).await;
    send(&mut host, video(1, 1, 1, true), Some(&[1; 64])).await;
    let consumer = viewer.video_sink().attach().unwrap();
    pull(&consumer).await;
    assert!(consumer.presented(1, 1));
    viewer.request_control(true).unwrap();
    until(&mut host, |m| {
        matches!(m, ViewerMessage::Control { enabled: true })
    })
    .await;
    send(&mut host, state(1, true), None).await;
    eventually(|| viewer.status().controlling).await;

    let cursor = |x, input_sequence| HostMessage::Cursor {
        generation: 1,
        x,
        y: 0,
        visible: true,
        input_sequence: Some(input_sequence),
        shape: None,
    };
    let seen = || {
        let view = viewer.view();
        (view.cursor_seq, view.cursor_x)
    };
    // The first report of a generation is taken, however old.
    send(&mut host, cursor(10, 0), None).await;
    eventually(|| seen().1 == 10).await;
    let first = seen().0;
    viewer.input(1, &[Input::Move { x: 20, y: 0 }]).unwrap();
    let ViewerMessage::Input { event } =
        until(&mut host, |m| matches!(m, ViewerMessage::Input { .. })).await
    else {
        unreachable!()
    };
    send(&mut host, cursor(30, event.sequence - 1), None).await;
    send(&mut host, cursor(40, event.sequence), None).await;
    eventually(|| seen().1 == 40).await;
    assert_eq!(seen().0, first + 1, "the older report was taken");

    viewer.request_control(false).unwrap();
    send(&mut host, cursor(50, 0), None).await;
    eventually(|| seen().1 == 50).await;
    drop(host);
    viewer.stop().await.unwrap();
}

/// To a host that listed `wheel_hires`, a scroll goes as it was given, in
/// 1/120 of a notch, its continuity named only when set.
#[tokio::test]
async fn a_host_that_lists_wheel_hires_is_sent_scrolls() {
    let (viewer, mut host, _) = connect(HostMessage::Accepted {
        codec: VideoCodec::H264,
        limits: VideoLimits::for_viewer(60.0),
        nominal_fps: 60,
        quality: QualityPreset::Balanced,
        capabilities: vec![crate::protocol::CAPABILITY_WHEEL_HIRES.into()],
        ticket: None,
    })
    .await;
    let viewer = viewer.unwrap();
    send(&mut host, state(1, false), None).await;
    send(&mut host, video(1, 1, 1, true), Some(&[1; 64])).await;
    let consumer = viewer.video_sink().attach().unwrap();
    pull(&consumer).await;
    assert!(consumer.presented(1, 1));
    viewer.request_control(true).unwrap();
    send(&mut host, state(1, true), None).await;
    eventually(|| viewer.status().controlling).await;
    let scroll = |vertical, continuous| Input::Scroll {
        horizontal: 2,
        vertical,
        continuous,
    };
    viewer
        .input(1, &[scroll(-9, true), scroll(240, false)])
        .unwrap();
    for (vertical, continuous) in [(-9, true), (240, false)] {
        let ViewerMessage::Input { event } =
            until(&mut host, |m| matches!(m, ViewerMessage::Input { .. })).await
        else {
            unreachable!()
        };
        assert!(matches!(
            event.input,
            Input::Scroll { horizontal: 2, vertical: v, continuous: c }
                if v == vertical && c == continuous
        ));
    }
    viewer.stop().await.unwrap();
}

/// What a host that listed `cursor_shape` defines in `slot`.
fn shape_record(slot: usize, kind: crate::CursorKind) -> (HostMessage, crate::CursorShape) {
    let shape = crate::CursorShape::new(kind, 2, 1, (1, 0), vec![kind as u8; 8]).unwrap();
    let id = crate::protocol::ShapeSlot::new(slot).unwrap();
    (
        HostMessage::CursorShape(crate::protocol::ShapeRecord::new(id, &shape)),
        shape,
    )
}

/// A host that listed `cursor_shape` defines shapes in slots and names one
/// in each report: the viewer takes the shape of a report whose position
/// its own move overtook, follows a slot the host overwrites, and treats a
/// slot never defined as a broken protocol.
#[tokio::test]
async fn the_shape_of_every_report_is_taken_and_follows_its_slot() {
    let (viewer, mut host, _) = connect(HostMessage::Accepted {
        codec: VideoCodec::H264,
        limits: VideoLimits::for_viewer(60.0),
        nominal_fps: 60,
        quality: QualityPreset::Balanced,
        capabilities: vec![CAPABILITY_CURSOR_SHAPE.into()],
        ticket: None,
    })
    .await;
    let viewer = viewer.unwrap();
    send(&mut host, state(1, false), None).await;
    send(&mut host, video(1, 1, 1, true), Some(&[1; 64])).await;
    let consumer = viewer.video_sink().attach().unwrap();
    pull(&consumer).await;
    assert!(consumer.presented(1, 1));
    viewer.request_control(true).unwrap();
    send(&mut host, state(1, true), None).await;
    eventually(|| viewer.status().controlling).await;
    let cursor = |x, input_sequence, slot: Option<usize>| HostMessage::Cursor {
        generation: 1,
        x,
        y: 0,
        visible: true,
        input_sequence: Some(input_sequence),
        shape: slot.and_then(crate::protocol::ShapeSlot::new),
    };
    // The generation's first report, taken as every first one is.
    send(&mut host, cursor(10, 0, None), None).await;
    eventually(|| viewer.view().cursor_x == 10).await;
    viewer.input(1, &[Input::Move { x: 20, y: 0 }]).unwrap();
    let ViewerMessage::Input { event } =
        until(&mut host, |m| matches!(m, ViewerMessage::Input { .. })).await
    else {
        unreachable!()
    };
    // Sampled before the move: its position is set aside.
    let cursor = |slot| cursor(5, event.sequence - 1, Some(slot));
    let shown = || {
        let view = viewer.view();
        (view.cursor_shape, viewer.cursor_shape(view.cursor_shape))
    };

    let (define, ibeam) = shape_record(0, crate::CursorKind::Ibeam);
    send(&mut host, define, Some(ibeam.rgba())).await;
    assert_eq!(shown().0, 0, "defined, not yet named");
    send(&mut host, cursor(0), None).await;
    eventually(|| shown().1.as_ref() == Some(&ibeam)).await;
    let (first, _) = shown();
    assert_eq!(viewer.view().cursor_x, 10);
    // The host overwrites the slot in use: a new number, the old one gone.
    let (define, custom) = shape_record(0, crate::CursorKind::Custom);
    send(&mut host, define, Some(custom.rgba())).await;
    eventually(|| shown().1.as_ref() == Some(&custom)).await;
    assert_ne!(shown().0, first);
    assert_eq!(viewer.cursor_shape(first), None);

    send(&mut host, cursor(1), None).await;
    eventually(|| viewer.status().reason == Some(ViewerReason::Protocol)).await;
    viewer.stop().await.unwrap();
}

/// Once the counter has gone round, a new definition passes over every
/// number a slot holds and the one last asked for: no number resolves to a
/// bitmap other than its own, and the one a caller shows keeps its own.
#[test]
fn a_shape_number_never_names_two_definitions_after_the_counter_wraps() {
    use crate::{CursorKind, CursorShape, protocol::ShapeSlot};
    let shape = |kind| CursorShape::new(kind, 1, 1, (0, 0), vec![kind as u8; 4]).unwrap();
    let slot = |index| ShapeSlot::new(index).unwrap();
    let mut table = ShapeTable::default();
    let arrow = table.define(slot(0), shape(CursorKind::Arrow));
    let ibeam = table.define(slot(1), shape(CursorKind::Ibeam));
    // Shown, then overwritten in its slot: no slot holds it any more.
    assert_eq!(table.shape(ibeam), Some(shape(CursorKind::Ibeam)));
    let hand = table.define(slot(1), shape(CursorKind::Hand));
    assert_eq!((arrow, ibeam, hand), (1, 2, 3));

    // The next number would be 1, 2 and 3 again.
    table.defined = u16::MAX - 1;
    assert_eq!(table.define(slot(2), shape(CursorKind::Wait)), u16::MAX);
    let custom = table.define(slot(3), shape(CursorKind::Custom));
    assert_eq!(custom, 4);
    for (number, kind) in [
        (arrow, CursorKind::Arrow),
        (hand, CursorKind::Hand),
        (custom, CursorKind::Custom),
    ] {
        assert_eq!(table.shape(number), Some(shape(kind)));
    }
    // The number last asked for is free again once another is asked for.
    assert_eq!(table.shape(ibeam), None);
    table.shape(custom);
    table.defined = 1;
    assert_eq!(table.define(slot(4), shape(CursorKind::Move)), ibeam);
}

/// A shape from a host that did not list `cursor_shape`, or whose bitmap is
/// not the size its header gives, breaks the protocol.
#[tokio::test]
async fn an_unasked_or_misfit_shape_breaks_the_protocol() {
    for listed in [false, true] {
        let capabilities = if listed {
            vec![CAPABILITY_CURSOR_SHAPE.into()]
        } else {
            vec![]
        };
        let (viewer, mut host, _) = connect(HostMessage::Accepted {
            codec: VideoCodec::H264,
            limits: VideoLimits::for_viewer(60.0),
            nominal_fps: 60,
            quality: QualityPreset::Balanced,
            capabilities,
            ticket: None,
        })
        .await;
        let viewer = viewer.unwrap();
        let (define, shape) = shape_record(0, crate::CursorKind::Arrow);
        let rgba = if listed {
            &shape.rgba()[1..]
        } else {
            shape.rgba()
        };
        send(&mut host, define, Some(rgba)).await;
        eventually(|| viewer.status().reason == Some(ViewerReason::Protocol)).await;
        viewer.stop().await.unwrap();
    }
}

/// Dart reconnects after 5 s without video while streaming: neither
/// unavailable capture nor a pause may count, however long, before the
/// host's IDR arrives.
#[tokio::test]
async fn time_without_video_counts_only_while_streaming() {
    let (viewer, mut host, _) = connect(accepted()).await;
    let viewer = viewer.unwrap();
    send(&mut host, state(1, false), None).await;
    send(&mut host, video(1, 1, 1, true), Some(&[1; 64])).await;
    until(&mut host, |m| {
        matches!(m, ViewerMessage::Received { seq: 1, .. })
    })
    .await;
    let age_within = |due: Instant| {
        let status = viewer.status();
        assert_eq!(status.state, ViewerState::Streaming);
        assert!(status.last_video_age_ms.unwrap() <= saturating_millis(due.elapsed()));
    };

    let HostMessage::State(streaming) = state(1, false) else {
        unreachable!()
    };
    let unavailable = StateRecord {
        state: SessionState::CaptureUnavailable,
        ..streaming
    };
    send(&mut host, HostMessage::State(unavailable), None).await;
    eventually(|| viewer.status().state == ViewerState::CaptureUnavailable).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let due = Instant::now();
    send(&mut host, state(2, false), None).await;
    eventually(|| viewer.status().state == ViewerState::Streaming).await;
    age_within(due);

    viewer.pause();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let due = Instant::now();
    viewer.resume();
    age_within(due);
    drop(host);
    viewer.stop().await.unwrap();
}

/// The host's figures reach the status the quality sheet reads: its
/// skipped ticks as a rate, what it sent, its encoder dwell and receipt
/// queue, beside the preset and ceiling the session asked for.
#[tokio::test]
async fn host_stats_reach_the_viewer_status() {
    let (viewer, mut host, _) = connect(accepted()).await;
    let viewer = viewer.unwrap();
    let stats = |skipped_ticks, keyframes| {
        HostMessage::Stats(crate::protocol::StatsRecord {
            capture_fps: 59.5,
            pace_fps: 60,
            target_fps: 60,
            fps_cap: 0,
            bitrate: 4_000_000,
            encoder_bitrate: 4_000_000,
            sent_bitrate: 3_900_000,
            rtt_ms: Some(40),
            base_rtt_ms: Some(38),
            queue_delay_ms: Some(2),
            ack_queue_ms: 12,
            forward_queue_ms: Some(4),
            reverse_queue_ms: Some(300),
            encoder_dwell_ms: Some(3),
            dropped_frames: 0,
            skipped_ticks,
            keyframes,
            frames: 60,
            bytes: 500_000,
            adaptation: crate::Adaptation::Steady,
            rate_model: crate::RateModel::Nominal,
            gop: u32::MAX,
        })
    };
    let keyframes = || viewer.status().stats.keyframes;
    send(&mut host, stats(10, 1), None).await;
    eventually(|| keyframes() == 1).await;
    // 30 more right behind it, as a link that held the first delivers
    // them: the host sent the two at least `STATS_INTERVAL` apart.
    send(&mut host, stats(40, 2), None).await;
    eventually(|| keyframes() == 2).await;
    let json = serde_json::to_value(viewer.status().stats).unwrap();
    let skipped = json["skipped_per_s"].as_f64().unwrap();
    assert!((15.0..=30.0).contains(&skipped), "{skipped}");
    assert_eq!(json["preset"], "balanced");
    assert_eq!(json["max_fps"], 60);
    assert_eq!(json["sent_bitrate"], 3_900_000);
    assert_eq!(json["encoder_dwell_ms"], 3);
    assert_eq!(json["ack_queue_ms"], 12);
    assert_eq!(json["forward_queue_ms"], 4);
    assert_eq!(json["reverse_queue_ms"], 300);
    viewer.set_quality(QualityPreset::Smooth);
    assert_eq!(viewer.status().stats.preset, QualityPreset::Smooth);
    drop(host);
    viewer.stop().await.unwrap();
}

/// The display the window is on caps the host at its rate from the next
/// tick, before any picture is judged, with the `FpsCap` every host takes; a
/// fractional mode asks the whole rate, back on a display as fast as the
/// session's maximum the cap is cleared, and a value that is no rate
/// changes nothing. A frame rate the user chose ignores the display.
#[tokio::test]
async fn the_window_display_caps_the_host_at_its_rate() {
    async fn next_cap(host: &mut DuplexStream) -> u32 {
        match until(host, |m| matches!(m, ViewerMessage::FpsCap { .. })).await {
            ViewerMessage::FpsCap { fps } => fps,
            other => panic!("expected an fps cap, got {other:?}"),
        }
    }
    async fn no_cap(host: &mut DuplexStream) {
        let sent = tokio::time::timeout(3 * VIEWER_TICK, next_cap(host)).await;
        assert!(sent.is_err(), "{sent:?}");
    }
    let at_120 = |fps_override| ViewerConfig {
        limits: VideoLimits::for_viewer(120.0),
        fps_override,
        ..config()
    };
    let (viewer, mut host, _) = connect_with(at_120(false), accepted()).await;
    let viewer = viewer.unwrap();
    send(&mut host, state(1, false), None).await;
    viewer.set_display_refresh(59.94);
    assert_eq!(next_cap(&mut host).await, 60);
    viewer.set_display_refresh(f64::NAN);
    no_cap(&mut host).await;
    viewer.set_display_refresh(119.88);
    assert_eq!(next_cap(&mut host).await, 120);
    drop(host);
    viewer.stop().await.unwrap();

    let (viewer, mut host, _) = connect_with(at_120(true), accepted()).await;
    let viewer = viewer.unwrap();
    send(&mut host, state(1, false), None).await;
    viewer.set_display_refresh(60.0);
    no_cap(&mut host).await;
    drop(host);
    viewer.stop().await.unwrap();
}

/// To a host that listed `arrival_time` and `keyframe_seq`, a probe echo
/// and a receipt carry when the probe, or the unit, was read, on the
/// session's clock,
/// and a decoder's request for an IDR, which drops predicted frames until
/// then, the last seq read; to one that did not, neither.
#[tokio::test]
async fn arrival_times_and_keyframe_seqs_go_to_a_host_that_listed_them() {
    let accepted_listing = |capabilities: &[&str]| HostMessage::Accepted {
        codec: VideoCodec::H264,
        limits: VideoLimits::for_viewer(60.0),
        nominal_fps: 60,
        quality: QualityPreset::Balanced,
        capabilities: capabilities
            .iter()
            .map(|value| (*value).to_owned())
            .collect(),
        ticket: None,
    };
    for listed in [true, false] {
        let answer = if listed {
            accepted_listing(&[CAPABILITY_ARRIVAL_TIME, CAPABILITY_KEYFRAME_SEQ])
        } else {
            accepted()
        };
        let (viewer, mut host, _) = connect(answer).await;
        let viewer = viewer.unwrap();
        send(&mut host, state(1, false), None).await;
        send(&mut host, HostMessage::Probe { nonce: 3 }, None).await;
        // The unit's header with the probe, its payload 30 ms later: the
        // receipt's time is the unit's, read whole.
        send(&mut host, video(1, 1, 1, true), None).await;
        let ViewerMessage::ProbeEcho { nonce: 3, at_us } = receive(&mut host).await else {
            panic!("expected the probe's echo");
        };
        tokio::time::sleep(Duration::from_millis(30)).await;
        host.write_u32(64).await.unwrap();
        host.write_all(&[1; 64]).await.unwrap();
        let ViewerMessage::Received {
            seq: 1,
            at_us: first,
        } = receive(&mut host).await
        else {
            panic!("expected the receipt");
        };
        assert_eq!(at_us.is_some(), listed);
        assert_eq!(first.is_some(), listed);
        if let Some((probe, unit)) = at_us.zip(first) {
            assert!(unit >= probe + 30_000, "{probe} {unit}");
        }
        // Shown: live, so a decoder's request goes at once.
        let consumer = viewer.video_sink().attach().unwrap();
        pull(&consumer).await;
        assert!(consumer.presented(1, 1));
        send(&mut host, video(2, 1, 2, false), Some(&[2; 64])).await;
        let ViewerMessage::Received { seq: 2, at_us } =
            until(&mut host, |m| matches!(m, ViewerMessage::Received { .. })).await
        else {
            panic!("expected the receipt");
        };
        assert!(at_us >= first, "{at_us:?} {first:?}");
        assert!(consumer.keyframe(KeyframeReason::Gap));
        let ViewerMessage::Keyframe {
            reason: KeyframeReason::Gap,
            after_seq,
        } = until(&mut host, |m| matches!(m, ViewerMessage::Keyframe { .. })).await
        else {
            panic!("expected the request");
        };
        assert_eq!(after_seq, listed.then_some(2));
        drop(host);
        viewer.stop().await.unwrap();
    }
}

/// An IDR slower to cross than the hold after a new generation: its
/// header answers the hold, so nothing asks for another while its payload
/// is still in transit.
#[tokio::test]
async fn an_idr_slower_than_the_hold_is_not_asked_for_again() {
    let (viewer, mut host, _) = connect(accepted()).await;
    let viewer = viewer.unwrap();
    send(&mut host, state(1, false), None).await;
    // The header now, its payload record only once the hold has expired.
    send(&mut host, video(1, 1, 1, true), None).await;
    tokio::time::sleep(recovery::HOLD_AFTER_DISCONTINUITY + 3 * VIEWER_TICK).await;
    host.write_u32(64).await.unwrap();
    host.write_all(&[1; 64]).await.unwrap();
    until(&mut host, |m| {
        matches!(m, ViewerMessage::Received { seq: 1, .. })
    })
    .await;
    assert_eq!(viewer.status().stats.keyframes_requested, 0);
    drop(host);
    viewer.stop().await.unwrap();
}

/// A session task dropped mid-session, as its runtime shutting down
/// drops it, still ends the session: the consumer exits and the status
/// says stopped, with no reason, as a local stop does.
#[test]
fn a_session_dropped_with_its_runtime_ends_stopped() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (viewer, consumer, host) = runtime.block_on(async {
        let (viewer, mut host, _) = connect(accepted()).await;
        let viewer = viewer.unwrap();
        let consumer = viewer.video_sink().attach().unwrap();
        send(&mut host, state(1, false), None).await;
        eventually(|| viewer.status().generation == 1).await;
        (viewer, consumer, host)
    });
    drop(runtime);
    assert!(matches!(
        consumer.next(Duration::ZERO, 1 << 20),
        Pull::Closed
    ));
    let status = viewer.status();
    assert_eq!((status.state, status.reason), (ViewerState::Stopped, None));
    drop(host);
}

/// A stream whose reads panic once `armed`, as a bug in the session's code
/// would.
struct Faulty {
    inner: DuplexStream,
    armed: Arc<AtomicBool>,
}
impl AsyncRead for Faulty {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        assert!(!self.armed.load(Ordering::SeqCst), "a bug in the session");
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}
impl AsyncWrite for Faulty {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// A session task that panics ends as a failure the supervisor's policy
/// retries, as it retried the stall such a panic used to leave behind; only
/// a drop that is not a panic reads as a local stop.
#[tokio::test]
async fn a_session_that_panics_ends_as_a_failure_the_supervisor_retries() {
    let (stream, mut host) = tokio::io::duplex(1 << 20);
    let armed = Arc::new(AtomicBool::new(false));
    let stream = Faulty {
        inner: stream,
        armed: armed.clone(),
    };
    let connecting = tokio::spawn(Viewer::start(stream, TOKEN.into(), config(), None, None));
    receive(&mut host).await;
    send(&mut host, accepted(), None).await;
    let viewer = connecting.await.unwrap().unwrap();
    let consumer = viewer.video_sink().attach().unwrap();
    send(&mut host, state(1, false), None).await;
    eventually(|| viewer.status().state == ViewerState::Streaming).await;

    armed.store(true, Ordering::SeqCst);
    send(&mut host, HostMessage::Probe { nonce: 1 }, None).await;
    eventually(|| viewer.status().state == ViewerState::Stopped).await;
    let status = viewer.status();
    assert_eq!(status.reason, Some(ViewerReason::Transport));
    assert!(matches!(
        consumer.next(Duration::ZERO, 1 << 20),
        Pull::Closed
    ));
    let mut policy = crate::supervisor::Reconnect::new(crate::supervisor::RetryPolicy::default());
    assert!(
        policy.after(&status, Instant::now()).is_some(),
        "a supervisor gives up on a panicked session"
    );
    drop(host);
    viewer.stop().await.unwrap();
}

#[tokio::test]
async fn a_decoder_that_cannot_recover_ends_the_session() {
    let (viewer, mut host, _) = connect(accepted()).await;
    let viewer = viewer.unwrap();
    send(&mut host, state(1, false), None).await;
    send(&mut host, video(1, 1, 1, true), Some(&[1; 64])).await;
    let consumer = viewer.video_sink().attach().unwrap();
    pull(&consumer).await;
    assert!(consumer.presented(1, 1));

    // The first error asks for an IDR; the fifth with no picture since
    // gives up, and the app is told why, in the decoder's words.
    let error = "Create H.264 decoder (0x80040154)";
    assert!(consumer.failed(error));
    for _ in 0..4 {
        assert!(!consumer.failed(error));
    }
    eventually(|| viewer.status().state == ViewerState::Stopped).await;
    let status = viewer.status();
    assert_eq!(status.reason, Some(ViewerReason::DecoderFailed));
    assert!(status.message.contains("0x80040154"), "{}", status.message);
    assert_eq!(status.decoder.state, DecoderState::Failed);
    assert!(matches!(
        consumer.next(Duration::ZERO, 1 << 20),
        Pull::Closed
    ));
    drop(host);
    viewer.stop().await.unwrap();
}

#[tokio::test]
async fn peer_cursors_require_capability_and_track_generation_and_visibility() {
    let msg = |generation, slot, color, x, y, visible| HostMessage::PeerCursor {
        generation,
        peer: PeerSlot::new(slot).unwrap(),
        color: PeerColor::new(color).unwrap(),
        x,
        y,
        visible,
    };
    let (unasked, mut unasked_host, _) = connect(accepted()).await;
    let unasked = unasked.unwrap();
    send(&mut unasked_host, state(1, false), None).await;
    send(&mut unasked_host, msg(1, 1, 1, 120, 80, true), None).await;
    eventually(|| unasked.status().reason == Some(ViewerReason::Protocol)).await;
    unasked.stop().await.unwrap();

    let (viewer, mut host, _) = connect(HostMessage::Accepted {
        codec: VideoCodec::H264,
        limits: VideoLimits::for_viewer(60.0),
        nominal_fps: 60,
        quality: QualityPreset::Balanced,
        capabilities: vec![CAPABILITY_PEER_CURSORS.into()],
        ticket: None,
    })
    .await;
    let viewer = viewer.unwrap();
    send(&mut host, state(2, false), None).await;
    eventually(|| viewer.view().generation == 2).await;
    // Stale generation is ignored; current generation packs active peers.
    send(&mut host, msg(1, 1, 1, 50, 60, true), None).await;
    send(&mut host, msg(2, 1, 2, 320, 240, true), None).await;
    eventually(|| viewer.view().peer_count == 1).await;
    let view = viewer.view();
    assert_eq!(view.peer_color[0], 2);
    assert_eq!((view.peer_x[0], view.peer_y[0]), (320, 240));

    viewer.pause();
    assert_eq!(viewer.view().peer_count, 0);
    viewer.resume();
    assert_eq!(viewer.view().peer_count, 1);

    send(&mut host, msg(2, 1, 2, 320, 240, false), None).await;
    eventually(|| viewer.view().peer_count == 0).await;
    drop(host);
    viewer.stop().await.unwrap();
}

#[tokio::test]
async fn secure_desktop_reason_marks_capture_unavailable_view_as_secure() {
    let (viewer, mut host, _) = connect(HostMessage::Accepted {
        codec: VideoCodec::H264,
        limits: VideoLimits::for_viewer(60.0),
        nominal_fps: 60,
        quality: QualityPreset::Balanced,
        capabilities: vec!["os_macos".into()],
        ticket: None,
    })
    .await;
    let viewer = viewer.unwrap();
    send(
        &mut host,
        HostMessage::State(StateRecord {
            state: SessionState::CaptureUnavailable,
            reason: Some(crate::StateReason::SecureDesktop),
            message: "the screen is locked".into(),
            control_allowed: true,
            controlling: false,
            generation: 0,
            display: None,
            desktop: DesktopKind::Ordinary,
            video: None,
            modes: None,
            displays: None,
        }),
        None,
    )
    .await;
    eventually(|| viewer.status().state == ViewerState::CaptureUnavailable).await;
    let status = viewer.status();
    assert_eq!(status.reason, Some(ViewerReason::SecureDesktop));
    assert_eq!(status.host_os, Some(crate::HostOs::Macos));
    let view = viewer.view();
    assert_eq!(view.state, DesktopView::STATE_CAPTURE_UNAVAILABLE);
    assert_ne!(view.flags & DesktopView::FLAG_SECURE_DESKTOP, 0);
    // Host did not offer `unlock` in `Accepted.capabilities`.
    assert_eq!(
        viewer.unlock("S3cr3t!".into()),
        Err(crate::UnlockError::NotOffered)
    );
    drop(host);
    viewer.stop().await.unwrap();
}

#[tokio::test]
async fn unlock_checks_capability_and_control_then_sends_secret_and_reads_notice() {
    let (viewer, mut host, _) = connect(HostMessage::Accepted {
        codec: VideoCodec::H264,
        limits: VideoLimits::for_viewer(60.0),
        nominal_fps: 60,
        quality: QualityPreset::Balanced,
        capabilities: vec!["os_macos".into(), crate::protocol::CAPABILITY_UNLOCK.into()],
        ticket: None,
    })
    .await;
    let viewer = viewer.unwrap();
    send(
        &mut host,
        HostMessage::State(StateRecord {
            state: SessionState::CaptureUnavailable,
            reason: Some(crate::StateReason::SecureDesktop),
            message: "the screen is locked".into(),
            control_allowed: false,
            controlling: false,
            generation: 1,
            display: None,
            desktop: DesktopKind::Secure,
            video: None,
            modes: None,
            displays: None,
        }),
        None,
    )
    .await;
    eventually(|| viewer.status().state == ViewerState::CaptureUnavailable).await;
    assert_eq!(
        viewer.unlock("S3cr3t!".into()),
        Err(crate::UnlockError::ControlNotAllowed)
    );
    assert!(matches!(
        viewer.unlock(String::new()),
        Err(crate::UnlockError::Invalid(_))
    ));

    send(
        &mut host,
        HostMessage::State(StateRecord {
            state: SessionState::CaptureUnavailable,
            reason: Some(crate::StateReason::SecureDesktop),
            message: "the screen is locked".into(),
            control_allowed: true,
            controlling: false,
            generation: 1,
            display: None,
            desktop: DesktopKind::Secure,
            video: None,
            modes: None,
            displays: None,
        }),
        None,
    )
    .await;
    eventually(|| viewer.status().control_allowed).await;
    viewer.unlock("CorrectHorse1!".into()).unwrap();
    let received = receive(&mut host).await;
    assert!(matches!(
        received,
        ViewerMessage::Unlock { password } if password.as_str() == "CorrectHorse1!"
    ));

    send(
        &mut host,
        HostMessage::Notice {
            code: NoticeCode::UnlockFailed,
            message: "incorrect Mac login password".into(),
        },
        None,
    )
    .await;
    eventually(|| viewer.status().notice.is_some()).await;
    let notice = viewer.status().notice.unwrap();
    assert_eq!(notice.code, NoticeCode::UnlockFailed);
    assert_eq!(notice.message, "incorrect Mac login password");
    drop(host);
    viewer.stop().await.unwrap();
}
