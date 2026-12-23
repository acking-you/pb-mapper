use super::*;
use pb_mapper_client::sdk::Connection;
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};
use tokio::{net::TcpStream, sync::Mutex};
use tokio_rustls::client::TlsStream;
use tokio_util::sync::CancellationToken;

pub type Stream = TlsStream<TcpStream>;

/// A pinned, authenticated connection already admitted to the exchange.
pub struct Pipe {
    pub(super) channel: Channel<Stream>,
    _tunnel: Arc<Connection>,
}

impl Pipe {
    pub fn new(stream: Stream, tunnel: Arc<Connection>) -> Self {
        Self {
            channel: Channel::new(stream),
            _tunnel: tunnel,
        }
    }
}

/// A reply, its payload and the session it echoed.
type Reply = (Response, Bytes, Option<String>);

impl<S: AsyncRead + AsyncWrite + Unpin> Channel<S> {
    pub(super) async fn request(
        &mut self,
        request: &Request<&str>,
        data: &[u8],
        session: Option<&str>,
    ) -> Result<(Response, Bytes)> {
        let (reply, data, _) = self.request_with_session(request, data, session).await?;
        Ok((reply, data))
    }

    pub(super) async fn request_with_session(
        &mut self,
        request: &Request<&str>,
        data: &[u8],
        session: Option<&str>,
    ) -> Result<Reply> {
        let max = match request {
            Request::List { .. } => MAX_SNAPSHOT,
            Request::Get { limit, .. } => *limit as usize,
            _ => 0,
        };
        self.write(request, data, session).await?;
        let Record {
            header,
            bytes,
            session,
        } = self
            .read::<Response>(Duration::from_secs(20))
            .await?
            .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))?;
        if bytes as usize > max {
            return Err(Error::Protocol);
        }
        let data = self.payload(bytes).await?;
        if let Response::Refused { reason } = header {
            return Err(reason.into());
        }
        Ok((header, data, session))
    }
}

/// The caller supplies the authenticated upgrade for its protocol.
/// The future can borrow the invitation and is never boxed.
pub trait Connector: Send + Sync + 'static {
    fn connect(&self) -> impl Future<Output = Result<Pipe>> + Send;
}

/// Created lazily. A cancelled call drops its pipe rather than lending a
/// half-read reply to another caller. Only SSH takes an independent pipe.
pub struct Peer<C: Connector> {
    connector: C,
    idle: Mutex<Option<(Pipe, Instant)>>,
    pub(super) cancel: CancellationToken,
    pub(super) ssh: Mutex<Option<Box<ssh::Mapping<C>>>>,
    /// What the last list said of the clipboard.
    pub(super) clipboard: AtomicBool,
}

impl<C: Connector> Peer<C> {
    pub fn new(connector: C) -> Arc<Self> {
        Arc::new(Self {
            connector,
            idle: Mutex::new(None),
            cancel: CancellationToken::new(),
            ssh: Mutex::new(None),
            clipboard: AtomicBool::new(false),
        })
    }

    pub fn close(&self) {
        self.cancel.cancel();
        if let Ok(mut guard) = self.idle.try_lock() {
            guard.take();
        }
        if let Ok(mut guard) = self.ssh.try_lock() {
            guard.take();
        }
    }

    pub(super) async fn open(&self) -> Result<Pipe> {
        tokio::select! {
            biased;
            () = self.cancel.cancelled() => Err(Refusal::Disabled.into()),
            result = tokio::time::timeout(Duration::from_secs(30), self.connector.connect()) =>
                result.map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?,
        }
    }

    pub(super) async fn call(
        &self,
        request: &Request<&str>,
        data: &[u8],
        session: Option<&str>,
    ) -> Result<(Response, Bytes)> {
        tokio::select! {
            biased;
            () = self.cancel.cancelled() => Err(Refusal::Disabled.into()),
            result = self.send(request, data, session) => {
                let (reply, data, echo) = result?;
                if let Request::List { since } = request {
                    self.clipboard.store(since.is_some() && echo.is_some(), Ordering::Relaxed);
                }
                Ok((reply, data))
            }
        }
    }

    async fn send(
        &self,
        request: &Request<&str>,
        data: &[u8],
        session: Option<&str>,
    ) -> Result<Reply> {
        let mut idle = self.idle.lock().await;
        let (mut pipe, reused) = match idle.take() {
            Some((pipe, at)) if at.elapsed() < Duration::from_secs(45) => (pipe, true),
            _ => (self.open().await?, false),
        };
        let read = matches!(request, Request::List { .. } | Request::Get { .. });
        // The host may have retired an idle pipe. Only reads on an old
        // connection can be repeated, keeping the original session pin.
        let mut result = pipe
            .channel
            .request_with_session(request, data, session)
            .await;
        if reused && read && matches!(result, Err(Error::Io(_))) {
            drop(pipe);
            pipe = self.open().await?;
            result = pipe
                .channel
                .request_with_session(request, data, session)
                .await;
        }
        if result.is_ok() || matches!(result, Err(Error::Refused(_))) {
            if !self.cancel.is_cancelled() {
                *idle = Some((pipe, Instant::now()));
            }
        } else if !read {
            return Err(Error::Uncertain);
        }
        result
    }
}
impl<C: Connector> Drop for Peer<C> {
    fn drop(&mut self) {
        self.close();
    }
}
