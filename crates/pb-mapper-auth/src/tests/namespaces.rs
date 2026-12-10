//! Allocated namespaces.

use super::*;

/// The configuration these tests run with.
fn config_for(state_dir: &Path) -> AuthConfig {
    config(state_dir, 8)
}

/// Allocation outlives everything that replaces the encrypted state, including a
/// reset out of a damaged snapshot that could not say what had been handed out.
#[tokio::test]
async fn an_allocated_namespace_is_never_handed_out_again() {
    let _process_credential_guard = PROCESS_CREDENTIAL_TEST_LOCK.lock().await;
    let state_dir = TempPath::new("namespace-never-reused");
    let (runtime, admin) = start(&config_for(&state_dir)).await;
    let mut allocated = vec![runtime.allocate_namespace(&admin).await.unwrap()];

    let (runtime, admin) = restart(runtime).await;
    allocated.push(runtime.allocate_namespace(&admin).await.unwrap());

    runtime.gc(&admin).await.unwrap();
    allocated.push(runtime.allocate_namespace(&admin).await.unwrap());

    runtime.reset(&admin).await.unwrap();
    allocated.push(runtime.allocate_namespace(&admin).await.unwrap());

    let rotated_key = *b"abcdefghijklmnopqrstuvwxyz012345";
    runtime.rotate_root(&admin, rotated_key).await.unwrap();
    let rotated_admin = runtime
        .authenticate_presented(ADMIN_KEY_ID, &rotated_key)
        .unwrap();
    allocated.push(runtime.allocate_namespace(&rotated_admin).await.unwrap());
    stop(runtime).await;

    std::fs::write(state_dir.join("auth.snapshot"), b"damaged").unwrap();
    let runtime = AuthRuntime::start(rotated_key, config_for(&state_dir))
        .await
        .unwrap();
    let admin = runtime
        .authenticate_presented(ADMIN_KEY_ID, &rotated_key)
        .unwrap();
    assert!(runtime.status(&admin).await.unwrap().safe_mode);
    assert_eq!(
        runtime.allocate_namespace(&admin).await.unwrap_err().code,
        "temporary_key_store_unavailable"
    );
    runtime.reset(&admin).await.unwrap();
    allocated.push(runtime.allocate_namespace(&admin).await.unwrap());

    assert_eq!(allocated, [1, 2, 3, 4, 5, 6]);
    // Generation 0 is what keeps these apart from every key's own namespace.
    let issued = runtime.issue(&admin, HOUR, None).await.unwrap();
    assert_ne!(issued.metadata.key_id.generation(), Generation::FIRST);
    for namespace in allocated {
        assert_eq!(
            KeyId::from_u64(namespace).generation(),
            Generation::FIRST,
            "namespace {namespace} must sit in the generation no key uses"
        );
    }
    set_process_msg_header_key(None).unwrap();
}
