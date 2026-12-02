//! The state directory and its files: atomic writes, staged candidates, locks and modes, and a corrupt WAL.
use super::*;

/// The state and key files: replaced whole in a directory created for them,
/// owner-only on unix; a replace that fails reports against the target and
/// leaves nothing beside it.
#[test]
fn atomic_write_replaces_whole_and_a_failed_one_leaves_no_temporary() {
    let state_dir = TempPath::new("atomic-write");
    let path = state_dir.join("admin.key");
    atomic_write(&path, b"first", 0o600).unwrap();
    atomic_write(&path, b"second", 0o600).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"second");
    #[cfg(unix)]
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );

    let occupied = state_dir.join("occupied");
    std::fs::create_dir_all(occupied.join("kept")).unwrap();
    let failure = atomic_write(&occupied, b"new", 0o600).unwrap_err();
    assert_eq!(failure.code, codes::AUTH_STATE_UNAVAILABLE);
    assert!(!failure.retryable);
    assert!(
        failure
            .message
            .starts_with(&format!("failed to replace `{}`: ", occupied.display())),
        "{}",
        failure.message
    );
    let mut entries = std::fs::read_dir(&state_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect::<Vec<_>>();
    entries.sort();
    assert_eq!(entries, ["admin.key", "occupied"]);
}

#[test]
fn initialize_admin_key_refuses_to_replace_a_key_when_encrypted_state_exists() {
    let state_dir = TempPath::new("force-init-state");
    std::fs::create_dir_all(&state_dir).unwrap();
    let key_path = state_dir.join("admin.key");
    std::fs::write(&key_path, format!("{TEST_ADMIN_KEY}\n")).unwrap();
    std::fs::write(state_dir.join("auth.snapshot"), b"encrypted").unwrap();
    let error = initialize_admin_key(&key_path, true).unwrap_err();
    assert_eq!(error.code, "administrator_key_state_exists");
    let missing = state_dir.join("missing-admin.key");
    let error = initialize_admin_key(&missing, false).unwrap_err();
    assert_eq!(error.code, "administrator_key_state_exists");
    let error =
        write_admin_key_file(&key_path, "abcdefghijklmnopqrstuvwxyz012345", true).unwrap_err();
    assert_eq!(error.code, "administrator_key_state_exists");
    write_admin_key_file(
        &state_dir.join("admin.key.next"),
        "abcdefghijklmnopqrstuvwxyz012345",
        true,
    )
    .unwrap();
}

/// A staged candidate is the only copy of a key the relay may already have
/// installed, so a second rotation attempt must not overwrite it with a third
/// key: that would leave no way back into the relay.
#[test]
fn staging_a_second_rotation_candidate_refuses_to_replace_the_first() {
    let state_dir = TempPath::new("stage-candidate");
    std::fs::create_dir_all(&state_dir).unwrap();
    let key_path = state_dir.join("admin.key");
    let first = "abcdefghijklmnopqrstuvwxyz012345";
    let second = "zyxwvutsrqponmlkjihgfedcba543210";

    let staged = stage_admin_key_candidate(&key_path, first).unwrap();
    assert_eq!(staged, staged_admin_key_path(&key_path));
    assert_eq!(std::fs::read_to_string(&staged).unwrap().trim(), first);

    // Restaging the same key is a retry of the same rotation, so it is allowed.
    stage_admin_key_candidate(&key_path, first).unwrap();
    assert_eq!(std::fs::read_to_string(&staged).unwrap().trim(), first);

    let error = stage_admin_key_candidate(&key_path, second).unwrap_err();
    assert_eq!(error.code, "administrator_key_staged");
    assert!(!error.retryable);
    assert_eq!(
        std::fs::read_to_string(&staged).unwrap().trim(),
        first,
        "the first candidate must survive a rejected second attempt"
    );

    // Once resolved, the next rotation stages freely again.
    discard_staged_admin_key(&staged);
    stage_admin_key_candidate(&key_path, second).unwrap();
    assert_eq!(std::fs::read_to_string(&staged).unwrap().trim(), second);
}

/// Two rotations racing to stage a candidate: exactly one may win, and the
/// loser must be told rather than silently overwriting the winner's file.
///
/// The check-then-act this replaced let both pass the existence check, and a
/// rename always wins — so the loser destroyed the winner's candidate, which may
/// be the only copy of the key the relay had already installed.
#[test]
fn racing_rotations_stage_exactly_one_candidate() {
    let state_dir = TempPath::new("stage-candidate-race");
    std::fs::create_dir_all(&state_dir).unwrap();
    let key_path = state_dir.join("admin.key");
    let staged_path = staged_admin_key_path(&key_path);

    // Distinct keys, so whichever file survives names its winner unambiguously.
    let keys = [
        "abcdefghijklmnopqrstuvwxyz012345",
        "zyxwvutsrqponmlkjihgfedcba543210",
        "0123456789abcdefghijklmnopqrstuv",
        "vutsrqponmlkjihgfedcba9876543210",
    ];

    let barrier = std::sync::Arc::new(std::sync::Barrier::new(keys.len()));
    let outcomes: Vec<_> = std::thread::scope(|scope| {
        let handles: Vec<_> = keys
            .iter()
            .map(|key| {
                let key_path = key_path.clone();
                let barrier = barrier.clone();
                scope.spawn(move || {
                    barrier.wait();
                    stage_admin_key_candidate(&key_path, key).map(|_| *key)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect()
    });

    let winners: Vec<_> = outcomes.iter().filter_map(|o| o.as_ref().ok()).collect();
    assert_eq!(
        winners.len(),
        1,
        "exactly one racer may claim the staged path, got {outcomes:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&staged_path).unwrap().trim(),
        *winners[0],
        "the file must hold the winner's key, not a later racer's"
    );
    for outcome in &outcomes {
        if let Err(error) = outcome {
            assert_eq!(error.code, "administrator_key_staged");
            assert!(!error.retryable);
        }
    }
}

/// A staged candidate is a live administrator key, so it must never be readable
/// by another user — not even for the moment between creating it and writing it.
#[cfg(unix)]
#[test]
fn a_staged_candidate_is_owner_only_from_the_moment_it_exists() {
    use std::os::unix::fs::PermissionsExt;

    let state_dir = TempPath::new("stage-candidate-mode");
    std::fs::create_dir_all(&state_dir).unwrap();
    let key_path = state_dir.join("admin.key");

    let staged_path =
        stage_admin_key_candidate(&key_path, "abcdefghijklmnopqrstuvwxyz012345").unwrap();
    let mode = std::fs::metadata(&staged_path)
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(
        mode & 0o777,
        0o600,
        "staged key mode was {:o}",
        mode & 0o777
    );
}

/// `create_new_write` gives up atomic contents in exchange for claiming the
/// path, so a crash between the create and the write leaves a short file. That
/// file is somebody else's unresolved rotation, and staging over it would
/// destroy it — even though it does not parse as a key.
#[test]
fn a_truncated_staged_candidate_still_blocks_rotation() {
    let state_dir = TempPath::new("stage-candidate-truncated");
    std::fs::create_dir_all(&state_dir).unwrap();
    let key_path = state_dir.join("admin.key");
    let staged_path = staged_admin_key_path(&key_path);
    std::fs::write(&staged_path, b"abcdef").unwrap();

    let error =
        stage_admin_key_candidate(&key_path, "abcdefghijklmnopqrstuvwxyz012345").unwrap_err();
    assert_eq!(error.code, "administrator_key_staged");
    assert_eq!(
        std::fs::read_to_string(&staged_path).unwrap(),
        "abcdef",
        "a short candidate is still evidence of an unresolved rotation"
    );
}

/// A WAL whose mode cannot be set refuses the append, having written nothing,
/// and the store goes on serving: its state is not in doubt, so it does not
/// fail closed and end the sessions of every live key.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_wal_whose_mode_cannot_be_set_refuses_the_append_and_keeps_serving() {
    // Root could change /dev/null's mode, which is the failure this needs.
    if unix_effective_uid() == 0 {
        return;
    }
    let state_dir = TempPath::new("wal-mode");
    let (runtime, admin) = start(&config(&state_dir, 4)).await;
    let live = runtime.issue(&admin, HOUR, None).await.unwrap();
    let session = authenticate_for_test(&runtime, live.metadata.key_id)
        .unwrap()
        .cancellation_token()
        .unwrap();
    // A WAL this user can write but does not own, so its mode cannot be set.
    let wal = state_dir.join("auth.wal");
    std::fs::remove_file(&wal).unwrap();
    std::os::unix::fs::symlink("/dev/null", &wal).unwrap();

    let refused = runtime.issue(&admin, HOUR, None).await.unwrap_err();
    assert_eq!(refused.code, "temporary_key_store_unavailable");
    assert!(!runtime.status(&admin).await.unwrap().safe_mode);
    assert!(!session.is_cancelled());
    authenticate_for_test(&runtime, live.metadata.key_id).unwrap();
    stop(runtime).await;
}

/// One runtime at a time owns a state directory, and dropping its last handle,
/// with no shutdown, is enough to stop its actor and free the directory.
#[tokio::test]
async fn overlapping_runtimes_cannot_share_an_auth_state_directory() {
    let state_dir = TempPath::new("auth-dir-lock");
    let config = config(&state_dir, 4);
    let first = AuthRuntime::start(TEST_ADMIN_KEY_BYTES, config.clone())
        .await
        .unwrap();
    let clone = first.clone();
    let error = match AuthRuntime::start(TEST_ADMIN_KEY_BYTES, config.clone()).await {
        Ok(_) => panic!("second runtime should not share the auth directory"),
        Err(error) => error,
    };
    assert_eq!(error.code, "auth_state_locked");
    drop(first);
    drop(clone);

    // The actor lets go of the directory once it runs again and sees the
    // channel closed.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let recovered = loop {
        match AuthRuntime::start(TEST_ADMIN_KEY_BYTES, config.clone()).await {
            Ok(runtime) => break runtime,
            Err(error)
                if error.code == codes::AUTH_STATE_LOCKED
                    && tokio::time::Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Err(error) => panic!(
                "dropping every handle did not free the directory: {}",
                error.code
            ),
        }
    };
    stop(recovered).await;
}

#[tokio::test]
async fn from_isolated_state_takes_the_state_lock_before_creating_admin_key() {
    let state_dir = TempPath::new("lock-before-key");
    prepare_state_dir(&state_dir).unwrap();
    let _lock = acquire_state_dir_lock(&state_dir).unwrap();
    let config = config(&state_dir, 4);
    let error = match AuthRuntime::from_isolated_state(config).await {
        Ok(_) => panic!("a locked start should not create a second runtime"),
        Err(error) => error,
    };
    assert_eq!(error.code, "auth_state_locked");
    assert!(
        !state_dir.join("admin.key").exists(),
        "a locked start must not create a competing administrator key"
    );
    drop(_lock);
}

#[test]
fn platform_default_auth_state_dir_is_writable_outside_linux_system_paths() {
    let dir = platform_default_auth_state_dir();
    #[cfg(windows)]
    {
        assert!(
            dir.ends_with(std::path::Path::new("pb-mapper").join("auth")),
            "windows default auth dir should be under a user-writable pb-mapper path: {}",
            dir.display()
        );
        assert_ne!(dir, PathBuf::from(r"\var\lib\pb-mapper\auth"));
    }
    #[cfg(target_os = "macos")]
    {
        assert!(
            dir.ends_with("Library/Application Support/pb-mapper/auth")
                || dir == std::path::Path::new("/Library/Application Support/pb-mapper/auth"),
            "macos default auth dir should be under Application Support: {}",
            dir.display()
        );
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        if unix_effective_uid() != 0 && !linux_system_auth_dir_usable() {
            assert_ne!(
                dir,
                PathBuf::from(DEFAULT_AUTH_STATE_DIR),
                "unprivileged Linux should not default to the system auth directory: {}",
                dir.display()
            );
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
#[test]
fn linux_default_auth_state_dir_prefers_user_data_when_system_dir_is_unusable() {
    assert_eq!(
        linux_default_auth_state_dir(0, false, None, Some(std::ffi::OsStr::new("/home/op"))),
        PathBuf::from(DEFAULT_AUTH_STATE_DIR)
    );
    assert_eq!(
        linux_default_auth_state_dir(1000, true, None, Some(std::ffi::OsStr::new("/home/op"))),
        PathBuf::from(DEFAULT_AUTH_STATE_DIR)
    );
    assert_eq!(
        linux_default_auth_state_dir(
            1000,
            false,
            Some(std::ffi::OsStr::new("/xdg")),
            Some(std::ffi::OsStr::new("/home/op"))
        ),
        PathBuf::from("/xdg/pb-mapper/auth")
    );
    assert_eq!(
        linux_default_auth_state_dir(1000, false, None, Some(std::ffi::OsStr::new("/home/op"))),
        PathBuf::from("/home/op/.local/share/pb-mapper/auth")
    );
    assert_eq!(
        linux_default_auth_state_dir(1000, false, None, None),
        PathBuf::from(DEFAULT_AUTH_STATE_DIR)
    );
}

#[tokio::test]
async fn corrupt_wal_fails_temporary_keys_closed_until_admin_reset() {
    let state_dir = TempPath::new("auth-safe-mode");
    let config = config(&state_dir, 4);
    let (runtime, admin) = start(&config).await;
    let issued = runtime
        .issue(
            &admin,
            Duration::from_secs(60),
            Some("corrupt-me".to_string()),
        )
        .await
        .unwrap();
    stop(runtime).await;
    std::fs::write(state_dir.join("auth.wal"), b"broken-wal").unwrap();

    let (recovered, recovered_admin) = start(&config).await;
    assert!(recovered.status(&recovered_admin).await.unwrap().safe_mode);
    assert_eq!(
        authenticate_for_test(&recovered, issued.metadata.key_id)
            .unwrap_err()
            .code,
        "temporary_key_store_unavailable"
    );
    recovered.reset(&recovered_admin).await.unwrap();
    assert!(!recovered.status(&recovered_admin).await.unwrap().safe_mode);

    stop(recovered).await;
}
