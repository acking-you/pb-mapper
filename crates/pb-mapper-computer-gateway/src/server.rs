//! The listener: HTTP/1.1 on 127.0.0.1 and `[::1]` at one port, at most
//! `max_connections` connections at once (`places`), each request
//! answered by `routes`.

use crate::fleet::Fleet;
use crate::places::{Busy, Place, Places};
use crate::routes::Body;
use crate::token::{MIN_TOKEN, random};
use bytes::Bytes;
use hyper::body::{Frame, Incoming, SizeHint};
use hyper::rt::{Read, ReadBufCursor, Write};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response};
use hyper_util::rt::{TokioIo, TokioTimer};
use std::collections::VecDeque;
use std::convert::Infallible;
use std::io::{ErrorKind, IoSlice};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

/// The gateway's port unless another is chosen.
pub const DEFAULT_PORT: u16 = 47391;
/// A request's head after a connection's first must arrive within this,
/// idle keep-alive time included.
const HEADER_WAIT: Duration = Duration::from_secs(30);
/// A client may take nothing of an answer this long before it is closed.
const SEND_WAIT: Duration = Duration::from_secs(60);
/// A computer no agent's call used for this long is let go of: its remote
/// desktop session, which streams and may hold input control, and its idle
/// connections. The next call connects again.
const IDLE: Duration = Duration::from_secs(180);
/// How often what is idle is looked for.
const IDLE_SWEEP: Duration = Duration::from_secs(30);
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

    /// Whether `token`, which let a request in, is still the gateway's: a
    /// request that waited (for its body, for a call slot) works no computer
    /// under a token replaced meanwhile.
    pub(crate) fn holds(&self, token: &Arc<str>) -> bool {
        Arc::ptr_eq(token, &self.token())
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

/// An answer's body: its request counts as under way, and its connection
/// keeps its place, until hyper has taken all of it and dropped it.
struct Answer {
    body: Body,
    _busy: Busy,
}

impl hyper::body::Body for Answer {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        Pin::new(&mut self.get_mut().body).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

/// A connection's socket, telling its place when a flush completes: hyper
/// flushes only once all it buffered was written, so everything answered
/// so far has gone out. A client that takes nothing of an answer for
/// `SEND_WAIT` is closed: its place is not idle while an answer waits to go
/// out, so one that asked and then stopped reading would hold it for ever.
struct Sending<S> {
    io: TokioIo<S>,
    place: Arc<Place>,
    /// While a write or a flush waits on the client: when it is given up.
    stalled: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl<S> Sending<S> {
    fn new(stream: S, place: Arc<Place>) -> Self {
        Self {
            io: TokioIo::new(stream),
            place,
            stalled: None,
        }
    }

    /// `sent`, a write's or a flush's outcome, with its wait for the client
    /// bounded: the wait starts when the socket first takes nothing and
    /// ends whenever it takes something again.
    fn bounded<T>(
        &mut self,
        cx: &mut Context<'_>,
        sent: Poll<std::io::Result<T>>,
    ) -> Poll<std::io::Result<T>> {
        if sent.is_ready() {
            self.stalled = None;
            return sent;
        }
        let stalled = self
            .stalled
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(SEND_WAIT)));
        match stalled.as_mut().poll(cx) {
            Poll::Ready(()) => Poll::Ready(Err(std::io::Error::new(
                ErrorKind::TimedOut,
                "the client took nothing of the answer",
            ))),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> Read for Sending<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: ReadBufCursor<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().io).poll_read(cx, buf)
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> Write for Sending<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let this = self.get_mut();
        let written = Pin::new(&mut this.io).poll_write(cx, buf);
        this.bounded(cx, written)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<std::io::Result<usize>> {
        let this = self.get_mut();
        let written = Pin::new(&mut this.io).poll_write_vectored(cx, bufs);
        this.bounded(cx, written)
    }

    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        let this = self.get_mut();
        let flushed = Pin::new(&mut this.io).poll_flush(cx);
        if matches!(flushed, Poll::Ready(Ok(()))) {
            this.place.sent();
        }
        this.bounded(cx, flushed)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().io).poll_shutdown(cx)
    }
}

/// HTTP/1.1 as every connection is served.
fn builder() -> http1::Builder {
    let mut http = http1::Builder::new();
    http.timer(TokioTimer::new())
        .header_read_timeout(HEADER_WAIT);
    http
}

/// One connection, holding `place`, each request answered by `answer`.
/// Each request keeps the place busy until its answer has all gone out to
/// the socket. It ends when the client does, when the place gives way, or
/// when no first request comes within `head_wait`; later ones get
/// `HEADER_WAIT`, which hyper keeps.
async fn connection<S, A, F>(
    http: http1::Builder,
    stream: S,
    place: Arc<Place>,
    head_wait: Duration,
    answer: A,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    A: Fn(Request<Incoming>) -> F + Send + 'static,
    F: Future<Output = Response<Body>> + Send + 'static,
{
    let service = {
        let place = Arc::clone(&place);
        service_fn(move |request| {
            let busy = place.busy();
            let answered = answer(request);
            async move {
                let response = answered.await;
                Ok::<_, Infallible>(response.map(|body| Answer { body, _busy: busy }))
            }
        })
    };
    let io = Sending::new(stream, Arc::clone(&place));
    let connection = http.serve_connection(io, service);
    tokio::pin!(connection);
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

/// While the gateway serves: what no agent used for `IDLE` is let go of.
async fn release_idle(fleet: Arc<Fleet>, cancel: CancellationToken) {
    let mut sweep = tokio::time::interval(IDLE_SWEEP);
    sweep.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            () = cancel.cancelled() => return,
            _ = sweep.tick() => fleet.release_idle(IDLE).await,
        }
    }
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
    async fn closed(stream: &mut (impl tokio::io::AsyncRead + Unpin)) -> bool {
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

    /// An answer still going out keeps its connection's place, however long
    /// the client takes to read it: a new connection waits rather than cut
    /// it off, and takes the place once it has all gone and the connection
    /// is idle.
    #[tokio::test]
    async fn an_answer_still_going_out_keeps_its_place() {
        // An in-memory pipe holding 64 KiB: what the client has not read
        // stays on the server's side, whatever an OS's sockets would buffer
        // (Windows' loopback takes a whole 64 MiB answer).
        const SIZE: usize = 8 << 20;
        let places = Places::new(1);
        let (mut client, stream) = tokio::io::duplex(64 << 10);
        let picture = Bytes::from(vec![b'x'; SIZE]);
        let answer = move |_| {
            let picture = picture.clone();
            async move { Response::new(Body::new(picture)) }
        };
        let place = places.admit().await;
        tokio::spawn(connection(builder(), stream, place, WAIT, answer));
        client
            .write_all(b"GET /screenshot HTTP/1.1\r\nhost: x\r\n\r\n")
            .await
            .unwrap();
        let mut read = vec![0; 1 << 16];
        let mut answered = client.read(&mut read).await.unwrap();
        let head = loop {
            if let Some(at) = read[..answered].windows(4).position(|w| w == b"\r\n\r\n") {
                break at + 4;
            }
            answered += client.read(&mut read[answered..]).await.unwrap();
        };
        let mut body = answered - head;

        let waiting = tokio::spawn({
            let places = Arc::clone(&places);
            async move { places.admit().await }
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!waiting.is_finished(), "the answer is still going out");
        while body < SIZE {
            let n = client.read(&mut read).await.unwrap();
            assert!(n > 0, "the answer was cut off at {body} of {SIZE} bytes");
            body += n;
        }
        assert_eq!(body, SIZE);
        tokio::time::timeout(WAIT, waiting).await.unwrap().unwrap();
        assert!(closed(&mut client).await, "idle once sent, it gave way");
    }

    /// A client that asked and then takes nothing of the answer keeps its
    /// place for `SEND_WAIT` and no longer: an answer waiting to go out
    /// keeps a place from being idle, so unbounded it would never be free,
    /// and as many such clients as there are places would lock out everyone.
    #[tokio::test(start_paused = true)]
    async fn a_client_that_stops_reading_loses_its_place() {
        let places = Places::new(1);
        let (mut client, stream) = tokio::io::duplex(64 << 10);
        let picture = Bytes::from(vec![b'x'; 1 << 20]);
        let answer = move |_| {
            let picture = picture.clone();
            async move { Response::new(Body::new(picture)) }
        };
        let place = places.admit().await;
        let serving = tokio::spawn(connection(builder(), stream, place, WAIT, answer));
        client
            .write_all(b"GET /screenshot HTTP/1.1\r\nhost: x\r\n\r\n")
            .await
            .unwrap();
        // The answer has begun: from here the client takes no more of it.
        client.read_exact(&mut [0; 16]).await.unwrap();
        let asked = tokio::time::Instant::now();
        let _next = tokio::time::timeout(SEND_WAIT * 2, places.admit())
            .await
            .expect("the place never came back");
        let waited = asked.elapsed();
        assert!(
            waited >= SEND_WAIT && waited < SEND_WAIT + WAIT,
            "the place came back after {waited:?}"
        );
        serving.await.unwrap();
    }

    /// A request let in under a token that is reset while it still waits
    /// (here for its body, as it would for a call slot) works no computer:
    /// it is refused as the old token is. The gateway asks for a body only
    /// once the token passed, so `100 Continue` shows the request was let in.
    #[tokio::test]
    async fn a_request_still_waiting_when_the_token_is_reset_is_refused() {
        let gateway = start(|_| {}).await;
        let addr = gateway.addr();
        let call = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "screenshot", "arguments": { "computer": "x" } },
        })
        .to_string();
        for (path, body) in [
            ("/v1/computers/x/tools/screenshot", "{}".to_string()),
            ("/mcp", call),
        ] {
            let mut stream = TcpStream::connect(addr).await.unwrap();
            let head = format!(
                "POST {path} HTTP/1.1\r\nhost: {addr}\r\nauthorization: Bearer {TOKEN}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nexpect: 100-continue\r\nconnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).await.unwrap();
            let mut interim = Vec::new();
            while !interim.ends_with(b"\r\n\r\n") {
                let byte = tokio::time::timeout(WAIT, stream.read_u8()).await;
                interim.push(byte.unwrap().unwrap());
            }
            assert!(interim.starts_with(b"HTTP/1.1 100"), "{path} was let in");
            gateway
                .set_token("another-token-of-the-test".into())
                .unwrap();
            stream.write_all(body.as_bytes()).await.unwrap();
            let mut answer = Vec::new();
            tokio::time::timeout(WAIT, stream.read_to_end(&mut answer))
                .await
                .unwrap()
                .unwrap();
            assert!(answer.starts_with(b"HTTP/1.1 401"), "{path}");
            gateway.set_token(TOKEN.into()).unwrap();
        }
        gateway.stop().await;
    }

    /// A connection kept open is asked for the token with every request,
    /// and ends with the gateway: an agent that connected before the owner
    /// reset the token, or turned agent access off, gets no further.
    #[tokio::test]
    async fn a_connection_kept_open_follows_the_token_and_ends_with_the_gateway() {
        /// One request on `stream`, left open, and its answer's status.
        async fn ask(stream: &mut TcpStream, addr: SocketAddr) -> u16 {
            let request = format!(
                "GET /v1/computers HTTP/1.1\r\nhost: {addr}\r\nauthorization: Bearer {TOKEN}\r\n\r\n"
            );
            stream.write_all(request.as_bytes()).await.unwrap();
            let mut answer = Vec::new();
            while !answer.ends_with(b"\r\n\r\n") {
                answer.push(stream.read_u8().await.unwrap());
            }
            let head = String::from_utf8_lossy(&answer).to_ascii_lowercase();
            let length = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .and_then(|length| length.trim().parse::<usize>().ok())
                .unwrap_or(0);
            stream.read_exact(&mut vec![0; length]).await.unwrap();
            head.split_whitespace()
                .nth(1)
                .and_then(|status| status.parse().ok())
                .unwrap_or(0)
        }
        let gateway = start(|_| {}).await;
        let addr = gateway.addr();
        let mut stream = TcpStream::connect(addr).await.unwrap();
        assert_eq!(ask(&mut stream, addr).await, 200);
        gateway
            .set_token("another-token-of-the-test".into())
            .unwrap();
        assert_eq!(ask(&mut stream, addr).await, 401);
        gateway.stop().await;
        assert!(closed(&mut stream).await);
    }

    /// A request that names another host in its target, or carries two
    /// Hosts or two tokens, is refused though one of them is right; and a
    /// body that declares no length is cut off at the limit like one that
    /// does.
    #[tokio::test]
    async fn a_request_saying_two_things_is_refused_and_no_body_is_unbounded() {
        let gateway = start(|options| options.max_body = 1024).await;
        let addr = gateway.addr();
        let token = format!("authorization: Bearer {TOKEN}\r\n");
        let get = |target: &str, headers: &str| {
            format!("GET {target} HTTP/1.1\r\n{headers}connection: close\r\n\r\n")
        };
        let host = format!("host: {addr}\r\n");
        let elsewhere = format!("http://evil.example:{}/v1/computers", addr.port());
        for (request, refused) in [
            (get(&elsewhere, &format!("{host}{token}")), 403),
            (get("/v1/computers", &format!("{host}{host}{token}")), 400),
            (
                get(
                    "/v1/computers",
                    &format!("{host}{token}authorization: Bearer no\r\n"),
                ),
                401,
            ),
        ] {
            assert_eq!(answered(addr, request.clone()).await, refused, "{request}");
        }
        let chunked = format!(
            "POST /mcp HTTP/1.1\r\n{host}{token}transfer-encoding: chunked\r\nconnection: close\r\n\r\n1000\r\n{}\r\n0\r\n\r\n",
            "x".repeat(0x1000)
        );
        assert_eq!(answered(addr, chunked).await, 413);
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
