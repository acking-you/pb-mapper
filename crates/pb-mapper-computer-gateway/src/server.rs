//! The listener: HTTP/1.1 on 127.0.0.1 and `[::1]` at one port, at most
//! `max_connections` connections at once (`places`), each served by
//! `conn` and its requests answered by `routes`.

use crate::conn::{builder, connection};
use crate::places::Places;
use crate::token::{MIN_TOKEN, random};
use pb_mapper_computer_fleet::Fleet;
use std::collections::VecDeque;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

/// The gateway's port unless another is chosen.
pub const DEFAULT_PORT: u16 = 47391;
/// MCP and REST sessions remembered at once. The oldest goes first.
const SESSIONS: usize = 256;
/// Ports tried for any free one: one free on 127.0.0.1 may be taken on
/// `[::1]`.
const ANY_PORT_TRIES: usize = 8;

/// Where and how a gateway serves.
#[derive(Debug, Clone)]
pub struct GatewayOptions {
    /// The port on 127.0.0.1 and `[::1]`: 0 for any free one.
    pub port: u16,
    /// What every request but `GET /health` carries as
    /// `Authorization: Bearer <token>`; at least 16 characters.
    pub token: String,
    /// The largest buffered request body, including JSON file writes.
    /// Streaming exchange uploads use bounded blocks and the room quota.
    pub max_body: usize,
    /// Connections served at once. When all are taken, an idle one (no
    /// request under way, and all it answered sent) is closed for a new one:
    /// one that never sent a request first, else the one idle longest. While
    /// none is idle, more wait to be accepted.
    pub max_connections: usize,
    /// How long a new connection may take to send its first request head
    /// before it is closed.
    pub head_wait: Duration,
    /// Calls of a computer's tools, and checks, run at once; more wait their
    /// turn. Nothing else waits for one: a handshake, a ping, a list.
    pub max_calls: usize,
}

impl GatewayOptions {
    pub fn new(port: u16, token: String) -> Self {
        Self {
            port,
            token,
            max_body: 16 << 20,
            max_connections: 64,
            head_wait: Duration::from_secs(5),
            max_calls: 16,
        }
    }
}

#[derive(Debug)]
pub enum GatewayError {
    /// The token is shorter than 16 characters.
    WeakToken,
    /// The system gave no random bytes.
    Random,
    /// 127.0.0.1 or `[::1]` at the port cannot be listened on: `AddrInUse`
    /// when another program has the port on either.
    Bind(std::io::Error),
}

impl GatewayError {
    /// Whether another program listens on the port.
    pub fn port_taken(&self) -> bool {
        matches!(self, Self::Bind(error) if error.kind() == ErrorKind::AddrInUse)
    }
}

impl std::fmt::Display for GatewayError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::WeakToken => write!(
                f,
                "the gateway token must be {MIN_TOKEN} characters or more"
            ),
            Self::Random => f.write_str("the system gave no random bytes for a secret"),
            Self::Bind(error) if error.kind() == ErrorKind::AddrInUse => {
                f.write_str("another program listens on the gateway's port")
            }
            Self::Bind(_) => f.write_str("cannot listen on loopback at the gateway's port"),
        }
    }
}

impl std::error::Error for GatewayError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Bind(error) => Some(error),
            Self::WeakToken | Self::Random => None,
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum Api {
    Mcp,
    Rest,
}

struct Session {
    id: String,
    api: Api,
    caller: pb_mapper_computer_mcp::Caller,
}

/// What every connection's requests share.
pub(crate) struct Shared {
    pub(crate) fleet: Arc<Fleet>,
    /// The port bound, which a request's Host must name.
    pub(crate) port: u16,
    token: RwLock<Arc<str>>,
    sessions: Mutex<VecDeque<Session>>,
    pub(crate) calls: Arc<Semaphore>,
    /// A long-running tool must not consume the owner's last call slot.
    pub(crate) owner_calls: Semaphore,
    pub(crate) max_body: usize,
}

impl Shared {
    pub(crate) fn token(&self) -> Arc<str> {
        Arc::clone(&self.token.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// Whether `token`, which let a request in, is still the gateway's: a
    /// request that waited (for its body, for a call slot) works no computer
    /// under a token replaced meanwhile.
    pub(crate) fn holds(&self, token: &Arc<str>) -> bool {
        Arc::ptr_eq(token, &self.token())
    }

    fn sessions(&self) -> MutexGuard<'_, VecDeque<Session>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Mint independent opaque transport and local caller IDs. A session
    /// identifies a caller, never a host role or an authorization grant.
    pub(crate) fn open_session(&self, api: Api) -> Result<String, crate::GatewayError> {
        let id = random::<16>()?;
        let mut sessions = self.sessions();
        if sessions.len() >= SESSIONS {
            sessions.pop_front();
        }
        sessions.push_back(Session {
            id: id.clone(),
            api,
            caller: pb_mapper_computer_mcp::Caller::new(),
        });
        Ok(id)
    }

    pub(crate) fn caller(&self, api: Api, id: &str) -> Option<pb_mapper_computer_mcp::Caller> {
        self.sessions()
            .iter()
            .find(|s| s.api == api && s.id == id)
            .map(|s| s.caller)
    }

    pub(crate) fn close_session(&self, api: Api, id: &str) -> bool {
        let mut sessions = self.sessions();
        let before = sessions.len();
        sessions.retain(|known| known.api != api || known.id != id);
        sessions.len() != before
    }
}

/// A running gateway. Dropping it without `stop` ends it too, at once.
pub struct Gateway {
    addr: SocketAddr,
    shared: Arc<Shared>,
    cancel: CancellationToken,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl Gateway {
    /// Serve `fleet` on 127.0.0.1 and `[::1]` at `options.port`.
    pub async fn start(fleet: Arc<Fleet>, options: GatewayOptions) -> Result<Self, GatewayError> {
        if options.token.chars().count() < MIN_TOKEN {
            return Err(GatewayError::WeakToken);
        }
        let listeners = Listeners::bind(options.port).await?;
        let addr = listeners.v4.local_addr().map_err(GatewayError::Bind)?;
        let shared = Arc::new(Shared {
            fleet,
            port: addr.port(),
            token: RwLock::new(options.token.into()),
            sessions: Mutex::new(VecDeque::new()),
            calls: Arc::new(Semaphore::new(options.max_calls.max(1))),
            owner_calls: Semaphore::new(2),
            max_body: options.max_body,
        });
        let cancel = CancellationToken::new();
        let task = tokio::spawn(serve(
            listeners,
            Arc::clone(&shared),
            cancel.clone(),
            options.max_connections,
            options.head_wait,
        ));
        Ok(Self {
            addr,
            shared,
            cancel,
            task: Some(task),
        })
    }

    /// The address on 127.0.0.1; `[::1]` serves the same port.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// `http://127.0.0.1:<port>`: REST lives under `/v1`.
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Where MCP clients post.
    pub fn mcp_url(&self) -> String {
        format!("http://{}/mcp", self.addr)
    }

    /// Take `token` from now on: the old one is refused at once, and MCP
    /// sessions begun under it end.
    pub fn set_token(&self, token: String) -> Result<(), GatewayError> {
        if token.chars().count() < MIN_TOKEN {
            return Err(GatewayError::WeakToken);
        }
        *self
            .shared
            .token
            .write()
            .unwrap_or_else(PoisonError::into_inner) = token.into();
        self.shared.sessions().clear();
        Ok(())
    }

    /// Stop listening and end every connection, a call under way included.
    pub async fn stop(mut self) {
        self.cancel.cancel();
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Where the gateway listens: `localhost` names both loopback addresses,
/// and a client may try either, so another program listening on the other
/// at this port would be sent what agents send, their token included.
struct Listeners {
    v4: TcpListener,
    /// None where this system has no IPv6 loopback: nothing can listen
    /// there then, nor be reached there.
    v6: Option<TcpListener>,
}

impl Listeners {
    /// 127.0.0.1 and `[::1]` at `port`, or at one port free on both for 0.
    /// Either taken is `AddrInUse`.
    async fn bind(port: u16) -> Result<Self, GatewayError> {
        let mut tries = if port == 0 { ANY_PORT_TRIES } else { 1 };
        loop {
            let v4 = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
                .await
                .map_err(GatewayError::Bind)?;
            let bound = v4.local_addr().map_err(GatewayError::Bind)?.port();
            let error = match TcpListener::bind((Ipv6Addr::LOCALHOST, bound)).await {
                Ok(v6) => return Ok(Self { v4, v6: Some(v6) }),
                Err(error) => error,
            };
            if error.kind() != ErrorKind::AddrInUse {
                // Nothing listens at any port of [::1] here: no IPv6 loopback.
                if TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await.is_err() {
                    tracing::debug!(%error, "no IPv6 loopback: the gateway listens on 127.0.0.1 alone");
                    return Ok(Self { v4, v6: None });
                }
                return Err(GatewayError::Bind(error));
            }
            tries -= 1;
            if tries == 0 {
                return Err(GatewayError::Bind(error));
            }
        }
    }

    /// The next connection on either; none after a failure, waited out so
    /// as not to spin (out of descriptors, say).
    async fn accept(&self) -> Option<TcpStream> {
        let accepted = match &self.v6 {
            Some(v6) => tokio::select! {
                accepted = self.v4.accept() => accepted,
                accepted = v6.accept() => accepted,
            },
            None => self.v4.accept().await,
        };
        match accepted {
            Ok((stream, _)) => Some(stream),
            Err(error) => {
                tracing::debug!(%error, "the gateway could not accept a connection");
                tokio::time::sleep(Duration::from_millis(50)).await;
                None
            }
        }
    }
}

async fn serve(
    listeners: Listeners,
    shared: Arc<Shared>,
    cancel: CancellationToken,
    max_connections: usize,
    head_wait: Duration,
) {
    let places = Places::new(max_connections);
    let http = builder();
    let mut connections = JoinSet::new();
    // Beside the connections, so that it never delays or drops one.
    let idle = tokio::spawn(release_idle(Arc::clone(&shared.fleet), cancel.clone()));
    loop {
        let next = async {
            let stream = listeners.accept().await?;
            Some((stream, places.admit().await))
        };
        let (stream, place) = tokio::select! {
            biased;
            () = cancel.cancelled() => break,
            next = next => match next {
                Some(next) => next,
                None => continue,
            },
        };
        let shared = Arc::clone(&shared);
        let answer = move |request| {
            let shared = Arc::clone(&shared);
            async move { crate::routes::answer(&shared, request).await }
        };
        connections.spawn(connection(http.clone(), stream, place, head_wait, answer));
        // Those that ended, let go.
        while connections.try_join_next().is_some() {}
    }
    // Dropping the set ends every connection.
    connections.shutdown().await;
    idle.abort();
}

async fn release_idle(fleet: Arc<Fleet>, cancel: CancellationToken) {
    tokio::select! {
        () = cancel.cancelled() => {}
        () = fleet.sweep_idle() => {}
    }
}
