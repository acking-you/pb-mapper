//! The relay's own behavior, driven with hand-written frames.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use pb_mapper_client::client::run_client_side_cli_with_callback;
use pb_mapper_client::server::{ServerTunnelOptions, run_server_side_cli_with_pinned_credential};
use pb_mapper_core::checksum::{Credential, parse_credential};
use pb_mapper_protocol::command::{
    AdminRequest, AdminResponse, LocalServer, MessageSerializer, PbConnRequest, PbConnResponse,
    PbConnStatusReq, PbConnStatusResp, PbServerRequest,
};
use pb_mapper_protocol::secure::ClientHeaderSession;
use pb_mapper_protocol::{
    MessageReader, MessageWriter, get_header_msg_reader, get_header_msg_writer,
};
use pb_mapper_server::run_server_with_auth_config;
use pb_mapper_testkit::{
    PROBE, Transport, V2ControlSpec, admin_credential, register_v2_control, reserve_addr, tcp_echo,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use uni_stream::stream::TcpStreamProvider;

use crate::bound_listener::{BoundListener, with_bound_listener};
use crate::credential::{StateDir, auth_config};
use crate::fixtures::{
    InProcessRelay, issue_before_start, read_stream_request, register_control_conn_parts,
    serve_one_stream, subscribe,
};

/// How long a case waits for what the relay does at once: a bound for a
/// loaded machine, not a timing the case asserts.
const READY: Duration = Duration::from_secs(5);

/// How a control connection that never opens a data stream ends.
enum StaleEnd {
    /// It receives a stream request and leaves it unacknowledged.
    IgnoreStream,
    /// As `IgnoreStream`, then waits for the relay to retire it and reports that.
    IgnoreStreamUntilRetired(oneshot::Sender<()>),
    /// It acknowledges its first stream request and opens nothing.
    AckStream,
    /// It acknowledges its first stream request [`LATE_ACK`] late and opens
    /// nothing, then ends as `IgnoreStreamUntilRetired`.
    AckLateThenIgnoreUntilRetired(oneshot::Sender<()>),
}

/// Late for the relay's first 300 ms acknowledgement timeout, and early in the
/// two-second grace that follows it, so the relay readmits the connection and
/// learns to wait 825 ms for its next acknowledgement.
const LATE_ACK: Duration = Duration::from_millis(500);

/// A stale provider: register `key` as a legacy control connection, report it
/// `ready`, and end as `end` says.
async fn stale_control(addr: SocketAddr, key: String, ready: oneshot::Sender<()>, end: StaleEnd) {
    let control = TcpStream::connect(addr).await.unwrap();
    let (mut reader_stream, mut writer_stream) = control.into_split();
    let mut reader = get_header_msg_reader(&mut reader_stream).unwrap();
    {
        let mut writer = get_header_msg_writer(&mut writer_stream).unwrap();
        register_control_conn_parts(&mut reader, &mut writer, &key).await;
    }
    ready.send(()).unwrap();
    let ack = |client_id, server_generation| {
        PbServerRequest::StreamAck {
            client_id,
            server_generation,
        }
        .encode()
        .unwrap()
    };
    match end {
        StaleEnd::IgnoreStream => {
            read_stream_request(&mut reader, "stale control").await;
        }
        StaleEnd::IgnoreStreamUntilRetired(retired) => {
            read_stream_request(&mut reader, "stale control").await;
            until_retired(&mut reader, retired).await;
            return;
        }
        StaleEnd::AckStream => {
            let (client_id, server_generation) =
                read_stream_request(&mut reader, "stale control").await;
            let mut writer = get_header_msg_writer(&mut writer_stream).unwrap();
            writer
                .write_msg(&ack(client_id, server_generation))
                .await
                .unwrap();
        }
        StaleEnd::AckLateThenIgnoreUntilRetired(retired) => {
            let (client_id, server_generation) =
                read_stream_request(&mut reader, "stale control").await;
            tokio::time::sleep(LATE_ACK).await;
            let mut writer = get_header_msg_writer(&mut writer_stream).unwrap();
            writer
                .write_msg(&ack(client_id, server_generation))
                .await
                .unwrap();
            read_stream_request(&mut reader, "stale control").await;
            until_retired(&mut reader, retired).await;
            return;
        }
    }
    std::future::pending::<()>().await;
}

/// Wait for the relay to close the control connection `reader` reads, which
/// a missed acknowledgement earns after a two-second grace, and report it.
async fn until_retired(reader: &mut impl MessageReader, retired: oneshot::Sender<()>) {
    let closed = timeout(Duration::from_secs(5), reader.read_msg())
        .await
        .expect("stale control was not retired by the server");
    if let Ok(bytes) = closed {
        assert!(bytes.is_empty());
    }
    retired.send(()).unwrap();
}

async fn read_status(server_addr: SocketAddr, request: PbConnStatusReq) -> PbConnStatusResp {
    let mut stream = TcpStream::connect(server_addr).await.unwrap();
    let request = PbConnRequest::Status(request).encode().unwrap();
    {
        let mut writer = get_header_msg_writer(&mut stream).unwrap();
        writer.write_msg(&request).await.unwrap();
    }

    let mut reader = get_header_msg_reader(&mut stream).unwrap();
    let response = timeout(READY, reader.read_msg())
        .await
        .expect("status response timed out")
        .unwrap();
    let PbConnResponse::Status(status) = PbConnResponse::decode(response).unwrap() else {
        panic!("unexpected status response");
    };
    status
}

async fn read_status_keys(server_addr: SocketAddr) -> Vec<String> {
    let PbConnStatusResp::Keys(keys) = read_status(server_addr, PbConnStatusReq::Keys).await else {
        panic!("unexpected status keys response");
    };
    keys
}

/// Whether the relay routes to each registration of `key`, by connection id,
/// as its status reports them; none once `key` has none.
async fn read_service_health(server_addr: SocketAddr, key: &str) -> Vec<(u32, bool)> {
    let request = PbConnStatusReq::Service {
        direct_query: None,
        key: key.to_string(),
    };
    let PbConnStatusResp::Service { connections, .. } = read_status(server_addr, request).await
    else {
        panic!("unexpected service status response");
    };
    connections
        .iter()
        .map(|connection| (connection.conn_id, connection.healthy))
        .collect()
}

/// Assert that `response` is the retryable refusal a subscribe gets when no
/// registration can serve it: the client tries again, and counts it neither
/// against the relay nor against the connection it came over.
fn assert_unavailable(response: &[u8]) {
    let response = PbConnResponse::decode(response).unwrap();
    let PbConnResponse::Error(refusal) = response else {
        panic!("expected a refusal, got {response:?}");
    };
    assert_eq!(refusal.code, "service_not_available");
    assert!(refusal.retryable, "the refusal is not retryable");
}

/// Acknowledge a stream request on a control connection's `writer`.
async fn acknowledge(writer: &mut impl MessageWriter, (client_id, server_generation): (u32, u64)) {
    let ack = PbServerRequest::StreamAck {
        client_id,
        server_generation,
    }
    .encode()
    .unwrap();
    writer.write_msg(&ack).await.unwrap();
}

/// Open the data stream a stream request asked `key`'s provider for.
async fn open_stream(
    addr: SocketAddr,
    key: &str,
    (dst_id, server_generation): (u32, u64),
) -> TcpStream {
    let mut data = TcpStream::connect(addr).await.unwrap();
    let request = PbConnRequest::Stream {
        data_protocol: None,
        key: key.to_string(),
        dst_id,
        server_generation,
    }
    .encode()
    .unwrap();
    get_header_msg_writer(&mut data)
        .unwrap()
        .write_msg(&request)
        .await
        .unwrap();
    data
}

async fn send_v2_request(
    server_addr: SocketAddr,
    credential: &Credential,
    request: PbConnRequest,
) -> (TcpStream, ClientHeaderSession, PbConnResponse) {
    let mut stream = TcpStream::connect(server_addr).await.unwrap();
    let session = ClientHeaderSession::new_v2(credential).unwrap();
    session
        .write_initial(&mut stream, &request.encode().unwrap())
        .await
        .unwrap();
    let response = {
        let mut reader = session.response_reader(&mut stream).unwrap();
        let message = timeout(READY, reader.read_msg())
            .await
            .expect("v2 response timed out")
            .unwrap();
        PbConnResponse::decode(message).unwrap()
    };
    (stream, session, response)
}

/// `run_server_with_auth_config`, the published entry point that binds for
/// its caller and that `InProcessRelay` inlines: it loads the process
/// credential, binds, serves, and returns `Ok` once cancelled.
#[tokio::test]
async fn run_server_with_auth_config_serves_until_cancelled() {
    let config = auth_config();
    let _state = StateDir(config.state_dir.clone());
    // It binds the address itself and says where only in its log, so it is
    // handed a reserved port; this binary starts no process that could hold
    // the reservation's socket.
    let addr = reserve_addr(Transport::Tcp).await;
    let shutdown = CancellationToken::new();
    let server = tokio::spawn(run_server_with_auth_config(
        addr,
        shutdown.clone(),
        None,
        false,
        config,
    ));

    // Connect once it listens, some time after it is spawned.
    timeout(Duration::from_secs(5), async {
        while TcpStream::connect(addr).await.is_err() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the relay did not start listening");
    assert!(read_status_keys(addr).await.is_empty());

    shutdown.cancel();
    timeout(Duration::from_secs(5), server)
        .await
        .expect("the relay did not stop once cancelled")
        .unwrap()
        .unwrap();
}

mod credentials;
mod providers;
mod subscribers;
