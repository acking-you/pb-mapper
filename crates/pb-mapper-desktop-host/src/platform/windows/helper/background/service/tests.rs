use super::*;
use crate::{
    HostIdentity,
    platform::windows::helper::background::storage::protect,
    test_util::{Pixel, until_within},
};
fn options() -> Options {
    Options {
        server: "127.0.0.1:7666".into(),
        credential: "background-test-key-000000000000".into(),
        relay_transport: RelayTransport::Tcp,
        settings: Settings {
            service: "desktop:background-test".into(),
            display_id: 1,
            display_device: None,
            allow_control: false,
            allow_direct: false,
            keep_awake: false,
            auto_start: true,
        },
        lan_first: true,
    }
}
fn state(saved: Saved) -> Supervisor {
    Supervisor {
        saved: Some(saved),
        enabled: true,
        host: None,
        awake: None,
        pending: None,
        session: None,
        login: None,
        message: String::new(),
        retry_at: Instant::now(),
        retry: retry(),
        persistence_failed: false,
    }
}

#[tokio::test]
async fn a_waiting_service_holds_power_until_stopped_even_if_persisting_stop_fails() {
    let mut opts = options();
    opts.settings.keep_awake = true;
    let saved = Saved::prepare(opts, "owner-one", None, None).unwrap();
    let mut service = state(saved);
    service.restore_power_request().await.unwrap();
    assert!(service.awake.is_some());
    assert!(service.host.is_none());

    // A nonexistent installation cannot save a stop. The owner's
    // request must still take effect in the running service.
    let missing = pb_mapper_core::test_support::TempPath::new("missing-service-install");
    assert!(
        service
            .command(Command::Stop {}, &missing, "owner-one")
            .await
            .is_err()
    );
    assert!(service.awake.is_none());
    assert!(!service.enabled);
}

#[test]
fn machine_storage_protects_grants_and_preserves_namespace_identity() {
    let original = Saved::prepare(options(), "owner-one", None, None).unwrap();
    let original_secret = original.identity.encode_secret().unwrap();
    let plaintext = serde_json::to_vec(&original).unwrap();
    let cipher = protect(&plaintext, true).unwrap();
    assert!(
        !cipher
            .windows(original.options.credential.len())
            .any(|part| part == original.options.credential.as_bytes())
    );
    assert_eq!(protect(&cipher, false).unwrap(), plaintext);
    let mut tampered = cipher;
    let last = tampered.len() - 1;
    tampered[last] ^= 1;
    assert!(protect(&tampered, false).is_err());
    let mut rotated = options();
    rotated.credential = "background-test-key-111111111111".into();
    let retained = Saved::prepare(rotated, "owner-one", Some(&original), None).unwrap();
    assert_eq!(retained.identity.encode_secret().unwrap(), original_secret);
    let mut another_namespace = options();
    another_namespace.credential =
        pb_mapper_core::checksum::encode_temporary_credential(9, &[7; 32]);
    let replaced = Saved::prepare(another_namespace, "owner-one", Some(&original), None).unwrap();
    assert_ne!(replaced.identity.encode_secret().unwrap(), original_secret);
    let changed_owner = Saved::prepare(options(), "owner-two", Some(&original), None).unwrap();
    assert_ne!(
        changed_owner.identity.encode_secret().unwrap(),
        original_secret
    );
    let snapshot = serde_json::to_vec(&state(original.clone()).snapshot()).unwrap();
    assert!(
        !snapshot
            .windows(original.options.credential.len())
            .any(|part| part == original.options.credential.as_bytes())
    );
    assert!(!format!("{:?}", original.options).contains(&original.options.credential));
    // An interrupted revocation must not fall through to loading an older
    // grant (or silently look like an empty installation).
    let directory = pb_mapper_core::test_support::TempPath::new("background-marker");
    std::fs::create_dir(&directory).unwrap();
    std::fs::write(directory.join(REVOKED_MARKER), b"revoked").unwrap();
    assert!(load(&directory, "owner-one").is_err());
    // The refusal keeps the marker, so every later load refuses too, and
    // leaves nothing else behind.
    assert!(directory.join(REVOKED_MARKER).exists());
    assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 1);
}

#[tokio::test]
async fn owner_session_starts_a_registered_background_host() {
    let relay = pb_mapper_testkit::Relay::start("background-registration").await;
    let mut configured = options();
    configured.server = relay.addr().to_string();
    configured.credential = pb_mapper_testkit::TEST_ADMIN_KEY.into();
    let mut supervisor = state(Saved::prepare(configured, "owner-one", None, None).unwrap());
    supervisor.reconcile_session(Ok(Some(7))).await;
    let pending = supervisor
        .pending
        .take()
        .expect("owner session starts registration");
    let host = tokio::time::timeout(Duration::from_secs(5), pending)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(host.status().state, HostState::Waiting);
    let invitation = host.invitation().encode();
    supervisor.host = Some(host);
    supervisor.reconcile_session(Ok(None)).await;
    assert!(supervisor.host.is_none());
    supervisor.reconcile_session(Ok(Some(8))).await;
    let host = tokio::time::timeout(Duration::from_secs(5), supervisor.pending.take().unwrap())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(host.invitation().encode(), invitation);
    host.stop().await.unwrap();
}

/// Poll `condition` for up to 5 s.
async fn until(condition: impl FnMut() -> bool) {
    until_within(Duration::from_secs(5), condition).await;
}

/// Revoking the grant tells the background host's viewer `revoked`, as an
/// in-app host's revocation does, so it does not reconnect; stopping is
/// still `host_stopped`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn revocation_tells_the_viewer_its_access_was_withdrawn() {
    use crate::{QualityPreset, VideoCodec, VideoLimits, Viewer, ViewerConfig};
    use crate::{ViewerReason, ViewerState};
    use pb_mapper_client::sdk::{ConnectOptions, PathPolicy};
    let relay = pb_mapper_testkit::Relay::start("background-revocation").await;
    let mut configured = options();
    configured.server = relay.addr().to_string();
    configured.credential = pb_mapper_testkit::TEST_ADMIN_KEY.into();
    let saved = Saved::prepare(configured, "owner-one", None, None).unwrap();
    let client = client(&saved.options).unwrap();
    let revoke = Command::RevokeScope {
        server: saved.options.server.clone(),
        namespace: Some(namespace(&saved.options).unwrap()),
    };
    for (command, heard) in [
        (Command::Stop {}, ViewerReason::HostStopped),
        (revoke, ViewerReason::Revoked),
    ] {
        let mut options = HostOptions::new(saved.options.settings.service.clone());
        options.allow_direct = false;
        let host = Host::builder(options)
            .identity(saved.identity.clone())
            .backend(|| Ok(Pixel))
            .start(&client)
            .await
            .unwrap();
        let viewer = Viewer::connect(
            &client,
            host.invitation(),
            ConnectOptions {
                path: PathPolicy::RelayOnly,
                ..Default::default()
            },
            ViewerConfig {
                codecs: vec![VideoCodec::Jpeg],
                limits: VideoLimits::for_viewer(60.0),
                fps_override: false,
                quality: QualityPreset::Balanced,
                progress: None,
            },
        )
        .await
        .unwrap();
        // `Accepted` reaches the viewer before the host holds the session.
        until(|| host.status().viewer.is_some()).await;
        let mut supervisor = state(saved.clone());
        supervisor.host = Some(host);
        // Outside the protected installation persisting fails, but only
        // after the host has stopped.
        let _ = supervisor
            .command(command, &std::env::temp_dir(), "owner-one")
            .await;
        assert!(supervisor.host.is_none());
        until(|| viewer.status().state == ViewerState::Stopped).await;
        assert_eq!(viewer.status().reason, Some(heard));
    }
}

#[test]
fn imported_identity_survives_restart_but_never_replaces_an_existing_link() {
    let identity = HostIdentity::generate().unwrap();
    let original = Saved::prepare(options(), "owner-one", None, Some(identity.clone())).unwrap();
    let secret = identity.encode_secret().unwrap();
    assert_eq!(original.identity.encode_secret().unwrap(), secret);
    let encrypted = protect(&serde_json::to_vec(&original).unwrap(), true).unwrap();
    let mut restored: Saved = serde_json::from_slice(&protect(&encrypted, false).unwrap()).unwrap();
    restored.options.settings.auto_start = false;
    let restarted = Saved::prepare(
        options(),
        "owner-one",
        Some(&restored),
        Some(HostIdentity::generate().unwrap()),
    )
    .unwrap();
    assert!(restarted.options.settings.auto_start);
    assert_eq!(restarted.identity.encode_secret().unwrap(), secret);
}

#[tokio::test]
async fn session_query_failure_cancels_start_without_claiming_owner_is_logged_out() {
    let mut supervisor = state(Saved::prepare(options(), "owner-one", None, None).unwrap());
    let pending = tokio::spawn(std::future::pending::<Result<Host>>());
    let cancelled = pending.abort_handle();
    supervisor.pending = Some(pending);
    supervisor.session = Some(7);
    supervisor
        .reconcile_session(Err(error("session query failed (998)")))
        .await;
    assert!(cancelled.is_finished());
    assert!(supervisor.pending.is_none());
    assert!(supervisor.host.is_none());
    assert!(supervisor.session.is_none());
    assert!(supervisor.enabled);
    assert!(!supervisor.message.is_empty());
    assert_ne!(supervisor.message, "waiting_for_owner_session");
    supervisor.reconcile_session(Ok(None)).await;
    assert_eq!(supervisor.message, "waiting_for_owner_session");
}

/// While it hosts, the supervisor asks Windows nothing about a login it
/// attested on the console's session, rechecks that login once
/// `RECHECK` has passed, and attests in full when the console changes
/// hands, when a recheck fails and before every start.
#[tokio::test(start_paused = true)]
async fn an_attested_login_is_trusted_between_rechecks_and_never_for_a_start() {
    let identity = |session| os::SessionIdentity {
        session,
        logon_time: 100,
        user: "owner".into(),
        domain: "desk".into(),
    };
    let attested = || -> Result<Option<os::SessionIdentity>> { Ok(Some(identity(7))) };
    let unasked = || -> Result<Option<os::SessionIdentity>> { panic!("attested in full") };
    let unchecked = |_: &os::SessionIdentity| -> bool { panic!("rechecked") };
    let mut supervisor = state(Saved::prepare(options(), "owner-one", None, None).unwrap());
    // A tick that may start the host attests in full.
    assert_eq!(
        supervisor.owner_session(7, unchecked, attested).unwrap(),
        Some(7)
    );
    // Hosting, the login stands on the same console session.
    supervisor.pending = Some(tokio::spawn(std::future::pending::<Result<Host>>()));
    assert_eq!(
        supervisor.owner_session(7, unchecked, unasked).unwrap(),
        Some(7)
    );
    // Once `RECHECK` has passed it is rechecked, and stands again.
    tokio::time::advance(login::RECHECK).await;
    assert_eq!(
        supervisor.owner_session(7, |_| true, unasked).unwrap(),
        Some(7)
    );
    assert_eq!(
        supervisor.owner_session(7, unchecked, unasked).unwrap(),
        Some(7)
    );
    // A failed recheck attests in full: the owner signed out.
    tokio::time::advance(login::RECHECK).await;
    assert_eq!(
        supervisor.owner_session(7, |_| false, || Ok(None)).unwrap(),
        None
    );
    assert!(supervisor.login.is_none());
    // Another console session is attested at once, and a failure to
    // attest forgets the login it had.
    supervisor.owner_session(7, unchecked, attested).unwrap();
    assert_eq!(
        supervisor
            .owner_session(8, unchecked, || Ok(Some(identity(8))))
            .unwrap(),
        Some(8)
    );
    assert!(
        supervisor
            .owner_session(9, unchecked, || Err(error("WTSQueryUserToken failed")))
            .is_err()
    );
    assert!(supervisor.login.is_none());
    // Before a start, even a login attested this instant is attested again.
    supervisor.owner_session(7, unchecked, attested).unwrap();
    supervisor.pending.take().unwrap().abort();
    let mut asked = false;
    supervisor
        .owner_session(7, unchecked, || {
            asked = true;
            attested()
        })
        .unwrap();
    assert!(asked);
}

#[tokio::test]
async fn scoped_revoke_preserves_another_owner_and_reports_failed_persistence() {
    let saved = Saved::prepare(options(), "owner-one", None, None).unwrap();
    let expected = namespace(&saved.options).unwrap();
    let server = saved.options.server.clone();
    let mut supervisor = state(saved);
    let pending = tokio::spawn(std::future::pending::<Result<Host>>());
    let cancelled = pending.abort_handle();
    supervisor.pending = Some(pending);
    let outside = std::env::temp_dir();
    assert!(
        supervisor
            .command(
                Command::RevokeScope {
                    server: server.clone(),
                    namespace: Some(expected.wrapping_add(1)),
                },
                &outside,
                "owner-one"
            )
            .await
            .is_err()
    );
    assert!(supervisor.enabled);
    assert!(supervisor.saved.is_some());
    assert!(supervisor.pending.is_some());
    assert!(!cancelled.is_finished());
    // The same-scope owner is stopped even if its protected persistence
    // cannot be updated, but that failure must not be acknowledged as OK.
    assert!(
        supervisor
            .command(
                Command::RevokeScope {
                    server,
                    namespace: Some(expected),
                },
                &outside,
                "owner-one"
            )
            .await
            .is_err()
    );
    assert!(!supervisor.enabled);
    assert!(supervisor.saved.is_none());
    assert!(supervisor.pending.is_none());
    assert!(cancelled.is_finished());
}

#[tokio::test]
async fn failed_configuration_preserves_pending_host_but_failed_revoke_cancels_it() {
    use tokio::io::AsyncReadExt;
    let blackhole = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut configured = options();
    configured.settings.allow_control = true;
    configured.server = blackhole.local_addr().unwrap().to_string();
    let original = Saved::prepare(configured, "owner-one", None, None).unwrap();
    let original_secret = original.identity.encode_secret().unwrap();
    let mut supervisor = state(original.clone());
    supervisor.pending = Some(tokio::spawn(async move {
        let mut options = HostOptions::new(original.options.settings.service.clone());
        options.allow_direct = false;
        Host::builder(options)
            .identity(original.identity)
            .backend(|| Err::<Pixel, _>(error("capture must never start in this test")))
            .start(&client(&original.options)?)
            .await
    }));
    let (mut socket, _) = tokio::time::timeout(Duration::from_secs(2), blackhole.accept())
        .await
        .unwrap()
        .unwrap();
    // This path is outside the protected installation. Failed persistence
    // must leave the running/pending endpoint and its identity untouched.
    let outside = std::env::temp_dir();
    assert!(
        supervisor
            .command(
                Command::Configure {
                    options: options(),
                    identity: None
                },
                &outside,
                "owner-one"
            )
            .await
            .is_err()
    );
    assert!(supervisor.enabled);
    assert!(supervisor.pending.is_some());
    assert_eq!(
        supervisor
            .saved
            .as_ref()
            .unwrap()
            .identity
            .encode_secret()
            .unwrap(),
        original_secret
    );
    assert!(
        tokio::time::timeout(
            Duration::from_secs(2),
            supervisor.command(
                Command::Permission {
                    allow_control: false
                },
                &outside,
                "owner-one"
            )
        )
        .await
        .unwrap()
        .is_err()
    );
    assert!(supervisor.pending.is_none());
    assert!(!supervisor.enabled);
    assert!(
        !supervisor
            .saved
            .as_ref()
            .unwrap()
            .options
            .settings
            .allow_control
    );
    assert!(
        supervisor
            .command(Command::Start {}, &outside, "owner-one")
            .await
            .is_err()
    );
    assert!(
        supervisor
            .command(
                Command::Permission {
                    allow_control: true
                },
                &outside,
                "owner-one"
            )
            .await
            .is_err()
    );
    // The registration owns its TCP socket even while relay readiness is
    // blocked. Cancellation releases it rather than leaking a connection.
    let mut bytes = Vec::new();
    tokio::time::timeout(Duration::from_secs(2), socket.read_to_end(&mut bytes))
        .await
        .unwrap()
        .unwrap();
    assert!(supervisor.host.is_none());
}
