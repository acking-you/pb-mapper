//! Expose one already running SSH service. The protocol has no address or
//! port argument. End-to-end SSH authentication is still the user's.
use super::*;
use ring::digest::{SHA256, digest};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional},
    net::{TcpListener, TcpStream},
    sync::Semaphore,
};
use tokio_util::sync::CancellationToken;

const TTL: u64 = 30;

#[derive(serde::Serialize)]
pub struct Tunnel {
    pub host: &'static str,
    pub port: u16,
    pub connect_within_secs: u64,
}

impl<C: Connector> Peer<C> {
    pub(super) async fn open_ssh(&self, session: Option<&str>) -> Result<Tunnel> {
        if self
            .ssh
            .lock()
            .as_ref()
            .is_some_and(|task| !task.is_finished())
        {
            return Err(Refusal::Busy.into());
        }
        let mut pipe = self.open().await?;
        pipe.channel.upgrade_ssh(session).await?;
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
        let port = listener.local_addr()?.port();
        let mut current = self.ssh.lock();
        if self.cancel.is_cancelled() {
            return Err(Refusal::Disabled.into());
        }
        if current.as_ref().is_some_and(|task| !task.is_finished()) {
            return Err(Refusal::Busy.into());
        }
        *current = Some(tokio::spawn(async move {
            // Move the whole pipe into the task to keep the tunnel alive.
            let mut connection = pipe;
            let remote = &mut connection.channel.stream;
            // Buffer the banner first. A closed host will also retire a
            // listener that has not yet accepted a local SSH client.
            let mut banner = Vec::with_capacity(256);
            let wait = async {
                let mut buffer = [0u8; 1024];
                loop {
                    tokio::select! {
                        accepted = listener.accept() => return accepted,
                        n = remote.read(&mut buffer) => {
                            let n = n?;
                            if n == 0 || banner.len() + n > 64 * 1024 {
                                return Err(io::ErrorKind::InvalidData.into());
                            }
                            banner.extend_from_slice(&buffer[..n]);
                        }
                    }
                }
            };
            if let Ok(Ok((mut local, _))) =
                tokio::time::timeout(Duration::from_secs(TTL), wait).await
            {
                drop(listener);
                if local.write_all(&banner).await.is_ok() {
                    let _ = copy_bidirectional(&mut local, remote).await;
                }
            }
        }));
        Ok(Tunnel {
            host: "127.0.0.1",
            port,
            connect_within_secs: TTL,
        })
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

impl<S: AsyncRead + AsyncWrite + Unpin> Channel<S> {
    async fn upgrade_ssh(&mut self, session: Option<&str>) -> Result<()> {
        match self.request(&Request::Ssh, &[], session).await?.0 {
            Response::Ssh => Ok(()),
            _ => Err(Error::Protocol),
        }
    }

    async fn profile(&mut self, fingerprint: String, session: Option<&str>) -> Result<SshProfile> {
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
        let (listening, login) = if echo.is_some() {
            match self.request(&Request::SshInfo, &[], Some(&id)).await?.0 {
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
        Ok(SshProfile {
            fingerprint,
            session: id,
            login,
            listening,
        })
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
    /// Inspect once, on an authenticated pipe. No authorization is cached.
    pub async fn ssh_profile(&self) -> Result<SshProfile> {
        let (peer, session) = match self {
            Self::Remote(peer) => (peer, None),
            Self::Scoped(peer, id) => (peer, Some(id.as_ref())),
            Self::Host(_) => return Err(Refusal::Invalid.into()),
        };
        tokio::select! {
            biased;
            () = peer.cancel.cancelled() => Err(Refusal::Disabled.into()),
            result = async {
                let mut pipe = peer.open().await?;
                let fingerprint = pipe.fingerprint()?;
                pipe.channel.profile(fingerprint, session).await
            } => result,
        }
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
    let mut ssh = TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port)).await?;
    let mut banner = [0u8; 8];
    ssh.read_exact(&mut banner).await?;
    if &banner != b"SSH-2.0-" {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(ssh)
}

pub(super) async fn bridge<S: AsyncRead + AsyncWrite + Unpin>(
    channel: &mut Channel<S>,
    slots: Option<&Semaphore>,
) -> Result<()> {
    bridge_to(channel, slots, 22).await
}

async fn bridge_to<S: AsyncRead + AsyncWrite + Unpin>(
    channel: &mut Channel<S>,
    slots: Option<&Semaphore>,
    port: u16,
) -> Result<()> {
    let Some(slots) = slots else {
        return channel.refuse(Refusal::Disabled).await;
    };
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
        let ((), result) = tokio::join!(legacy, controller.profile(String::new(), None));
        let profile = result.unwrap();
        assert!(profile.listening && profile.login.is_none());
    }

    /// Preserve the server identification and arbitrary binary data in both directions.
    #[tokio::test]
    async fn ssh_upgrade_preserves_the_banner_and_both_streams() {
        let ssh = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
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
        let ((), (), result) =
            tokio::join!(backend, local, bridge_to(&mut host, Some(&slots), port));
        result.unwrap();
    }
}
