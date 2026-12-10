//! End-to-end tunnel tests over the full `server` + `register` + `connect` path.
//!
//! The case builds its own relay, echo server, and tunnel on reserved loopback
//! ports, so it never collides with a relay already running on the machine.
//! The scaffolding lives in `pb-mapper-testkit`, so any other test file can
//! stand up the same flow.

use pb_mapper_testkit::{Transport, TunnelHarness, run_udp_datagram_echo};

/// Push datagrams through a UDP tunnel and assert every one comes back byte
/// for byte.
///
/// These cases verify the logic. For latency numbers, run a separate binary.
async fn assert_udp_tunnel_echoes(need_codec: bool) {
    let harness = TunnelHarness::start(Transport::Udp, need_codec).await;
    run_udp_datagram_echo(harness.tunnel_addr(), 10, 8, None).await;
}

#[tokio::test]
async fn udp_tunnel_echoes_with_codec() {
    assert_udp_tunnel_echoes(true).await;
}
