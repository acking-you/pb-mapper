//! Expose one already running SSH service. The protocol has no address or
//! port argument. End-to-end SSH authentication is still the user's.
use super::*;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional},
    net::{TcpListener, TcpStream},
};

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
        let (Response::Ssh, _) = pipe.request(&Request::Ssh, &[], session).await? else {
            return Err(Error::Protocol);
        };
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
    enabled: bool,
) -> Result<()> {
    bridge_to(channel, enabled, 22).await
}

async fn bridge_to<S: AsyncRead + AsyncWrite + Unpin>(
    channel: &mut Channel<S>,
    enabled: bool,
    port: u16,
) -> Result<()> {
    if !enabled {
        return channel
            .write(
                Response::Refused {
                    reason: Refusal::Disabled,
                },
                &[],
                None,
            )
            .await;
    }
    let Ok(Ok(mut ssh)) = tokio::time::timeout(Duration::from_secs(3), server(port)).await else {
        return channel
            .write(
                Response::Refused {
                    reason: Refusal::SshUnavailable,
                },
                &[],
                None,
            )
            .await;
    };
    channel.write(Response::Ssh, &[], None).await?;
    let stream = &mut channel.stream;
    stream.write_all(b"SSH-2.0-").await?;
    stream.flush().await?;
    copy_bidirectional(stream, &mut ssh).await?;
    Ok(())
}

/// An SSH service keeps its identification line, receives the client's
/// bytes unmodified and can return binary data after the upgrade.
#[cfg(test)]
mod tests {
    use super::*;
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
        let ((), (), result) = tokio::join!(backend, local, bridge_to(&mut host, true, port));
        result.unwrap();
    }
}
