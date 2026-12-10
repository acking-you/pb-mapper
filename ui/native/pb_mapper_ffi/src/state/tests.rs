use std::sync::Arc;

use pb_mapper_client::sdk::{DirectStage, LanTransport, PortMapping, RelayTransport, TunnelStatus};
use pb_mapper_core::checksum::set_process_msg_header_key;
use pb_mapper_core::test_support::{PROCESS_CREDENTIAL_TEST_LOCK, TEST_ADMIN_KEY};
use tokio::sync::Mutex;

use super::views::PathOutcome;
use super::{
    AppConfig, ConnectSpec, DirectOptions, PathInfo, PbMapperState, ShareSpec, connect_service,
    register_service,
};
use crate::test_support::TempRoot;

type ProcessCredentialGuard = tokio::sync::MutexGuard<'static, ()>;

/// A state rooted in a temporary directory, so a test never reads or writes
/// the real user config.
///
/// Building a state applies its stored `MSG_HEADER_KEY` to the process, and
/// a fresh temporary directory has no stored key — so this *clears* the
/// process credential. That is process-global, so the returned guard is what
/// keeps one test's state from wiping the credential another test just set.
/// Hold it for the whole test, not just the construction.
async fn temp_state(name: &str) -> (ProcessCredentialGuard, Arc<Mutex<PbMapperState>>, TempRoot) {
    let guard = PROCESS_CREDENTIAL_TEST_LOCK.lock().await;
    let root = TempRoot::new(name);
    let state = PbMapperState::new(Some(root.path().to_string_lossy().into_owned()));
    (guard, Arc::new(Mutex::new(state)), root)
}

/// Waits until the connection under each of `keys` is connected, which the
/// list shows as `running`.
async fn until_connected(state: &Mutex<PbMapperState>, keys: &[&str]) {
    let statuses: Vec<_> = {
        let state = state.lock().await;
        keys.iter()
            .map(|key| state.running_tunnel(false, key).unwrap().subscribe())
            .collect()
    };
    tokio::time::timeout(pb_mapper_testkit::READY_TIMEOUT, async {
        for mut status in statuses {
            status
                .wait_for(|status| matches!(status, TunnelStatus::Connected))
                .await
                .expect("the connection is still running");
        }
    })
    .await
    .expect("the connections come up");
}

mod persistence;
mod relays;
