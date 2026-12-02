//! The background host: consent, ownership, snapshots, resumed settings, revocation and an outdated service.
use super::*;

#[test]
fn background_consent_and_ui_ownership_boundaries() {
    let root = TempRoot::new("desktop-background-boundaries");
    let handle = new_handle(&root);
    handle.runtime.block_on(async {
        let config = handle.state.lock().await;
        let lifecycle = handle.desktop.host.lock().await;
        // Neither an old client nor partial consent may reach the service
        // or even wait for application configuration.
        for (privileged, remember) in [(false, true), (true, false)] {
            let request = Request::HostStart(HostStart {
                service: "desktop:background-test".into(),
                display_id: 1,
                allow_control: false,
                relay_only: false,
                privileged,
                remember,
                auto_start: true,
                background: true,
            });
            let failure = tokio::time::timeout(Duration::from_secs(1), call(&handle, request))
                .await
                .unwrap()
                .unwrap_err();
            assert_eq!(failure.code(), ErrorCode::InvalidArgument);
        }

        let snapshot = Background {
            configured: true,
            enabled: true,
            ..unavailable_background("waiting for an interactive session")
        };
        handle.desktop.cache_background(snapshot.clone());
        // A blocked service mutation cannot hold up host status, which
        // reads the held lock as busy and still shows the pending
        // background grant.
        let status =
            tokio::time::timeout(Duration::from_secs(1), call(&handle, Request::HostStatus))
                .await
                .unwrap()
                .unwrap();
        assert!(status["host"].is_null());
        assert_eq!(status["busy"], true);
        assert_eq!(status["background"]["enabled"], true);
        drop(lifecycle);

        // UI exit must not load legacy trust, issue background IPC, or
        // clear the service-owned grant, even while settings are locked.
        tokio::time::timeout(
            Duration::from_secs(1),
            call(&handle, Request::HostStop { on_exit: true }),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(cached(&handle.desktop), Some(json(&snapshot)));
        drop(config);
    });
}

/// The cached background snapshot, as the app reads it.
fn cached(state: &DesktopState) -> Option<Value> {
    state.background.lock().snapshot.as_ref().map(json)
}

#[tokio::test]
async fn late_background_discovery_cannot_hide_a_new_grant() {
    let state = DesktopState::default();
    let (reply, pending) = tokio::sync::oneshot::channel();
    let mut discovery = std::pin::pin!(discover_background(&state, async {
        pending.await.map_err(err)
    }));
    assert!(
        discovery
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );
    let configured = Background {
        configured: true,
        enabled: true,
        ..unavailable_background("")
    };
    state.cache_background(configured.clone());
    assert!(reply.send(unavailable_background("")).is_ok());
    assert_eq!(json(discovery.await), json(&configured));
    assert_eq!(cached(&state), Some(json(&configured)));
}

/// What the background card reads, key for key: to it a key that is absent
/// and one that is null differ.
#[test]
fn background_snapshots_keep_their_keys() {
    let unavailable = json!({"configured": false, "enabled": false, "host": null,
        "invitation": null, "settings": null, "server": null, "namespace": null,
        "supported": cfg!(windows), "message": "off"});
    assert_eq!(json(unavailable_background("off")), unavailable);
    let mut failed = unavailable.clone();
    failed["message"] = json!("lost");
    failed["service_disabled"] = json!(false);
    assert_eq!(json(failed_background(None, err("lost"))), failed);

    // As the service answers: no `supported`, and nothing it did not say.
    let configured = json!({"configured": true, "enabled": true, "host": null,
        "invitation": "pbd1.invitation", "settings": null, "server": "relay:7666",
        "namespace": 1, "message": "sharing"});
    let service = Background {
        configured: true,
        enabled: true,
        invitation: Some("pbd1.invitation".into()),
        server: Some("relay:7666".into()),
        namespace: Some(1),
        message: "sharing".into(),
        ..Background::default()
    };
    let state = DesktopState::default();
    assert_eq!(json(state.cache_background(service.clone())), configured);
    let mut lost = configured.clone();
    lost["message"] = json!("lost");
    lost["service_disabled"] = json!(false);
    assert_eq!(json(failed_background(Some(&service), err("lost"))), lost);
    let mut matched = configured.clone();
    matched["matches_relay"] = json!(true);
    let current = RelayScope {
        server: "relay:7666".into(),
        namespace: Some(1),
    };
    assert_eq!(with_relay_match(&service, Some(&current)), matched);
    matched["matches_relay"] = Value::Null;
    assert_eq!(with_relay_match(&service, None), matched);

    // Windows forbids the service to start: the saved grant stays, off.
    let disabled = Background {
        service_disabled: Some(true),
        ..unavailable_background("disabled")
    };
    let mut kept = configured;
    kept["enabled"] = json!(false);
    kept["message"] = json!("disabled");
    kept["service_disabled"] = json!(true);
    assert_eq!(json(state.cache_background(disabled.clone())), kept);
    // With nothing saved, the observation is all there is.
    let mut alone = unavailable;
    alone["message"] = json!("disabled");
    alone["service_disabled"] = json!(true);
    assert_eq!(
        json(DesktopState::default().cache_background(disabled)),
        alone
    );
}

/// The service's own answer reaches the app as the service wrote it.
#[cfg(windows)]
#[test]
fn a_service_snapshot_keeps_its_keys() {
    use desktop::privileged::background::{Settings, Snapshot};
    let snapshot = Snapshot {
        configured: true,
        enabled: false,
        host: None,
        invitation: Some("pbd1.invitation".into()),
        settings: Some(Settings {
            service: "desktop:study".into(),
            display_id: 2,
            display_device: Some(r"\\.\DISPLAY2".into()),
            allow_control: true,
            allow_direct: false,
            keep_awake: false,
            auto_start: true,
        }),
        server: Some("relay:7666".into()),
        namespace: Some(3),
        message: "stopped".into(),
    };
    assert_eq!(json(Background::from(snapshot.clone())), json(snapshot));
}

#[test]
fn a_host_matches_the_settings_only_on_their_relay_and_namespace() {
    let current = RelayScope {
        server: "relay:7666".into(),
        namespace: Some(1),
    };
    assert!(current.holds("relay:7666", Some(1)));
    assert!(!current.holds("old-relay:7666", Some(1)));
    assert!(!current.holds("relay:7666", Some(2)));
    // The background service's host says so; until the settings are
    // read, it says nothing.
    let elsewhere = Background {
        configured: true,
        server: Some("old-relay:7666".into()),
        namespace: Some(1),
        ..unavailable_background("")
    };
    assert_eq!(
        with_relay_match(&elsewhere, Some(&current))["matches_relay"],
        false
    );
    assert_eq!(
        with_relay_match(&elsewhere, None)["matches_relay"],
        Value::Null
    );
}

/// Resuming publishes the saved host where the settings name now: the
/// bug was a resume that kept publishing on the relay the owner had left.
/// Moving it there changes its invitation, so only a confirmed resume
/// may, whatever the card showed.
#[cfg(windows)]
#[test]
fn resume_configures_the_saved_host_from_the_current_settings() {
    use desktop::privileged::background::{Options, Settings};
    use pb_mapper_client::sdk::RelayTransport;
    let config = crate::state::AppConfig {
        keep_awake: Some(true),
        server_address: "new-relay:7666".into(),
        relay_transport: RelayTransport::Quic,
        lan_first: false,
        ..Default::default()
    };
    let nothing = unavailable_background("");
    assert!(resume_options(&nothing, config.clone(), 1, "key".into(), true).is_err());
    let saved = Background {
        configured: true,
        server: Some("old-relay:7666".into()),
        namespace: Some(1),
        settings: Some(Settings {
            service: "desktop:study".into(),
            display_id: 2,
            display_device: None,
            allow_control: true,
            allow_direct: false,
            keep_awake: false,
            auto_start: false,
        }),
        ..unavailable_background("")
    };
    let unconfirmed = resume_options(&saved, config.clone(), 1, "new-key".into(), false);
    assert_eq!(unconfirmed.unwrap_err().code(), ErrorCode::RelayChanged);
    // The same relay in another namespace is elsewhere too; in the same
    // one it resumes unasked.
    let here = Background {
        server: Some("new-relay:7666".into()),
        ..saved.clone()
    };
    let other = resume_options(&here, config.clone(), 2, "new-key".into(), false);
    assert_eq!(other.unwrap_err().code(), ErrorCode::RelayChanged);
    assert!(resume_options(&here, config.clone(), 1, "new-key".into(), false).is_ok());
    assert_eq!(
        resume_options(&saved, config, 1, "new-key".into(), true).unwrap(),
        Options {
            server: "new-relay:7666".into(),
            credential: "new-key".into(),
            relay_transport: RelayTransport::Quic,
            settings: Settings {
                service: "desktop:study".into(),
                display_id: 2,
                display_device: None,
                allow_control: true,
                allow_direct: false,
                keep_awake: true,
                auto_start: true,
            },
            lan_first: false,
        }
    );
}

#[cfg(windows)]
#[test]
fn revocation_waits_for_handoff_and_uses_the_actual_owner() {
    let root = TempRoot::new("desktop-revoke-handoff");
    let handle = new_handle(&root);
    handle.runtime.block_on(async {
        let directory = handle.state.lock().await.desktop_config_dir();
        let scope = trust::Scope {
            directory: directory.clone(),
            relay: "test-relay:7666".into(),
            namespace: 1,
        };
        let pending =
            trust::Saved::for_background(&scope, "desktop:handoff".into(), 1, true, None, None)
                .unwrap();
        trust::save(&directory, &pending).unwrap();
        let lifecycle = handle.desktop.host.lock().await;
        let actual_owner = parking_lot::Mutex::new(false);
        let mut revoke = std::pin::pin!(revoke_trust_with_background(&handle, async {
            assert!(*actual_owner.lock(), "the pending handoff completed first");
            assert!(trust::load(&directory).unwrap().is_none());
            *actual_owner.lock() = false;
            Ok(unavailable_background(""))
        }));
        assert!(
            revoke
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
        // Configure completes while the UI still has no background snapshot.
        *actual_owner.lock() = true;
        assert!(handle.desktop.background.lock().snapshot.is_none());
        drop(lifecycle);
        revoke.await.unwrap();
        assert!(!*actual_owner.lock());

        // Failed service revocation stays visible, retaining the observed
        // grant; the removed local pending record cannot resurrect it.
        let configured = Background {
            configured: true,
            enabled: true,
            ..Background::default()
        };
        handle.desktop.cache_background(configured.clone());
        assert!(
            revoke_trust_with_background(&handle, async {
                Err(err("service management unavailable"))
            })
            .await
            .is_err()
        );
        assert_eq!(cached(&handle.desktop), Some(json(&configured)));
        assert!(trust::load(&directory).unwrap().is_none());
        std::fs::remove_dir(&directory).unwrap();
    });
}

#[cfg(windows)]
#[tokio::test]
async fn disabled_service_allows_local_host_but_unknown_background_stays_blocked() {
    let state = DesktopState::default();
    state.cache_background(Background {
        configured: true,
        enabled: true,
        settings: Some(desktop::privileged::background::Settings {
            service: "desktop:study".into(),
            display_id: 1,
            display_device: None,
            allow_control: false,
            allow_direct: true,
            keep_awake: false,
            auto_start: true,
        }),
        ..unavailable_background("")
    });

    // A portable UI may share normally when SCM explicitly forbids service
    // restart. No management IPC is required and the saved grant survives.
    let disabled = tokio::time::timeout(
        Duration::from_secs(1),
        query_background_for_helper(
            desktop::privileged::Status {
                installed: true,
                startup_disabled: true,
                ..Default::default()
            },
            std::future::pending(),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    let disabled = state.cache_background(disabled);
    assert!(disabled.configured);
    assert!(!disabled.enabled);
    assert!(
        disabled
            .settings
            .as_ref()
            .is_some_and(|settings| settings.auto_start)
    );
    assert_eq!(disabled.service_disabled, Some(true));

    // This app's service stopped with automatic recovery pending, and
    // another user's (whose it is is said first, even while it is stopped),
    // both leave a potentially active grant unknown.
    for (authorized_application, owned_by_user, code) in [
        (true, true, ErrorCode::HelperStopped),
        (false, false, ErrorCode::HelperOtherOwner),
    ] {
        let result = tokio::time::timeout(
            Duration::from_secs(1),
            query_background_for_helper(
                desktop::privileged::Status {
                    installed: true,
                    authorized_application,
                    owned_by_user,
                    ..Default::default()
                },
                std::future::pending(),
            ),
        )
        .await
        .unwrap();
        assert_eq!(result.as_ref().map_err(CtlError::code).err(), Some(code));
        let observed = discover_background(&state, async { result }).await;
        assert!(observed.configured);
        assert_eq!(observed.service_disabled, Some(false));
    }

    state.cache_background(Background {
        enabled: true,
        service_disabled: Some(false),
        ..disabled
    });
    // An installed/running service is not usable if its image cannot be
    // verified. Fail before management IPC and preserve the unknown grant.
    let unverified = query_background_for_helper(
        desktop::privileged::Status {
            installed: true,
            running: true,
            authorized_application: true,
            ..Default::default()
        },
        async { panic!("unverified service must not receive management requests") },
    )
    .await;
    assert_eq!(
        unverified.as_ref().map_err(CtlError::code).err(),
        Some(ErrorCode::HelperUnverified)
    );
    let observed = discover_background(&state, async { unverified }).await;
    assert!(observed.configured);
    assert!(observed.enabled);
    let disconnected = query_background_for_helper(
        desktop::privileged::Status {
            installed: true,
            running: true,
            authorized_application: true,
            identity_verified: true,
            ..Default::default()
        },
        async { Err(err("management connection lost")) },
    )
    .await;
    assert!(disconnected.is_err());
    let observed = discover_background(&state, async { disconnected }).await;
    assert!(observed.configured);
    assert!(observed.enabled);
}

/// After an upgrade from 0.11 the service is an older build, still sharing
/// the grant it saved, that this app cannot ask: its pipes are another
/// protocol's, and it serves only the copy of the app it was installed from.
/// A cold start sees that grant as held (configured, enabled while the
/// service runs) rather than as nothing, which offered setup; and setup or a
/// resume refuse to configure over it, which would have replaced its policy.
#[cfg(windows)]
#[tokio::test]
async fn an_older_service_keeps_its_grant_held_until_it_is_updated() {
    let older = || desktop::privileged::Status {
        installed: true,
        running: true,
        owned_by_user: true,
        identity_verified: true,
        protocol: desktop::privileged::HELPER_PROTOCOL - 1,
        update_required: true,
        update_available: true,
        background_saved: true,
        ..Default::default()
    };
    let state = DesktopState::default();
    let held = query_background_for_helper(older(), async {
        panic!("an older service's pipes are not this protocol's")
    })
    .await
    .unwrap();
    let held = discover_background(&state, async { Ok(held) }).await;
    assert!(held.held && held.configured && held.enabled);
    assert!(held.settings.is_none() && held.invitation.is_none());
    // Its relay is unknown, not elsewhere: no notice offers to move it.
    let current = RelayScope {
        server: "relay:7666".into(),
        namespace: Some(1),
    };
    assert_eq!(
        with_relay_match(&held, Some(&current))["matches_relay"],
        Value::Null
    );
    // Updating it is the way on, and says so in the code the card explains.
    assert_eq!(
        refuse_held_grant(&older()).map_err(|e| e.code()).err(),
        Some(ErrorCode::HelperOutdated)
    );

    // Stopped or paused it shares nothing now, but its grant stays held.
    let stopped = query_background_for_helper(
        desktop::privileged::Status {
            running: false,
            ..older()
        },
        std::future::pending(),
    )
    .await
    .unwrap();
    assert!(stopped.held && stopped.configured && !stopped.enabled);

    // With no grant saved there is nothing to keep: setup may run, and
    // installs this build as part of it.
    let empty = desktop::privileged::Status {
        background_saved: false,
        ..older()
    };
    assert!(refuse_held_grant(&empty).is_ok());
    let empty = query_background_for_helper(empty, std::future::pending())
        .await
        .unwrap();
    assert!(empty.held && !empty.configured && !empty.enabled);

    // A service of this protocol installed from another copy of the app,
    // where every later upgrade's installer reopens it, is held the same way.
    let other_copy = desktop::privileged::Status {
        protocol: desktop::privileged::HELPER_PROTOCOL,
        update_required: false,
        ..older()
    };
    assert_eq!(
        refuse_held_grant(&other_copy).map_err(|e| e.code()).err(),
        Some(ErrorCode::HelperForeignApp)
    );
    let other_copy = query_background_for_helper(other_copy, std::future::pending())
        .await
        .unwrap();
    assert!(other_copy.held && other_copy.enabled);

    // The service this app was installed for is asked as before.
    let ready = desktop::privileged::Status {
        authorized_application: true,
        protocol: desktop::privileged::HELPER_PROTOCOL,
        update_required: false,
        update_available: false,
        ..older()
    };
    assert!(refuse_held_grant(&ready).is_ok());
    let asked = query_background_for_helper(ready, async {
        Ok(Background {
            configured: true,
            ..unavailable_background("asked")
        })
    })
    .await
    .unwrap();
    assert!(!asked.held && asked.message == "asked");
}

#[cfg(windows)]
#[test]
fn setup_installs_an_outdated_helper_again_and_turns_it_on() {
    use desktop::privileged::Action;
    // Of an older protocol: enabling it again would still refuse to
    // capture, and updating it alone would leave a stopped one off.
    let outdated = desktop::privileged::Status {
        installed: true,
        running: false,
        authorized_application: true,
        identity_verified: true,
        protocol: 2,
        update_required: true,
        ..Default::default()
    };
    assert_eq!(
        helper_setup_action(&outdated),
        Action::Install { enable: true }
    );
    let current = desktop::privileged::Status {
        protocol: desktop::privileged::HELPER_PROTOCOL,
        update_required: false,
        ..outdated
    };
    assert_eq!(helper_setup_action(&current), Action::Enable);
    // Another build, ready: it hosts the old code, so an action the owner
    // started installs this one; startup's restore uses it as it is.
    let other_build = desktop::privileged::Status {
        running: true,
        update_available: true,
        ..current
    };
    assert_eq!(
        helper_setup(&other_build, true),
        Some(Action::Install { enable: true })
    );
    assert_eq!(helper_setup(&other_build, false), None);
    let ready = desktop::privileged::Status {
        update_available: false,
        ..other_build
    };
    assert_eq!(helper_setup(&ready, true), None);
}
