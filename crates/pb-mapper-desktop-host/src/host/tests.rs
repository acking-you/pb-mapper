use super::*;
use crate::{
    BackendCaps, QualityPreset, VideoCodec, VideoLimits,
    launch::Launcher,
    protocol::{CAPABILITY_H265, HostMessage, RateModel, RejectReason, ViewerMessage},
    security,
    test_util::{Pixel, until_within},
    wire,
};
use pb_mapper_client::sdk::{ConnectOptions, Connection, PathPolicy};
use std::sync::atomic::AtomicU32;
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream as ClientStream;

fn options() -> HostOptions {
    let mut options = HostOptions::new("desktop:remembered");
    options.allow_direct = false;
    options
}

/// A scripted v2 viewer: its TLS stream, and the tunnel it rides on.
struct Viewer {
    stream: ClientStream<TcpStream>,
    _connection: Connection,
}

/// A v2 viewer's TLS connection to `invitation`, pinned to its fingerprint.
async fn tls(client: &Client, invitation: &Invitation) -> std::io::Result<Viewer> {
    let (socket, connection) = client
        .connect_tcp(
            invitation.service.clone(),
            ConnectOptions {
                path: PathPolicy::RelayOnly,
                ..Default::default()
            },
        )
        .await
        .map_err(error)?;
    let stream = security::client(invitation.fingerprint)?
        .connect(
            quinn::rustls::pki_types::ServerName::try_from(security::NAME).unwrap(),
            socket,
        )
        .await?;
    Ok(Viewer {
        stream,
        _connection: connection,
    })
}

/// Authenticate with `token`; returns the viewer and the host's answer.
async fn authenticate(
    client: &Client,
    invitation: &Invitation,
    token: String,
    codecs: Vec<VideoCodec>,
) -> (Viewer, HostMessage) {
    authenticate_with(client, invitation, token, codecs, vec![]).await
}

/// `authenticate`, listing `capabilities`.
async fn authenticate_with(
    client: &Client,
    invitation: &Invitation,
    token: String,
    codecs: Vec<VideoCodec>,
    capabilities: Vec<String>,
) -> (Viewer, HostMessage) {
    authenticate_as(client, invitation, token, codecs, capabilities, None).await
}

/// `authenticate_with`, as the standby of the session whose ticket is
/// `standby_for`, when there is one.
async fn authenticate_as(
    client: &Client,
    invitation: &Invitation,
    token: String,
    codecs: Vec<VideoCodec>,
    capabilities: Vec<String>,
    standby_for: Option<String>,
) -> (Viewer, HostMessage) {
    let mut viewer = tls(client, invitation).await.unwrap();
    let authenticate = ViewerMessage::Authenticate {
        token,
        codecs,
        limits: VideoLimits::for_viewer(60.0),
        quality: QualityPreset::Balanced,
        capabilities,
        standby_for,
    };
    wire::write_message(&mut viewer.stream, &authenticate, None)
        .await
        .unwrap();
    let answer = wire::read_header(&mut viewer.stream, Duration::from_secs(5))
        .await
        .unwrap()
        .unwrap();
    (viewer, answer)
}

/// The next message of a kind other than probe or stats, past a video
/// unit's payload record; `None` at a clean close.
async fn next(viewer: &mut Viewer) -> Option<HostMessage> {
    loop {
        match wire::read_header(&mut viewer.stream, Duration::from_secs(5))
            .await
            .unwrap()?
        {
            HostMessage::Probe { .. } | HostMessage::Stats { .. } => {}
            message @ HostMessage::Video { .. } => {
                wire::read_payload(&mut viewer.stream).await.unwrap();
                return Some(message);
            }
            message => return Some(message),
        }
    }
}

/// The rate model of the next `Stats`, past a video unit's payload record.
async fn rate_model(viewer: &mut Viewer) -> RateModel {
    loop {
        match wire::read_header(&mut viewer.stream, Duration::from_secs(5))
            .await
            .unwrap()
            .unwrap()
        {
            HostMessage::Stats(stats) => return stats.rate_model,
            HostMessage::Video { .. } => {
                wire::read_payload(&mut viewer.stream).await.unwrap();
            }
            _ => {}
        }
    }
}

fn rejected(answer: &HostMessage) -> Option<RejectReason> {
    match answer {
        HostMessage::Rejected { reason } => Some(*reason),
        _ => None,
    }
}

/// Poll `condition` for up to 5 s.
async fn until(condition: impl FnMut() -> bool) {
    until_within(Duration::from_secs(5), condition).await;
}

mod sessions;
mod standby;
mod video;
