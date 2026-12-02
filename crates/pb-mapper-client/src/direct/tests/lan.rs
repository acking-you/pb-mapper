//! The LAN path: dialed on its first answer, over TCP when asked, and back on QUIC when refused.
use super::*;

/// Strong evidence of one LAN: the LAN path is dialed on its first answer,
/// the paths off it wait, and the session says where it runs while it is
/// open. A publisher that serves TCP opens nothing for a consumer that does
/// not ask for it.
#[tokio::test]
async fn a_lan_is_dialed_on_its_first_answer_and_reported_while_open() {
    let share = Share::start("lan", true).await;
    let network = lan_network();
    let diagnostics = Diagnostics::default();
    let consumer = share.consumer(network, diagnostics.clone(), LanTransport::Quic);
    let prepared = prepare(&consumer, "lan").await;
    assert!(matches!(
        prepared.path,
        DataPath::Direct {
            conn: DirectConn::Quic { .. },
            ..
        }
    ));
    let forward = share.forward(prepared).await;
    let read = || {
        diagnostics
            .snapshot(&RelayEndpoint::shared("127.0.0.1:1"))
            .direct
            .unwrap()
    };
    let direct = read();
    let link = direct
        .link
        .clone()
        .expect("an open direct session has a link");
    assert_eq!(
        (link.kind, link.family, link.same_lan),
        (
            LinkKind::Lan,
            AddressFamily::Ipv4,
            Some(LanEvidence::PublicIpSubnet)
        )
    );
    // Every other address of the share answered too, and was held back.
    assert_eq!(link.candidates.handshakes, 1);
    assert!(link.candidates.answered >= 1);
    assert!(link.stats.rtt_us > 0, "QUIC's round trip, read live");
    let timings = link.timings;
    assert_eq!(timings.stun, StunOutcome::Ok);
    for stage in [
        timings.negotiate_ms,
        timings.discover_ms,
        timings.grant_ms,
        timings.lan_first_pong_ms,
        timings.handshake_ms,
        timings.commit_ms,
    ] {
        assert!(stage.is_some(), "{timings:?}");
    }
    assert_eq!(
        (direct.active_lan, direct.lan_sessions, direct.lan_detected),
        (1, 1, 1)
    );
    assert_eq!(
        (direct.lan_missed, direct.last_kind),
        (0, Some(LinkKind::Lan))
    );
    // Its bytes count on the LAN, which is direct, and only there.
    let traffic = diagnostics.metrics(RelayTransport::Tcp).traffic;
    let echoed = ByteCount {
        sent: 12,
        received: 12,
    };
    assert_eq!((traffic.lan, traffic.direct), (echoed, echoed));
    assert_eq!(traffic.relay, ByteCount::default());
    // The session's end lets its connection go: closing it in diagnostics
    // and letting its link go are one step.
    let mut events = diagnostics.subscribe();
    drop(forward);
    next(&mut events, |kind| match kind {
        TunnelEventKind::SessionClosed { .. } => Some(()),
        _ => None,
    })
    .await;
    assert!(read().link.is_none());
    assert_eq!(read().active_lan, 0);
    share.stop().await;
}

/// Asked for, TCP carries a session within the LAN: it is dialed first, the
/// QUIC paths wait, the bytes go over it with the backend dialed once, and
/// the session says so.
#[tokio::test]
async fn a_lan_asked_for_tcp_runs_over_it() {
    let share = Share::start("tcp", true).await;
    let diagnostics = Diagnostics::default();
    let mut events = diagnostics.subscribe();
    let consumer = share.consumer(lan_network(), diagnostics.clone(), LanTransport::Tcp);
    let prepared = prepare(&consumer, "tcp").await;
    assert!(matches!(
        prepared.path,
        DataPath::Direct {
            conn: DirectConn::Tcp { .. },
            ..
        }
    ));
    let _forward = share.forward(prepared).await;
    let selected = next(&mut events, |kind| match kind {
        TunnelEventKind::PathSelected {
            link, transport, ..
        } => Some((link, transport)),
        _ => None,
    })
    .await;
    assert_eq!(selected, (LinkKind::Lan, DirectTransport::Tcp));
    let direct = diagnostics
        .snapshot(&RelayEndpoint::shared("127.0.0.1:1"))
        .direct
        .unwrap();
    let link = direct.link.unwrap();
    assert_eq!(
        (link.kind, link.transport),
        (LinkKind::Lan, DirectTransport::Tcp)
    );
    assert!(link.stats.rtt_us > 0, "the handshake's round trip");
    assert_eq!((direct.active_lan_tcp, direct.lan_tcp_sessions), (1, 1));
    let traffic = diagnostics.metrics(RelayTransport::Tcp).traffic;
    assert_eq!(traffic.lan.sent, 12);
    share.stop().await;
}

/// A publisher that does not serve TCP answers as one that predates it: the
/// consumer that asked takes QUIC on the LAN and says why; nothing pauses.
#[tokio::test]
async fn a_publisher_without_tcp_leaves_the_lan_on_quic() {
    let share = Share::start("no-tcp", false).await;
    let diagnostics = Diagnostics::default();
    let mut events = diagnostics.subscribe();
    let consumer = share.consumer(lan_network(), diagnostics.clone(), LanTransport::Tcp);
    let prepared = prepare(&consumer, "no-tcp").await;
    assert!(matches!(
        prepared.path,
        DataPath::Direct {
            conn: DirectConn::Quic { .. },
            ..
        }
    ));
    let missed = next(&mut events, |kind| match kind {
        TunnelEventKind::LanTcpMissed { reason, took } => Some((reason, took)),
        _ => None,
    })
    .await;
    assert_eq!(
        missed,
        (LanTcpMiss::NotOffered, Some(DirectTransport::Quic))
    );
    assert!(!consumer.tcp_cooldown().active(Instant::now()));
    let _forward = share.forward(prepared).await;
    share.stop().await;
}

/// TCP refused: QUIC on the LAN carries the session within the head start.
/// The relay is not paused, as direct worked; TCP is, so later sessions do
/// not pay the head start again.
#[tokio::test]
async fn refused_tcp_falls_back_to_quic_on_the_lan_and_pauses_tcp_alone() {
    let share = Share::start("refused", true).await;
    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let network = lan_network();
    network
        .tcp_redirect
        .set(closed.local_addr().unwrap())
        .unwrap();
    drop(closed);
    let diagnostics = Diagnostics::default();
    let mut events = diagnostics.subscribe();
    let consumer = share.consumer(network, diagnostics.clone(), LanTransport::Tcp);
    let prepared = prepare(&consumer, "refused").await;
    assert!(matches!(
        prepared.path,
        DataPath::Direct {
            conn: DirectConn::Quic { .. },
            ..
        }
    ));
    let (reason, took) = next(&mut events, |kind| match kind {
        TunnelEventKind::LanTcpMissed { reason, took } => Some((reason, took)),
        _ => None,
    })
    .await;
    // Windows tries a refused connect again for a second or two, so the
    // head start can run out before it says so.
    assert!(
        matches!(reason, LanTcpMiss::Refused | LanTcpMiss::TimedOut),
        "{reason:?}"
    );
    assert_eq!(took, Some(DirectTransport::Quic));
    assert!(consumer.tcp_cooldown().active(Instant::now()));
    let metrics = diagnostics.metrics(RelayTransport::Tcp);
    assert_eq!(metrics.direct_cooldown_ms, None);
    let _forward = share.forward(prepared).await;
    share.stop().await;
}
