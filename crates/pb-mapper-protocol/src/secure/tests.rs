//! End-to-end protocol-v2 framing and admission invariants.
//!
//! ```text
//! client session -> duplex transport -> ServerSecurity -> authenticated context
//! captured frame -- concurrent replay -----------------> exactly one admission
//! oversized first header ------------------------------> reject before body read
//! ```
//!
//! These tests intentionally exercise both administrator and derived temporary
//! credentials, while lifecycle persistence remains covered by `pb-mapper-auth`'s own tests.

use pb_mapper_auth::{AuthConfig, LegacyProtocolPolicy};
use pb_mapper_core::checksum::{
    encode_temporary_credential, parse_credential, set_process_msg_header_key,
};
use pb_mapper_core::test_support::{PROCESS_CREDENTIAL_TEST_LOCK, TEST_ADMIN_KEY_BYTES, TempPath};
use ring::aead::AES_256_GCM;

use super::replay::{
    FirstFlightAdmit, REPLAY_COMPACT_INTERVAL_SECONDS, REPLAY_RECORD_LEN, RotatingBloom,
    truncate_replay_log,
};
use super::*;
use crate::frame_read::cancel_partial_read;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A relay configuration whose state lives as long as the returned guard.
fn temp_config() -> (AuthConfig, TempPath) {
    let state = TempPath::new("v2");
    let config = AuthConfig {
        state_dir: state.to_path_buf(),
        max_temporary_keys: 8,
        max_temporary_key_ttl: std::time::Duration::from_secs(3600),
        legacy_protocol: LegacyProtocolPolicy::Allow,
    };
    (config, state)
}

async fn encode_initial(session: &ClientHeaderSession, payload: &[u8]) -> Vec<u8> {
    let (mut writer, mut reader) = tokio::io::duplex(128 * 1024);
    let write = async {
        session.write_initial(&mut writer, payload).await.unwrap();
        drop(writer);
    };
    let read = async {
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).await.unwrap();
        bytes
    };
    let (_, bytes) = tokio::join!(write, read);
    bytes
}

/// A replay log record as a relay appends it, admitted at `at`.
fn replay_record(fingerprint: [u8; 32], at: u64) -> Vec<u8> {
    [&fingerprint[..], &at.to_be_bytes()].concat()
}

/// A fingerprint of its own for each `round` and `index`, spread over the
/// filter as real ones are.
fn fingerprint(round: u8, index: u8) -> [u8; 32] {
    let mut salt = [0; CONNECTION_SALT_LEN];
    salt[0] = round;
    salt[1] = index;
    replay_fingerprint(KeyId::from_u64(1), &salt)
}

mod admission;
mod first_flight;
mod frames;
mod races;
mod replay_log;
