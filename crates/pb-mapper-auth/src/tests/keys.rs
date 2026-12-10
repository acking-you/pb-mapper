//! Temporary keys: issue, renew, revoke and persist, and their derivation.
use super::*;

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
