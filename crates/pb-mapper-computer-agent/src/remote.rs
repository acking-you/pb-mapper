//! A client of one computer host: the pinned TLS connection through the
//! relay (peer to peer where possible), the bearer token, and calls. GUI
//! calls go on one connection, one at a time as the host runs them; work
//! (commands, files) on up to `WORK_CONNECTIONS`, so a long build holds up
//! neither a screenshot nor the next command. A connection that broke is
//! reopened; only a request that changes nothing is sent again after it
//! may have arrived.

use bytes::Bytes;
use pb_mapper_client::sdk::{Client, ConnectOptions, Connection};
use pb_mapper_computer_proto::{
    ALPN, ComputerInvitation, DenyReason, Failure, FailureKind, ForwardRequest, Header, Outcome,
    PROTOCOL_VERSION, Request,
};
use pb_mapper_desktop_transport::{security, wire};
use quinn::rustls::pki_types::ServerName;
use serde::de::DeserializeOwned;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio::sync::{Mutex, Semaphore};
use tokio_rustls::client::TlsStream;

const HANDSHAKE: Duration = Duration::from_secs(20);
/// An action is not sent on a connection idle this long: it is reopened
/// first, as a silently dead path would leave the action's fate unknown.
const STALE: Duration = Duration::from_secs(90);
/// Work connections open at once: a long command holds one, and the next
/// work call takes another instead of waiting it out.
const WORK_CONNECTIONS: usize = 4;

pub type Stream = TlsStream<TcpStream>;

#[derive(Debug)]
pub enum CallError {
    /// The host is not reachable, or the connection broke. `sent`: after the
    /// request was written, so the host may have carried it out.
    Transport { error: io::Error, sent: bool },
    /// The host's certificate is not the invitation's.
    IdentityChanged,
    /// The host refused this controller.
    Denied(DenyReason),
    /// The host answered with a failure.
    Remote(Failure),
    /// The host broke the protocol before any request reached it.
    Protocol(&'static str),
    /// The host took a request and answered what this agent cannot read:
    /// it may have carried the request out.
    Unreadable,
}

impl CallError {
    fn unreachable(error: io::Error) -> Self {
        Self::Transport { error, sent: false }
    }

    /// What an agent is told.
    pub fn into_failure(self) -> Failure {
        match self {
            Self::Transport { error, sent: false } => Failure::new(
                FailureKind::Unreachable,
                format!("the computer service does not answer: {error}"),
            ),
            Self::Transport { error, sent: true } => Failure::new(
                FailureKind::Unreachable,
                format!(
                    "the connection broke after the request was sent, so whether it was carried out is unknown: look before repeating it ({error})"
                ),
            ),
            Self::IdentityChanged => Failure::new(
                FailureKind::PermissionDenied,
                "the computer's identity is not the invitation's: ask its owner for a new invitation",
            ),
            Self::Denied(DenyReason::Token) => Failure::new(
                FailureKind::PermissionDenied,
                "the computer refused the invitation: it was revoked or replaced",
            ),
            Self::Denied(DenyReason::Version) => Failure::unsupported(
                "the computer runs another protocol version: update pb-mapper on both machines",
            ),
            Self::Denied(DenyReason::Busy) => Failure::new(
                FailureKind::Busy,
                "the computer serves too many controllers",
            ),
            Self::Denied(DenyReason::Other) => {
                Failure::new(FailureKind::PermissionDenied, "the computer refused")
            }
            Self::Remote(failure) => failure,
            Self::Protocol(what) => {
                Failure::failed(format!("the computer broke the protocol: {what}"))
            }
            Self::Unreadable => Failure::failed(
                "the computer's answer cannot be read, so whether the request was carried out is unknown: look before repeating it",
            ),
        }
    }
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Transport { .. } => f.write_str("the computer service does not answer"),
            Self::IdentityChanged => f.write_str("the computer's identity changed"),
            Self::Denied(reason) => write!(f, "the computer refused: {reason:?}"),
            Self::Remote(failure) => failure.fmt(f),
            Self::Protocol(what) => write!(f, "protocol error: {what}"),
            Self::Unreadable => f.write_str("the computer's answer cannot be read"),
        }
    }
}

impl std::error::Error for CallError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Transport { error, .. } => Some(error),
            Self::Remote(failure) => Some(failure),
            _ => None,
        }
    }
}

/// A connection to the host counted open while it lives.
struct Open(Arc<AtomicUsize>);

impl Open {
    fn new(count: &Arc<AtomicUsize>) -> Self {
        count.fetch_add(1, Ordering::Relaxed);
        Self(Arc::clone(count))
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

struct Conn {
    stream: Stream,
    _tunnel: Connection,
    _open: Open,
    next: u64,
    used: Instant,
}

/// A connection given over to a forwarded port: keep both for as long as
/// the bytes flow.
pub struct Forwarded {
    pub stream: Stream,
    pub tunnel: Connection,
}

pub struct Remote {
    client: Client,
    invitation: ComputerInvitation,
    options: ConnectOptions,
    gui: Mutex<Option<Conn>>,
    /// Idle work connections; `working` has a permit for each one open.
    work: std::sync::Mutex<Vec<Conn>>,
    working: Semaphore,
    /// The connections open to the host, idle or in a call.
    open: Arc<AtomicUsize>,
    /// Let go of for good ([`Remote::close`]): no call is sent any more.
    closed: AtomicBool,
}

/// What a call answers once its computer was let go of.
pub(crate) fn let_go() -> Failure {
    Failure::new(
        FailureKind::Unreachable,
        "this computer was let go of while the call ran: call again",
    )
}

struct Broken {
    /// The call may have reached the host.
    sent: bool,
    error: io::Error,
}

fn broken(sent: bool) -> impl Fn(wire::WireError) -> Broken {
    move |error| Broken {
        sent,
        error: error.into(),
    }
}

impl Remote {
    pub fn new(client: Client, invitation: ComputerInvitation, options: ConnectOptions) -> Self {
        Self {
            client,
            invitation,
            options,
            gui: Mutex::new(None),
            work: std::sync::Mutex::new(Vec::new()),
            working: Semaphore::new(WORK_CONNECTIONS),
            open: Arc::default(),
            closed: AtomicBool::new(false),
        }
    }

    /// Lets go of the computer for good: idle connections close, and a
    /// call that waited for its turn, or would connect again, is refused
    /// when that turn comes instead of reaching a computer no longer its
    /// caller's to use.
    pub(crate) fn close(&self) {
        self.closed.store(true, Ordering::Relaxed);
        self.release_idle(Duration::ZERO);
    }

    /// Whether a connection to the computer service is open: one a call
    /// opened, kept until it breaks or the driver goes. Making a driver
    /// opens none.
    pub fn connected(&self) -> bool {
        self.open.load(Ordering::Relaxed) > 0
    }

    /// Closes the connections no call used for `idle`; one in a call
    /// stays. The next call opens another.
    pub(crate) fn release_idle(&self, idle: Duration) {
        if let Ok(mut gui) = self.gui.try_lock()
            && gui.as_ref().is_some_and(|conn| conn.used.elapsed() >= idle)
        {
            *gui = None;
        }
        self.idle().retain(|conn| conn.used.elapsed() < idle);
    }

    fn idle(&self) -> std::sync::MutexGuard<'_, Vec<Conn>> {
        self.work
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn invitation(&self) -> &ComputerInvitation {
        &self.invitation
    }

    async fn open(&self) -> Result<Conn, CallError> {
        let (tcp, tunnel) = self
            .client
            .connect_tcp(self.invitation.service.clone(), self.options)
            .await
            .map_err(|e| CallError::unreachable(io::Error::other(e)))?;
        let _ = tcp.set_nodelay(true);
        let connector = security::client_for(self.invitation.fingerprint, ALPN)
            .map_err(CallError::unreachable)?;
        let name = ServerName::try_from(security::NAME)
            .map_err(|_| CallError::Protocol("the TLS name is invalid"))?;
        let mut stream = tokio::time::timeout(HANDSHAKE, connector.connect(name, tcp))
            .await
            .map_err(|_| CallError::unreachable(io::ErrorKind::TimedOut.into()))?
            .map_err(|error| match security::handshake_failure(&error) {
                Some(security::HandshakeFailure::IdentityChanged) => CallError::IdentityChanged,
                Some(security::HandshakeFailure::VersionMismatch) => {
                    CallError::Denied(DenyReason::Version)
                }
                None => CallError::unreachable(error),
            })?;
        let hello = Header::Hello {
            version: PROTOCOL_VERSION,
            token: self.invitation.token.clone(),
        };
        wire::write_message(&mut stream, &hello, None)
            .await
            .map_err(|e| CallError::unreachable(e.into()))?;
        match wire::read_header::<_, Header>(&mut stream, HANDSHAKE)
            .await
            .map_err(|e| CallError::unreachable(e.into()))?
        {
            Some(Header::Welcome { .. }) => Ok(Conn {
                stream,
                _tunnel: tunnel,
                _open: Open::new(&self.open),
                next: 0,
                used: Instant::now(),
            }),
            Some(Header::Denied { reason }) => Err(CallError::Denied(reason)),
            None => Err(CallError::unreachable(io::ErrorKind::UnexpectedEof.into())),
            Some(_) => Err(CallError::Protocol("no welcome")),
        }
    }

    /// Send `request` with `data` and wait up to `wait` for its reply.
    pub async fn call<T: DeserializeOwned>(
        &self,
        request: &Request,
        data: &[u8],
        wait: Duration,
    ) -> Result<(T, Bytes), CallError> {
        let work = matches!(
            request,
            Request::Exec(_)
                | Request::Spawn(_)
                | Request::Jobs
                | Request::JobOutput(_)
                | Request::JobKill(_)
                | Request::ReadFile(_)
                | Request::WriteFile(_)
                | Request::ListDir(_)
        );
        let read_only = matches!(
            request,
            Request::Info
                | Request::Screenshot(_)
                | Request::Windows(_)
                | Request::UiTree(_)
                | Request::Jobs
                | Request::JobOutput(_)
                | Request::ReadFile(_)
                | Request::ListDir(_)
        );
        let json = serde_json::to_vec(request)
            .map_err(|_| CallError::Protocol("the request does not encode"))?;
        if json.len() + data.len() > wire::MAX_PAYLOAD {
            return Err(CallError::Remote(Failure::invalid(
                "the request is larger than 4 MiB",
            )));
        }
        if !work {
            let mut slot = self.gui.lock().await;
            return self.on(&mut slot, &json, data, wait, read_only).await;
        }
        // An idle work connection, else another while fewer than
        // `WORK_CONNECTIONS` are open.
        let _permit = self.working.acquire().await.ok();
        let mut slot = self.idle().pop();
        let result = self.on(&mut slot, &json, data, wait, read_only).await;
        if let Some(conn) = slot {
            self.idle().push(conn);
        }
        result
    }

    /// One call on the connection in `slot`, opened when there is none. It
    /// is out of the slot while the call runs: a call given up half-way
    /// leaves no reply behind for the next one to read.
    async fn on<T: DeserializeOwned>(
        &self,
        slot: &mut Option<Conn>,
        json: &[u8],
        data: &[u8],
        wait: Duration,
        read_only: bool,
    ) -> Result<(T, Bytes), CallError> {
        for attempt in 1..=2 {
            // Asked here, its turn come: a call may have waited behind
            // others while the computer was let go of.
            if self.closed.load(Ordering::Relaxed) {
                return Err(CallError::Remote(let_go()));
            }
            let mut conn = match slot.take() {
                Some(conn) if read_only || conn.used.elapsed() <= STALE => conn,
                _ => self.opened().await?,
            };
            match exchange(&mut conn, json, data, wait).await {
                Ok((json, binary)) => {
                    conn.used = Instant::now();
                    *slot = Some(conn);
                    return match serde_json::from_slice::<Outcome<T>>(&json) {
                        Ok(Outcome::Ok(value)) => Ok((value, binary)),
                        Ok(Outcome::Error(failure)) => Err(CallError::Remote(failure)),
                        Err(_) => Err(CallError::Unreadable),
                    };
                }
                Err(Broken { sent, error }) => {
                    if attempt == 1 && (!sent || read_only) {
                        tracing::debug!(%error, "the computer connection broke; reconnecting");
                        continue;
                    }
                    return Err(CallError::Transport { error, sent });
                }
            }
        }
        Err(CallError::Transport {
            error: io::ErrorKind::ConnectionAborted.into(),
            sent: true,
        })
    }

    /// A new connection, for a request about to be sent on it: none when
    /// the computer was let go of while it connected.
    async fn opened(&self) -> Result<Conn, CallError> {
        let conn = self.open().await?;
        if self.closed.load(Ordering::Relaxed) {
            return Err(CallError::Remote(let_go()));
        }
        Ok(conn)
    }

    /// A connection of its own, spliced to local port `port` on the host.
    pub async fn forward(&self, port: u16) -> Result<Forwarded, CallError> {
        let mut conn = self.opened().await?;
        let json = serde_json::to_vec(&Request::Forward(ForwardRequest { port }))
            .map_err(|_| CallError::Protocol("the request does not encode"))?;
        let (json, _) = exchange(&mut conn, &json, &[], HANDSHAKE)
            .await
            .map_err(|broken| CallError::Transport {
                error: broken.error,
                sent: broken.sent,
            })?;
        match serde_json::from_slice::<Outcome<serde_json::Value>>(&json) {
            Ok(Outcome::Ok(_)) => Ok(Forwarded {
                stream: conn.stream,
                tunnel: conn._tunnel,
            }),
            Ok(Outcome::Error(failure)) => Err(CallError::Remote(failure)),
            Err(_) => Err(CallError::Unreadable),
        }
    }
}

async fn exchange(
    conn: &mut Conn,
    json: &[u8],
    data: &[u8],
    wait: Duration,
) -> Result<(Bytes, Bytes), Broken> {
    conn.next += 1;
    let id = conn.next;
    let header = Header::Call {
        id,
        json: json.len() as u32,
        binary: data.len() as u32,
    };
    let mut payload = Vec::with_capacity(json.len() + data.len());
    payload.extend_from_slice(json);
    payload.extend_from_slice(data);
    // A write that failed or timed out left bytes of the record on this
    // side: `write_message` ends only once its flush handed every TLS byte
    // to the socket. So the host never had the record whole, and never ran
    // it; only an error after this point leaves the outcome unknown.
    wire::write_message(&mut conn.stream, &header, Some(&payload))
        .await
        .map_err(broken(false))?;
    let reply = wire::read_header::<_, Header>(&mut conn.stream, wait)
        .await
        .map_err(broken(true))?;
    let Some(Header::Reply {
        id: answered,
        json,
        binary,
    }) = reply
    else {
        return Err(Broken {
            sent: true,
            error: io::Error::new(io::ErrorKind::InvalidData, "the computer sent no reply"),
        });
    };
    let total = json as usize + binary as usize;
    if answered != id || json == 0 || total > wire::MAX_PAYLOAD {
        return Err(Broken {
            sent: true,
            error: io::Error::new(io::ErrorKind::InvalidData, "the reply breaks the framing"),
        });
    }
    let payload = wire::read_payload_of(&mut conn.stream, total)
        .await
        .map_err(broken(true))?;
    Ok((
        payload.slice(..json as usize),
        payload.slice(json as usize..),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pb_mapper_computer_proto::Empty;

    /// A call that waited for its turn behind another while the computer
    /// was let go of is refused when the turn comes: it opens no connection
    /// and sends nothing to a computer no longer its caller's to use.
    #[tokio::test]
    async fn a_call_waiting_when_the_computer_is_let_go_of_sends_nothing() {
        let client = Client::from_credential(
            "127.0.0.1:9".to_string(),
            pb_mapper_testkit::admin_credential(),
            false,
            None,
        );
        let invitation = ComputerInvitation {
            service: "computer:office".into(),
            fingerprint: [7; 32],
            token: "token".into(),
            desktop: None,
        };
        let remote = Arc::new(Remote::new(client, invitation, ConnectOptions::default()));
        let turn = remote.gui.lock().await;
        let waiting = tokio::spawn({
            let remote = Arc::clone(&remote);
            async move {
                remote
                    .call::<Empty>(&Request::Info, &[], Duration::from_secs(5))
                    .await
            }
        });
        tokio::task::yield_now().await;
        remote.close();
        drop(turn);
        let refused = waiting.await.unwrap().map(drop);
        assert!(
            matches!(&refused, Err(CallError::Remote(failure)) if failure.kind == FailureKind::Unreachable),
            "{refused:?}"
        );
    }
}
