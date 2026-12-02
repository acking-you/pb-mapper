use super::*;
use tokio::{io::AsyncReadExt, net::TcpListener};
use tokio_util::task::AbortOnDropHandle;
use uni_stream::stream::TcpStreamProvider;

#[tokio::test]
async fn reports_refused_by_a_full_route_are_retried() {
    let reports = ProviderReports::default();
    let (route, mut writes) = mpsc::channel(1);
    reports.connected(route);
    let update = |state| {
        let id = random_session_id();
        SessionUpdate {
            session: SessionSummary {
                server_instance: id,
                id,
                namespace: 0,
                service: "svc".into(),
                is_datagram: false,
                consumer_key: 0,
                provider_key: 0,
            },
            secret: SessionSecret::random(),
            report: SessionReport {
                id,
                seq: 1,
                path: SessionPath::Direct,
                state,
                reason: None,
                link: None,
            },
        }
    };
    reports.put(update(SessionState::Active));
    let closed = update(SessionState::Closed);
    let closed_id = closed.report.id;
    reports.put(closed);
    assert!(
        reports.has_unsent(),
        "a full route must not lose the final report"
    );
    reports.retry();
    assert!(reports.has_unsent(), "still full");
    let _ = writes.recv().await;
    reports.retry();
    assert!(!reports.has_unsent());
    let Some(LocalControlWrite::Direct(message)) = writes.recv().await else {
        panic!("expected the retried report");
    };
    assert!(matches!(*message, DirectProviderMessage::Report(u) if u.report.id == closed_id));
}

#[tokio::test]
async fn committed_direct_cannot_acknowledge_relay_or_dial_backend_twice() {
    let provider = Network::new(
        Role::Serve(crate::sdk::CongestionControl::Cubic),
        crate::sdk::PortMapping::Off,
        &crate::diagnostics::Diagnostics::default(),
    )
    .unwrap();
    let consumer = Network::new(
        Role::Dial,
        crate::sdk::PortMapping::Off,
        &crate::diagnostics::Diagnostics::default(),
    )
    .unwrap();
    let stun = "127.0.0.1:9".parse().unwrap();
    let mut grant = SessionGrant {
        id: random_session_id(),
        server_instance: random_session_id(),
        generation: 1,
        namespace: 0,
        service: "commit-boundary".into(),
        is_datagram: false,
        consumer_key: 0,
        provider_key: 0,
        consumer: consumer.peer(stun).await.peer,
        provider: PeerInfo {
            certificate: vec![],
            candidates: vec![],
            lan_tcp: None,
        },
        secret: SessionSecret::random(),
        ttl_ms: SETUP_TTL_MS,
    };
    let backend = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (replies, mut reply_rx) = mpsc::channel(16);
    let (events, event_rx) = mpsc::channel(8);
    let active = Arc::new(AtomicUsize::new(0));
    let ctx = SessionContext {
        local: ResolvedAddrs::from(backend.local_addr().unwrap()),
        idle: None,
        diagnostics: Diagnostics::default(),
        active: active.clone(),
        reports: Arc::new(ProviderReports::default()),
        policy: crate::direct_policy::DirectPolicy {
            port_mapping: crate::sdk::PortMapping::Off,
            lan_first: true,
            lan_transport: crate::sdk::LanTransport::Quic,
            lan_tcp: true,
            congestion: crate::sdk::CongestionControl::Cubic,
        },
        is_datagram: false,
    };
    let offer = Offer {
        network: provider.clone(),
        grant: grant.clone(),
        stun_addr: stun,
        reply: replies,
        events: event_rx,
    };
    let task = AbortOnDropHandle::new(tokio::spawn(session::<TcpStreamProvider>(ctx, offer)));
    let Some(LocalControlWrite::Direct(accepted)) = reply_rx.recv().await else {
        panic!("expected accepted offer");
    };
    let DirectProviderMessage::Accept { peer, .. } = *accepted else {
        panic!("expected accepted offer");
    };
    grant.provider = peer;
    // Race all discovered paths. A losing TLS handshake never sends a
    // session binding, so only the winner may reach the commit worker.
    let port = grant
        .provider
        .candidates
        .iter()
        .find(|addr| addr.is_ipv4() && addr.ip().is_loopback())
        .expect("test requires a discovered IPv4 loopback path")
        .port();
    grant
        .provider
        .candidates
        .push(std::net::SocketAddr::from(([127, 0, 0, 2], port)));
    let deadline = Instant::now() + Duration::from_secs(3);
    consumer.authorize(&grant, false, deadline).unwrap();
    events.send(SessionEvent::Granted).await.unwrap();
    let dispatch = {
        let provider = provider.clone();
        let events = events.clone();
        AbortOnDropHandle::new(tokio::spawn(async move {
            let mut arrivals = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    connection = provider.accept() => {
                        let Some(connection) = connection else { break };
                        arrivals.spawn(tokio::time::timeout_at(deadline, session_bind(connection)));
                    }
                    Some(result) = arrivals.join_next(), if !arrivals.is_empty() => {
                        if let Ok(Ok(Ok((_, incoming)))) = result {
                            // A test that already gave up reports its own
                            // timeout; a send failure here would hide it.
                            let _ = events.send(SessionEvent::Incoming(incoming)).await;
                            break;
                        }
                    }
                }
            }
        }))
    };
    let (conn, _) = consumer
        .connect(
            &grant,
            deadline,
            &Assessment::default(),
            &mut tcp::Race::idle(),
        )
        .await
        .unwrap();
    let DirectConn::Quic {
        connection,
        mut send,
        mut recv,
    } = conn
    else {
        panic!("a consumer that did not ask for TCP takes QUIC");
    };
    send.write_all(&grant.id).await.unwrap();
    send.write_all(&super::super::binding::binding(&connection.0, &grant).unwrap())
        .await
        .unwrap();
    tokio::time::timeout_at(deadline, dispatch)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(recv.read_u8().await.unwrap(), 1);
    assert!(
        tokio::time::timeout(Duration::from_millis(50), backend.accept())
            .await
            .is_err(),
        "preparation must not connect the backend"
    );
    send.write_all(&[2]).await.unwrap();
    let (_backend, _) = tokio::time::timeout(Duration::from_secs(2), backend.accept())
        .await
        .unwrap()
        .unwrap();
    // The consumer loses Started. A late relay request must not authorize
    // replay, whether the provider is forwarding or notices the reset first.
    let _ = recv.stop(0u32.into());
    let _ = events.send(SessionEvent::Relay).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(100), backend.accept())
            .await
            .is_err()
    );
    connection.0.close(0u32.into(), b"test complete");
    let _ = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap();
    while let Ok(message) = reply_rx.try_recv() {
        assert!(!matches!(
            message,
            LocalControlWrite::Direct(message)
                if matches!(*message, DirectProviderMessage::RelaySelected { .. })
        ));
    }
    assert_eq!(active.load(Ordering::Acquire), 0);
    // Serving TCP costs nothing until a consumer asks for it.
    assert!(!provider.lan_tcp_opened());
}
