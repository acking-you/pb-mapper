//! End-to-end protocol-v2 framing and admission invariants.
//!
//! ```text
//! client session -> duplex transport -> ServerSecurity -> authenticated context
//! captured frame -- concurrent replay -----------------> exactly one admission
//! oversized first header ------------------------------> reject before body read
//! ```
//!
//! Lifecycle persistence is covered by `pb-mapper-auth`'s own tests.

use pb_mapper_auth::{AuthConfig, LegacyProtocolPolicy};
use pb_mapper_core::test_support::{TEST_ADMIN_KEY_BYTES, TempPath};

use super::*;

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

mod first_flight;
mod frames;
