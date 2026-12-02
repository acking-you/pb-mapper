//! The claim a registration or a connect holds on its key.
use super::*;

/// The claim is what stands in for the lock that registration no longer
/// holds across its slow phase. Without it, two callers — the window and a
/// terminal, say — could both finish the preflight and both insert, and the
/// second would replace the first's handle, stopping a tunnel the first
/// caller was told had started.
#[tokio::test]
async fn a_second_registration_of_the_same_key_is_refused() {
    let (_process_credential_guard, state, _root) = temp_state("claim").await;

    let held = {
        let guard = state.lock().await;
        guard
            .claim_registering("home")
            .expect("first claim should succeed")
    };

    let err = register_service(
        &state,
        ShareSpec {
            service_key: "home".to_string(),
            local_address: "127.0.0.1:8080".to_string(),
            protocol: "TCP".to_string(),
            enable_encryption: false,
            enable_keep_alive: false,
            direct: DirectOptions {
                allow_direct: true,
                port_mapping: PortMapping::Off,
            },
        },
    )
    .await
    .expect_err("a claimed key must be refused");
    assert_eq!(
        err.code(),
        ErrorCode::AlreadyInProgress,
        "expected a claim error, got: {err}"
    );

    // A different key is unaffected: the claim is per key, not a global gate.
    {
        let guard = state.lock().await;
        guard
            .claim_registering("other")
            .expect("an unrelated key should still be claimable");
    }

    drop(held);
}

/// The claim has to survive every way a setup can end, including the ones
/// that return early. It is released by `Drop` precisely so that no error
/// path can forget it — this pins that.
#[tokio::test]
async fn a_failed_registration_releases_its_claim() {
    let (_process_credential_guard, state, _root) = temp_state("release").await;
    struct RestoreProcessKey;
    impl Drop for RestoreProcessKey {
        fn drop(&mut self) {
            let _ = set_process_msg_header_key(None);
        }
    }
    set_process_msg_header_key(Some(TEST_ADMIN_KEY)).expect("test credential");
    let _restore_process_key = RestoreProcessKey;

    // Fails in phase 2, while the claim is held.
    let first = register_service(
        &state,
        ShareSpec {
            service_key: "home".to_string(),
            local_address: "not a socket address".to_string(),
            protocol: "TCP".to_string(),
            enable_encryption: false,
            enable_keep_alive: false,
            direct: DirectOptions {
                allow_direct: true,
                port_mapping: PortMapping::Off,
            },
        },
    )
    .await
    .expect_err("an unparseable local address should fail");
    assert_eq!(
        first.code(),
        ErrorCode::InvalidAddress,
        "expected an address error, got: {first}"
    );

    // If the claim had leaked, this would be refused rather than reaching
    // the same address parsing it failed on before.
    let second = register_service(
        &state,
        ShareSpec {
            service_key: "home".to_string(),
            local_address: "not a socket address".to_string(),
            protocol: "TCP".to_string(),
            enable_encryption: false,
            enable_keep_alive: false,
            direct: DirectOptions {
                allow_direct: true,
                port_mapping: PortMapping::Off,
            },
        },
    )
    .await
    .expect_err("still an unparseable address");
    assert_ne!(
        second.code(),
        ErrorCode::AlreadyInProgress,
        "the claim leaked after a failed registration: {second}"
    );
}

/// Registering and connecting share a key space in the UI but not a claim:
/// exposing `home` and subscribing to `home` are different operations and
/// must not block each other.
#[tokio::test]
async fn registering_and_connecting_claim_separately() {
    let (_process_credential_guard, state, _root) = temp_state("separate").await;

    let guard = state.lock().await;
    let _registering = guard
        .claim_registering("home")
        .expect("register claim should succeed");
    guard
        .claim_connecting("home")
        .expect("connecting the same key must not be blocked by registering it");

    drop(guard);
}
