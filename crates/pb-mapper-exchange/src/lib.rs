//! Temporary, explicit sharing. Authorization and service selection belong to
//! the embedding host and connector. Neither end accepts a peer's local path.
mod peer;
mod room;
mod ssh;
mod transfer;

pub use pb_mapper_exchange_proto::*;
pub use peer::{Connector, Peer, Pipe, Stream};
pub use room::{Admission, Room, Slot};
pub use ssh::{SshProfile, Tunnel, listening as ssh_listening};
pub use transfer::Download;

use bytes::Bytes;
use pb_mapper_desktop_transport::wire;
use std::{fmt, io, sync::Arc, time::Duration};
use tokio::io::{AsyncRead, AsyncWrite};

#[derive(Debug)]
pub enum Error {
    Refused(Refusal),
    Io(io::Error),
    /// The requested loopback port could not be bound. A previous mapping
    /// remains usable if changing the port failed.
    LocalPort {
        port: u16,
        source: io::Error,
    },
    Protocol,
    /// The write may have reached the host. Never reconnect and repeat it.
    Uncertain,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "exchange I/O failed ({})", e.kind()),
            Self::LocalPort { port, source } => write!(
                f,
                "cannot bind local SSH port {port} ({}). Choose another local port",
                source.kind()
            ),
            Self::Protocol => f.write_str("invalid exchange response or file checksum"),
            Self::Uncertain => {
                f.write_str("exchange interrupted. Check shared items before sending again")
            }
            Self::Refused(reason) => f.write_str(match reason {
                Refusal::Invalid => "invalid exchange operation, file name, size or offset",
                Refusal::Disabled => "enable sharing on a compatible host with control allowed",
                Refusal::IdentityChanged => "exchange host identity differs from the pinned host",
                Refusal::NoControl => "sharing requires an active control grant on this device",
                Refusal::Full => "the host's temporary file quota is full",
                Refusal::Missing => "that shared file is not available",
                Refusal::Conflict => "the exchange or upload changed or expired",
                Refusal::Storage => "temporary storage unavailable",
                Refusal::SshUnavailable => "no SSH server available on the host's loopback port 22",
                Refusal::Busy => "exchange is busy",
            }),
        }
    }
}
impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::LocalPort { source, .. } | Self::Io(source) => Some(source),
            _ => None,
        }
    }
}
impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}
impl From<wire::WireError> for Error {
    fn from(e: wire::WireError) -> Self {
        Self::Io(e.into())
    }
}
impl From<Refusal> for Error {
    fn from(e: Refusal) -> Self {
        Self::Refused(e)
    }
}
pub type Result<T> = std::result::Result<T, Error>;

/// One scratch buffer per admitted stream. Header reads and writes are
/// strictly alternating. File data stays outside this buffer.
struct Channel<S> {
    stream: S,
    header: Vec<u8>,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Channel<S> {
    fn new(stream: S) -> Self {
        Self {
            stream,
            header: Vec::new(),
        }
    }

    async fn read<H: serde::de::DeserializeOwned>(
        &mut self,
        wait: Duration,
    ) -> Result<Option<Record<H>>> {
        Ok(wire::read_header_with(&mut self.stream, &mut self.header, wait).await?)
    }

    async fn write<H: serde::Serialize>(
        &mut self,
        header: H,
        data: &[u8],
        session: Option<&str>,
    ) -> Result<()> {
        let bytes = u32::try_from(data.len()).map_err(|_| Error::Protocol)?;
        wire::write_message_with(
            &mut self.stream,
            &mut self.header,
            &Record {
                header,
                bytes,
                session,
            },
            (!data.is_empty()).then_some(data),
        )
        .await?;
        Ok(())
    }

    async fn refuse(&mut self, reason: Refusal) -> Result<()> {
        self.write(Response::Refused { reason }, &[], None).await
    }

    async fn payload(&mut self, bytes: u32) -> Result<Bytes> {
        if bytes == 0 {
            Ok(Bytes::new())
        } else {
            Ok(wire::read_payload_of(&mut self.stream, bytes as usize).await?)
        }
    }
}

fn parse_snapshot(data: &[u8]) -> Result<Snapshot> {
    let snapshot: Snapshot = serde_json::from_slice(data).map_err(|_| Error::Protocol)?;
    if !snapshot.valid() {
        return Err(Error::Protocol);
    }
    Ok(snapshot)
}

pub enum Endpoint<C: Connector> {
    Host(Arc<Room>),
    Remote(Arc<Peer<C>>),
    Scoped(Arc<Peer<C>>, Arc<str>),
}

impl<C: Connector> Clone for Endpoint<C> {
    fn clone(&self) -> Self {
        match self {
            Self::Host(room) => Self::Host(room.clone()),
            Self::Remote(peer) => Self::Remote(peer.clone()),
            Self::Scoped(peer, id) => Self::Scoped(peer.clone(), id.clone()),
        }
    }
}

impl<C: Connector> Endpoint<C> {
    /// Pin subsequent work (notably automatic clipboard updates) to
    /// the same exchange, even if the network connection is replaced.
    pub fn in_session(self, id: &str) -> Result<Self> {
        if !valid_id(id) {
            return Err(Refusal::Invalid.into());
        }
        match self {
            Self::Host(ref room) if room.id() == id => Ok(self),
            Self::Remote(peer) => Ok(Self::Scoped(peer, id.into())),
            Self::Scoped(_, ref current) if current.as_ref() == id => Ok(self),
            _ => Err(Refusal::Conflict.into()),
        }
    }

    async fn call(&self, request: Request<&str>, data: &[u8]) -> Result<(Response, Bytes)> {
        if !request.valid(data.len()) || matches!(request, Request::Ssh) {
            return Err(Refusal::Invalid.into());
        }
        match self {
            Self::Host(room) => room.handle(Sender::Host, request, data).await,
            Self::Remote(peer) => peer.call(&request, data, None).await,
            Self::Scoped(peer, id) => peer.call(&request, data, Some(id)).await,
        }
    }

    pub async fn snapshot(&self, since: Option<u64>) -> Result<Option<Snapshot>> {
        if let Self::Host(room) = self {
            return room.snapshot(since);
        }
        let (reply, data) = self.call(Request::List { since }, &[]).await?;
        match reply {
            Response::Unchanged if since.is_some() => Ok(None),
            Response::Snapshot => Ok(Some(parse_snapshot(&data)?)),
            _ => Err(Error::Protocol),
        }
    }

    /// Whether the owner takes clipboard text from this end, as the last
    /// [snapshot](Self::snapshot) since a revision found it. False until
    /// then, and always with a host from before owners could say.
    pub fn takes_clipboard(&self) -> bool {
        match self {
            Self::Host(_) => true,
            Self::Remote(peer) | Self::Scoped(peer, _) => {
                peer.clipboard.load(std::sync::atomic::Ordering::Relaxed)
            }
        }
    }

    pub async fn publish(&self, clipboard: bool, text: &str) -> Result<u64> {
        let request = if clipboard {
            Request::Clipboard
        } else {
            Request::Message
        };
        match self.call(request, text.as_bytes()).await?.0 {
            Response::Sent { seq } => Ok(seq),
            _ => Err(Error::Protocol),
        }
    }

    /// Reuse this peer's loopback SSH port until sharing ends.
    pub async fn open_ssh(&self) -> Result<Tunnel> {
        Ok(self.map_ssh(None).await?.0)
    }
}
