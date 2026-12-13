//! What reaches only a viewer that listed it: display modes.
use super::*;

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
            Arc::new(Policy::new(true, Default::default(), Default::default())),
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
                    if drained.iter().any(|(command, _, _)| {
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
