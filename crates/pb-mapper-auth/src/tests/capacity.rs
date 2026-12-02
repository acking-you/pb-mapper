//! Limits and capacity: key ids across a shrink and an expansion, and their collection.
use super::*;

/// A start refuses limits outside the range the CLI and the environment
/// accept, before it touches the state directory. Taken as given, a capacity
/// near `usize::MAX` aborted the start on allocation, and a maximum TTL past
/// the timing wheel's span issued keys that were already retired.
#[tokio::test]
async fn a_start_refuses_limits_out_of_range() {
    let state_dir = TempPath::new("config-range");
    for out_of_range in [
        AuthConfig {
            max_temporary_keys: MAX_TEMP_KEY_CAPACITY + 1,
            ..config(&state_dir, 1)
        },
        AuthConfig {
            max_temporary_key_ttl: MAX_TEMP_KEY_TTL + Duration::from_secs(1),
            ..config(&state_dir, 1)
        },
    ] {
        let refused = AuthRuntime::start(TEST_ADMIN_KEY_BYTES, out_of_range)
            .await
            .err()
            .expect("a limit out of range is refused");
        assert_eq!(refused.code, "auth_config_invalid");
    }
    assert!(!state_dir.exists());

    let (runtime, _) = start(&AuthConfig {
        max_temporary_key_ttl: MAX_TEMP_KEY_TTL,
        ..config(&state_dir, 1)
    })
    .await;
    stop(runtime).await;
}

#[tokio::test]
async fn shrinking_then_expanding_capacity_does_not_reuse_old_key_ids() {
    let state_dir = TempPath::new("capacity-shrink");
    let config_two = config(&state_dir, 2);
    let (runtime, admin) = start(&config_two).await;
    let first = runtime
        .issue(&admin, Duration::from_secs(60), Some("first".to_string()))
        .await
        .unwrap();
    let second = runtime
        .issue(&admin, Duration::from_secs(60), Some("second".to_string()))
        .await
        .unwrap();
    let first_id = first.metadata.key_id;
    let second_id = second.metadata.key_id;
    runtime.revoke(&admin, first_id).await.unwrap();
    runtime.revoke(&admin, second_id).await.unwrap();
    runtime.gc(&admin).await.unwrap();
    stop(runtime).await;

    let config_one = config(&state_dir, 1);
    let (runtime, admin) = start(&config_one).await;
    assert!(!runtime.status(&admin).await.unwrap().safe_mode);
    let _third = runtime
        .issue(&admin, Duration::from_secs(60), Some("third".to_string()))
        .await
        .unwrap();
    stop(runtime).await;

    let (runtime, admin) = start(&config_two).await;
    assert!(!runtime.status(&admin).await.unwrap().safe_mode);
    let fourth = runtime
        .issue(&admin, Duration::from_secs(60), Some("fourth".to_string()))
        .await
        .unwrap();
    let fourth_id = fourth.metadata.key_id;
    assert_ne!(fourth_id, second_id);
    stop(runtime).await;
}

#[tokio::test]
async fn gc_removes_inactive_high_slot_entries_and_keeps_their_generations() {
    let state_dir = TempPath::new("gc-high-slots");
    let config_two = config(&state_dir, 2);
    let (runtime, admin) = start(&config_two).await;
    let first = runtime
        .issue(&admin, Duration::from_secs(60), Some("first".to_string()))
        .await
        .unwrap();
    let second = runtime
        .issue(&admin, Duration::from_secs(60), Some("second".to_string()))
        .await
        .unwrap();
    let first_id = first.metadata.key_id;
    let second_id = second.metadata.key_id;
    runtime.revoke(&admin, first_id).await.unwrap();
    runtime.revoke(&admin, second_id).await.unwrap();
    stop(runtime).await;

    let config_one = config(&state_dir, 1);
    let (runtime, admin) = start(&config_one).await;
    assert_eq!(runtime.high_slot_entry_count(), 1);
    let removed = runtime.gc(&admin).await.unwrap();
    assert!(removed >= 1);
    assert_eq!(runtime.high_slot_entry_count(), 0);
    stop(runtime).await;

    let (runtime, admin) = start(&config_two).await;
    let _low = runtime
        .issue(&admin, Duration::from_secs(60), Some("low".to_string()))
        .await
        .unwrap();
    let high = runtime
        .issue(&admin, Duration::from_secs(60), Some("high".to_string()))
        .await
        .unwrap();
    let reused_id = high.metadata.key_id;
    assert_ne!(reused_id, second_id);
    stop(runtime).await;
}

#[tokio::test]
async fn admin_lifecycle_covers_high_slot_keys_after_capacity_shrink() {
    let state_dir = TempPath::new("high-slot-admin");
    let config_two = config(&state_dir, 2);
    let (runtime, admin) = start(&config_two).await;
    let first = runtime
        .issue(&admin, Duration::from_secs(60), Some("first".to_string()))
        .await
        .unwrap();
    let second = runtime
        .issue(&admin, Duration::from_secs(60), Some("second".to_string()))
        .await
        .unwrap();
    stop(runtime).await;

    let config_one = config(&state_dir, 1);
    let (runtime, admin) = start(&config_one).await;
    assert_eq!(runtime.high_slot_entry_count(), 1);
    let high_id = [first.metadata.key_id, second.metadata.key_id]
        .into_iter()
        .find(|key_id| key_id.slot().as_index() >= 1)
        .expect("one issued key should land above the shrunken table");
    let page = runtime.list(&admin, 0, 100).await.unwrap();
    assert_eq!(page.items.len(), 2);
    assert!(page.items.iter().any(|item| item.key_id == high_id));
    let shown = runtime.show(&admin, high_id, false).await.unwrap();
    assert_eq!(shown.metadata.key_id, high_id);
    assert_eq!(shown.metadata.state, "active");
    assert_eq!(
        authenticate_for_test(&runtime, high_id).unwrap_err().code,
        "temporary_key_not_found"
    );
    let status = runtime.status(&admin).await.unwrap();
    assert_eq!(status.active_keys, 2);
    let renewed = runtime
        .renew(&admin, high_id, Duration::from_secs(120))
        .await
        .unwrap();
    assert!(renewed.metadata.expires_at > shown.metadata.expires_at);
    runtime.revoke(&admin, high_id).await.unwrap();
    let revoked = runtime.show(&admin, high_id, false).await.unwrap();
    assert_eq!(revoked.metadata.state, "revoked");
    stop(runtime).await;

    let (runtime, admin) = start(&config_two).await;
    let restored = runtime.show(&admin, high_id, false).await.unwrap();
    assert_eq!(restored.metadata.state, "revoked");
    stop(runtime).await;
}

#[tokio::test]
async fn reset_clears_retained_high_slot_entries() {
    let state_dir = TempPath::new("reset-high-slots");
    let config_two = config(&state_dir, 2);
    let (runtime, admin) = start(&config_two).await;
    let first = runtime
        .issue(&admin, Duration::from_secs(60), Some("first".to_string()))
        .await
        .unwrap();
    let second = runtime
        .issue(&admin, Duration::from_secs(60), Some("second".to_string()))
        .await
        .unwrap();
    stop(runtime).await;

    let config_one = config(&state_dir, 1);
    let (runtime, admin) = start(&config_one).await;
    runtime.reset(&admin).await.unwrap();
    // Gone at once, not only from the snapshot the reset wrote: one still
    // held in memory would reach the next compaction's snapshot.
    let page = runtime.list(&admin, 0, 100).await.unwrap();
    assert!(page.items.is_empty(), "{:?}", page.items);
    stop(runtime).await;

    let (runtime, admin) = start(&config_two).await;
    let page = runtime.list(&admin, 0, 100).await.unwrap();
    assert!(page.items.is_empty());
    assert!(authenticate_for_test(&runtime, first.metadata.key_id).is_err());
    assert!(authenticate_for_test(&runtime, second.metadata.key_id).is_err());
    stop(runtime).await;
}

#[test]
fn key_id_packs_generation_and_slot_into_a_plain_integer() {
    let key_id = KeyId::new(Generation::from_u32(3), SlotIndex::from_index(2));
    assert_eq!(key_id.generation(), Generation::from_u32(3));
    assert_eq!(key_id.slot(), SlotIndex::from_index(2));
    assert_eq!(serde_json::to_string(&key_id).unwrap(), "12884901890");
    assert_eq!(
        serde_json::from_str::<KeyId>("12884901890").unwrap(),
        key_id
    );
    assert_eq!(
        serde_json::to_string(&Generation::from_u32(7)).unwrap(),
        "7"
    );
}
