//! Cases that run the `pb-mapper` binary.
//!
//! A binary of its own, because they start processes. On Windows a child
//! inherits every inheritable socket open in its parent when it starts and
//! keeps it until it exits, so a connection another case dropped stays open,
//! then resets, and a listener it dropped keeps its port (Tokio's sockets
//! were inheritable until mio 1.2.1). No case here waits for a close.

// An integration test: a failed `unwrap` is a failed test, which is the report
// this target exists to produce. `allow-unwrap-in-tests` covers `#[cfg(test)]`
// modules but not a `tests/` target, whose whole body is test code.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "../regression/credential.rs"]
mod credential;
#[path = "../regression/fixtures.rs"]
mod fixtures;

use std::time::Duration;

use pb_mapper_testkit::TEST_ADMIN_KEY;
use tokio::time::timeout;

use credential::auth_config;
use fixtures::{InProcessRelay, issue_before_start};

#[tokio::test]
async fn admin_all_preserves_json_output_mode() {
    let config = auth_config();
    issue_before_start(&config, ["json-output"]).await;
    let relay = InProcessRelay::start(config).await;

    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_pb-mapper"));
    command
        .arg("admin")
        .arg("--server")
        .arg(relay.addr.to_string())
        .arg("--output")
        .arg("json")
        .arg("key")
        .arg("list")
        .arg("--all")
        .env("MSG_HEADER_KEY", TEST_ADMIN_KEY)
        .env("RUST_LOG", "off")
        .kill_on_drop(true);
    let output = timeout(Duration::from_secs(3), command.output())
        .await
        .expect("admin JSON request timed out")
        .unwrap();
    assert!(output.status.success());
    let document: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(document["schema_version"], 1);
    assert_eq!(
        document["data"]["KeyList"]["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    relay.stop().await;
}
