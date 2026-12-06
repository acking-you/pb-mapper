//! The listener: HTTP/1.1 on 127.0.0.1 alone, at most `max_connections`
//! connections at once, each request answered by `routes`.

use crate::fleet::Fleet;
use crate::token::{MIN_TOKEN, random};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use std::collections::VecDeque;
use std::convert::Infallible;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

/// The gateway's port unless another is chosen.
pub const DEFAULT_PORT: u16 = 47391;
/// A request's head must arrive within this, idle keep-alive time included.
const HEADER_WAIT: Duration = Duration::from_secs(30);
/// The MCP sessions remembered at once; the oldest goes first.
const SESSIONS: usize = 256;

/// Where and how a gateway serves.
#[derive(Debug, Clone)]
pub struct GatewayOptions {
    /// The port on 127.0.0.1: 0 for any free one.
    pub port: u16,
    /// What every request but `GET /health` carries as
    /// `Authorization: Bearer <token>`; at least 16 characters.
    pub token: String,
    /// The largest request body, a file written included.
    pub max_body: usize,
    /// Connections served at once; more wait to be accepted.
    pub max_connections: usize,
    /// Tool calls run at once; more wait their turn.
    pub max_calls: usize,
}

impl GatewayOptions {
    pub fn new(port: u16, token: String) -> Self {
        Self {
            port,
            token,
            max_body: 16 << 20,
            max_connections: 64,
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
    /// 127.0.0.1 at the port cannot be listened on: `AddrInUse` when
    /// another program has the port.
    Bind(std::io::Error),
}

impl GatewayError {
    /// Whether another program listens on the port.
    pub fn port_taken(&self) -> bool {
        matches!(self, Self::Bind(error) if error.kind() == std::io::ErrorKind::AddrInUse)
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
            Self::Bind(error) if error.kind() == std::io::ErrorKind::AddrInUse => {
                f.write_str("another program listens on the gateway's port")
            }
            Self::Bind(_) => f.write_str("cannot listen on 127.0.0.1 at the gateway's port"),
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

/// What every connection's requests share.
pub(crate) struct Shared {
    pub(crate) fleet: Arc<Fleet>,
    /// The port bound, which a request's Host must name.
    pub(crate) port: u16,
    token: RwLock<Arc<str>>,
    sessions: Mutex<VecDeque<String>>,
    pub(crate) calls: Semaphore,
    pub(crate) max_body: usize,
}

impl Shared {
    pub(crate) fn token(&self) -> Arc<str> {
        Arc::clone(&self.token.read().unwrap_or_else(PoisonError::into_inner))
    }

    fn sessions(&self) -> MutexGuard<'_, VecDeque<String>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A new MCP session's id; the oldest is forgotten past `SESSIONS`.
    pub(crate) fn open_session(&self) -> Result<String, crate::GatewayError> {
        let id = random::<16>()?;
        let mut sessions = self.sessions();
        if sessions.len() >= SESSIONS {
            sessions.pop_front();
        }
        sessions.push_back(id.clone());
        Ok(id)
    }

    pub(crate) fn has_session(&self, id: &str) -> bool {
        self.sessions().iter().any(|known| known == id)
    }

    pub(crate) fn close_session(&self, id: &str) -> bool {
        let mut sessions = self.sessions();
        let before = sessions.len();
        sessions.retain(|known| known != id);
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
    /// Serve `fleet` on 127.0.0.1 at `options.port`.
    pub async fn start(fleet: Arc<Fleet>, options: GatewayOptions) -> Result<Self, GatewayError> {
        if options.token.chars().count() < MIN_TOKEN {
            return Err(GatewayError::WeakToken);
        }
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, options.port))
            .await
            .map_err(GatewayError::Bind)?;
        let addr = listener.local_addr().map_err(GatewayError::Bind)?;
        let shared = Arc::new(Shared {
            fleet,
            port: addr.port(),
            token: RwLock::new(options.token.into()),
            sessions: Mutex::new(VecDeque::new()),
            calls: Semaphore::new(options.max_calls.max(1)),
            max_body: options.max_body,
        });
        let cancel = CancellationToken::new();
        let task = tokio::spawn(serve(
            listener,
            Arc::clone(&shared),
            cancel.clone(),
            options.max_connections,
        ));
        Ok(Self {
            addr,
            shared,
            cancel,
            task: Some(task),
        })
    }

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

/// A connection's place, once one is free, and the connection.
async fn accept(
    listener: &TcpListener,
    places: &Arc<Semaphore>,
) -> Option<(TcpStream, OwnedSemaphorePermit)> {
    let place = Arc::clone(places).acquire_owned().await.ok()?;
    match listener.accept().await {
        Ok((stream, _)) => Some((stream, place)),
        Err(error) => {
            // Out of descriptors, say: wait rather than spin.
            tracing::debug!(%error, "the gateway could not accept a connection");
            tokio::time::sleep(Duration::from_millis(50)).await;
            None
        }
    }
}

async fn serve(
    listener: TcpListener,
    shared: Arc<Shared>,
    cancel: CancellationToken,
    max_connections: usize,
) {
    let places = Arc::new(Semaphore::new(max_connections.max(1)));
    let mut http = http1::Builder::new();
    http.timer(TokioTimer::new())
        .header_read_timeout(HEADER_WAIT);
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            () = cancel.cancelled() => break,
            Some(_) = connections.join_next(), if !connections.is_empty() => {}
            accepted = accept(&listener, &places) => {
                let Some((stream, place)) = accepted else { continue };
                let shared = Arc::clone(&shared);
                let http = http.clone();
                connections.spawn(async move {
                    let _place = place;
                    let service = service_fn(move |request| {
                        let shared = Arc::clone(&shared);
                        async move { Ok::<_, Infallible>(crate::routes::answer(&shared, request).await) }
                    });
                    if let Err(error) = http.serve_connection(TokioIo::new(stream), service).await {
                        tracing::debug!(%error, "a gateway connection ended");
                    }
                });
            }
        }
    }
    // Dropping the set ends every connection.
    connections.shutdown().await;
}
