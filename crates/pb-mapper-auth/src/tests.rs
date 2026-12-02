//! Authentication invariants exercised at the state-machine boundary.
//!
//! ```text
//! issue -> renew -> expire/revoke -> persist/restart
//!   |                                |
//!   +-> lease cancellation           +-> encrypted recovery
//! root rotate -> reject old key + reject already-authenticated old context
//! ```
//!
//! Protocol framing has its own tests in `pb-mapper-protocol`'s
//! `src/secure/tests.rs`; this module focuses on lifecycle, persistence, audit,
//! and replay. `schedule.rs` drives the lease schedule with explicit seconds, and
//! the timing wheel's own tests sit beside it in `timing_wheel/tests.rs`.

use pb_mapper_core::test_support::{
    PROCESS_CREDENTIAL_TEST_LOCK, TEST_ADMIN_KEY, TEST_ADMIN_KEY_BYTES, TempPath,
};

use super::*;
#[cfg(not(any(windows, target_os = "macos")))]
use crate::config::{
    linux_default_auth_state_dir, linux_system_auth_dir_usable, unix_effective_uid,
};
use crate::config::{parse_legacy_protocol_policy, platform_default_auth_state_dir};
use crate::persistence::{
    append_wal, auth_snapshot_path, auth_wal_path, prepare_state_dir, read_instance_id_file,
    seal_blob, try_load_persisted_state,
};

mod namespaces;
mod schedule;

const HOUR: Duration = Duration::from_secs(3600);

/// A configuration for `state_dir` with room for `capacity` keys.
fn config(state_dir: &Path, capacity: usize) -> AuthConfig {
    AuthConfig {
        state_dir: state_dir.to_path_buf(),
        max_temporary_keys: capacity,
        max_temporary_key_ttl: HOUR,
        legacy_protocol: LegacyProtocolPolicy::Allow,
    }
}

/// Starts a runtime under [`TEST_ADMIN_KEY_BYTES`] and authenticates its administrator.
async fn start(config: &AuthConfig) -> (AuthRuntime, AuthContext) {
    let runtime = AuthRuntime::start(TEST_ADMIN_KEY_BYTES, config.clone())
        .await
        .unwrap();
    let admin = authenticate_for_test(&runtime, ADMIN_KEY_ID).unwrap();
    (runtime, admin)
}

/// Stops a runtime, waiting for its actor, so the directory is free again.
async fn stop(runtime: AuthRuntime) {
    runtime.shutdown_actor().await;
    drop(runtime);
}

/// Stops a runtime and brings the same configuration back up.
async fn restart(runtime: AuthRuntime) -> (AuthRuntime, AuthContext) {
    let config = runtime.config().clone();
    stop(runtime).await;
    start(&config).await
}

fn authenticate_for_test(runtime: &AuthRuntime, key_id: KeyId) -> Result<AuthContext, AuthFailure> {
    let key = runtime.derive_key(key_id)?;
    runtime.authenticate_presented(key_id, &key)
}

/// An empty snapshot of `slots` first-generation rows for `instance_id`.
fn snapshot_for_test(
    instance_id: [u8; INSTANCE_ID_LEN],
    slots: usize,
    root_epoch: u64,
) -> PersistedSnapshot {
    PersistedSnapshot {
        schema_version: SNAPSHOT_SCHEMA_VERSION,
        instance_id,
        generations: vec![Generation::FIRST; slots],
        entries: Vec::new(),
        legacy_protocol: LegacyProtocolPolicy::Allow,
        admin_replays: Vec::new(),
        audit_records: VecDeque::new(),
        root_epoch,
        namespace_high_water: 0,
    }
}

mod capacity;
mod keys;
mod recovery;
mod retention;
mod state_files;
