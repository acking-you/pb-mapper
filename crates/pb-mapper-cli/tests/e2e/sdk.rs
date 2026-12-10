//! End-to-end coverage of the client SDK: tunnels and administrator RPCs.

use pb_mapper_client::sdk::{
    Client, ClientConfig, ConnectRequest, RegisterOptions, RegisterRequest, Registration,
    Transport, TunnelStatus,
};
use pb_mapper_testkit::{
    Echo, READY_TIMEOUT, Relay, admin_client, publish, run_raw_tcp_echo, tcp_echo, udp_echo,
};

/// An echo backend published as `key` with the SDK's default options, ready.
///
/// The [`Echo`] is the backend: hold it for as long as the tunnel should work.
async fn register_echo(
    client: &Client,
    key: &str,
    transport: Transport,
    codec: bool,
) -> (Registration, Echo) {
    let echo = match transport {
        Transport::Tcp => tcp_echo(None).await,
        Transport::Udp => udp_echo(None).await,
    };
    let registration = publish(
        client,
        key,
        echo.addr(),
        transport,
        codec,
        RegisterOptions::default(),
    )
    .await;
    assert_eq!(registration.status(), TunnelStatus::Connected);
    (registration, echo)
}

#[tokio::test]
async fn sdk_tcp_tunnel_round_trips() {
    #[cfg(feature = "relay-quic")]
    let relay = Relay::start_with_quic("sdk-tcp-tunnel").await;
    #[cfg(not(feature = "relay-quic"))]
    let relay = Relay::start("sdk-tcp-tunnel").await;
    // The pre-QUIC configuration/request literals must still compile, and a
    // QUIC-capable relay must not change an existing client's default carrier.
    let client = Client::new(ClientConfig {
        server: relay.addr().to_string(),
        credential: pb_mapper_testkit::TEST_ADMIN_KEY.into(),
        keep_alive: false,
        namespace: None,
    })
    .unwrap();
    assert_eq!(
        client.relay_transport(),
        pb_mapper_client::sdk::RelayTransport::Tcp
    );

    let echo = tcp_echo(None).await;
    let registration = client
        .register(RegisterRequest {
            key: "echo".into(),
            local_addr: echo.addr().to_string(),
            transport: Transport::Tcp,
            codec: false,
            force_namespace: false,
        })
        .await
        .unwrap();
    registration
        .wait_ready_timeout(READY_TIMEOUT)
        .await
        .unwrap();
    assert_eq!(registration.status(), TunnelStatus::Connected);

    let keys = client.list_keys().await.unwrap();
    assert!(keys.iter().any(|key| key == "echo"));

    let connection = client
        .connect(ConnectRequest {
            key: "echo".into(),
            local_addr: "127.0.0.1:0".into(),
            transport: Transport::Tcp,
        })
        .await
        .unwrap();
    connection.wait_ready_timeout(READY_TIMEOUT).await.unwrap();
    let listen_addr = connection.local_addr().unwrap();

    run_raw_tcp_echo(listen_addr, 8, None).await;

    assert_eq!(
        connection.diagnostics().relay_transport,
        pb_mapper_client::sdk::RelayTransport::Tcp
    );
    let diagnostics = client.relay_diagnostics().await;
    assert_eq!(diagnostics.connections_created, 0);
    assert!(diagnostics.connections.is_empty());

    connection.stop().await.unwrap();
    registration.stop().await.unwrap();
}

#[tokio::test]
async fn sdk_status_and_admin_inventory() {
    let relay = Relay::start("sdk-inventory").await;
    let client = admin_client(relay.addr());
    let (registration, _echo) = register_echo(&client, "echo-inv", Transport::Tcp, false).await;

    let keys = client.list_keys().await.unwrap();
    assert!(keys.iter().any(|key| key == "echo-inv"));

    let conns = client.service_status("echo-inv").await.unwrap();
    assert!(
        conns.iter().any(|conn| conn.healthy),
        "registered service should have a healthy control connection"
    );
    client.remote_id().await.unwrap();

    let admin = client.admin().unwrap();
    let status = admin.auth_status().await.unwrap();
    assert!(status.capacity > 0);
    assert!(!status.server_instance_id.is_empty());

    let services = admin.list_services_all(None).await.unwrap();
    assert!(services.iter().any(|svc| svc.service_name == "echo-inv"));

    let connections = admin.list_connections_all(None).await.unwrap();
    assert!(
        connections
            .iter()
            .any(|conn| conn.service_name == "echo-inv")
    );

    registration.stop().await.unwrap();
}
