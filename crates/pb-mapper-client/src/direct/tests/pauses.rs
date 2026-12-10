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
