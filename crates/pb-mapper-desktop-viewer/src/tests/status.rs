//! What the viewer's status reports: time without video, the host's stats, its caps and the secure desktop.
use super::*;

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
