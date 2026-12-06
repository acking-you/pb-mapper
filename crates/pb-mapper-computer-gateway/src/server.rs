//! The listener: HTTP/1.1 on 127.0.0.1 and `[::1]` at one port, at most
//! `max_connections` connections at once (`places`), each request
//! answered by `routes`.

use crate::fleet::Fleet;
use crate::places::Places;
use crate::token::{MIN_TOKEN, random};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use std::collections::VecDeque;
use std::convert::Infallible;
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
/// A request's head after a connection's first must arrive within this,
/// idle keep-alive time included.
const HEADER_WAIT: Duration = Duration::from_secs(30);
/// The MCP sessions remembered at once; the oldest goes first.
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
    /// The largest request body, a file written included.
    pub max_body: usize,
    /// Connections served at once. When all are taken, one with no request
    /// under way is closed for a new one (one that never sent a request
    /// first, else the one idle longest); while every one has a request
    /// under way, more wait to be accepted.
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
            calls: Semaphore::new(options.max_calls.max(1)),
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
    let mut http = http1::Builder::new();
    http.timer(TokioTimer::new())
        .header_read_timeout(HEADER_WAIT);
    let mut connections = JoinSet::new();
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
        let http = http.clone();
        connections.spawn(async move {
            let place = Arc::new(place);
            let service = {
                let place = Arc::clone(&place);
                service_fn(move |request| {
                    let shared = Arc::clone(&shared);
                    let place = Arc::clone(&place);
                    async move {
                        let _busy = place.busy();
                        Ok::<_, Infallible>(crate::routes::answer(&shared, request).await)
                    }
                })
            };
            let connection = http.serve_connection(TokioIo::new(stream), service);
            tokio::pin!(connection);
            // The first request within `head_wait`; later ones within
            // `HEADER_WAIT`, which hyper keeps.
            let silent = async {
                tokio::time::sleep(head_wait).await;
                if place.spoke() {
                    std::future::pending::<()>().await;
                }
            };
            tokio::select! {
                biased;
                () = place.gave_way() => {
                    tracing::debug!("a gateway connection gave its place to a new one");
                }
                ended = &mut connection => {
                    if let Err(error) = ended {
                        tracing::debug!(%error, "a gateway connection ended");
                    }
                }
                () = silent => tracing::debug!("a gateway connection sent no request in time"),
            }
        });
        // Those that ended, let go.
        while connections.try_join_next().is_some() {}
    }
    // Dropping the set ends every connection.
    connections.shutdown().await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const TOKEN: &str = "a-token-of-the-test";
    const WAIT: Duration = Duration::from_secs(5);

    async fn start(choose: impl FnOnce(&mut GatewayOptions)) -> Gateway {
        let mut options = GatewayOptions::new(0, TOKEN.into());
        choose(&mut options);
        Gateway::start(Arc::new(Fleet::new()), options)
            .await
            .unwrap()
    }

    /// The status `request` is answered with on a connection of its own.
    async fn status(addr: SocketAddr, request: String) -> u16 {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).await.unwrap();
        String::from_utf8_lossy(&answer)
            .split_whitespace()
            .nth(1)
            .and_then(|status| status.parse().ok())
            .unwrap_or(0)
    }

    /// `status`, or 0 when no answer comes within `WAIT`.
    async fn answered(addr: SocketAddr, request: String) -> u16 {
        tokio::time::timeout(WAIT, status(addr, request))
            .await
            .unwrap_or(0)
    }

    fn get(addr: SocketAddr, path: &str) -> String {
        format!(
            "GET {path} HTTP/1.1\r\nhost: {addr}\r\nauthorization: Bearer {TOKEN}\r\nconnection: close\r\n\r\n"
        )
    }

    fn mcp(addr: SocketAddr, message: &Value) -> String {
        let body = message.to_string();
        format!(
            "POST /mcp HTTP/1.1\r\nhost: {addr}\r\nauthorization: Bearer {TOKEN}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    /// Whether `stream` was closed by the gateway within `WAIT`.
    async fn closed(stream: &mut TcpStream) -> bool {
        let mut byte = [0; 1];
        matches!(
            tokio::time::timeout(WAIT, stream.read(&mut byte)).await,
            Ok(Ok(0) | Err(_))
        )
    }

    /// `localhost` names `[::1]` too: another program listening there at the
    /// gateway's port would be sent agents' tokens. So the gateway does not
    /// start while one does, and holds it itself once started. Without IPv6
    /// loopback nothing can listen there, and 127.0.0.1 serves alone.
    #[tokio::test]
    async fn the_gateway_holds_both_loopback_addresses_at_its_port() {
        if TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await.is_err() {
            let gateway = start(|_| {}).await;
            assert_eq!(
                answered(gateway.addr(), get(gateway.addr(), "/health")).await,
                200
            );
            return;
        }
        let squatter = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await.unwrap();
        let port = squatter.local_addr().unwrap().port();
        let refused = Gateway::start(
            Arc::new(Fleet::new()),
            GatewayOptions::new(port, TOKEN.into()),
        )
        .await;
        assert!(refused.err().is_some_and(|error| error.port_taken()));
        drop(squatter);

        let gateway = start(|_| {}).await;
        let port = gateway.addr().port();
        assert_eq!(gateway.url(), format!("http://127.0.0.1:{port}"));
        let squat = TcpListener::bind((Ipv6Addr::LOCALHOST, port)).await;
        assert_eq!(
            squat.err().map(|error| error.kind()),
            Some(ErrorKind::AddrInUse)
        );
        let v6 = SocketAddr::from((Ipv6Addr::LOCALHOST, port));
        assert_eq!(answered(v6, get(v6, "/v1/computers")).await, 200);
        gateway.stop().await;
    }

    /// With every call slot taken by calls that work computers, a new
    /// agent's handshake, a ping, the lists and the catalogue are answered
    /// at once; only a call of a computer's tool waits for a slot.
    #[tokio::test]
    async fn only_a_computers_tool_waits_for_a_call_slot() {
        let gateway = start(|options| options.max_calls = 2).await;
        let addr = gateway.addr();
        let slots = gateway.shared.calls.acquire_many(2).await.unwrap();
        let rpc = |method: &str, params: Value| json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        for message in [
            rpc("initialize", json!({ "protocolVersion": "2025-06-18" })),
            rpc("ping", json!({})),
            rpc("tools/list", json!({})),
            rpc("tools/call", json!({ "name": "list_computers" })),
            rpc(
                "tools/call",
                json!({ "name": "nope", "arguments": { "computer": "x" } }),
            ),
        ] {
            assert_eq!(answered(addr, mcp(addr, &message)).await, 200, "{message}");
        }
        for path in ["/v1/computers", "/v1/tools", "/health"] {
            assert_eq!(answered(addr, get(addr, path)).await, 200, "{path}");
        }
        let screenshot = rpc(
            "tools/call",
            json!({ "name": "screenshot", "arguments": { "computer": "x" } }),
        );
        let call = tokio::spawn(status(addr, mcp(addr, &screenshot)));
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!call.is_finished(), "a computer's tool waits for a slot");
        drop(slots);
        assert_eq!(
            tokio::time::timeout(WAIT, call).await.unwrap().unwrap(),
            200
        );
        gateway.stop().await;
    }

    /// Connections that send nothing take no place from one that asks: a
    /// new one takes the place of the one silent longest, and one that
    /// stays silent past `head_wait` is closed.
    #[tokio::test]
    async fn connections_that_send_nothing_lock_out_no_one() {
        let gateway = start(|options| {
            options.max_connections = 2;
            options.head_wait = Duration::from_secs(30);
        })
        .await;
        let addr = gateway.addr();
        let mut first = TcpStream::connect(addr).await.unwrap();
        let _second = TcpStream::connect(addr).await.unwrap();
        assert_eq!(answered(addr, get(addr, "/health")).await, 200);
        assert!(closed(&mut first).await, "the one silent longest gave way");
        gateway.stop().await;

        let gateway = start(|options| options.head_wait = Duration::from_millis(100)).await;
        let mut silent = TcpStream::connect(gateway.addr()).await.unwrap();
        assert!(closed(&mut silent).await);
        gateway.stop().await;
    }
}
