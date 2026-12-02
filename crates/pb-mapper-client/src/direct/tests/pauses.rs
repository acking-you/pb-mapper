//! Falling back to the relay, and the pause that spares the next connect a doomed punch.
use super::*;

#[test]
fn fallback_cooldown_doubles_to_its_cap_and_clears() {
    let start = Instant::now();
    let mut cooldown = Cooldown::default();
    assert!(!cooldown.active(start));

    cooldown.back_off(start);
    assert!(cooldown.active(start + COOLDOWN_INITIAL - Duration::from_millis(1)));
    assert!(!cooldown.active(start + COOLDOWN_INITIAL));

    // Fallbacks within a running pause belong to the same failure.
    cooldown.back_off(start + Duration::from_secs(1));
    assert!(!cooldown.active(start + COOLDOWN_INITIAL));

    // Each fallback after a pause ends pauses longer, never past the cap.
    let mut now = start + COOLDOWN_INITIAL;
    let mut pause = COOLDOWN_INITIAL;
    for _ in 0..16 {
        cooldown.back_off(now);
        pause = (pause * 2).min(COOLDOWN_MAX);
        assert!(cooldown.active(now + pause - Duration::from_millis(1)));
        assert!(!cooldown.active(now + pause));
        now += pause;
    }
    assert_eq!(pause, COOLDOWN_MAX);

    // A success or a network change starts the schedule over.
    cooldown.clear();
    assert!(!cooldown.active(now));
    cooldown.back_off(now);
    assert!(!cooldown.active(now + COOLDOWN_INITIAL));
}

/// A client keeps the pauses of [`MAX_SERVICES`] services at most. Past it,
/// those that no call holds and that hold nothing back on this network go
/// first, however late they end, so a running pause and a running call's
/// outlive them; with every service paused, the pause that ends soonest goes.
#[test]
fn direct_memory_is_bounded_and_keeps_running_pauses_longest() {
    let now = Instant::now();
    // Pause `service` from `at`, on network `generation`.
    let pause = |memory: &mut DirectMemory, service: &str, generation: u64, at: Instant| {
        let pauses = memory.pauses(service, now, generation);
        let mut entry = pauses.lock();
        entry.on_network(generation);
        entry.direct.back_off(at);
        drop(entry);
        pauses
    };
    let later = now + Duration::from_secs(1);

    let mut memory = DirectMemory::default();
    pause(&mut memory, "paused", 1, now);
    let held = memory.pauses("held", now, 1);
    for service in 2..MAX_SERVICES {
        pause(&mut memory, &service.to_string(), 0, later);
    }
    assert_eq!(memory.len(), MAX_SERVICES);
    memory.pauses("new", now, 1);
    assert_eq!(memory.len(), 3);
    assert!(memory.pauses("paused", now, 1).lock().direct.active(now));
    assert!(Arc::ptr_eq(&memory.pauses("held", now, 1), &held));

    let mut memory = DirectMemory::default();
    let soonest = pause(&mut memory, "soonest", 1, now);
    for service in 1..MAX_SERVICES {
        pause(&mut memory, &service.to_string(), 1, later);
    }
    memory.pauses("new", now, 1);
    assert_eq!(memory.len(), MAX_SERVICES);
    assert!(!Arc::ptr_eq(&memory.pauses("soonest", now, 1), &soonest));
}

/// No handshake gets across: the session takes the relay, which carries and
/// counts its bytes. The share is on a LAN of this end, by strong evidence
/// (see the next test), so the miss is reported with where it went instead.
#[tokio::test]
async fn blocked_quic_selects_relay_and_dials_backend_once() {
    let share = Share::start("fallback", true).await;
    let network = lan_network();
    network.block_quic();
    let diagnostics = Diagnostics::default();
    let mut events = diagnostics.subscribe();
    let consumer = share.consumer(network, diagnostics.clone(), LanTransport::Quic);
    let prepared = prepare(&consumer, "fallback").await;
    assert!(matches!(prepared.path, DataPath::Relay { .. }));
    // The fallback pauses direct: the next session goes to the relay at once.
    let paused = consumer
        .prepare("fallback", Instant::now() + Duration::from_secs(8))
        .await
        .unwrap();
    assert!(paused.is_none());
    let paused = diagnostics.metrics(RelayTransport::Tcp);
    assert!(paused.direct_cooldown_ms.is_some());
    assert_eq!(paused.cooldown_skips, 1);
    // A reconnect snapshot can include more retained reports than the control
    // channel can hold. Every authenticated observation must eventually arrive.
    let mut report_ids = std::collections::HashSet::new();
    for _ in 0..128 {
        let mut summary = SessionSummary::from(&prepared.grant);
        summary.id = random_session_id();
        report_ids.insert(summary.id);
        consumer.reports.put(SessionUpdate {
            report: SessionReport {
                id: summary.id,
                seq: 1,
                path: SessionPath::Direct,
                state: SessionState::Active,
                reason: None,
                link: None,
            },
            session: summary,
            secret: SessionSecret::random(),
        });
    }
    consumer.report_wake.notify_one();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            for observation in share.client.sessions().await.unwrap() {
                report_ids.remove(&observation.id);
            }
            if report_ids.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("snapshot must drain beyond the control channel capacity");
    let _forward = share.forward(prepared).await;
    let missed = next(&mut events, |kind| match kind {
        TunnelEventKind::LanMissed { evidence, took } => Some((evidence, took)),
        _ => None,
    })
    .await;
    assert_eq!(missed, (LanEvidence::PublicIpSubnet, None));
    let metrics = diagnostics.metrics(RelayTransport::Tcp);
    assert_eq!((metrics.lan.detected, metrics.lan.missed), (1, 1));
    assert_eq!(
        metrics.traffic.relay,
        ByteCount {
            sent: 12,
            received: 12
        }
    );
    share.stop().await;
}

#[tokio::test]
async fn relay_recovery_preserves_direct_cooldown_until_network_changes() {
    use crate::sdk::ConnectRequest;
    use tokio::net::TcpStream;

    tokio::time::timeout(Duration::from_secs(8), async {
        let relay = TestRelay::start("cooldown", None).await;
        let relay_addr = relay.addr;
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
        let mut client =
            Client::from_credential(relay_addr.to_string(), relay.credential, false, None);
        Arc::get_mut(&mut client.inner).unwrap().endpoint =
            RelayEndpoint::isolated(relay_addr.into());
        let registration = client
            .register_with_options(
                RegisterRequest {
                    key: "cooldown".into(),
                    local_addr: backend_addr.to_string(),
                    transport: Transport::Tcp,
                    codec: true,
                    force_namespace: false,
                },
                RegisterOptions {
                    allow_direct: false,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        registration
            .wait_ready_timeout(Duration::from_secs(3))
            .await
            .unwrap();
        // The SDK owns its listener and cannot accept a bound socket.
        let reservation = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local = reservation.local_addr().unwrap();
        drop(reservation);
        let tunnel = client
            .connect(ConnectRequest {
                key: "cooldown".into(),
                local_addr: local.to_string(),
                transport: Transport::Tcp,
            })
            .await
            .unwrap();
        tunnel
            .wait_ready_timeout(Duration::from_secs(3))
            .await
            .unwrap();
        let exchange = async || {
            let mut stream = TcpStream::connect(local).await.unwrap();
            stream.write_all(b"x").await.unwrap();
            let mut response = [0; 1];
            stream.read_exact(&mut response).await.unwrap();
            assert_eq!(&response, b"x");
        };
        exchange().await;
        assert_eq!(tunnel.diagnostics().direct.unwrap().fallbacks, 1);
        exchange().await;
        let before = tunnel.diagnostics();
        assert_eq!(before.direct.unwrap().fallbacks, 1);

        // A shared endpoint's recovery must wake the worker's health probe,
        // without claiming that this tunnel's direct path became reachable.
        let endpoint = &client.inner.endpoint;
        endpoint.transport_failed(None);
        endpoint.protocol_succeeded();
        while tunnel.diagnostics().attempts == before.attempts {
            tokio::task::yield_now().await;
        }
        exchange().await;
        let recovered = tunnel.diagnostics();
        assert_eq!(recovered.network_generation, before.network_generation);
        assert_eq!(recovered.direct.unwrap().fallbacks, 1);

        endpoint.notify_network_change();
        while !tunnel
            .diagnostics()
            .events
            .iter()
            .any(|event| matches!(event.kind, TunnelEventKind::NetworkChanged))
        {
            tokio::task::yield_now().await;
        }
        exchange().await;
        let changed = tunnel.diagnostics();
        assert_ne!(changed.network_generation, before.network_generation);
        assert_eq!(changed.direct.unwrap().fallbacks, 2);
        tunnel.stop().await.unwrap();
        registration.stop().await.unwrap();
        drop(echo);
        drop(relay);
    })
    .await
    .unwrap();
}

/// A `connect_tcp`'s fallback pauses its client's direct only once the relay
/// carries the connection. One that ran out of time against a relay that
/// never answers, as in an outage, leaves the pause alone.
#[tokio::test]
async fn a_client_pause_waits_for_the_relay_to_carry_the_fallback() {
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let pauses = SharedPauses::default();
    let diagnostics = Diagnostics::default();
    let mut events = diagnostics.subscribe();
    let consumer = Consumer::new(
        RelayEndpoint::fixed(ResolvedAddrs::from(silent.local_addr().unwrap())),
        pb_mapper_core::checksum::Credential::Admin(pb_mapper_core::checksum::gen_random_key()),
        None,
        false,
        true,
        diagnostics,
        crate::direct_policy::DirectPolicy {
            port_mapping: PortMapping::Off,
            lan_first: true,
            lan_transport: LanTransport::Quic,
            lan_tcp: false,
            congestion: CongestionControl::Cubic,
        },
        PauseScope::Client(pauses.clone()),
    );

    let prepared = consumer
        .prepare("silent", Instant::now() + Duration::from_millis(200))
        .await
        .unwrap();
    assert!(prepared.is_none());
    let reason = next(&mut events, |kind| match kind {
        TunnelEventKind::DirectFallback { reason, .. } => Some(reason),
        _ => None,
    })
    .await;
    assert_eq!(reason, FallbackReason::NegotiationTimeout);
    assert!(!pauses.lock().direct.active(Instant::now()));

    consumer.relay_carried();
    assert!(pauses.lock().direct.active(Instant::now()));
}

/// Each `connect_tcp` sets up a consumer of its own, yet a fallback in one
/// pauses direct for the client's next to the service: that one takes the
/// relay at once instead of spending the punch budget again, and says why.
/// A network change clears the pause.
#[tokio::test]
async fn a_fallback_pauses_direct_for_the_clients_next_connect_tcp() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let (relay, backend, _echo) = echo_relay("connect-tcp-pause", true).await;
        let registration = publish_direct(&relay, "paused", backend).await;

        // A client on a network of its own, which this test changes, whose
        // direct endpoints get no QUIC packet out: no punch succeeds.
        let mut client =
            Client::from_credential(relay.addr.to_string(), relay.credential, false, None);
        Arc::get_mut(&mut client.inner).unwrap().endpoint =
            RelayEndpoint::isolated(relay.addr.into());
        let endpoint = client.inner.endpoint.clone();
        client
            .inner
            .direct_memory
            .lock()
            .pauses("paused", Instant::now(), endpoint.network_generation())
            .lock()
            .block_quic = true;

        let (fell_back, first) = connect_tcp_first_byte(&client, "paused").await;
        assert_eq!(direct_counts(&first), (0, 1, 0));
        assert!(first.metrics().direct_cooldown_ms.is_some());

        let (skipped, second) = connect_tcp_first_byte(&client, "paused").await;
        assert_eq!(direct_counts(&second), (0, 0, 1));
        assert!(second.metrics().direct_cooldown_ms.is_some());
        // The fallback spent the punch budget, the skip next to none of it.
        // The counts above are what is exact: a busy machine slows the relay.
        assert!(fell_back >= PUNCH_BUDGET, "{fell_back:?}");
        assert!(skipped < PUNCH_BUDGET / 2, "{skipped:?}");

        endpoint.notify_network_change();
        let (retried, third) = connect_tcp_first_byte(&client, "paused").await;
        assert_eq!(direct_counts(&third), (0, 1, 0));
        assert!(retried >= PUNCH_BUDGET, "{retried:?}");
        eprintln!(
            "connect_tcp to the first byte: {fell_back:?} falling back, \
             {skipped:?} inside the pause, {retried:?} after a network change"
        );

        for connection in [first, second, third] {
            connection.stop().await.unwrap();
        }
        registration.stop().await.unwrap();
    })
    .await
    .unwrap();
}

/// A `connect_tcp` made while its publisher is away falls back without a
/// grant, which says nothing of the path, even when the publisher is back in
/// time for the relay to carry that call: the client's next call goes
/// direct instead of spending its whole session on the relay.
#[tokio::test]
async fn a_connect_tcp_that_finds_no_publisher_leaves_the_next_direct() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let (relay, backend, _echo) = echo_relay("connect-tcp-away", true).await;
        let client = Client::from_credential(relay.addr.to_string(), relay.credential, false, None);

        let (mut stream, away) = client.connect_tcp("away", direct_first()).await.unwrap();
        let mut events = away.subscribe_events();
        let reason = loop {
            if let TunnelEventKind::DirectFallback { reason, .. } =
                events.recv().await.unwrap().unwrap().kind
            {
                break reason;
            }
        };
        assert_eq!(reason, FallbackReason::NotOffered);
        // Back while that call still retries its subscription.
        let registration = publish_direct(&relay, "away", backend).await;
        stream.write_all(b"x").await.unwrap();
        let mut byte = [0; 1];
        stream.read_exact(&mut byte).await.unwrap();
        assert_eq!(&byte, b"x");
        assert_eq!(direct_counts(&away), (0, 1, 0));
        assert_eq!(
            away.diagnostics().direct.unwrap_or_default().relay_sessions,
            1
        );

        let (_, back) = connect_tcp_first_byte(&client, "away").await;
        assert_eq!(direct_counts(&back), (1, 0, 0));

        for connection in [away, back] {
            connection.stop().await.unwrap();
        }
        registration.stop().await.unwrap();
    })
    .await
    .unwrap();
}

/// A relay without direct is so for every call: once it has carried the
/// first `connect_tcp`, the client's next goes to it without asking.
#[tokio::test]
async fn a_relay_without_direct_pauses_the_clients_next_connect_tcp() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let (relay, backend, _echo) = echo_relay("connect-tcp-relay-only", false).await;
        let registration = publish_direct(&relay, "relayed", backend).await;
        let client = Client::from_credential(relay.addr.to_string(), relay.credential, false, None);

        let (_, first) = connect_tcp_first_byte(&client, "relayed").await;
        assert_eq!(direct_counts(&first), (0, 1, 0));
        assert!(first.metrics().direct_cooldown_ms.is_some());
        let (_, second) = connect_tcp_first_byte(&client, "relayed").await;
        assert_eq!(direct_counts(&second), (0, 0, 1));

        for connection in [first, second] {
            connection.stop().await.unwrap();
        }
        registration.stop().await.unwrap();
    })
    .await
    .unwrap();
}
