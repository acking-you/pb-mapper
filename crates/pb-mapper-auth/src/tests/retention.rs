//! What is kept and for how long: audit records, compaction, replay pruning and tombstones.
use super::*;

#[tokio::test]
async fn admitted_admin_mutation_replay_survives_restart() {
    let state_dir = TempPath::new("admin-replay-restart");
    let config = config(&state_dir, 4);
    let fingerprint = [0x5a; 32];
    let timestamp = unix_seconds();
    let (runtime, admin) = start(&config).await;
    runtime
        .claim_admin_mutation(&admin, fingerprint, timestamp)
        .await
        .unwrap();
    stop(runtime).await;

    let (restored, restored_admin) = start(&config).await;
    assert_eq!(
        restored
            .claim_admin_mutation(&restored_admin, fingerprint, timestamp)
            .await
            .unwrap_err()
            .code,
        "admin_request_replayed"
    );

    stop(restored).await;
}

#[tokio::test]
async fn snapshot_compaction_preserves_audit_records() {
    let state_dir = TempPath::new("audit-compaction");
    let config = config(&state_dir, 4);
    let (runtime, admin) = start(&config).await;
    runtime
        .issue(&admin, Duration::from_secs(60), Some("audited".to_string()))
        .await
        .unwrap();
    runtime.gc(&admin).await.unwrap();

    let instance_id = load_or_create_instance_id(&state_dir).unwrap();
    let persisted = try_load_persisted_state(&config, &TEST_ADMIN_KEY_BYTES, instance_id).unwrap();
    let actions = persisted
        .audit_records
        .iter()
        .map(|record| record.action.as_str())
        .collect::<Vec<_>>();
    assert!(actions.contains(&"temporary_key_issue"));
    assert!(actions.contains(&"temporary_key_gc"));

    stop(runtime).await;
}

/// The five-minute compaction writes only when something a snapshot carries
/// has changed since the last one. A key's expiry and reap are such changes,
/// though no WAL record says so: a snapshot from before them would bring the
/// key back at a restart after the clock stepped back before its deadline.
#[test]
fn a_compaction_writes_only_after_a_change_and_an_expiry_is_one() {
    const T: u64 = 1_000_000;
    let instance_id = [7; INSTANCE_ID_LEN];
    let state_dir = TempPath::new("idle-compaction");
    let config = config(&state_dir, 4);
    let key_id = KeyId::new(Generation::from_u32(1), SlotIndex::from_index(0));
    let mut generations = vec![Generation::FIRST; 4];
    generations[0] = key_id.generation();
    let snapshot = PersistedSnapshot {
        generations,
        entries: vec![PersistedEntry {
            key_id,
            state: SlotState::Active,
            issued_at: T - 100,
            expires_at: T + 650,
            label: None,
            tombstoned_at: None,
            namespace: None,
        }],
        ..snapshot_for_test(instance_id, 0, 0)
    };
    // The actor a start at second T builds from that state.
    let (restored, live) = RestoredState::from_snapshot(Some(&snapshot), false, &config, T);
    let admin_lease = Arc::new(AuthLease::new(ADMIN_KEY_ID, None, u64::MAX));
    let authority = Arc::downgrade(&admin_lease);
    let inner = Arc::new(AuthStateInner::new(
        TEST_ADMIN_KEY_BYTES,
        &admin_lease,
        false,
        instance_id,
        false,
        restored,
    ));
    let leases = Leases::restored(&inner, T, live);
    let state_lock = prepare_state_dir_and_lock(&state_dir).unwrap();
    let replays = AdminReplays::restored(&[], T);
    let mut actor = Actor::new(
        inner,
        admin_lease,
        config.clone(),
        leases,
        replays,
        state_lock,
        T,
    );
    let written = || std::fs::read(auth_snapshot_path(&state_dir)).unwrap();
    let persisted =
        || try_load_persisted_state(&config, &TEST_ADMIN_KEY_BYTES, instance_id).unwrap();
    // The key's row as a start at second `at` would restore it from `state`.
    let restored_row = |state: &PersistedSnapshot, at| {
        let (restored, _) = RestoredState::from_snapshot(Some(state), false, &config, at);
        let row = &restored.slots[0];
        (row.generation, row.state)
    };

    // A start may have changed what it restored, so the first compaction writes.
    actor.advance(T + 300);
    assert!(actor.compaction_due(T + 300));
    actor.compact(T + 300);
    let before_expiry = (written(), persisted());

    // An interval with nothing changed writes nothing.
    actor.advance(T + 600);
    assert!(!actor.compaction_due(T + 600));
    assert_eq!(written(), before_expiry.0);

    // The key expires at T + 650 and its row is reaped a minute later.
    actor.advance(T + 900);
    assert!(actor.compaction_due(T + 900));
    actor.compact(T + 900);
    assert_ne!(written(), before_expiry.0);
    // The clock steps back before the deadline: the row stays free, where
    // the snapshot from before the expiry would have the key live again.
    let step_back = T + 620;
    assert_eq!(
        restored_row(&persisted(), step_back),
        (key_id.generation(), SlotState::Free)
    );
    assert_eq!(
        restored_row(&before_expiry.1, step_back),
        (key_id.generation(), SlotState::Active)
    );

    // A WAL append is a change too, and the compaction after it empties the WAL.
    actor.advance(T + 1200);
    assert!(!actor.compaction_due(T + 1200));
    let (response, mut answer) = oneshot::channel();
    let _ = actor.handle(AuthCommand::SetLegacyProtocol {
        authority,
        policy: LegacyProtocolPolicy::Deny,
        response,
    });
    answer.try_recv().unwrap().unwrap();
    actor.advance(T + 1500);
    assert!(actor.compaction_due(T + 1500));
    actor.compact(T + 1500);
    let wal = std::fs::metadata(auth_wal_path(&state_dir)).unwrap();
    assert_eq!(wal.len(), 0);
}

#[tokio::test]
async fn revoking_keeps_the_row_until_its_retention_elapses() {
    let state_dir = TempPath::new("revoke-retention");
    let config = config(&state_dir, 4);
    let (runtime, admin) = start(&config).await;
    let issued = runtime
        .issue(&admin, Duration::from_secs(60), Some("revoked".to_string()))
        .await
        .unwrap();
    let key_id = issued.metadata.key_id;
    let presented = runtime.derive_key(key_id).unwrap();

    runtime.revoke(&admin, key_id).await.unwrap();

    // The credential stops working at once, but the row survives so the reason
    // is still reportable rather than degrading to "unknown key".
    assert_eq!(
        runtime
            .authenticate_presented(key_id, &presented)
            .unwrap_err()
            .code,
        "temporary_key_revoked"
    );
    assert!(
        runtime
            .list(&admin, 0, 100)
            .await
            .unwrap()
            .items
            .iter()
            .any(|item| item.key_id == key_id && item.state == "revoked")
    );

    stop(runtime).await;
}

/// Retention counts from the relay's own acceptance time, falling back to the
/// client's timestamp only for records written before that was kept.
#[test]
fn replay_pruning_removes_only_records_outside_the_retention_window() {
    let now = 10_000;
    let retention = ADMIN_REPLAY_RETENTION.as_secs();
    let record = |fingerprint: u8, client_timestamp: u64, accepted_at: u64| AdminReplayRecord {
        fingerprint: [fingerprint; 32],
        client_timestamp,
        accepted_at,
    };
    let records = [
        record(1, now - retention - 1, now - retention - 1),
        record(2, now, now),
        // Backdated by the client, but accepted recently.
        record(3, now - retention - 1, now - 1),
        // Future-dated by the client, but accepted too long ago.
        record(4, now + retention / 2, now - retention - 1),
        // Legacy records, without an acceptance time.
        record(5, now - retention - 1, 0),
        record(6, now, 0),
    ];
    // Restored at time 0, nothing has left the window yet.
    let mut replays = AdminReplays::restored(&records, 0);
    assert_eq!(replays.records().len(), records.len());

    replays.prune(now);

    let kept = replays
        .records()
        .iter()
        .map(|record| record.fingerprint[0])
        .collect::<Vec<_>>();
    assert_eq!(kept, [2, 3, 6]);
    for fingerprint in 1..=6 {
        assert_eq!(
            replays.admitted(&[fingerprint; 32]),
            kept.contains(&fingerprint),
            "fingerprint {fingerprint}"
        );
    }
}

#[test]
fn tombstone_migration_prefers_audit_time_and_persists_fail_closed_fallback() {
    let now = 10_000;
    let revoked_with_audit = PersistedEntry {
        key_id: KeyId::new(Generation::from_u32(1), SlotIndex::from_index(0)),
        state: SlotState::Revoked,
        issued_at: 100,
        expires_at: 20_000,
        label: None,
        tombstoned_at: None,
        namespace: None,
    };
    let revoked_without_audit = PersistedEntry {
        key_id: KeyId::new(Generation::from_u32(1), SlotIndex::from_index(1)),
        state: SlotState::Revoked,
        issued_at: 100,
        expires_at: 20_000,
        label: None,
        tombstoned_at: None,
        namespace: None,
    };
    let audit_at = now - 30;
    let mut snapshot = PersistedSnapshot {
        generations: vec![Generation::from_u32(1), Generation::from_u32(1)],
        entries: vec![revoked_with_audit, revoked_without_audit],
        legacy_protocol: LegacyProtocolPolicy::Deny,
        audit_records: VecDeque::from([AuditRecord {
            at: audit_at,
            action: "temporary_key_revoke".to_string(),
            key_id: Some(KeyId::new(
                Generation::from_u32(1),
                SlotIndex::from_index(0),
            )),
            label: None,
            namespace: None,
        }]),
        ..snapshot_for_test([1; INSTANCE_ID_LEN], 0, 0)
    };

    assert!(normalize_tombstone_times(&mut snapshot, now));
    assert_eq!(snapshot.entries[0].tombstoned_at, Some(audit_at));
    assert_eq!(snapshot.entries[1].tombstoned_at, Some(now));
    assert!(!normalize_tombstone_times(&mut snapshot, now + 1));
    assert_eq!(snapshot.entries[1].tombstoned_at, Some(now));
}
