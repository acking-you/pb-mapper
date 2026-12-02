//! What reaches only a viewer that listed it: cursor extras, display modes and the host's displays.
use super::*;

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
