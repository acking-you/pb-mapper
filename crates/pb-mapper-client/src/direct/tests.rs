use super::{
    binding,
    conn::DirectConn,
    consumer::{Consumer, DataPath, PUNCH_BUDGET, Prepared},
    endpoint::{Arrival, InterfaceSource, Network, Role},
    lan::{Assessment, Interface, Interfaces},
    memory::{
        COOLDOWN_INITIAL, COOLDOWN_MAX, Cooldown, DirectMemory, MAX_SERVICES, PauseScope,
        SharedPauses,
    },
    tcp,
};
use crate::{
    diagnostics::{
        ByteCount, CongestionControl, Diagnostics, FallbackReason, InterfaceTier, LanEvidence,
        LanTcpMiss, LinkKind, StunOutcome, TunnelEventKind,
    },
    endpoint::RelayEndpoint,
    relay::RelayTransport,
    sdk::{
        Client, ConnectOptions, Connection, LanTransport, PathPolicy, PortMapping, RegisterOptions,
        RegisterRequest, Registration, Transport,
    },
    test_relay::TestRelay,
};
use pb_mapper_core::config::ResolvedAddrs;
use pb_mapper_protocol::direct::*;
use pb_mapper_server::DirectServerConfig;
use std::{io, net::SocketAddr, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    time::Instant,
};
use tokio_util::task::AbortOnDropHandle;
use uni_stream::stream::{StreamProvider, TcpStreamProvider};

/// A loopback relay that offers direct, with a share of a local TCP backend
/// on it.
struct Share {
    client: Client,
    registration: Registration,
    backend: TcpListener,
    relay: TestRelay,
}

impl Share {
    async fn start(key: &str, lan_tcp: bool) -> Self {
        let relay = TestRelay::start(
            &format!("direct-{key}"),
            Some(DirectServerConfig {
                listen: "127.0.0.1:0".parse().unwrap(),
                advertise: "127.0.0.1:0".parse().unwrap(),
            }),
        )
        .await;
        let backend = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = Client::from_credential(relay.addr.to_string(), relay.credential, false, None);
        let registration = client
            .register_with_options(
                RegisterRequest {
                    key: key.into(),
                    local_addr: backend.local_addr().unwrap().to_string(),
                    transport: Transport::Tcp,
                    codec: true,
                    force_namespace: false,
                },
                RegisterOptions {
                    allow_direct: true,
                    lan_tcp,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        registration
            .wait_ready_timeout(Duration::from_secs(5))
            .await
            .unwrap();
        Self {
            client,
            registration,
            backend,
            relay,
        }
    }

    /// A consumer of the share over `network`, asking for `lan_transport`.
    fn consumer(
        &self,
        network: Arc<Network>,
        diagnostics: Diagnostics,
        lan_transport: LanTransport,
    ) -> Arc<Consumer> {
        let consumer = Consumer::new(
            RelayEndpoint::fixed(ResolvedAddrs::from(self.relay.addr)),
            self.relay.credential,
            None,
            false,
            true,
            diagnostics,
            crate::direct_policy::DirectPolicy {
                port_mapping: PortMapping::Off,
                lan_first: true,
                lan_transport,
                lan_tcp: false,
                congestion: CongestionControl::Cubic,
            },
            PauseScope::Own,
        );
        consumer
            .network
            .set(network)
            .unwrap_or_else(|_| panic!("network already initialized"));
        consumer
    }

    /// Forward a prepared session from a local application, and check that
    /// bytes reach the backend; returns the forwarding task.
    async fn forward(&self, prepared: Prepared) -> AbortOnDropHandle<io::Result<()>> {
        let (mut service, _) = tokio::time::timeout(Duration::from_secs(1), self.backend.accept())
            .await
            .unwrap()
            .unwrap();
        let downstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local = TcpStreamProvider::from_addr(downstream.local_addr().unwrap())
            .await
            .unwrap();
        let forward =
            AbortOnDropHandle::new(tokio::spawn(prepared.forward(local, self.relay.credential)));
        let (mut application, _) = downstream.accept().await.unwrap();
        application.write_all(b"exactly once").await.unwrap();
        let mut bytes = [0; 12];
        tokio::time::timeout(Duration::from_secs(2), service.read_exact(&mut bytes))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&bytes, b"exactly once");
        service.write_all(&bytes).await.unwrap();
        application.read_exact(&mut bytes).await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(100), self.backend.accept())
                .await
                .is_err(),
            "exactly one backend connection"
        );
        forward
    }

    async fn stop(self) {
        self.registration.stop().await.unwrap();
    }
}

/// A consumer's endpoint on which this machine's loopback stands in for a
/// LAN: injected as one, its subnet holds the share's 127.0.0.1, which is
/// also what the relay's STUN sees of this end, and it holds ::1, the other
/// loopback a share on it offers TCP at. Which of the two a TCP race wins
/// is the host's to say: under WSL's mirrored networking 127.0.0.1 takes a
/// detour through the Windows host and ::1 wins.
fn lan_network() -> Arc<Network> {
    let mut network = Network::new(Role::Dial, PortMapping::Off, &Diagnostics::default()).unwrap();
    Arc::get_mut(&mut network).unwrap().interfaces =
        InterfaceSource::Fixed(Interfaces::new(vec![Interface::new(
            "lan0",
            InterfaceTier::Lan,
            [
                ("127.0.0.2".parse().unwrap(), 8),
                ("::1".parse().unwrap(), 128),
            ],
        )]));
    network
}

/// Prepare one session of `share` through `consumer`.
async fn prepare(consumer: &Arc<Consumer>, key: &str) -> Prepared {
    tokio::time::timeout(
        Duration::from_secs(8),
        consumer.prepare(key, Instant::now() + Duration::from_secs(8)),
    )
    .await
    .unwrap()
    .unwrap()
    .unwrap()
}

/// The next event of `kind` that `events` delivers.
async fn next<T>(
    events: &mut crate::diagnostics::TunnelEvents,
    kind: impl Fn(TunnelEventKind) -> Option<T>,
) -> T {
    loop {
        let event = tokio::time::timeout(Duration::from_secs(1), events.recv())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if let Some(found) = kind(event.kind) {
            return found;
        }
    }
}

/// A loopback relay, offering direct if `direct`, and a TCP backend for its
/// services that echoes the first byte of each connection.
async fn echo_relay(label: &str, direct: bool) -> (TestRelay, SocketAddr, AbortOnDropHandle<()>) {
    let relay = TestRelay::start(
        label,
        direct.then(|| DirectServerConfig {
            listen: "127.0.0.1:0".parse().unwrap(),
            advertise: "127.0.0.1:0".parse().unwrap(),
        }),
    )
    .await;
    let backend = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_addr = backend.local_addr().unwrap();
    let echo = AbortOnDropHandle::new(tokio::spawn(async move {
        loop {
            let (mut stream, _) = backend.accept().await.unwrap();
            let mut byte = [0; 1];
            stream.read_exact(&mut byte).await.unwrap();
            stream.write_all(&byte).await.unwrap();
        }
    }));
    (relay, backend_addr, echo)
}

/// Publish `backend` as `key` on `relay`, allowing direct.
async fn publish_direct(relay: &TestRelay, key: &str, backend: SocketAddr) -> Registration {
    let publisher = Client::from_credential(relay.addr.to_string(), relay.credential, false, None);
    let registration = publisher
        .register_with_options(
            RegisterRequest {
                key: key.into(),
                local_addr: backend.to_string(),
                transport: Transport::Tcp,
                codec: true,
                force_namespace: false,
            },
            RegisterOptions {
                allow_direct: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    registration
        .wait_ready_timeout(Duration::from_secs(5))
        .await
        .unwrap();
    registration
}

/// What `connect_tcp` to `key` asks for in these tests: direct first, over
/// QUIC, without a gateway.
fn direct_first() -> ConnectOptions {
    ConnectOptions {
        path: PathPolicy::Auto,
        port_mapping: PortMapping::Off,
        lan_first: true,
        lan_transport: LanTransport::Quic,
    }
}

/// `connect_tcp` to `key` through `client`, and the time to its first
/// echoed byte.
async fn connect_tcp_first_byte(client: &Client, key: &str) -> (Duration, Connection) {
    let started = Instant::now();
    let (mut stream, connection) = client.connect_tcp(key, direct_first()).await.unwrap();
    stream.write_all(b"x").await.unwrap();
    let mut byte = [0; 1];
    stream.read_exact(&mut byte).await.unwrap();
    assert_eq!(&byte, b"x");
    (started.elapsed(), connection)
}

/// The direct sessions, fallbacks and cooldown skips of `connection`.
fn direct_counts(connection: &Connection) -> (u64, u64, u64) {
    let direct = connection.diagnostics().direct.unwrap_or_default();
    (
        direct.direct_sessions,
        direct.fallbacks,
        connection.metrics().cooldown_skips,
    )
}

mod lan;
mod pauses;
mod sessions;
