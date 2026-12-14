//! Allocation costs for the local and remote exchange, including the
//! loopback relay, TLS and temporary storage. No video room or OS capture.
//! Run with `cargo run --release -p pb-mapper-desktop --example exchange_bench`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "video_bench/counting.rs"]
mod counting;

use pb_mapper_client::sdk::{Client, ConnectOptions, PathPolicy};
use pb_mapper_core::test_support::TempPath;
use pb_mapper_desktop::{Host, HostOptions, NativeBackend, Result, Viewer, exchange::Endpoint};
use pb_mapper_testkit::{Relay, admin_credential};
use std::time::Instant;

async fn measure(case: &str, count: usize, mut run: impl AsyncFnMut()) {
    run().await;
    let start = Instant::now();
    let (a, b) = counting::now();
    for _ in 0..count {
        run().await;
    }
    let (allocs, bytes) = counting::now();
    println!(
        "case={case} runs={count} allocs_per_run={:.1} bytes_per_run={:.1} us_per_run={:.1}",
        (allocs - a) as f64 / count as f64,
        (bytes - b) as f64 / count as f64,
        start.elapsed().as_secs_f64() * 1e6 / count as f64,
    );
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let relay = Relay::start("exchange-bench").await;
    let client = Client::from_credential(relay.addr().to_string(), admin_credential(), true, None);
    let mut options = HostOptions::new("desktop:exchange-bench");
    options.allow_control = true;
    options.allow_direct = false;
    let host = Host::builder(options)
        .backend(|| -> Result<NativeBackend> { unreachable!("exchange must not start video") })
        .start(&client)
        .await
        .unwrap();
    let dir = TempPath::new("exchange-bench");
    std::fs::create_dir(&dir).unwrap();
    let room = host.enable_exchange(&dir, false).unwrap();
    let viewer = Endpoint::Remote(Viewer::exchange_peer(
        client,
        host.invitation().clone(),
        ConnectOptions {
            path: PathPolicy::RelayOnly,
            ..Default::default()
        },
    ))
    .in_session(room.id())
    .unwrap();
    let local = Endpoint::Host(room);
    for _ in 0..32 {
        local.publish(false, &"a".repeat(512)).await.unwrap();
    }
    measure("host_list", 1000, async || {
        let snapshot = local.snapshot(None).await.unwrap().unwrap();
        assert_eq!(snapshot.messages.len(), 32);
    })
    .await;
    let revision = viewer.snapshot(None).await.unwrap().unwrap().revision;
    measure("remote_unchanged", 256, async || {
        assert!(viewer.snapshot(Some(revision)).await.unwrap().is_none());
    })
    .await;
    let data = vec![42; 8 * 1024 * 1024];
    for (case, endpoint) in [("host_file", &local), ("remote_file", &viewer)] {
        measure(case, 8, async || {
            let file = endpoint
                .send_reader(data.as_slice(), "data.bin", data.len() as u64, |_, _| {})
                .await
                .unwrap();
            let mut download = endpoint.download(&file.id).await.unwrap();
            let mut length = 0;
            while let Some(bytes) = download.next_chunk().await.unwrap() {
                length += bytes.len();
            }
            assert_eq!(length, data.len());
        })
        .await;
    }
    drop(viewer);
    host.stop().await.unwrap();
}
