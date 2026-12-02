//! A viewer's session at the host: the handshake, status and its changes, consent and a remembered invitation.
use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn handshake_reports_denied_and_busy_before_close() {
    let relay = pb_mapper_testkit::Relay::start("desktop-handshake").await;
    let client = Client::from_credential(
        relay.addr().to_string(),
        pb_mapper_testkit::admin_credential(),
        true,
        None,
    );
    let backends = Arc::new(AtomicU32::new(0));
    let created = backends.clone();
    let host = Host::builder(options())
        .backend(move || {
            created.fetch_add(1, Ordering::Relaxed);
            Ok(Pixel)
        })
        .start(&client)
        .await
        .unwrap();
    let invitation = host.invitation().clone();
    let token = invitation.token_text();
    let wrong = "A".repeat(token.len());

    // A wrong token is denied, then closed, before any capture starts.
    let (mut denied, answer) =
        authenticate(&client, &invitation, wrong.clone(), vec![VideoCodec::Jpeg]).await;
    assert_eq!(rejected(&answer), Some(RejectReason::Denied));
    assert!(next(&mut denied).await.is_none());
    assert_eq!(backends.load(Ordering::Relaxed), 0);

    // The first viewer establishes a JPEG-only room.
    let (mut first, answer) =
        authenticate(&client, &invitation, token.clone(), vec![VideoCodec::Jpeg]).await;
    assert!(
        matches!(
            answer,
            HostMessage::Accepted {
                codec: VideoCodec::Jpeg,
                nominal_fps: 60,
                ..
            }
        ),
        "{answer:?}"
    );
    // A viewer without a common codec is busy. Authentication and request
    // validation still happen before room admission.
    let (_, answer) =
        authenticate(&client, &invitation, token.clone(), vec![VideoCodec::H264]).await;
    assert_eq!(rejected(&answer), Some(RejectReason::Busy));
    let (_, answer) = authenticate(&client, &invitation, token.clone(), vec![]).await;
    assert_eq!(rejected(&answer), Some(RejectReason::InvalidRequest));
    let (_, answer) = authenticate(&client, &invitation, wrong, vec![VideoCodec::Jpeg]).await;
    assert_eq!(rejected(&answer), Some(RejectReason::Denied));

    // The first viewer's session is unaffected.
    assert!(matches!(
        next(&mut first).await,
        Some(HostMessage::State(_))
    ));
    let both = || vec![VideoCodec::Jpeg, VideoCodec::H264];
    let (second, answer) = authenticate(&client, &invitation, token.clone(), both()).await;
    assert!(matches!(
        answer,
        HostMessage::Accepted {
            codec: VideoCodec::Jpeg,
            ..
        }
    ));
    until(|| host.status().viewers.len() == 2).await;
    drop(first);
    until(|| host.status().viewers.len() == 1).await;
    // Both viewers now support H.264. Upgrading here would disconnect the
    // second viewer even though the third can join its JPEG stream.
    let (third, answer) = authenticate(&client, &invitation, token, both()).await;
    assert!(matches!(
        answer,
        HostMessage::Accepted {
            codec: VideoCodec::Jpeg,
            ..
        }
    ));
    drop((second, third));
    host.stop().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn status_reports_the_viewer_and_end_session_keeps_hosting() {
    let relay = pb_mapper_testkit::Relay::start("desktop-viewer").await;
    let client = Client::from_credential(
        relay.addr().to_string(),
        pb_mapper_testkit::admin_credential(),
        true,
        None,
    );
    let mut options = options();
    options.allow_control = true;
    let host = Host::builder(options)
        .backend(|| Ok(Pixel))
        .start(&client)
        .await
        .unwrap();
    let status = host.status();
    assert_eq!(status.state, HostState::Waiting);
    assert!(status.viewer.is_none() && status.control_allowed);
    // An embedder's backend that describes nothing can do nothing more.
    assert!(status.capabilities.is_empty());

    let invitation = host.invitation().clone();
    let token = invitation.token_text();
    let (mut viewer, answer) =
        authenticate(&client, &invitation, token.clone(), vec![VideoCodec::Jpeg]).await;
    assert!(matches!(answer, HostMessage::Accepted { .. }), "{answer:?}");
    // The host publishes the session just after writing `Accepted`.
    until(|| host.status().viewer.is_some()).await;
    let watching = host.status().viewer.unwrap();
    assert_eq!(
        (
            watching.path,
            watching.controlling,
            watching.paused,
            watching.quality
        ),
        (HostPath::Relay, false, false, QualityPreset::Balanced)
    );
    assert!(watching.started_unix_ms > 0);

    // The viewer hides and picks another preset; the host shows both.
    for message in [
        ViewerMessage::Pause {},
        ViewerMessage::Quality {
            preset: QualityPreset::Smooth,
        },
    ] {
        wire::write_message(&mut viewer.stream, &message, None)
            .await
            .unwrap();
    }
    until(|| {
        host.status()
            .viewer
            .is_some_and(|viewer| viewer.paused && viewer.quality == QualityPreset::Smooth)
    })
    .await;
    assert_eq!(host.status().state, HostState::Paused);

    // Disconnect ends this session only: the viewer hears why ...
    host.end_session();
    loop {
        match next(&mut viewer).await {
            Some(HostMessage::Stopped { reason, .. }) => {
                assert_eq!(reason, StopReason::HostEnded);
                break;
            }
            Some(_) => {}
            None => panic!("closed without Stopped"),
        }
    }
    assert!(next(&mut viewer).await.is_none());
    until(|| host.status().viewer.is_none()).await;
    assert_eq!(host.status().state, HostState::Waiting);

    // ... and hosting continues with the same invitation.
    let (_again, answer) = authenticate(&client, &invitation, token, vec![VideoCodec::Jpeg]).await;
    assert!(matches!(answer, HostMessage::Accepted { .. }), "{answer:?}");
    host.stop().await.unwrap();
    assert_eq!(host.status().state, HostState::Stopped);
}

/// The next wake of a running host's `changes`; fails when none comes.
async fn woken(changes: &mut crate::HostChanges) {
    let woken = tokio::time::timeout(Duration::from_secs(5), changes.changed())
        .await
        .expect("a change the status shows wakes its watchers");
    assert!(woken, "the host is still running");
}

/// What an app that shows the host reads on each wake: the status, until it
/// says `wanted`. Fails when no wake brings it.
async fn woken_until(
    host: &Host,
    changes: &mut crate::HostChanges,
    wanted: impl Fn(&HostStatus) -> bool,
) {
    while !wanted(&host.status()) {
        woken(changes).await;
    }
}

/// `Host::changes` is what lets an app stop polling an idle host: it wakes
/// when a viewer arrives, before its backend has started, when it changes or
/// leaves, when control is withdrawn and when hosting stops, each wake after
/// the status shows it; and an idle host wakes nobody.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn changes_wake_on_arrival_departure_and_stop() {
    /// A screen that describes itself at once but holds thread C before its
    /// first state until `open`, as a backend slow to start does.
    struct Gated(Arc<AtomicBool>);
    impl crate::Backend for Gated {
        fn display(&mut self) -> Result<crate::Display> {
            crate::Backend::display(&mut Pixel)
        }
        fn describe(&mut self, _: bool) -> Result<crate::Description> {
            Ok(crate::Description {
                display: self.display()?,
                caps: BackendCaps::default(),
            })
        }
        fn configure_video(&mut self, limits: VideoLimits, _: u32) -> Result<()> {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while !self.0.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            limits.validate()
        }
        fn capture(&mut self) -> Result<Vec<u8>> {
            Ok(vec![1])
        }
        fn input(&mut self, _: &crate::Input) -> Result<()> {
            Err(error("read-only test backend"))
        }
        fn release(&mut self) {}
    }
    let relay = pb_mapper_testkit::Relay::start("desktop-changes").await;
    let client = Client::from_credential(
        relay.addr().to_string(),
        pb_mapper_testkit::admin_credential(),
        true,
        None,
    );
    let mut options = options();
    options.allow_control = true;
    let open = Arc::new(AtomicBool::new(false));
    let gate = open.clone();
    let host = Host::builder(options)
        .backend(move || Ok(Gated(gate.clone())))
        .start(&client)
        .await
        .unwrap();
    let mut changes = host.changes();
    assert!(
        tokio::time::timeout(Duration::from_millis(300), changes.changed())
            .await
            .is_err(),
        "a host with no viewer bumps nothing"
    );

    // The owner's policy, with no viewer to show it.
    host.set_control_allowed(false);
    woken(&mut changes).await;
    assert!(!host.status().control_allowed);
    host.set_control_allowed(true);
    woken(&mut changes).await;
    assert!(host.status().control_allowed);

    // An arrival: the wake comes after the status lists the viewer.
    let invitation = host.invitation().clone();
    let (mut viewer, answer) = authenticate(
        &client,
        &invitation,
        invitation.token_text(),
        vec![VideoCodec::Jpeg],
    )
    .await;
    assert!(matches!(answer, HostMessage::Accepted { .. }), "{answer:?}");
    woken(&mut changes).await;
    let arrived = host.status();
    assert!(arrived.viewer.is_some(), "woken before the viewer shows");
    assert_eq!(arrived.state, HostState::Connecting);
    // Its backend starts, and the session streams.
    open.store(true, Ordering::Release);
    woken_until(&host, &mut changes, |status| {
        status.state == HostState::Streaming
    })
    .await;

    // What the viewer does: another preset, which no state of thread C's
    // carries; pausing; and taking control once back.
    let smooth = ViewerMessage::Quality {
        preset: QualityPreset::Smooth,
    };
    wire::write_message(&mut viewer.stream, &smooth, None)
        .await
        .unwrap();
    woken_until(&host, &mut changes, |status| {
        status
            .viewer
            .as_ref()
            .is_some_and(|viewer| viewer.quality == QualityPreset::Smooth)
    })
    .await;
    wire::write_message(&mut viewer.stream, &ViewerMessage::Pause {}, None)
        .await
        .unwrap();
    woken_until(&host, &mut changes, |status| {
        status.viewer.as_ref().is_some_and(|viewer| viewer.paused)
    })
    .await;
    for message in [
        ViewerMessage::Resume {},
        ViewerMessage::Control { enabled: true },
    ] {
        wire::write_message(&mut viewer.stream, &message, None)
            .await
            .unwrap();
    }
    woken_until(&host, &mut changes, |status| {
        status
            .viewer
            .as_ref()
            .is_some_and(|viewer| !viewer.paused && viewer.controlling)
    })
    .await;

    // A departure.
    host.end_session();
    woken_until(&host, &mut changes, |status| status.viewer.is_none()).await;
    drop(viewer);

    // A stop, which a watcher that saw everything before it hears, and then
    // the end once the host is gone.
    let mut changes = host.changes();
    host.stop().await.unwrap();
    woken(&mut changes).await;
    assert_eq!(host.status().state, HostState::Stopped);
    drop(host);
    let ended = tokio::time::timeout(Duration::from_secs(5), async {
        while changes.changed().await {}
    })
    .await;
    assert!(ended.is_ok(), "a dropped host's changes end");
}

/// A JPEG capture that loses consent ends the session on the wire. The viewer
/// treats HostEnded as a deliberate disconnect and does not reconnect.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn withdrawn_capture_consent_ends_the_viewer_session() {
    struct Stopped;
    impl crate::Backend for Stopped {
        fn display(&mut self) -> Result<crate::Display> {
            crate::Backend::display(&mut Pixel)
        }
        fn capture(&mut self) -> Result<Vec<u8>> {
            Err(
                crate::BackendError::new(crate::FailureKind::ConsentRevoked, "capture stopped")
                    .into(),
            )
        }
        fn input(&mut self, _: &crate::Input) -> Result<()> {
            Err(error("read-only test backend"))
        }
        fn release(&mut self) {}
    }

    let relay = pb_mapper_testkit::Relay::start("desktop-capture-consent").await;
    let client = Client::from_credential(
        relay.addr().to_string(),
        pb_mapper_testkit::admin_credential(),
        true,
        None,
    );
    let host = Host::builder(options())
        .backend(|| Ok(Stopped))
        .start(&client)
        .await
        .unwrap();
    let invitation = host.invitation();
    let (mut viewer, answer) = authenticate(
        &client,
        invitation,
        invitation.token_text(),
        vec![VideoCodec::Jpeg],
    )
    .await;
    assert!(matches!(answer, HostMessage::Accepted { .. }));
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match next(&mut viewer).await {
                Some(HostMessage::Stopped { reason, .. }) => {
                    assert_eq!(reason, StopReason::HostEnded);
                    break;
                }
                Some(HostMessage::State(_)) => {}
                other => panic!("unexpected message after capture stopped: {other:?}"),
            }
        }
    })
    .await
    .unwrap();
    drop(viewer);
    host.stop().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remembered_invitation_survives_restart_but_not_revocation() {
    let relay = pb_mapper_testkit::Relay::start("desktop-trust").await;
    let client = Client::from_credential(
        relay.addr().to_string(),
        pb_mapper_testkit::admin_credential(),
        true,
        None,
    );
    let identity = crate::HostIdentity::generate().unwrap();
    let saved = identity.encode_secret().unwrap();
    let start = |identity| {
        Host::builder(options())
            .identity(identity)
            .backend(|| Ok(Pixel))
            .start(&client)
    };
    let host = start(identity).await.unwrap();
    // What the viewer keeps is the pbd1 text.
    let invitation = Invitation::decode(&host.invitation().encode()).unwrap();
    host.stop().await.unwrap();
    let resumed = start(crate::HostIdentity::decode_secret(&saved).unwrap())
        .await
        .unwrap();
    let viewer = async |control_allowed: bool| {
        let (mut viewer, answer) = authenticate(
            &client,
            &invitation,
            invitation.token_text(),
            vec![VideoCodec::Jpeg],
        )
        .await;
        assert!(matches!(answer, HostMessage::Accepted { .. }), "{answer:?}");
        let Some(HostMessage::State(state)) = next(&mut viewer).await else {
            panic!("no state");
        };
        assert_eq!(state.control_allowed, control_allowed);
        viewer
    };
    let mut watching = viewer(false).await;

    // Another display keeps the identity, the backend and the live
    // control policy; the viewer hears why it may reconnect.
    resumed.set_control_allowed(true);
    let switched = resumed
        .switch_display(crate::DisplaySelection::Id(2))
        .await
        .unwrap();
    loop {
        match next(&mut watching).await {
            Some(HostMessage::Stopped { reason, .. }) => {
                assert_eq!(reason, StopReason::Restarting);
                break;
            }
            Some(_) => {}
            None => panic!("closed without Stopped"),
        }
    }
    assert_eq!(switched.invitation().encode(), invitation.encode());
    assert_eq!(switched.options().display, crate::DisplaySelection::Id(2));
    drop(viewer(true).await);
    switched.stop().await.unwrap();

    // A new identity revokes the remembered invitation: the pin fails.
    let replacement = start(crate::HostIdentity::generate().unwrap())
        .await
        .unwrap();
    let failure = tls(&client, &invitation).await.err().unwrap();
    assert_eq!(
        security::handshake_failure(&failure),
        Some(security::HandshakeFailure::IdentityChanged)
    );
    replacement.stop().await.unwrap();
}
