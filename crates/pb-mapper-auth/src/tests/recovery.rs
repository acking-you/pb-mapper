//! Rotation of the root key.
use super::*;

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
