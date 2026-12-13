//! Changes to a direct setup's exit are local to the next decision.
use super::*;
use crate::network::egress::{Best, Exit};

fn route(network: &Network, interface: u32, host_route: bool) {
    let mut routes = Best::default();
    let exit = Exit {
        interface,
        next_hop: "192.0.2.1".parse().unwrap(),
    };
    routes.consider(0, 10, exit);
    if host_route {
        routes.consider(
            32,
            1,
            Exit {
                interface: 3,
                ..exit
            },
        );
    }
    network.exits.update(routes);
}

fn split_tunnel(network: &Network, gateway: u8, halves: &[u8], cost: u64) -> u64 {
    let mut routes = Best::default();
    let physical = Exit {
        interface: 7,
        next_hop: [192, 0, 2, gateway].into(),
    };
    let tunnel = Exit {
        interface: 9,
        next_hop: [198, 51, 100, 1].into(),
    };
    routes.consider(0, 10, physical);
    routes.consider_route([203, 0, 113, 1].into(), 32, 1, physical);
    if !halves.is_empty() {
        routes.consider(0, cost, tunnel);
    }
    for &half in halves {
        routes.consider_route([half, 0, 0, 0].into(), 1, cost, tunnel);
    }
    network.exits.update(routes);
    network.exits.generation()
}

#[tokio::test]
async fn route_only_change_invalidates_discovery_once() {
    let share = Share::start("refresh", false).await;
    let network = lan_network();
    let consumer = share.consumer(network.clone(), Diagnostics::default(), LanTransport::Quic);
    route(&network, 7, false);
    let baseline = network.exits.generation();
    let first = prepare(&consumer, "refresh").await;
    let actual = first.grant.consumer.candidates[0];
    let _first = share.forward(first).await;
    let stun = network.cached_stun().await;
    let host_route = split_tunnel(&network, 1, &[], 60);
    let cached = network.discover(stun, async { panic!("cache miss") }).await;
    assert_eq!(cached.stun, StunOutcome::Cached);

    // A second lookup is in flight when the exit changes again. Give it
    // a different endpoint. It must never enter the next session's grant.
    let connected = split_tunnel(&network, 1, &[0, 128], 60);
    for _ in 0..3 {
        assert_eq!(split_tunnel(&network, 1, &[128, 0], 65), connected);
    }
    let mut stale = actual;
    stale.set_port(if actual.port() == 3000 { 3001 } else { 3000 });
    let pending = network
        .discover(stun, async {
            split_tunnel(&network, 1, &[], 60);
            Some(Ok(stale))
        })
        .await;
    assert_eq!(pending.peer.candidates[0], stale);
    let next = prepare(&consumer, "refresh").await;
    assert_eq!(next.grant.consumer.candidates[0], actual);
    assert!(matches!(next.path, DataPath::Direct { .. }));
    let _next = share.forward(next).await;
    let cached = network
        .discover(stun, async { panic!("duplicate lookup") })
        .await;
    assert_eq!(cached.stun, StunOutcome::Cached);
    assert_eq!(cached.peer.candidates[0], actual);
    let disconnected = network.exits.generation();
    let moved = split_tunnel(&network, 2, &[], 60);
    assert_eq!(
        [baseline, host_route, connected, disconnected, moved],
        [0, 0, 1, 2, 3]
    );
    // Only the low half is captured. Changing the physical default
    // still invalidates a grant through the uncovered high half.
    assert_eq!(split_tunnel(&network, 2, &[0], 60), 4);
    assert_eq!(split_tunnel(&network, 1, &[0], 60), 5);
    let last = prepare(&consumer, "refresh").await;
    assert!(matches!(last.path, DataPath::Direct { .. }));
    let _last = share.forward(last).await;
    share.stop().await;
}

/// A non-local peer may never be directed at this machine's loopback.
#[tokio::test]
async fn loopback_observation_does_not_become_a_lan_peer() {
    let mut network = lan_network();
    Arc::get_mut(&mut network).unwrap().interfaces = InterfaceSource::Fixed(Interfaces::new(vec![
        Interface::new(
            "lan",
            InterfaceTier::Lan,
            [("192.0.2.2".parse().unwrap(), 24)],
        ),
        Interface::new(
            "virtual",
            InterfaceTier::Virtual,
            [("198.51.100.4".parse().unwrap(), 24)],
        ),
        Interface::new(
            "lo",
            InterfaceTier::Loopback,
            [("127.0.0.1".parse().unwrap(), 8)],
        ),
    ]));
    let observed = "127.0.0.1:54321".parse().unwrap();
    let remote = "203.0.113.4:3478".parse().unwrap();
    let found = network.discover(remote, async { Some(Ok(observed)) }).await;
    assert_eq!(found.offered_lan, 1);
    assert!(
        found
            .peer
            .candidates
            .iter()
            .all(|addr| !addr.ip().is_loopback())
    );
    assert!(found.local.public.is_empty());
    // io::ErrorKind as reported by Windows (WSAEADDRNOTAVAIL), on any OS.
    let bind = io::Error::new(
        io::ErrorKind::AddrNotAvailable,
        io::Error::from_raw_os_error(10049),
    );
    assert_eq!(
        tcp::connect_failure(&bind),
        LanTcpMiss::LocalAddressUnavailable
    );
    assert!(!tcp::Race::costly(tcp::connect_failure(&bind)));
}

#[tokio::test]
async fn mapped_endpoint_changes_recover_without_replay() {
    let share = Share::start("mapping", false).await;
    let network = lan_network();
    let diagnostics = Diagnostics::default();
    let consumer = share.consumer(network.clone(), diagnostics.clone(), LanTransport::Quic);
    route(&network, 1, false);
    let first = prepare(&consumer, "mapping").await;
    let original = first.grant.consumer.candidates[0];
    assert!(matches!(first.path, DataPath::Direct { .. }));
    let _one = share.forward(first).await;

    let mut different = original;
    different.set_port(if original.port() == 49153 {
        49154
    } else {
        49153
    });
    *network.test_mapping.lock() = Some(different);
    route(&network, 2, false);
    network.block_quic();
    let fallback = prepare(&consumer, "mapping").await;
    assert_eq!(fallback.grant.consumer.candidates[0], different);
    assert!(matches!(fallback.path, DataPath::Relay { .. }));
    let _two = share.forward(fallback).await;
    assert!(
        diagnostics
            .metrics(RelayTransport::Tcp)
            .direct_cooldown_ms
            .is_some()
    );

    *network.test_mapping.lock() = None;
    network.resume_quic();
    let since = consumer.generation();
    let changed = consumer.direct_changed(since);
    tokio::pin!(changed);
    tokio::select! {
        biased;
        () = &mut changed => panic!("the old exit is still in use"),
        () = std::future::ready(()) => {}
    }
    route(&network, 1, false);
    tokio::time::timeout(Duration::from_secs(5), changed)
        .await
        .unwrap();
    let recovered = prepare(&consumer, "mapping").await;
    assert_eq!(recovered.grant.consumer.candidates[0], original);
    assert!(matches!(recovered.path, DataPath::Direct { .. }));
    let _three = share.forward(recovered).await;
    let metrics = diagnostics.metrics(RelayTransport::Tcp);
    assert_eq!((metrics.sessions.direct, metrics.sessions.relay), (2, 1));
    assert_eq!(metrics.direct_cooldown_ms, None);
    share.stop().await;
}

/// The same relay stream still carries each subsequent frame, and another
/// attempt on the paused service still skips a punch.
#[tokio::test]
async fn unrelated_host_routes_keep_the_active_relay() {
    let share = Share::start("routes", false).await;
    let network = lan_network();
    route(&network, 7, false);
    network.block_quic();
    let diagnostics = Diagnostics::default();
    let consumer = share.consumer(network.clone(), diagnostics.clone(), LanTransport::Quic);
    let prepared = prepare(&consumer, "routes").await;
    assert!(matches!(prepared.path, DataPath::Relay { .. }));

    tokio::time::timeout(Duration::from_secs(5), async {
        let (mut service, _) = share.backend.accept().await.unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local = TcpStreamProvider::from_addr(listener.local_addr().unwrap())
            .await
            .unwrap();
        let _relay = AbortOnDropHandle::new(tokio::spawn(
            prepared.forward(local, share.relay.credential),
        ));
        let (mut viewer, _) = listener.accept().await.unwrap();
        for (frame, extra) in [(1, false), (2, true), (3, false)] {
            route(&network, 7, extra);
            service.write_u8(frame).await.unwrap();
            assert_eq!(viewer.read_u8().await.unwrap(), frame);
        }
        let next = consumer
            .prepare("routes", Instant::now() + Duration::from_secs(4))
            .await
            .unwrap();
        assert!(next.is_none());
        let metrics = diagnostics.metrics(RelayTransport::Tcp);
        assert_eq!((metrics.sessions.relay, metrics.cooldown_skips), (1, 1));
        assert!(metrics.direct_cooldown_ms.is_some());
        split_tunnel(&network, 1, &[0, 128], 60);
        service.write_u8(4).await.unwrap();
        assert_eq!(viewer.read_u8().await.unwrap(), 4);
        route(&network, 7, false);
        service.write_u8(5).await.unwrap();
        assert_eq!(viewer.read_u8().await.unwrap(), 5);
        assert_eq!(diagnostics.metrics(RelayTransport::Tcp).sessions.relay, 1);
    })
    .await
    .unwrap();
    share.stop().await;
}

/// A client remembers a failed path only for the service it tried. An
/// application-level refusal or a caller closing the stream is no new miss.
#[tokio::test]
async fn human_first_cooldown_is_service_scoped() {
    let relay = TestRelay::start("service-pauses", None).await;
    let client = || Client::from_credential(relay.addr.to_string(), relay.credential, false, None);
    let shared = client();
    let backend = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut registrations = Vec::new();
    for key in ["desktop:one", "desktop:two"] {
        let registration = shared
            .register(RegisterRequest {
                key: key.into(),
                local_addr: backend.local_addr().unwrap().to_string(),
                transport: Transport::Tcp,
                codec: true,
                force_namespace: false,
            })
            .await
            .unwrap();
        registration
            .wait_ready_timeout(Duration::from_secs(5))
            .await
            .unwrap();
        registrations.push(registration);
    }
    let session = async |client: &Client, key: &'static str| {
        let (mut stream, tunnel) = client.connect_tcp(key, Default::default()).await.unwrap();
        stream.write_all(b"hello").await.unwrap();
        let (mut incoming, _) = tokio::time::timeout(Duration::from_secs(5), backend.accept())
            .await
            .unwrap()
            .unwrap();
        let mut bytes = [0u8; 5];
        incoming.read_exact(&mut bytes).await.unwrap();
        assert_eq!(&bytes, b"hello");
        let (metrics, path) = tunnel.path_sample();
        assert_eq!(metrics.sessions.active_relay, 1);
        path.unwrap()
    };
    let human = session(&shared, "desktop:one").await;
    let agent = session(&shared, "desktop:one").await;
    assert_eq!(
        human.direct.reason,
        Some(crate::sdk::FallbackReason::NotOffered)
    );
    assert_eq!(agent.direct.skipped, Some("cooldown"));
    assert_eq!(agent.direct.origin, Some(human.attempt));
    for isolated in [
        session(&shared, "desktop:two").await,
        session(&client(), "desktop:one").await,
    ] {
        assert_eq!(isolated.direct.reason, human.direct.reason);
        assert_eq!(isolated.direct.origin, None);
    }
    tokio::time::pause();
    tokio::time::advance(COOLDOWN_INITIAL).await;
    tokio::time::resume();
    let new_attempt = session(&shared, "desktop:one").await;
    assert_eq!(new_attempt.direct.reason, human.direct.reason);
    assert!(
        new_attempt
            .direct
            .retry_in_ms
            .is_some_and(|ms| ms > 10_000 && ms <= 20_000)
    );
    for registration in registrations {
        registration.stop().await.unwrap();
    }
}
