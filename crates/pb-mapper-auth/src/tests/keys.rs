//! Temporary keys: issue, renew, revoke and persist, their derivation, and the legacy-protocol policy.
use super::*;

#[tokio::test]
async fn safe_mode_denies_legacy_protocol_instead_of_restoring_the_default() {
    let state_dir = TempPath::new("safe-mode-legacy");
    let config = config(&state_dir, 4);
    let (runtime, admin) = start(&config).await;
    runtime
        .set_legacy_protocol(&admin, LegacyProtocolPolicy::Deny)
        .await
        .unwrap();
    stop(runtime).await;
    std::fs::write(state_dir.join("auth.wal"), b"broken-wal").unwrap();

    let (runtime, admin) = start(&config).await;
    let status = runtime.status(&admin).await.unwrap();
    assert!(status.safe_mode);
    assert_eq!(status.legacy_protocol, LegacyProtocolPolicy::Deny);
    stop(runtime).await;
}

/// The app's stop path aborts a wedged actor and relies on the state being gone
/// once this returns. An actor that ends without stopping still ends the
/// sessions of every live temporary key: its schedule drops, and retires each
/// key, before the state does.
#[tokio::test]
async fn abort_actor_ends_live_keys_and_returns_once_the_state_has_dropped() {
    let state_dir = TempPath::new("abort-actor");
    let config = config(&state_dir, 4);
    let (runtime, admin) = start(&config).await;
    let issued = runtime.issue(&admin, HOUR, None).await.unwrap();
    let session = authenticate_for_test(&runtime, issued.metadata.key_id)
        .unwrap()
        .cancellation_token()
        .unwrap();

    runtime.abort_actor().await.unwrap();
    assert!(session.is_cancelled());
    assert_eq!(
        authenticate_for_test(&runtime, ADMIN_KEY_ID)
            .unwrap_err()
            .code,
        "auth_state_unavailable"
    );
    drop(runtime);
}

#[test]
fn legacy_protocol_policy_trims_valid_values_and_rejects_unknown_values() {
    assert_eq!(
        parse_legacy_protocol_policy(" allow\n"),
        Some(LegacyProtocolPolicy::Allow)
    );
    assert_eq!(
        parse_legacy_protocol_policy(" DENY "),
        Some(LegacyProtocolPolicy::Deny)
    );
    assert_eq!(parse_legacy_protocol_policy("enabled"), None);
    assert_eq!(parse_legacy_protocol_policy(""), None);
}

/// An issued key's `Debug` leaves its credential out, as `Credential`'s own
/// does: an SDK caller that logs the answer to an issue must not log the
/// secret with it.
#[test]
fn an_issued_keys_debug_output_leaves_the_credential_out() {
    let issued = IssuedTemporaryKey {
        metadata: TemporaryKeyMetadata {
            key_id: KeyId::new(Generation::from_u32(1), SlotIndex::from_index(0)),
            state: "active".to_string(),
            issued_at: 1,
            expires_at: 2,
            label: None,
            namespace: None,
        },
        credential: "pbmt1_the-secret-itself".to_string(),
    };
    let debug = format!("{issued:?}");
    assert!(!debug.contains("the-secret-itself"), "{debug}");
}

#[test]
fn derived_key_is_bound_to_instance_and_key_id() {
    let instance_a = [1_u8; INSTANCE_ID_LEN];
    let instance_b = [2_u8; INSTANCE_ID_LEN];
    let key = derive_temporary_key(
        &TEST_ADMIN_KEY_BYTES,
        &instance_a,
        KeyId::new(Generation::from_u32(1), SlotIndex::from_index(7)),
    )
    .unwrap();
    assert_eq!(
        key,
        derive_temporary_key(
            &TEST_ADMIN_KEY_BYTES,
            &instance_a,
            KeyId::new(Generation::from_u32(1), SlotIndex::from_index(7))
        )
        .unwrap()
    );
    assert_ne!(
        key,
        derive_temporary_key(
            &TEST_ADMIN_KEY_BYTES,
            &instance_b,
            KeyId::new(Generation::from_u32(1), SlotIndex::from_index(7))
        )
        .unwrap()
    );
    assert_ne!(
        key,
        derive_temporary_key(
            &TEST_ADMIN_KEY_BYTES,
            &instance_a,
            KeyId::new(Generation::from_u32(2), SlotIndex::from_index(7))
        )
        .unwrap()
    );
}

#[tokio::test]
async fn isolated_runtime_preserves_remote_temporary_process_credential() {
    let _process_credential_guard = PROCESS_CREDENTIAL_TEST_LOCK.lock().await;
    let state_dir = TempPath::new("isolated-relay");
    let temporary_key_id = KeyId::new(Generation::from_u32(1), SlotIndex::from_index(0));
    let temporary_key = *b"temporary-remote-key-0123456789a";
    let temporary_credential =
        encode_temporary_credential(temporary_key_id.as_u64(), &temporary_key);
    set_process_msg_header_key(Some(&temporary_credential)).unwrap();
    let config = config(&state_dir, 4);

    let runtime = AuthRuntime::from_isolated_state(config).await.unwrap();
    assert_eq!(
        get_process_credential().unwrap(),
        Credential::Temporary {
            key_id: temporary_key_id.as_u64(),
            key: temporary_key,
        }
    );

    let local_admin_raw = std::fs::read_to_string(state_dir.join("admin.key")).unwrap();
    let Credential::Admin(local_admin_key) = parse_credential(local_admin_raw.trim()).unwrap()
    else {
        panic!("isolated relay key should be an administrator credential");
    };
    let local_admin = runtime
        .authenticate_presented(ADMIN_KEY_ID, &local_admin_key)
        .unwrap();
    runtime
        .rotate_root(&local_admin, *b"isolated-new-admin-key-012345678")
        .await
        .unwrap();
    assert_eq!(
        get_process_credential().unwrap(),
        Credential::Temporary {
            key_id: temporary_key_id.as_u64(),
            key: temporary_key,
        }
    );

    set_process_msg_header_key(None).unwrap();
    stop(runtime).await;
}

#[tokio::test]
async fn issue_renew_revoke_and_persist() {
    let state_dir = TempPath::new("auth-lifecycle");
    let config = config(&state_dir, 8);
    let (runtime, admin) = start(&config).await;
    let issued = runtime
        .issue(&admin, Duration::from_secs(60), Some("demo".to_string()))
        .await
        .unwrap();
    assert!(issued.credential.starts_with("pbmt1_"));
    let context = authenticate_for_test(&runtime, issued.metadata.key_id).unwrap();
    assert!(!context.is_admin);
    let cancellation = context.cancellation_token().unwrap();
    let renewed = runtime
        .renew(&admin, issued.metadata.key_id, Duration::from_secs(120))
        .await
        .unwrap();
    assert_eq!(renewed.metadata.key_id, issued.metadata.key_id);
    assert_eq!(renewed.credential, issued.credential);
    assert!(renewed.metadata.expires_at > issued.metadata.expires_at);
    let presented = runtime.derive_key(issued.metadata.key_id).unwrap();
    runtime
        .revoke(&admin, issued.metadata.key_id)
        .await
        .unwrap();
    let mut mistyped = presented;
    mistyped[0] ^= 0x01;
    assert_eq!(
        runtime
            .authenticate_presented(issued.metadata.key_id, &mistyped)
            .unwrap_err()
            .code,
        "temporary_key_invalid"
    );
    assert!(cancellation.is_cancelled());
    assert_eq!(
        context.ensure_active().unwrap_err().code,
        "temporary_key_revoked"
    );
    assert_eq!(
        authenticate_for_test(&runtime, issued.metadata.key_id)
            .unwrap_err()
            .code,
        "temporary_key_revoked"
    );
    let instance_id = load_or_create_instance_id(&state_dir).unwrap();
    let persisted = try_load_persisted_state(&config, &TEST_ADMIN_KEY_BYTES, instance_id).unwrap();
    let revoked = persisted
        .entries
        .iter()
        .find(|entry| entry.key_id == issued.metadata.key_id)
        .unwrap();
    assert_eq!(revoked.state, SlotState::Revoked);
    assert!(revoked.tombstoned_at.is_some());
    stop(runtime).await;
    let restored = AuthRuntime::start(TEST_ADMIN_KEY_BYTES, config)
        .await
        .unwrap();
    assert_eq!(
        authenticate_for_test(&restored, issued.metadata.key_id)
            .unwrap_err()
            .code,
        "temporary_key_revoked"
    );
}

/// Mutations sent at once take effect one at a time, and each one's record
/// reaches the WAL in the order the changes took effect, so a restart replays
/// them to the state the relay held: of renewals of one key, the last applied
/// sets its deadline in both.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_mutations_persist_in_the_order_they_took_effect() {
    let state_dir = TempPath::new("mutation-order");
    let (runtime, admin) = start(&config(&state_dir, 4)).await;
    let key_id = runtime
        .issue(&admin, HOUR, None)
        .await
        .unwrap()
        .metadata
        .key_id;
    let renewals = (0..32)
        .map(|offset| {
            let (runtime, admin) = (runtime.clone(), admin.clone());
            tokio::spawn(async move {
                let ttl = Duration::from_secs(600 + offset);
                runtime.renew(&admin, key_id, ttl).await.unwrap();
            })
        })
        .collect::<Vec<_>>();
    for renewal in renewals {
        renewal.await.unwrap();
    }
    let shown = runtime.show(&admin, key_id, false).await.unwrap();
    let (restarted, admin) = restart(runtime).await;
    let restored = restarted.show(&admin, key_id, false).await.unwrap();
    assert_eq!(restored.metadata.expires_at, shown.metadata.expires_at);
    stop(restarted).await;
}

#[tokio::test]
async fn ensure_active_keeps_expiry_after_the_lease_is_cancelled() {
    let state_dir = TempPath::new("lease-expiry-reason");
    let config = config(&state_dir, 4);
    let (runtime, admin) = start(&config).await;
    let issued = runtime
        .issue(&admin, Duration::from_secs(60), Some("exp".to_string()))
        .await
        .unwrap();
    let context = authenticate_for_test(&runtime, issued.metadata.key_id).unwrap();
    let lease = context.ensure_active().unwrap();
    lease.set_expires_at(0);
    assert_eq!(
        context.ensure_active().unwrap_err().code,
        "temporary_key_expired"
    );
    assert_eq!(
        context.ensure_active().unwrap_err().code,
        "temporary_key_expired"
    );
    stop(runtime).await;
}

#[tokio::test]
async fn renew_replaces_a_lease_canceled_during_persistence() {
    let state_dir = TempPath::new("renew-canceled-lease");
    let config = config(&state_dir, 4);
    let (runtime, admin) = start(&config).await;
    let issued = runtime
        .issue(&admin, Duration::from_secs(60), Some("renew".to_string()))
        .await
        .unwrap();
    let context = authenticate_for_test(&runtime, issued.metadata.key_id).unwrap();
    let canceled = context.cancellation_token().unwrap();
    canceled.cancel();
    assert!(canceled.is_cancelled());

    let renewed = runtime
        .renew(&admin, issued.metadata.key_id, Duration::from_secs(120))
        .await
        .unwrap();
    assert_eq!(renewed.metadata.key_id, issued.metadata.key_id);
    let restored = authenticate_for_test(&runtime, issued.metadata.key_id).unwrap();
    assert!(!restored.cancellation_token().unwrap().is_cancelled());
    assert!(canceled.is_cancelled());

    stop(runtime).await;
}
