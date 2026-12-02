//! Direct sessions: direct only, sent under the publisher's controller, and bound to their peer.
use super::*;

/// Echo one byte over `stream`.
async fn echoes(stream: &mut tokio::net::TcpStream) {
    stream.write_all(b"x").await.unwrap();
    let mut byte = [0; 1];
    stream.read_exact(&mut byte).await.unwrap();
    assert_eq!(&byte, b"x");
}

/// A direct-only setup commits to direct or sets up nothing: its session
/// counts in the connection it returns, on one endpoint every setup of the
/// dialer reuses. One that finds no path says so, pauses direct for the
/// client's `connect_tcp` calls as a fallback would, and counts as none in
/// them; the next waits out that pause. Direct the publisher does not offer
/// says so, and takes no relay either.
#[tokio::test]
async fn a_direct_only_setup_never_takes_the_relay() {
    use crate::sdk::DirectOnlyError;
    tokio::time::timeout(Duration::from_secs(30), async {
        let (relay, backend, _echo) = echo_relay("direct-only", true).await;
        let registration = publish_direct(&relay, "direct-only", backend).await;

        let client = Client::from_credential(relay.addr.to_string(), relay.credential, false, None);
        let dialer = client.direct_dialer("direct-only", direct_first()).unwrap();
        let (mut stream, connection) = client.connect_tcp_direct(&dialer).await.unwrap();
        echoes(&mut stream).await;
        assert_eq!(connection.metrics().sessions.active_direct, 1);
        assert_eq!(direct_counts(&connection).1, 0);
        let network = dialer.consumer.network.get().unwrap().clone();
        let (mut again, second) = client.connect_tcp_direct(&dialer).await.unwrap();
        echoes(&mut again).await;
        assert!(Arc::ptr_eq(
            &network,
            dialer.consumer.network.get().unwrap()
        ));

        // A client whose direct endpoints get no QUIC packet out.
        let mut blocked =
            Client::from_credential(relay.addr.to_string(), relay.credential, false, None);
        Arc::get_mut(&mut blocked.inner).unwrap().endpoint =
            RelayEndpoint::isolated(relay.addr.into());
        let generation = blocked.inner.endpoint.network_generation();
        blocked
            .inner
            .direct_memory
            .lock()
            .pauses("direct-only", Instant::now(), generation)
            .lock()
            .block_quic = true;
        let unpunchable = blocked
            .direct_dialer("direct-only", direct_first())
            .unwrap();
        let missed = blocked
            .connect_tcp_direct(&unpunchable)
            .await
            .err()
            .unwrap();
        let DirectOnlyError::Failed {
            reason: FallbackReason::Unreachable,
            until: Some(until),
        } = missed
        else {
            panic!("{missed:?}");
        };
        let missed = blocked
            .connect_tcp_direct(&unpunchable)
            .await
            .err()
            .unwrap();
        assert!(
            matches!(missed, DirectOnlyError::Paused { until: paused } if paused == until),
            "{missed:?}"
        );
        // The client's own calls to the service go by that pause.
        let (_, relayed) = connect_tcp_first_byte(&blocked, "direct-only").await;
        assert_eq!(direct_counts(&relayed), (0, 0, 1));

        // A publisher without direct.
        let (other, backend, _echo) = echo_relay("direct-only-relay", false).await;
        let relayed_only = publish_direct(&other, "relay-only", backend).await;
        let plain = Client::from_credential(other.addr.to_string(), other.credential, false, None);
        let dialer = plain.direct_dialer("relay-only", direct_first()).unwrap();
        let missed = plain.connect_tcp_direct(&dialer).await.err().unwrap();
        assert!(matches!(missed, DirectOnlyError::NotOffered), "{missed:?}");

        for connection in [connection, second, relayed] {
            connection.stop().await.unwrap();
        }
        relayed_only.stop().await.unwrap();
        registration.stop().await.unwrap();
    })
    .await
    .unwrap();
}

/// A publisher sends its direct sessions under the controller it registered
/// with, and its link says so; the consumer's end of the same session sends
/// under Cubic, as a publisher that asks for nothing does.
#[tokio::test]
async fn a_publisher_sends_its_direct_sessions_under_its_controller() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let relay = TestRelay::start(
            "sender-congestion",
            Some(DirectServerConfig {
                listen: "127.0.0.1:0".parse().unwrap(),
                advertise: "127.0.0.1:0".parse().unwrap(),
            }),
        )
        .await;
        // An echo of one byte that keeps each connection open, so the
        // session and its link stay up while they are read.
        let backend = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let backend_addr = backend.local_addr().unwrap();
        let _echo = AbortOnDropHandle::new(tokio::spawn(async move {
            let mut held = Vec::new();
            loop {
                let (mut stream, _) = backend.accept().await.unwrap();
                let mut byte = [0; 1];
                stream.read_exact(&mut byte).await.unwrap();
                stream.write_all(&byte).await.unwrap();
                held.push(stream);
            }
        }));
        let link = |diagnostics: crate::sdk::TunnelDiagnostics| {
            diagnostics
                .direct
                .and_then(|direct| direct.link)
                .map(|link| (link.transport, link.congestion))
        };
        for (key, registered) in [
            ("sender-bbr", Some(CongestionControl::Bbr)),
            ("sender-default", None),
        ] {
            let publisher =
                Client::from_credential(relay.addr.to_string(), relay.credential, false, None);
            let request = RegisterRequest {
                key: key.into(),
                local_addr: backend_addr.to_string(),
                transport: Transport::Tcp,
                codec: true,
                force_namespace: false,
            };
            let options = RegisterOptions {
                allow_direct: true,
                ..Default::default()
            };
            let registration = match registered {
                Some(congestion) => {
                    publisher
                        .register_with_sender_congestion(request, options, congestion)
                        .await
                }
                None => publisher.register_with_options(request, options).await,
            }
            .unwrap();
            registration
                .wait_ready_timeout(Duration::from_secs(5))
                .await
                .unwrap();
            let consumer =
                Client::from_credential(relay.addr.to_string(), relay.credential, false, None);
            let (mut stream, connection) = consumer.connect_tcp(key, direct_first()).await.unwrap();
            stream.write_all(b"x").await.unwrap();
            let mut byte = [0; 1];
            stream.read_exact(&mut byte).await.unwrap();
            let sends = registered.unwrap_or(CongestionControl::Cubic);
            assert_eq!(
                link(registration.diagnostics()),
                Some((DirectTransport::Quic, Some(sends))),
                "{key}: the publisher's end"
            );
            assert_eq!(
                link(connection.diagnostics()),
                Some((DirectTransport::Quic, Some(CongestionControl::Cubic))),
                "{key}: the consumer's end"
            );
            drop(stream);
            connection.stop().await.unwrap();
            registration.stop().await.unwrap();
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn peer_certificate_and_session_binding_are_both_required() {
    let provider = Network::new(
        Role::Serve(CongestionControl::Cubic),
        PortMapping::Off,
        &Diagnostics::default(),
    )
    .unwrap();
    let consumer = Network::new(Role::Dial, PortMapping::Off, &Diagnostics::default()).unwrap();
    // Use one discovered loopback path for the TLS boundary test. With multiple
    // candidates, the client's winning connection and the first server accept
    // can be different TLS sessions, which correctly have different bindings.
    let stun: std::net::SocketAddr = "127.0.0.1:9".parse().unwrap();
    let mut provider_peer = provider.peer(stun).await.peer;
    let mut consumer_peer = consumer.peer(stun).await.peer;
    for peer in [&mut provider_peer, &mut consumer_peer] {
        peer.candidates
            .retain(|addr| addr.is_ipv4() && addr.ip().is_loopback());
        peer.candidates.truncate(1);
        assert_eq!(
            peer.candidates.len(),
            1,
            "an IPv4 loopback path is required"
        );
    }
    let grant = SessionGrant {
        id: [1; 16],
        server_instance: [2; 16],
        generation: 1,
        namespace: 0,
        service: "test".into(),
        is_datagram: false,
        consumer_key: 0,
        provider_key: 0,
        consumer: consumer_peer,
        provider: provider_peer,
        secret: SessionSecret([3; 32]),
        ttl_ms: 8000,
    };
    let deadline = Instant::now() + Duration::from_secs(3);
    provider.authorize(&grant, true, deadline).unwrap();
    consumer.authorize(&grant, false, deadline).unwrap();
    let no_lan = Assessment::default();
    let quic = tcp::Race::idle;
    let mut race = quic();
    let (outgoing, incoming) = tokio::join!(
        consumer.connect(&grant, deadline, &no_lan, &mut race),
        tokio::time::timeout_at(deadline, provider.accept())
    );
    let (outgoing, _) = outgoing.unwrap();
    let Some(Arrival::Quic(incoming)) = incoming.unwrap() else {
        panic!("expected a QUIC arrival");
    };
    let tag = outgoing.binding(&grant).unwrap();
    binding::verify_binding(&incoming, &grant, &tag).unwrap();
    let mut wrong = grant.clone();
    wrong.service = "another-service".into();
    assert!(binding::verify_binding(&incoming, &wrong, &tag).is_err());
    let stranger = Network::new(Role::Dial, PortMapping::Off, &Diagnostics::default()).unwrap();
    stranger
        .authorize(&grant, false, Instant::now() + Duration::from_secs(3))
        .unwrap();
    if let Ok((DirectConn::Quic { connection, .. }, _)) = stranger
        .connect(
            &grant,
            Instant::now() + Duration::from_millis(500),
            &no_lan,
            &mut quic(),
        )
        .await
    {
        // TLS 1.3 client completion can precede the server's client-cert decision.
        tokio::time::timeout(Duration::from_secs(1), connection.0.closed())
            .await
            .unwrap();
    }
    // Only the granted identity may reach application accept.
    let only_granted = || async {
        while let Ok(Some(accepted)) =
            tokio::time::timeout(Duration::from_millis(100), provider.accept()).await
        {
            assert_eq!(
                presented(&accepted).as_deref(),
                Some(grant.consumer.certificate.as_slice())
            );
        }
    };
    only_granted().await;
    let other_provider = Network::new(
        Role::Serve(CongestionControl::Cubic),
        PortMapping::Off,
        &Diagnostics::default(),
    )
    .unwrap();
    wrong.provider.certificate = other_provider.identity.certificate.clone();
    assert!(
        consumer
            .connect(
                &wrong,
                Instant::now() + Duration::from_millis(500),
                &no_lan,
                &mut quic()
            )
            .await
            .is_err(),
        "server certificate must match grant"
    );

    // Over TCP: the same identity and binding, under TCP's own label.
    let deadline = Instant::now() + Duration::from_secs(3);
    provider
        .identity
        .permissions
        .allow(grant.consumer.certificate.clone(), deadline)
        .unwrap();
    let (_offered, addrs) = provider
        .lan_tcp(true)
        .unwrap()
        .offer(&Interfaces::default());
    let client = |network: &Network| {
        network
            .identity
            .tcp_client(&grant.provider.certificate)
            .unwrap()
    };
    race = tcp::Race::start(&addrs[..1], client(&consumer));
    let (outgoing, incoming) = tokio::join!(
        race.next(),
        tokio::time::timeout_at(deadline, provider.accept())
    );
    let outgoing = outgoing.unwrap().stream;
    let Some(Arrival::Tcp {
        stream: incoming, ..
    }) = incoming.unwrap()
    else {
        panic!("expected a TCP arrival");
    };
    let tag = binding::binding(&*outgoing, &grant).unwrap();
    binding::verify_binding(&*incoming, &grant, &tag).unwrap();
    let quic_label = binding::tag(&*outgoing, b"pb-mapper/direct/1", &grant).unwrap();
    assert!(
        binding::verify_binding(&*incoming, &grant, &quic_label).is_err(),
        "a binding made for QUIC is worthless over TCP"
    );
    let _ = tcp::Race::start(&addrs[..1], client(&stranger))
        .next()
        .await;
    only_granted().await;
}

/// The one certificate an accepted connection presented.
fn presented(arrival: &Arrival) -> Option<Vec<u8>> {
    match arrival {
        Arrival::Quic(connection) => connection
            .peer_identity()?
            .downcast::<Vec<quinn::rustls::pki_types::CertificateDer<'static>>>()
            .ok()?
            .first()
            .map(|certificate| certificate.to_vec()),
        Arrival::Tcp { stream, .. } => tcp::peer_certificate(stream).map(<[u8]>::to_vec),
    }
}
