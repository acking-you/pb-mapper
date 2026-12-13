use super::*;
use crate::{Button, Input, Key};
use serde_json::{Value, json};

/// Serialise, parse back and serialise again: the JSON must not change.
fn round_trip<T: Serialize + serde::de::DeserializeOwned>(message: &T) -> Value {
    let first = serde_json::to_value(message).unwrap();
    let parsed: T = serde_json::from_value(first.clone()).unwrap();
    assert_eq!(serde_json::to_value(&parsed).unwrap(), first);
    first
}

/// The same JSON with one more field must be rejected.
fn rejects_extra_field<T: serde::de::DeserializeOwned>(mut value: Value) {
    value["unexpected"] = json!(1);
    assert!(serde_json::from_value::<T>(value).is_err());
}

fn event(input: Input) -> InputEvent {
    InputEvent {
        generation: 2,
        frame_id: 7,
        sequence: 9,
        input,
    }
}

#[test]
fn strict_parsing() {
    let limits = VideoLimits::for_viewer(60.0);
    let viewer = [
        ViewerMessage::Authenticate {
            token: "t".repeat(43),
            codecs: vec![VideoCodec::H264, VideoCodec::Jpeg],
            limits,
            quality: QualityPreset::Balanced,
            capabilities: vec![],
            standby_for: None,
        },
        ViewerMessage::Received {
            seq: 3,
            at_us: None,
        },
        ViewerMessage::Received {
            seq: 4,
            at_us: Some(1_250_000),
        },
        ViewerMessage::ProbeEcho {
            nonce: 1,
            at_us: None,
        },
        ViewerMessage::ProbeEcho {
            nonce: 2,
            at_us: Some(u64::MAX),
        },
        ViewerMessage::Presented {
            generation: 2,
            frame_id: 7,
        },
        ViewerMessage::Keyframe {
            reason: KeyframeReason::DecoderError,
            after_seq: None,
        },
        ViewerMessage::Keyframe {
            reason: KeyframeReason::Gap,
            after_seq: Some(41),
        },
        ViewerMessage::FpsCap { fps: 30 },
        ViewerMessage::Quality {
            preset: QualityPreset::Smooth,
        },
        ViewerMessage::Pause {},
        ViewerMessage::Resume {},
        ViewerMessage::Path {
            route: Route::RelayQuic,
        },
        ViewerMessage::Control { enabled: true },
        ViewerMessage::Release {},
        ViewerMessage::Input {
            event: event(Input::Button {
                button: Button::Left,
                down: true,
                drag_start: true,
            }),
        },
        ViewerMessage::Input {
            event: event(Input::Key {
                key: Key::Digit7,
                down: false,
            }),
        },
        ViewerMessage::Input {
            event: event(Input::Lock {}),
        },
        ViewerMessage::Input {
            event: event(Input::PhysicalKey {
                usage: 0xE1,
                down: true,
            }),
        },
        ViewerMessage::Ping {},
        ViewerMessage::DisplayMode {
            width: 1920,
            height: 1080,
        },
        ViewerMessage::RestoreDisplayMode {},
        ViewerMessage::SelectDisplay { id: 69_734_208 },
    ];
    for message in &viewer {
        rejects_extra_field::<ViewerMessage>(round_trip(message));
    }
    let host = [
        HostMessage::Accepted {
            codec: VideoCodec::H264,
            limits,
            nominal_fps: 60,
            quality: QualityPreset::Quality,
            capabilities: vec![CAPABILITY_LOCK.into(), "secure_desktop".into()],
            ticket: None,
        },
        HostMessage::Rejected {
            reason: RejectReason::Busy,
        },
        HostMessage::State(StateRecord {
            room: None,
            access: None,
            state: SessionState::CaptureUnavailable,
            reason: Some(StateReason::SecureDesktop),
            message: "secure desktop".into(),
            control_allowed: true,
            controlling: false,
            generation: 4,
            display: Some(Display {
                id: 1,
                name: "main".into(),
                x: -1920,
                y: 0,
                width: 1920,
                height: 1080,
            }),
            desktop: DesktopKind::Secure,
            video: Some(VideoSize {
                width: 1280,
                height: 720,
            }),
            modes: Some(ModeList {
                current: crate::Mode {
                    width: 1920,
                    height: 1080,
                },
                original: crate::Mode {
                    width: 2560,
                    height: 1440,
                },
                supported: vec![crate::Mode {
                    width: 1920,
                    height: 1080,
                }],
            }),
            displays: Some(
                DisplayList::new(vec![
                    Display {
                        id: 1,
                        name: "main".into(),
                        x: -1920,
                        y: 0,
                        width: 1920,
                        height: 1080,
                    },
                    Display {
                        id: 2,
                        name: "37D8832A-2D66-02CA-B9F7-8F30A301B230".into(),
                        x: 0,
                        y: 0,
                        width: 3840,
                        height: 2160,
                    },
                ])
                .unwrap(),
            ),
        }),
        HostMessage::Video {
            seq: 1,
            generation: 4,
            frame_id: 11,
            keyframe: true,
            duplicate: false,
            width: 1280,
            height: 720,
            pts_us: 16_666,
            host_us: 4_000,
        },
        HostMessage::Cursor {
            generation: 4,
            x: -3,
            y: 8,
            visible: true,
            input_sequence: Some(12),
            shape: ShapeSlot::new(CURSOR_SLOTS - 1),
        },
        HostMessage::CursorShape(ShapeRecord {
            id: ShapeSlot::new(3).unwrap(),
            kind: CursorKind::ResizeNwse,
            hot_x: 0,
            hot_y: 255,
            width: 1,
            height: 256,
        }),
        HostMessage::PeerCursor {
            generation: 4,
            peer: PeerSlot::new(1).unwrap(),
            color: PeerColor::new(2).unwrap(),
            x: 120,
            y: 340,
            visible: true,
        },
        HostMessage::Probe { nonce: 2 },
        HostMessage::Stats(StatsRecord {
            capture_fps: 59.5,
            pace_fps: 60,
            target_fps: 60,
            fps_cap: 0,
            bitrate: 4_000_000,
            encoder_bitrate: 4_000_000,
            sent_bitrate: 3_900_000,
            rtt_ms: Some(40),
            base_rtt_ms: None,
            queue_delay_ms: Some(2),
            ack_queue_ms: 0,
            forward_queue_ms: Some(1),
            reverse_queue_ms: Some(300),
            encoder_dwell_ms: Some(3),
            dropped_frames: 0,
            skipped_ticks: 1,
            keyframes: 1,
            frames: 60,
            bytes: 500_000,
            adaptation: Adaptation::Steady,
            rate_model: RateModel::Nominal,
            gop: u32::MAX,
        }),
        HostMessage::Notice {
            code: NoticeCode::LockFailed,
            message: "access denied".into(),
        },
        HostMessage::Notice {
            code: NoticeCode::DisplayModeFailed,
            message: "the remote resolution is still changing".into(),
        },
        HostMessage::Notice {
            code: NoticeCode::UnlockFailed,
            message: "incorrect Mac login password".into(),
        },
        HostMessage::Notice {
            code: NoticeCode::DisplaySwitchFailed,
            message: "the remote computer no longer has that display".into(),
        },
        HostMessage::Stopped {
            reason: StopReason::HostEnded,
            message: String::new(),
        },
    ];
    for message in &host {
        rejects_extra_field::<HostMessage>(round_trip(message));
    }

    let unlock = ViewerMessage::Unlock {
        password: UnlockSecret::new("S3cr3t!Pass".into()).unwrap(),
    };
    assert!(!format!("{unlock:?}").contains("S3cr3t!Pass"));
    rejects_extra_field::<ViewerMessage>(round_trip(&unlock));
    for bad in [
        "".to_owned(),
        "a\nb".to_owned(),
        "x".repeat(UNLOCK_PASSWORD_MAX + 1),
    ] {
        assert!(
            serde_json::from_value::<ViewerMessage>(json!({"op": "unlock", "password": bad}))
                .is_err()
        );
    }

    // drag_start is omitted when false, and absent means false.
    let press = |drag_start| {
        serde_json::to_value(Input::Button {
            button: Button::Left,
            down: true,
            drag_start,
        })
        .unwrap()
    };
    assert_eq!(press(true)["drag_start"], true);
    assert_eq!(
        press(false),
        json!({"kind": "button", "button": "left", "down": true})
    );
    assert!(matches!(
        serde_json::from_value(press(false)).unwrap(),
        Input::Button {
            drag_start: false,
            ..
        }
    ));

    // Nested structs, unknown ops and unknown values fail in both directions.
    let mut nested = serde_json::to_value(&viewer[0]).unwrap();
    nested["limits"]["bitrate"] = json!(1);
    assert!(serde_json::from_value::<ViewerMessage>(nested).is_err());
    let mut nested = serde_json::to_value(&viewer[15]).unwrap();
    assert_eq!(nested["op"], "input");
    nested["event"]["input"]["unexpected"] = json!(true);
    assert!(serde_json::from_value::<ViewerMessage>(nested).is_err());
    // An arrival time and a keyframe's seq are left out when absent, as
    // a host that never listed them reads these messages, and absent
    // means none.
    for (message, golden) in [
        (&viewer[1], json!({"op": "received", "seq": 3})),
        (
            &viewer[2],
            json!({"op": "received", "seq": 4, "at_us": 1_250_000}),
        ),
        (&viewer[3], json!({"op": "probe_echo", "nonce": 1})),
        (
            &viewer[6],
            json!({"op": "keyframe", "reason": "decoder_error"}),
        ),
        (
            &viewer[7],
            json!({"op": "keyframe", "reason": "gap", "after_seq": 41}),
        ),
    ] {
        assert_eq!(serde_json::to_value(message).unwrap(), golden);
    }
    assert!(matches!(
        serde_json::from_value(json!({"op": "received", "seq": 3})).unwrap(),
        ViewerMessage::Received {
            seq: 3,
            at_us: None
        }
    ));
    assert!(serde_json::from_value::<ViewerMessage>(json!({"op": "probe", "nonce": 1})).is_err());
    assert!(serde_json::from_value::<HostMessage>(json!({"t": "status"})).is_err());
    assert!(
        serde_json::from_value::<HostMessage>(json!({"t": "rejected", "reason": "maybe_later"}))
            .is_err()
    );
    // A shape slot, a side or a hotspot out of bounds is no message.
    let shape = serde_json::to_value(&host[5]).unwrap();
    assert_eq!(shape["t"], "cursor_shape");
    for (field, value) in [
        ("id", json!(CURSOR_SLOTS)),
        ("height", json!(CursorShape::MAX_SIDE + 1)),
        ("hot_y", json!(256)),
        ("kind", json!("spinner")),
    ] {
        let mut broken = shape.clone();
        broken[field] = value;
        assert!(
            serde_json::from_value::<HostMessage>(broken).is_err(),
            "{field}"
        );
    }
    let mut cursor = serde_json::to_value(&host[4]).unwrap();
    cursor["shape"] = json!(CURSOR_SLOTS);
    assert!(serde_json::from_value::<HostMessage>(cursor).is_err());
    let peer_cursor = serde_json::to_value(&host[6]).unwrap();
    assert_eq!(peer_cursor["t"], "peer_cursor");
    for field in ["peer", "color"] {
        let mut broken = peer_cursor.clone();
        broken[field] = json!(MAX_VIEWERS);
        assert!(
            serde_json::from_value::<HostMessage>(broken).is_err(),
            "{field}"
        );
    }

    assert!(valid_capabilities(&[
        "lock".into(),
        "secure_desktop".into()
    ]));
    assert!(!valid_capabilities(&["Lock".into()]));
    assert!(!valid_capabilities(&vec!["a".into(); MAX_CAPABILITIES + 1]));
}
