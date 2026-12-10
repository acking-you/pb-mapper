//! Direct sessions: bound to their peer.
use super::*;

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
