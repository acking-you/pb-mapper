use super::*;
use crate::{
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
            control_limits: ControlLimits::default(),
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

#[test]
fn machine_storage_protects_grants_and_preserves_namespace_identity() {
    let original = Saved::prepare(
        options(),
        "owner-one",
        None,
        Some(crate::HostIdentity::generate_paired().unwrap()),
    )
    .unwrap();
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
    assert!(replaced.identity.is_paired());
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
