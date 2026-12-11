use super::*;
use crate::{
    BackendCaps, QualityPreset, VideoCodec, VideoLimits,
    protocol::{HostMessage, RejectReason, ViewerMessage},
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

fn rejected(answer: &HostMessage) -> Option<RejectReason> {
    match answer {
        HostMessage::Rejected { reason } => Some(*reason),
        _ => None,
    }
}

/// A scripted viewer that keeps its session alive on its own: it reads
/// every message, acknowledging each unit and answering each probe, and
/// pings; what it read, and whether its connection closed, for the test.
struct Scripted {
    read: Arc<Mutex<Vec<HostMessage>>>,
    closed: Arc<AtomicBool>,
    send: tokio::sync::mpsc::UnboundedSender<ViewerMessage>,
    _task: tokio::task::JoinHandle<()>,
}

impl Scripted {
    fn start(viewer: Viewer) -> Self {
        let read = Arc::new(Mutex::new(Vec::new()));
        let closed = Arc::new(AtomicBool::new(false));
        let (send, mut outgoing) = tokio::sync::mpsc::unbounded_channel();
        let replies = send.clone();
        let (log, ended) = (read.clone(), closed.clone());
        let Viewer {
            stream,
            _connection: connection,
        } = viewer;
        let (mut reader, mut writer) = tokio::io::split(stream);
        let task = tokio::spawn(async move {
            let _connection = connection;
            let reading = async {
                while let Ok(Some(message)) =
                    wire::read_header::<_, HostMessage>(&mut reader, Duration::from_secs(10)).await
                {
                    match &message {
                        HostMessage::Video { seq, .. } => {
                            if wire::read_payload(&mut reader).await.is_err() {
                                break;
                            }
                            let _ = replies.send(ViewerMessage::Received {
                                seq: *seq,
                                at_us: None,
                            });
                        }
                        HostMessage::Probe { nonce } => {
                            let _ = replies.send(ViewerMessage::ProbeEcho {
                                nonce: *nonce,
                                at_us: None,
                            });
                        }
                        _ => {}
                    }
                    log.lock().push(message);
                }
                ended.store(true, Ordering::Release);
            };
            let writing = async {
                loop {
                    let message = tokio::time::timeout(Duration::from_millis(500), outgoing.recv())
                        .await
                        .unwrap_or(Some(ViewerMessage::Ping {}));
                    let Some(message) = message else { break };
                    if wire::write_message(&mut writer, &message, None)
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            };
            tokio::select! {
                () = reading => {}
                () = writing => {}
            }
        });
        Self {
            read,
            closed,
            send,
            _task: task,
        }
    }
    fn send(&self, message: ViewerMessage) {
        self.send.send(message).unwrap();
    }
    /// Whether each unit it read was a keyframe.
    fn videos(&self) -> Vec<bool> {
        self.read
            .lock()
            .iter()
            .filter_map(|message| match message {
                HostMessage::Video { keyframe, .. } => Some(*keyframe),
                _ => None,
            })
            .collect()
    }
    fn stopped(&self) -> bool {
        self.read
            .lock()
            .iter()
            .any(|message| matches!(message, HostMessage::Stopped { .. }))
    }
    fn last_state(&self) -> Option<crate::protocol::StateRecord> {
        self.read
            .lock()
            .iter()
            .rev()
            .find_map(|message| match message {
                HostMessage::State(state) => Some(state.clone()),
                _ => None,
            })
    }
    fn closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
}

impl Drop for Scripted {
    fn drop(&mut self) {
        self._task.abort();
    }
}

/// Poll `condition` for up to 5 s.
async fn until(condition: impl FnMut() -> bool) {
    until_within(Duration::from_secs(5), condition).await;
}

mod sessions;
mod standby;
