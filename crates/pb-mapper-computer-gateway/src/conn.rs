//! One connection: HTTP/1.1 over its socket, holding a place (`places`)
//! from when it is accepted. A request keeps the place busy until its
//! whole answer has gone out to the socket; a client that sends no first
//! request in time, or takes nothing of an answer for `SEND_WAIT`, is
//! closed, and one that is idle gives way when a new connection needs the
//! place.

use crate::places::{Busy, Place};
use crate::routes::Body;
use bytes::Bytes;
use hyper::body::{Frame, Incoming, SizeHint};
use hyper::rt::{Read, ReadBufCursor, Write};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response};
use hyper_util::rt::{TokioIo, TokioTimer};
use std::convert::Infallible;
use std::io::{ErrorKind, IoSlice};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};

/// A request's head after a connection's first must arrive within this,
/// idle keep-alive time included.
const HEADER_WAIT: Duration = Duration::from_secs(30);
/// A client may take nothing of an answer this long before it is closed.
const SEND_WAIT: Duration = Duration::from_secs(60);

/// An answer's body: its request counts as under way, and its connection
/// keeps its place, until hyper has taken all of it and dropped it.
struct Answer {
    body: Body,
    _busy: Busy,
}

impl hyper::body::Body for Answer {
    type Data = Bytes;
    type Error = <Body as hyper::body::Body>::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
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
pub(crate) fn builder() -> http1::Builder {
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
pub(crate) async fn connection<S, A, F>(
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
