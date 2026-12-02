//! What the viewer sends a host only once the host listed the matching capability.
use super::*;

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
