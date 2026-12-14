use super::*;
use pb_mapper_client::sdk::Connection;
use std::{future::Future, pin::Pin, time::Instant};
use tokio::{net::TcpStream, sync::Mutex};
use tokio_rustls::client::TlsStream;
use tokio_util::sync::CancellationToken;

pub type Stream = TlsStream<TcpStream>;

/// A pinned, authenticated connection already admitted to the exchange.
pub struct Pipe {
    pub stream: TlsStream<TcpStream>,
    pub tunnel: Arc<Connection>,
}

impl Pipe {
    pub(super) async fn request(
        &mut self,
        request: Request,
        data: &[u8],
        session: Option<&str>,
    ) -> Result<(Response, Bytes)> {
        let stream = &mut self.stream;
        let max = match request {
            Request::List { .. } => MAX_SNAPSHOT,
            Request::Get { limit, .. } => limit as usize,
            _ => 0,
        };
        write_for(stream, request, data, session).await?;
        let Record { header, bytes, .. } =
            wire::read_header::<_, Record<Response>>(stream, Duration::from_secs(20))
                .await?
                .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))?;
        if bytes as usize > max {
            return Err(Error::Protocol);
        }
        let data = payload(stream, bytes).await?;
        if let Response::Refused { reason } = header {
            return Err(reason.into());
        }
        Ok((header, data))
    }
}

type Connect = dyn Fn() -> Pin<Box<dyn Future<Output = Result<Pipe>> + Send>> + Send + Sync;

/// Created lazily. A cancelled call drops its pipe rather than lending a
/// half-read reply to another caller. Only SSH takes an independent pipe.
pub struct Peer {
    connect: Box<Connect>,
    idle: Mutex<Option<(Pipe, Instant)>>,
    pub(super) cancel: CancellationToken,
    pub(super) ssh: parking_lot::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl Peer {
    pub fn new<F, Fut>(open: F) -> Arc<Self>
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Pipe>> + Send + 'static,
    {
        Arc::new(Self {
            connect: Box::new(move || Box::pin(open())),
            idle: Mutex::new(None),
            cancel: CancellationToken::new(),
            ssh: parking_lot::Mutex::new(None),
        })
    }

    pub fn close(&self) {
        self.cancel.cancel();
        if let Ok(mut guard) = self.idle.try_lock() {
            guard.take();
        }
        if let Some(task) = self.ssh.lock().take() {
            task.abort();
        }
    }

    pub(super) async fn open(&self) -> Result<Pipe> {
        tokio::select! {
            biased;
            () = self.cancel.cancelled() => Err(Refusal::Disabled.into()),
            result = tokio::time::timeout(Duration::from_secs(30), (self.connect)()) =>
                result.map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?,
        }
    }

    pub(super) async fn call(
        &self,
        request: Request,
        data: &[u8],
        session: Option<&str>,
    ) -> Result<(Response, Bytes)> {
        tokio::select! {
            biased;
            () = self.cancel.cancelled() => Err(Refusal::Disabled.into()),
            result = self.send(request, data, session) => result,
        }
    }

    async fn send(
        &self,
        request: Request,
        data: &[u8],
        session: Option<&str>,
    ) -> Result<(Response, Bytes)> {
        let mut idle = self.idle.lock().await;
        let (mut pipe, reused) = match idle.take() {
            Some((pipe, at)) if at.elapsed() < Duration::from_secs(45) => (pipe, true),
            _ => (self.open().await?, false),
        };
        let read = matches!(request, Request::List { .. } | Request::Get { .. });
        // The host may have retired an idle pipe. Only reads on an old
        // connection can be repeated, keeping the original session pin.
        let retry = (reused && read).then(|| request.clone());
        let mut result = pipe.request(request, data, session).await;
        if let Some(request) = retry
            && matches!(result, Err(Error::Io(_)))
        {
            drop(pipe);
            pipe = self.open().await?;
            result = pipe.request(request, data, session).await;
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
impl Drop for Peer {
    fn drop(&mut self) {
        self.close();
    }
}
