//! The relay's own behavior, driven with hand-written frames.

use std::net::SocketAddr;
use std::time::Duration;

use pb_mapper_core::checksum::{Credential, parse_credential};
use pb_mapper_protocol::MessageReader;
use pb_mapper_protocol::command::{
    AdminRequest, AdminResponse, MessageSerializer, PbConnRequest, PbConnResponse, PbConnStatusReq,
    PbConnStatusResp,
};
use pb_mapper_protocol::secure::ClientHeaderSession;
use pb_mapper_testkit::admin_credential;
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::time::timeout;

use crate::credential::auth_config;
use crate::fixtures::{InProcessRelay, issue_before_start};

/// How long a case waits for what the relay does at once: a bound for a
/// loaded machine, not a timing the case asserts.
const READY: Duration = Duration::from_secs(5);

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

mod credentials;
