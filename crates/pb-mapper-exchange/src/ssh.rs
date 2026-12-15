//! Expose one already running SSH service. The protocol has no address or
//! port argument. End-to-end SSH authentication is still the user's.
use super::*;
use pb_mapper_core::timeout::RetryBackoff;
use ring::digest::{SHA256, digest};
use std::{net::Ipv4Addr, num::NonZeroU16, sync::Weak};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional},
    net::{TcpListener, TcpStream},
    sync::{Semaphore, SemaphorePermit, mpsc, oneshot},
    task::JoinSet,
};
use tokio_util::{sync::CancellationToken, task::AbortOnDropHandle};

const MAX_STREAMS: usize = 4;
const LEGACY_POLL: Duration = Duration::from_secs(5);
// Keep the control pipe alive across the forwarding layer's idle timeout.
// No SSH connection or room snapshot is needed for a heartbeat.
const WATCH_INTERVAL: Duration = Duration::from_secs(15);

#[derive(Debug, serde::Serialize)]
pub struct Tunnel {
    pub host: &'static str,
    pub port: u16,
    /// Compatibility with the one-use API. Zero means no connect deadline.
    pub connect_within_secs: u64,
}

/// The room has separate budgets for waiting controllers, active SSH
/// streams and ordinary exchange requests. Idle mappings never dial sshd.
pub(super) struct Access {
    pub login: parking_lot::RwLock<Option<String>>,
    streams: Semaphore,
    observers: Semaphore,
}

impl Access {
    pub(super) fn new() -> Self {
        Self {
            login: Default::default(),
            streams: Semaphore::new(MAX_STREAMS),
            observers: Semaphore::new(8),
        }
    }

    pub(super) async fn info<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        channel: &mut Channel<S>,
        session: &str,
        watch: bool,
        request: SemaphorePermit<'_>,
    ) -> Result<()> {
        // A profile or rebind is an ordinary bounded request. It must
        // succeed even when all observers belong to live mappings.
        let _permit = if watch {
            let Ok(observer) = self.observers.try_acquire() else {
                return channel.refuse(Refusal::Busy).await;
            };
            drop(request);
            observer
        } else {
            request
        };
        let listening = listening().await;
        let response = Response::SshInfo {
            listening,
            login: self.login.read().clone(),
        };
        if !watch || !listening {
            return channel.write(response, &[], None).await;
        }
        // The owner, room and grant cancellation paths all drop this pipe.
        channel.write(response, &[], Some(session)).await?;
        while let Ok(0) = channel.stream.read_u8().await {}
        Ok(())
    }

    pub(super) async fn bridge<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        channel: &mut Channel<S>,
    ) -> Result<()> {
        bridge_to(channel, &self.streams, 22).await
    }
}

/// A controller, its selected exchange and the full peer certificate pin.
/// Neither a local port nor a ProxyCommand keeps the controller alive.
pub struct SshRoute<C: Connector> {
    peer: Weak<Peer<C>>,
    session: Arc<str>,
    fingerprint: String,
}

impl<C: Connector> SshRoute<C> {
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    pub fn controller_alive(&self) -> bool {
        self.peer
            .upgrade()
            .is_some_and(|peer| !peer.cancel.is_cancelled())
    }

    fn target(&self) -> Result<Endpoint<C>> {
        let peer = self.peer.upgrade().ok_or(Refusal::Disabled)?;
        Ok(Endpoint::Scoped(peer, self.session.clone()))
    }

    /// A route is a pin only. Every client needs fresh admission.
    pub async fn connect(&self) -> Result<SshStream> {
        self.target()?.ssh_stream(&self.fingerprint).await
    }
}

pub(super) struct Mapping<C: Connector> {
    route: Arc<SshRoute<C>>,
    local: LocalPort,
}

struct Rebind {
    listener: TcpListener,
    ready: oneshot::Sender<()>,
}

struct LocalPort {
    port: u16,
    replace: mpsc::Sender<Rebind>,
    worker: AbortOnDropHandle<()>,
}

impl LocalPort {
    async fn bind(port: Option<NonZeroU16>) -> Result<TcpListener> {
        let port = port.map_or(0, NonZeroU16::get);
        TcpListener::bind((Ipv4Addr::LOCALHOST, port))
            .await
            .map_err(|source| Error::LocalPort { port, source })
    }

    async fn change_port(&mut self, port: Option<NonZeroU16>) -> Result<()> {
        if let Some(port) = port
            && self.port != port.get()
        {
            // Bind first. A conflict leaves the old command and all
            // established connections intact. Acknowledge after the old
            // listener has closed, so the caller can reuse it immediately.
            let listener = Self::bind(Some(port)).await?;
            let (ready, applied) = oneshot::channel();
            self.replace
                .send(Rebind { listener, ready })
                .await
                .map_err(|_| Refusal::Disabled)?;
            self.port = port.get();
            applied.await.map_err(|_| Refusal::Disabled)?;
        }
        Ok(())
    }

    fn tunnel(&self) -> Tunnel {
        Tunnel {
            host: "127.0.0.1",
            port: self.port,
            connect_within_secs: 0,
        }
    }

    fn start<F, T>(
        listener: TcpListener,
        ended: impl Future<Output = ()> + Send + 'static,
        connect: F,
    ) -> Result<Self>
    where
        F: Fn(TcpStream) -> T + Send + 'static,
        T: Future<Output = ()> + Send + 'static,
    {
        let port = listener.local_addr()?.port();
        let (replace, updates) = mpsc::channel(1);
        let worker = AbortOnDropHandle::new(tokio::spawn(serve(listener, updates, ended, connect)));
        Ok(Self {
            port,
            replace,
            worker,
        })
    }
}

// A temporary shortage of file descriptors must not terminate working
// SSH sessions. The caller can cancel the wait on rebind or revocation.
async fn accept(listener: &TcpListener) -> TcpStream {
    let mut backoff = RetryBackoff::default();
    loop {
        match listener.accept().await {
            Ok((stream, _)) => return stream,
            Err(e) if e.kind() == io::ErrorKind::ConnectionAborted => continue,
            Err(_) => tokio::time::sleep(backoff.next_delay()).await,
        }
    }
}

/// One accept loop for this sharing session. Changing the listening port
/// does not drop established streams. Losing the grant drops them all.
async fn serve<F, T>(
    mut listener: TcpListener,
    mut updates: mpsc::Receiver<Rebind>,
    ended: impl Future<Output = ()>,
    connect: F,
) where
    F: Fn(TcpStream) -> T,
    T: Future<Output = ()> + Send + 'static,
{
    let mut streams = JoinSet::new();
    tokio::pin!(ended);
    loop {
        tokio::select! {
            biased;
            () = &mut ended => return,
            next = updates.recv() => match next {
                Some(next) => {
                    listener = next.listener;
                    let _ = next.ready.send(());
                }
                None => return,
            },
            _ = streams.join_next(), if !streams.is_empty() => {},
            local = accept(&listener) => {
                if streams.len() < MAX_STREAMS {
                    streams.spawn(connect(local));
                }
            }
        }
    }
}

/// A session echo on SshInfo offers a dedicated lifetime signal. Older hosts
/// instead answer their existing revision query on the pooled control pipe.
enum Watch {
    Attached(Box<Pipe>),
    Legacy(u64),
}

impl Watch {
    async fn ended<C: Connector>(self, route: Arc<SshRoute<C>>) {
        match self {
            Self::Attached(mut pipe) => {
                let stream = &mut pipe.channel.stream;
                // An EOF or any reply ends the grant. Only the negotiated
                // watch accepts these bytes, never an SSH data stream.
                while tokio::time::timeout(WATCH_INTERVAL, stream.read_u8())
                    .await
                    .is_err()
                {
                    if stream.write_u8(0).await.is_err() || stream.flush().await.is_err() {
                        return;
                    }
                }
            }
            Self::Legacy(mut revision) => loop {
                tokio::time::sleep(LEGACY_POLL).await;
                let Ok(target) = route.target() else { return };
                // When the legacy host and its relay disappear together, do
                // not keep a stale listener through a full reconnect cycle.
                let check = target.snapshot(Some(revision));
                match tokio::time::timeout(LEGACY_POLL, check).await {
                    Ok(Ok(None)) => {}
                    Ok(Ok(Some(snapshot)))
                        if snapshot.ssh && snapshot.session == route.session.as_ref() =>
                    {
                        revision = snapshot.revision;
                    }
                    _ => return,
                }
            },
        }
    }
}

/// The certificate name is stable across new rooms. The session is not.
/// A command or a known_hosts entry must never contain an invitation.
#[derive(Debug, serde::Serialize)]
pub struct SshProfile {
    pub fingerprint: String,
    pub session: String,
    pub login: Option<String>,
    pub listening: bool,
}

impl Pipe {
    fn fingerprint(&self) -> Result<String> {
        let leaf = self
            .channel
            .stream
            .get_ref()
            .1
            .peer_certificates()
            .and_then(|chain| chain.first())
            .ok_or(Refusal::IdentityChanged)?;
        Ok(data_encoding::HEXLOWER.encode(digest(&SHA256, leaf.as_ref()).as_ref()))
    }
}

#[derive(Clone, Copy)]
enum Inspection<'a> {
    Profile,
    Map { live_session: Option<&'a str> },
}

impl Inspection<'_> {
    fn needs_watch(self, id: &str) -> bool {
        matches!(self, Self::Map { live_session } if live_session != Some(id))
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> Channel<S> {
    async fn upgrade_ssh(&mut self, session: Option<&str>) -> Result<()> {
        match self.request(&Request::Ssh, &[], session).await?.0 {
            Response::Ssh => Ok(()),
            _ => Err(Error::Protocol),
        }
    }

    async fn profile(
        &mut self,
        fingerprint: String,
        session: Option<&str>,
        inspection: Inspection<'_>,
    ) -> Result<(SshProfile, Option<u64>)> {
        let (Response::Snapshot, data, echo) = self
            .request_with_session(&Request::List { since: None }, &[], session)
            .await?
        else {
            return Err(Error::Protocol);
        };
        let snapshot = parse_snapshot(&data)?;
        if !snapshot.ssh {
            return Err(Refusal::Disabled.into());
        }
        let id = snapshot.session;
        if session.is_some_and(|pin| pin != id) || echo.as_deref().is_some_and(|pin| pin != id) {
            return Err(Refusal::Conflict.into());
        }
        let mut poll_since = Some(snapshot.revision);
        let (listening, login) = if echo.is_some() {
            let watch = inspection.needs_watch(&id);
            let (reply, _, observed) = self
                .request_with_session(&Request::SshInfo { watch }, &[], Some(&id))
                .await?;
            if let Some(observed) = observed {
                if observed != id {
                    return Err(Refusal::Conflict.into());
                }
                poll_since = None;
            }
            match reply {
                Response::SshInfo { listening, login }
                    if login.as_deref().is_none_or(valid_login) =>
                {
                    (listening, login)
                }
                _ => return Err(Error::Protocol),
            }
        } else {
            // v1 hosts have no account hint. Probe the existing upgrade on
            // this same pipe, then drop it without opening a local listener.
            match self.upgrade_ssh(Some(&id)).await {
                Ok(()) => (true, None),
                Err(Error::Refused(Refusal::SshUnavailable)) => (false, None),
                Err(error) => return Err(error),
            }
        };
        Ok((
            SshProfile {
                fingerprint,
                session: id,
                login,
                listening,
            },
            poll_since,
        ))
    }
}

impl<C: Connector> Peer<C> {
    async fn inspect(
        &self,
        session: Option<&str>,
        inspection: Inspection<'_>,
    ) -> Result<(SshProfile, Option<Watch>)> {
        tokio::select! {
            biased;
            () = self.cancel.cancelled() => Err(Refusal::Disabled.into()),
            result = async {
                let mut pipe = self.open().await?;
                let fingerprint = pipe.fingerprint()?;
                let (profile, poll) = pipe.channel.profile(fingerprint, session, inspection).await?;
                let watch = inspection.needs_watch(&profile.session).then(|| match poll {
                    None => Watch::Attached(Box::new(pipe)),
                    Some(revision) => Watch::Legacy(revision),
                });
                Ok((profile, watch))
            } => result,
        }
    }
}

/// The admitted TLS stream still owns the underlying connection and
/// observes cancellation even after a local CLI has taken over the pipe.
pub struct SshStream {
    pipe: Pipe,
    cancel: CancellationToken,
}

impl SshStream {
    pub async fn bridge<S: AsyncRead + AsyncWrite + Unpin>(mut self, local: &mut S) -> Result<()> {
        tokio::select! {
            biased;
            () = self.cancel.cancelled() => Err(Refusal::Disabled.into()),
            result = copy_bidirectional(local, &mut self.pipe.channel.stream) => {
                result?;
                Ok(())
            }
        }
    }
}

impl<C: Connector> Endpoint<C> {
    fn remote(&self) -> Result<(&Arc<Peer<C>>, Option<&str>)> {
        match self {
            Self::Remote(peer) => Ok((peer, None)),
            Self::Scoped(peer, id) => Ok((peer, Some(id.as_ref()))),
            Self::Host(_) => Err(Refusal::Invalid.into()),
        }
    }

    /// Inspect once, on an authenticated pipe. No authorization is cached.
    pub async fn ssh_profile(&self) -> Result<SshProfile> {
        let (peer, session) = self.remote()?;
        Ok(peer.inspect(session, Inspection::Profile).await?.0)
    }

    /// Name the machine and sharing session to check on every future dial.
    /// A listener and a ProxyCommand use exactly the same route checks.
    pub fn ssh_route(&self, profile: &SshProfile) -> Result<Arc<SshRoute<C>>> {
        let (peer, pin) = self.remote()?;
        if pin.is_some_and(|id| id != profile.session) {
            return Err(Refusal::Conflict.into());
        }
        Ok(Arc::new(SshRoute {
            peer: Arc::downgrade(peer),
            session: profile.session.as_str().into(),
            fingerprint: profile.fingerprint.clone(),
        }))
    }

    /// Nonblocking local observation for a UI sharing its controller with
    /// an agent. A port change in progress can wait for the next refresh.
    pub fn mapped_ssh(&self) -> Result<Option<Tunnel>> {
        let Self::Scoped(peer, id) = self else {
            return Err(Refusal::Invalid.into());
        };
        let guard = peer.ssh.try_lock().map_err(|_| Refusal::Busy)?;
        Ok(guard
            .as_ref()
            .filter(|m| {
                m.route.session == *id
                    && !m.local.worker.is_finished()
                    && !peer.cancel.is_cancelled()
            })
            .map(|m| m.local.tunnel()))
    }

    /// Open a reusable loopback listener. An omitted port reuses the current
    /// mapping or asks the OS to pick a free port on the first call.
    pub async fn map_ssh(&self, port: Option<NonZeroU16>) -> Result<(Tunnel, SshProfile)> {
        let (peer, session) = self.remote()?;
        // Serialize only requests to create or change this peer's mapping.
        // Dials, files and chat never wait for a port change.
        let mut current = peer.ssh.lock().await;
        let live_session = current
            .as_ref()
            .filter(|m| !m.local.worker.is_finished())
            .map(|m| m.route.session.as_ref());
        let (profile, watch) = peer
            .inspect(session, Inspection::Map { live_session })
            .await?;
        if !profile.listening {
            return Err(Refusal::SshUnavailable.into());
        }
        if let Some(live) = current.as_mut()
            && !live.local.worker.is_finished()
            && live.route.session.as_ref() == profile.session
        {
            if live.route.fingerprint != profile.fingerprint {
                return Err(Refusal::IdentityChanged.into());
            }
            live.local.change_port(port).await?;
            return Ok((live.local.tunnel(), profile));
        }
        // If the listener ended during a refresh, never replace its
        // watch with an unobserved socket.
        let watch = watch.ok_or(Refusal::Disabled)?;
        // A new share can begin before a legacy watch notices the old
        // one ending. Release its socket before reusing the selected port.
        if let Some(stale) = current.take() {
            let worker = stale.local.worker;
            worker.abort();
            let _ = worker.await;
        }
        let listener = LocalPort::bind(port).await?;
        if peer.cancel.is_cancelled() {
            return Err(Refusal::Disabled.into());
        }
        let route = self.ssh_route(&profile)?;
        let observed = watch.ended(route.clone());
        let cancel = peer.cancel.clone();
        let ended = async move {
            tokio::select! {
                () = cancel.cancelled() => {},
                () = observed => {},
            }
        };
        let target = route.clone();
        let local = LocalPort::start(listener, ended, move |mut local| {
            let route = target.clone();
            async move {
                if let Ok(remote) = route.connect().await {
                    let _ = remote.bridge(&mut local).await;
                }
            }
        })?;
        let tunnel = local.tunnel();
        *current = Some(Box::new(Mapping { route, local }));
        Ok((tunnel, profile))
    }

    /// Each invocation must be freshly admitted. Never retarget an old
    /// command to a replacement machine or a newly enabled exchange.
    pub async fn ssh_stream(&self, fingerprint: &str) -> Result<SshStream> {
        let Self::Scoped(peer, session) = self else {
            return Err(Refusal::Invalid.into());
        };
        tokio::select! {
            biased;
            () = peer.cancel.cancelled() => Err(Refusal::Disabled.into()),
            result = async {
                let mut pipe = peer.open().await?;
                if pipe.fingerprint()? != fingerprint {
                    return Err(Refusal::IdentityChanged.into());
                }
                pipe.channel.upgrade_ssh(Some(session)).await?;
                Ok(SshStream { pipe, cancel: peer.cancel.clone() })
            } => result,
        }
    }
}

pub async fn listening() -> bool {
    probe(22).await.is_ok()
}

async fn probe(port: u16) -> io::Result<TcpStream> {
    tokio::time::timeout(Duration::from_secs(3), server(port)).await?
}

async fn server(port: u16) -> io::Result<TcpStream> {
    let mut ssh = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await?;
    let mut banner = [0u8; 8];
    ssh.read_exact(&mut banner).await?;
    if &banner != b"SSH-2.0-" {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(ssh)
}

async fn bridge_to<S: AsyncRead + AsyncWrite + Unpin>(
    channel: &mut Channel<S>,
    slots: &Semaphore,
    port: u16,
) -> Result<()> {
    let Ok(_permit) = slots.try_acquire() else {
        return channel.refuse(Refusal::Busy).await;
    };
    let Ok(mut ssh) = probe(port).await else {
        return channel.refuse(Refusal::SshUnavailable).await;
    };
    channel.write(Response::Ssh, &[], None).await?;
    let stream = &mut channel.stream;
    stream.write_all(b"SSH-2.0-").await?;
    stream.flush().await?;
    copy_bidirectional(stream, &mut ssh).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One sharing session accepts repeated clients and moves ports
    /// without interrupting an existing stream. Revocation ends both.
    #[tokio::test]
    async fn local_port_follows_the_sharing_session() {
        let stop = CancellationToken::new();
        let mut local = LocalPort::start(
            LocalPort::bind(None).await.unwrap(),
            stop.clone().cancelled_owned(),
            |mut stream| async move {
                let (mut reader, mut writer) = stream.split();
                let _ = tokio::io::copy(&mut reader, &mut writer).await;
            },
        )
        .unwrap();
        let dial = async |port| {
            let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
                .await
                .unwrap();
            client.write_u8(42).await.unwrap();
            assert_eq!(client.read_u8().await.unwrap(), 42);
            client
        };
        let first = local.tunnel().port;
        let mut ongoing = dial(first).await;
        let reserved = LocalPort::bind(None).await.unwrap();
        let chosen = reserved.local_addr().unwrap().port();
        let port = NonZeroU16::new(chosen);
        assert!(matches!(
            local.change_port(port).await,
            Err(Error::LocalPort { .. })
        ));
        drop(dial(first).await);
        drop(reserved);
        local.change_port(port).await.unwrap();
        assert_eq!(local.tunnel().port, chosen);
        assert!(
            TcpStream::connect((Ipv4Addr::LOCALHOST, first))
                .await
                .is_err()
        );
        let mut next = dial(chosen).await;
        ongoing.write_u8(7).await.unwrap();
        assert_eq!(ongoing.read_u8().await.unwrap(), 7);
        stop.cancel();
        local.worker.await.unwrap();
        assert!(
            TcpStream::connect((Ipv4Addr::LOCALHOST, chosen))
                .await
                .is_err()
        );
        assert!(ongoing.read_u8().await.is_err());
        assert!(next.read_u8().await.is_err());
    }

    /// A v1 host does not echo the session. It must see a pinned SSH
    /// upgrade, never an unknown info request or a guessed login.
    #[tokio::test]
    async fn a_legacy_host_can_still_prepare_a_connection() {
        let (local, remote) = tokio::io::duplex(4096);
        let room = Room::create(std::env::temp_dir(), true).unwrap();
        let mut controller = Channel::new(local);
        let legacy = async {
            let mut host = Channel::new(remote);
            let next = host
                .read::<Request>(Duration::from_secs(2))
                .await
                .unwrap()
                .unwrap();
            let (reply, data) = room
                .handle(Sender::Controller, next.header, &[])
                .await
                .unwrap();
            host.write(reply, &data, None).await.unwrap();
            let upgrade = host
                .read::<Request>(Duration::from_secs(2))
                .await
                .unwrap()
                .unwrap();
            assert!(matches!(upgrade.header, Request::Ssh));
            assert_eq!(upgrade.session.as_deref(), Some(room.id()));
            host.write(Response::Ssh, &[], None).await.unwrap();
        };
        let ((), result) = tokio::join!(
            legacy,
            controller.profile(String::new(), None, Inspection::Map { live_session: None })
        );
        let (profile, poll) = result.unwrap();
        assert!(poll.is_some());
        assert!(profile.listening && profile.login.is_none());
    }

    /// Preserve the server identification and arbitrary binary data in both directions.
    #[tokio::test]
    async fn ssh_upgrade_preserves_the_banner_and_both_streams() {
        let ssh = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = ssh.local_addr().unwrap().port();
        let (mut client, host) = tokio::io::duplex(2048);
        let mut host = Channel::new(host);
        let backend = async {
            let (mut connection, _) = ssh.accept().await.unwrap();
            connection.write_all(b"SSH-2.0-test\r\n").await.unwrap();
            let mut data = [0; 4];
            connection.read_exact(&mut data).await.unwrap();
            assert_eq!(data, *b"test");
            connection.write_all(&[255, 0, 1]).await.unwrap();
        };
        let local = async move {
            let header =
                wire::read_header::<_, Record<Response>>(&mut client, Duration::from_secs(2))
                    .await
                    .unwrap()
                    .unwrap();
            assert!(matches!(header.header, Response::Ssh));
            client.write_all(b"test").await.unwrap();
            client.shutdown().await.unwrap();
            let mut reply = vec![];
            client.read_to_end(&mut reply).await.unwrap();
            assert_eq!(reply, b"SSH-2.0-test\r\n\xff\x00\x01");
        };
        let slots = Semaphore::new(1);
        let ((), (), result) = tokio::join!(backend, local, bridge_to(&mut host, &slots, port));
        result.unwrap();
    }
}
