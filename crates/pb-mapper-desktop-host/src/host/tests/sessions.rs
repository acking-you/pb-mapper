//! A viewer's session at the host: the handshake and a remembered invitation.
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
    let mut config = options();
    config.allow_control = true;
    config.control_limits.humans = 1;
    let host = Host::builder(config)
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

    // The first viewer establishes a JPEG-only room. Each viewer the test
    // holds reads and pings as a real one does: the host ends a session
    // silent for `HOST_READ_TIMEOUT`, and a slow relay can take that long to
    // admit the next viewer.
    let (first, answer) =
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
    let first = Scripted::start(first);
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
    until(|| first.last_state().is_some()).await;
    assert!(!first.stopped() && !first.closed());
    let both = || vec![VideoCodec::Jpeg, VideoCodec::H264];
    let (second, answer) = authenticate(&client, &invitation, token.clone(), both()).await;
    assert!(matches!(
        answer,
        HostMessage::Accepted {
            codec: VideoCodec::Jpeg,
            ..
        }
    ));
    let second = Scripted::start(second);
    until(|| host.status().viewers.len() == 2).await;
    // A viewing seat never implies a control place. The live human cap
    // applies to legacy viewers too, without disturbing their stream.
    first.send(ViewerMessage::Control { enabled: true });
    until(|| first.last_state().is_some_and(|s| s.controlling)).await;
    second.send(ViewerMessage::Control { enabled: true });
    until(|| {
        second
            .last_state()
            .is_some_and(|s| s.reason == Some(crate::protocol::StateReason::ControlDenied))
    })
    .await;
    assert_eq!(host.operators().operators.len(), 1);
    host.set_control_limits(pb_mapper_desktop_proto::access::ControlLimits {
        humans: 2,
        ..host.control_limits()
    })
    .unwrap();
    second.send(ViewerMessage::Control { enabled: true });
    until(|| second.last_state().is_some_and(|s| s.controlling)).await;
    assert_eq!(host.operators().operators.len(), 2);
    drop(first);
    until(|| host.status().viewers.len() == 1 && host.operators().operators.len() == 1).await;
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
