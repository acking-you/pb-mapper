#![cfg(feature = "relay-quic")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;

use pb_mapper_client::sdk::{
    Client, ConnectOptions, Connection, PathPolicy, RegisterOptions, Registration, RelayTransport,
    Transport,
};
use pb_mapper_core::checksum::Credential;
use pb_mapper_protocol::command::{MessageSerializer, PbConnRequest, PbConnResponse, QuicEndpoint};
use pb_mapper_protocol::secure::ClientHeaderSession;
use pb_mapper_protocol::{MessageReader, quic};
use pb_mapper_testkit::{
    READY_TIMEOUT, Relay, admin_client, admin_credential, publish, subscribe, tcp_echo,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

fn client(relay: &Relay, transport: RelayTransport) -> Client {
    admin_client(relay.addr())
        .with_relay_transport(transport)
        .unwrap()
}

/// [`tunnel_as`] under the key `echo`.
async fn tunnel(
    publisher: &Client,
    consumer: &Client,
    backend: SocketAddr,
    transport: Transport,
    codec: bool,
) -> (Registration, Connection, SocketAddr) {
    tunnel_as("echo", publisher, consumer, backend, transport, codec).await
}

/// A relay-only tunnel, ready: what crosses the carrier is the case's subject,
/// so neither end may take a direct path around it.
async fn tunnel_as(
    key: &str,
    publisher: &Client,
    consumer: &Client,
    backend: SocketAddr,
    transport: Transport,
    codec: bool,
) -> (Registration, Connection, SocketAddr) {
    let registration = publish(
        publisher,
        key,
        backend,
        transport,
        codec,
        RegisterOptions {
            allow_direct: false,
            ..Default::default()
        },
    )
    .await;
    let (connection, local_addr) = subscribe(
        consumer,
        key,
        transport,
        ConnectOptions {
            path: PathPolicy::RelayOnly,
            ..Default::default()
        },
    )
    .await;
    (registration, connection, local_addr)
}

/// The QUIC listener the relay at `relay` reports to `credential` over TCP.
async fn discover_quic(relay: SocketAddr, credential: &Credential) -> QuicEndpoint {
    let mut tcp = TcpStream::connect(relay).await.unwrap();
    let reply = ClientHeaderSession::new_v2(credential)
        .unwrap()
        .exchange(
            &mut tcp,
            &PbConnRequest::QuicEndpoint.encode().unwrap(),
            READY_TIMEOUT,
        )
        .await
        .unwrap();
    let PbConnResponse::QuicEndpoint(Some(capability)) = PbConnResponse::decode(&reply).unwrap()
    else {
        panic!("missing QUIC capability");
    };
    capability
}

async fn exchange(addr: SocketAddr, byte: u8) {
    let mut socket = TcpStream::connect(addr).await.unwrap();
    let payload = vec![byte; 256 << 10];
    let mut returned = Vec::new();
    let (mut read, mut write) = socket.split();
    tokio::time::timeout(READY_TIMEOUT, async {
        tokio::try_join!(
            async {
                write.write_all(&payload).await?;
                write.shutdown().await
            },
            read.read_to_end(&mut returned)
        )
        .unwrap();
    })
    .await
    .unwrap();
    assert_eq!(
        returned.len(),
        payload.len(),
        "FIN must preserve the complete response tail"
    );
    assert!(returned == payload);
}

#[tokio::test]
async fn multiplexed_quic_streams_preserve_fin_and_report_real_statistics() {
    let relay = Relay::start_with_quic("quic-multiplex").await;
    let client = client(&relay, RelayTransport::Quic);
    let backend = tcp_echo(None).await;
    let (registration, connection, addr) =
        tunnel(&client, &client, backend.addr(), Transport::Tcp, false).await;
    let mut tasks = tokio::task::JoinSet::new();
    for byte in 0..8 {
        tasks.spawn(exchange(addr, byte));
    }
    while let Some(result) = tasks.join_next().await {
        result.unwrap();
    }
    // Another client of the relay shares the process's carrier.
    let sibling = self::client(&relay, RelayTransport::Quic);
    sibling.list_keys().await.unwrap();
    let before = client.relay_diagnostics().await;
    assert_eq!(before.transport, RelayTransport::Quic);
    assert_eq!(before.connections_created, 1);
    assert_eq!(before.connections.len(), 1);
    assert!(before.streams_opened >= 16);
    assert!(before.streams_reused >= 15);
    assert!(before.connections[0].sent_bytes > 0 && before.connections[0].received_bytes > 0);
    assert_eq!(
        connection.diagnostics().relay_transport,
        RelayTransport::Quic
    );
    // Stop an individual downstream without closing its sibling or pooled carrier.
    let abandoned = TcpStream::connect(addr).await.unwrap();
    drop(abandoned);
    exchange(addr, 255).await;
    assert_eq!(client.relay_diagnostics().await.connections_created, 1);
    connection.stop().await.unwrap();
    registration.stop().await.unwrap();
}

#[tokio::test]
async fn running_tunnels_recover_after_quic_relay_restart() {
    let mut relay = Relay::start_with_quic("quic-restart").await;
    let client = client(&relay, RelayTransport::Quic);
    let backend = tcp_echo(None).await;
    let (registration, connection, addr) =
        tunnel(&client, &client, backend.addr(), Transport::Tcp, false).await;
    exchange(addr, 1).await;
    relay.stop_server().await;
    relay.restart_server(None).await;
    relay
        .wait_for_registration("echo", admin_credential(), None)
        .await;
    exchange(addr, 2).await;
    assert!(client.relay_diagnostics().await.connections_created >= 2);
    connection.stop().await.unwrap();
    registration.stop().await.unwrap();
}

#[tokio::test]
async fn quic_requires_the_discovered_certificate_and_exporter_bound_authentication() {
    let relay = Relay::start_with_quic("quic-security").await;
    let capability = discover_quic(relay.addr(), &admin_credential()).await;
    let endpoint = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
    let peer = SocketAddr::new(relay.addr().ip(), capability.port);
    let (_, unrelated_certificate) = quic::server_config().unwrap();
    endpoint.set_default_client_config(quic::client_config(&unrelated_certificate).unwrap());
    assert!(
        tokio::time::timeout(
            READY_TIMEOUT,
            endpoint.connect(peer, quic::SERVER_NAME).unwrap()
        )
        .await
        .unwrap()
        .is_err()
    );
    endpoint.set_default_client_config(quic::client_config(&capability.certificate).unwrap());
    let conn = endpoint
        .connect(peer, quic::SERVER_NAME)
        .unwrap()
        .await
        .unwrap();
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    let session = ClientHeaderSession::new_v2(&admin_credential()).unwrap();
    // Valid credential and certificate, wrong TLS channel: no routing is allowed.
    session.write_initial(&mut send, &[0; 32]).await.unwrap();
    assert!(
        tokio::time::timeout(
            READY_TIMEOUT,
            session.response_reader(&mut recv).unwrap().read_msg()
        )
        .await
        .unwrap()
        .is_err()
    );
    tokio::time::timeout(READY_TIMEOUT, conn.closed())
        .await
        .unwrap();
    endpoint.close(0u32.into(), b"done");
}
