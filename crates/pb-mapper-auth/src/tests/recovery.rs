//! Recovery and rotation: the environment recovery key, instance ids across a reset, and the root key.
use super::*;

#[tokio::test]
async fn env_recovery_key_is_not_written_when_it_cannot_decrypt_existing_state() {
    let _process_credential_guard = PROCESS_CREDENTIAL_TEST_LOCK.lock().await;
    let state_dir = TempPath::new("env-key-must-match-snapshot");
    prepare_state_dir(&state_dir).unwrap();
    let good = TEST_ADMIN_KEY_BYTES;
    let bad = *b"abcdefghijklmnopqrstuvwxyz012345";
    let config = config(&state_dir, 1);
    let snapshot = snapshot_for_test([4_u8; INSTANCE_ID_LEN], 1, 0);
    write_snapshot_and_truncate_wal(&config, &good, &snapshot).unwrap();
    set_process_msg_header_key(Some(std::str::from_utf8(&bad).unwrap())).unwrap();
    let error = match AuthRuntime::from_process(config).await {
        Ok(_) => panic!("a mismatched recovery key must not start the runtime"),
        Err(error) => error,
    };
    set_process_msg_header_key(None).unwrap();
    assert_eq!(error.code, "administrator_key_invalid");
    assert!(
        !state_dir.join("admin.key").exists(),
        "a mismatched MSG_HEADER_KEY must not become the live administrator key"
    );
}

#[tokio::test]
async fn env_recovery_key_is_accepted_for_wal_only_state() {
    let _process_credential_guard = PROCESS_CREDENTIAL_TEST_LOCK.lock().await;
    let state_dir = TempPath::new("env-key-matches-wal");
    prepare_state_dir(&state_dir).unwrap();
    let good = TEST_ADMIN_KEY_BYTES;
    let config = config(&state_dir, 1);
    append_wal(
        &config,
        &good,
        &WalRecord::Audit(AuditRecord {
            at: 1,
            action: "issue".to_string(),
            key_id: None,
            label: None,
            namespace: None,
        }),
    )
    .unwrap();
    set_process_msg_header_key(Some(std::str::from_utf8(&good).unwrap())).unwrap();
    let started = AuthRuntime::from_process(config).await;
    set_process_msg_header_key(None).unwrap();
    started.expect("a matching recovery key must start from WAL-only state");
    assert!(
        state_dir.join("admin.key").exists(),
        "a matching MSG_HEADER_KEY should become the live administrator key"
    );
}

#[tokio::test]
async fn env_recovery_key_is_not_written_when_wal_only_state_does_not_match() {
    let _process_credential_guard = PROCESS_CREDENTIAL_TEST_LOCK.lock().await;
    let state_dir = TempPath::new("env-key-must-match-wal");
    prepare_state_dir(&state_dir).unwrap();
    let good = TEST_ADMIN_KEY_BYTES;
    let bad = *b"abcdefghijklmnopqrstuvwxyz012345";
    let config = config(&state_dir, 1);
    append_wal(
        &config,
        &good,
        &WalRecord::Audit(AuditRecord {
            at: 1,
            action: "issue".to_string(),
            key_id: None,
            label: None,
            namespace: None,
        }),
    )
    .unwrap();
    set_process_msg_header_key(Some(std::str::from_utf8(&bad).unwrap())).unwrap();
    let error = match AuthRuntime::from_process(config).await {
        Ok(_) => panic!("a mismatched recovery key must not start from WAL-only state"),
        Err(error) => error,
    };
    set_process_msg_header_key(None).unwrap();
    assert_eq!(error.code, "administrator_key_invalid");
    assert!(
        !state_dir.join("admin.key").exists(),
        "a mismatched MSG_HEADER_KEY must not become the live administrator key"
    );
}

/// A key no relay could start with is refused before anything changes: the
/// store stays out of safe mode and live temporary keys keep working.
#[tokio::test]
async fn rotate_root_refuses_an_unusable_key_and_leaves_the_relay_serving() {
    let state_dir = TempPath::new("rotate-unusable");
    let config = config(&state_dir, 4);
    let (runtime, admin) = start(&config).await;
    let live = runtime.issue(&admin, HOUR, None).await.unwrap();
    let session = authenticate_for_test(&runtime, live.metadata.key_id)
        .unwrap()
        .cancellation_token()
        .unwrap();

    let mut with_nul = TEST_ADMIN_KEY_BYTES;
    with_nul[4] = 0;
    // Printable, but read back as a malformed temporary credential.
    let temporary_prefix = *b"pbmt1_abcdefghijklmnopqrstuvwxyz";
    for bad in [with_nul, temporary_prefix] {
        let error = runtime.rotate_root(&admin, bad).await.unwrap_err();
        assert_eq!(error.code, "administrator_key_invalid");
    }

    assert!(!runtime.status(&admin).await.unwrap().safe_mode);
    assert!(!session.is_cancelled());
    authenticate_for_test(&runtime, live.metadata.key_id).unwrap();
    stop(runtime).await;
}

#[tokio::test]
async fn reset_rotates_instance_and_prevents_old_key_id_reuse() {
    let state_dir = TempPath::new("auth-reset");
    let config = config(&state_dir, 1);
    let (runtime, admin) = start(&config).await;
    let before = runtime.status(&admin).await.unwrap().server_instance_id;
    let old = runtime
        .issue(
            &admin,
            Duration::from_secs(60),
            Some("before-reset".to_string()),
        )
        .await
        .unwrap();
    let old_context = authenticate_for_test(&runtime, old.metadata.key_id).unwrap();
    let old_cancellation = old_context.cancellation_token().unwrap();
    let old_presented = runtime.derive_key(old.metadata.key_id).unwrap();

    runtime.reset(&admin).await.unwrap();

    let after = runtime.status(&admin).await.unwrap().server_instance_id;
    assert_ne!(after, before);
    assert!(old_cancellation.is_cancelled());
    assert_eq!(
        runtime
            .authenticate_presented(old.metadata.key_id, &old_presented)
            .unwrap_err()
            .code,
        "temporary_key_rotated"
    );
    let replacement = runtime
        .issue(
            &admin,
            Duration::from_secs(60),
            Some("after-reset".to_string()),
        )
        .await
        .unwrap();
    assert_ne!(replacement.metadata.key_id, old.metadata.key_id);
    assert_ne!(replacement.credential, old.credential);
    // Derivations run from the kept extraction, which the reset replaced
    // with the new instance id's: the full derivation agrees.
    let instance_id = read_instance_id_file(&instance_id_path(&state_dir))
        .unwrap()
        .unwrap();
    let key_id = replacement.metadata.key_id;
    assert_eq!(
        runtime.derive_key(key_id).unwrap(),
        derive_temporary_key(&TEST_ADMIN_KEY_BYTES, &instance_id, key_id).unwrap()
    );

    stop(runtime).await;
}

#[test]
fn recover_instance_id_promotes_next_when_snapshot_matches() {
    let state_dir = TempPath::new("instance-next-promote");
    prepare_state_dir(&state_dir).unwrap();
    let current = [1_u8; INSTANCE_ID_LEN];
    let next = [2_u8; INSTANCE_ID_LEN];
    atomic_write(&state_dir.join("server-instance-id"), &current, 0o600).unwrap();
    atomic_write(&state_dir.join("server-instance-id.next"), &next, 0o600).unwrap();
    let config = config(&state_dir, 1);
    let snapshot = snapshot_for_test(next, 1, 0);
    write_snapshot_and_truncate_wal(&config, &TEST_ADMIN_KEY_BYTES, &snapshot).unwrap();
    std::fs::write(state_dir.join("auth.wal"), b"old-instance-wal").unwrap();

    let recovered =
        recover_instance_id_after_reset(&state_dir, &TEST_ADMIN_KEY_BYTES, current).unwrap();
    assert_eq!(recovered, next);
    assert_eq!(
        read_instance_id_file(&state_dir.join("server-instance-id")).unwrap(),
        Some(next)
    );
    assert!(!state_dir.join("server-instance-id.next").exists());
    assert_eq!(std::fs::read(state_dir.join("auth.wal")).unwrap(), b"");
}

#[test]
fn reset_already_installed_accepts_matching_live_id_and_snapshot() {
    let state_dir = TempPath::new("reset-already-installed");
    prepare_state_dir(&state_dir).unwrap();
    let new_id = [9_u8; INSTANCE_ID_LEN];
    atomic_write(&state_dir.join("server-instance-id"), &new_id, 0o600).unwrap();
    let config = config(&state_dir, 1);
    let snapshot = snapshot_for_test(new_id, 1, 1);
    write_snapshot_and_truncate_wal(&config, &TEST_ADMIN_KEY_BYTES, &snapshot).unwrap();
    assert!(reset_already_installed(
        &state_dir,
        &TEST_ADMIN_KEY_BYTES,
        &new_id
    ));
    assert!(!reset_already_installed(
        &state_dir,
        &TEST_ADMIN_KEY_BYTES,
        &[8_u8; INSTANCE_ID_LEN]
    ));
}

#[test]
fn recover_instance_id_discards_stale_next_when_snapshot_still_matches_current() {
    let state_dir = TempPath::new("instance-next-stale");
    prepare_state_dir(&state_dir).unwrap();
    let current = [3_u8; INSTANCE_ID_LEN];
    let next = [4_u8; INSTANCE_ID_LEN];
    atomic_write(&state_dir.join("server-instance-id"), &current, 0o600).unwrap();
    atomic_write(&state_dir.join("server-instance-id.next"), &next, 0o600).unwrap();
    let config = config(&state_dir, 1);
    let snapshot = snapshot_for_test(current, 1, 0);
    write_snapshot_and_truncate_wal(&config, &TEST_ADMIN_KEY_BYTES, &snapshot).unwrap();

    let recovered =
        recover_instance_id_after_reset(&state_dir, &TEST_ADMIN_KEY_BYTES, current).unwrap();
    assert_eq!(recovered, current);
    assert!(!state_dir.join("server-instance-id.next").exists());
}

#[test]
fn recover_admin_key_discards_leftover_wal_from_the_old_key() {
    let state_dir = TempPath::new("admin-next-wal");
    prepare_state_dir(&state_dir).unwrap();
    let old_key = TEST_ADMIN_KEY_BYTES;
    let new_key = *b"abcdefghijklmnopqrstuvwxyz012345";
    let old_key_str = std::str::from_utf8(&old_key).unwrap();
    let new_key_str = std::str::from_utf8(&new_key).unwrap();
    write_admin_key(&state_dir, old_key_str).unwrap();
    write_admin_key_file(&state_dir.join("admin.key.next"), new_key_str, true).unwrap();
    let config = config(&state_dir, 1);
    let snapshot = snapshot_for_test([9_u8; INSTANCE_ID_LEN], 1, 0);
    write_snapshot_and_truncate_wal(&config, &new_key, &snapshot).unwrap();
    std::fs::write(state_dir.join("auth.wal"), b"old-key-wal").unwrap();

    let recovered = recover_admin_key_after_rotation(&state_dir, old_key_str).unwrap();
    assert_eq!(recovered.trim(), new_key_str);
    assert_eq!(std::fs::read(state_dir.join("auth.wal")).unwrap(), b"");
    assert!(!state_dir.join("admin.key.next").exists());
}

#[test]
fn rotation_finalize_requires_the_live_admin_key() {
    let state_dir = TempPath::new("rotate-requires-live-key");
    prepare_state_dir(&state_dir).unwrap();
    let old_key = TEST_ADMIN_KEY_BYTES;
    let new_key = *b"abcdefghijklmnopqrstuvwxyz012345";
    let old_key_str = std::str::from_utf8(&old_key).unwrap();
    let new_key_str = std::str::from_utf8(&new_key).unwrap();
    write_admin_key(&state_dir, old_key_str).unwrap();
    let config = config(&state_dir, 1);
    let snapshot = snapshot_for_test([3_u8; INSTANCE_ID_LEN], 1, 1);
    write_snapshot_and_truncate_wal(&config, &new_key, &snapshot).unwrap();
    assert!(!rotation_already_installed(&state_dir, new_key_str));
    write_admin_key(&state_dir, new_key_str).unwrap();
    assert!(rotation_already_installed(&state_dir, new_key_str));
}

#[tokio::test]
async fn interrupted_reset_recovers_the_staged_instance_id_on_restart() {
    let state_dir = TempPath::new("reset-recover");
    let config = config(&state_dir, 4);
    let (runtime, admin) = start(&config).await;
    let issued = runtime
        .issue(
            &admin,
            Duration::from_secs(60),
            Some("before-interrupted-reset".to_string()),
        )
        .await
        .unwrap();
    stop(runtime).await;

    let old_instance_id = load_or_create_instance_id(&state_dir).unwrap();
    let next = random_instance_id();
    atomic_write(&state_dir.join("server-instance-id.next"), &next, 0o600).unwrap();
    let snapshot = snapshot_for_test(next, 4, 0);
    write_snapshot_and_truncate_wal(&config, &TEST_ADMIN_KEY_BYTES, &snapshot).unwrap();
    std::fs::write(state_dir.join("auth.wal"), b"old-instance-wal").unwrap();
    atomic_write(
        &state_dir.join("server-instance-id"),
        &old_instance_id,
        0o600,
    )
    .unwrap();

    let (restored, restored_admin) = start(&config).await;
    let status = restored.status(&restored_admin).await.unwrap();
    assert!(!status.safe_mode);
    assert_eq!(status.server_instance_id, hex(&next));
    assert!(authenticate_for_test(&restored, issued.metadata.key_id).is_err());
    assert!(!state_dir.join("server-instance-id.next").exists());
    stop(restored).await;
}

#[tokio::test]
async fn root_rotation_rejects_old_key_and_in_flight_admin_context() {
    let _process_credential_guard = PROCESS_CREDENTIAL_TEST_LOCK.lock().await;
    let state_dir = TempPath::new("auth-root-rotation");
    let old_key = TEST_ADMIN_KEY_BYTES;
    let new_key = *b"abcdefghijklmnopqrstuvwxyz012345";
    let config = config(&state_dir, 4);
    let runtime = AuthRuntime::start(old_key, config).await.unwrap();
    let old_admin = runtime
        .authenticate_presented(ADMIN_KEY_ID, &old_key)
        .unwrap();
    let issued = runtime
        .issue(
            &old_admin,
            Duration::from_secs(60),
            Some("before-rotate".to_string()),
        )
        .await
        .unwrap();
    let old_temporary = runtime.derive_key(issued.metadata.key_id).unwrap();
    let mut mistyped_temporary = old_temporary;
    mistyped_temporary[0] ^= 0x01;
    assert_eq!(
        runtime
            .authenticate_presented(issued.metadata.key_id, &mistyped_temporary)
            .unwrap_err()
            .code,
        "temporary_key_invalid"
    );
    let mistyped_key = *b"1123456789abcdefghijklmnopqrstuv";
    assert_eq!(
        runtime
            .authenticate_presented(ADMIN_KEY_ID, &mistyped_key)
            .unwrap_err()
            .code,
        "administrator_key_invalid"
    );

    runtime
        .rotate_root(&old_admin, new_key)
        .await
        .expect("root rotation should succeed");
    assert_eq!(
        runtime
            .authenticate_presented(issued.metadata.key_id, &old_temporary)
            .unwrap_err()
            .code,
        "temporary_key_rotated"
    );
    let new_admin = runtime
        .authenticate_presented(ADMIN_KEY_ID, &new_key)
        .unwrap();
    let replacement = runtime
        .issue(
            &new_admin,
            Duration::from_secs(60),
            Some("after-rotate".to_string()),
        )
        .await
        .unwrap();
    // Derivations run from the kept extraction, which the rotation replaced
    // with the new key's: the full derivation agrees.
    let instance_id = read_instance_id_file(&instance_id_path(&state_dir))
        .unwrap()
        .unwrap();
    let key_id = replacement.metadata.key_id;
    assert_eq!(
        runtime.derive_key(key_id).unwrap(),
        derive_temporary_key(&new_key, &instance_id, key_id).unwrap()
    );
    assert_eq!(
        runtime
            .authenticate_presented(issued.metadata.key_id, &old_temporary)
            .unwrap_err()
            .code,
        "temporary_key_rotated"
    );

    assert_eq!(
        runtime
            .authenticate_presented(ADMIN_KEY_ID, &old_key)
            .unwrap_err()
            .code,
        "administrator_key_invalid"
    );
    assert_eq!(
        runtime
            .issue(&old_admin, Duration::from_secs(60), None)
            .await
            .unwrap_err()
            .code,
        "administrator_key_rotated"
    );
    assert!(runtime.status(&new_admin).await.is_ok());

    stop(runtime).await;
    // The rotation synced the process credential; leave it as it was found.
    set_process_msg_header_key(None).unwrap();
}
