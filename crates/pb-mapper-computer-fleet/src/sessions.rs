//! A saved computer's restriction applies to every way of reaching it.
use super::*;
use pb_mapper_desktop_host::{Backend, Display, Host, HostOptions, HostPath, Input};
use pb_mapper_testkit::{Relay as TestRelay, admin_credential, loopback_direct};

struct Screen;
impl Backend for Screen {
    fn display(&mut self) -> std::io::Result<Display> {
        Ok(Display {
            id: 1,
            name: "synthetic".into(),
            x: 0,
            y: 0,
            width: 640,
            height: 480,
        })
    }
    fn capture(&mut self) -> std::io::Result<Vec<u8>> {
        // SOF of a 640x480 picture, all the agent reads.
        let mut jpeg = vec![0xff, 0xd8, 0xff, 0xc0, 0, 17, 8, 1, 224, 2, 128, 3];
        jpeg.extend_from_slice(&[0; 15]);
        jpeg.extend_from_slice(&[0xff, 0xd9]);
        Ok(jpeg)
    }
    fn input(&mut self, _: &Input) -> std::io::Result<()> {
        Ok(())
    }
    fn release(&mut self) {}
}

async fn share(client: &Client, id: &str) -> (Computer, Host) {
    let mut options = HostOptions::new(format!("desktop:{id}"));
    options.allow_control = true;
    let host = Host::builder(options)
        .backend(|| Ok(Screen))
        .start(client)
        .await
        .unwrap();
    let computer = Computer {
        id: id.into(),
        name: id.into(),
        source: Source::Remembered,
        computer: None,
        desktop: Some(host.invitation().clone()),
    };
    (computer, host)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn saved_policy_restricts_only_its_own_agent_and_probes() {
    use PathPolicy::{Auto, RelayOnly};
    let relay = TestRelay::start_with_direct("fleet-policy", Some(loopback_direct())).await;
    let client = Client::from_credential(relay.addr().to_string(), admin_credential(), true, None);
    let fleet = Fleet::new();
    fleet
        .set_relay(client.clone(), ConnectOptions::default())
        .await;
    let (a, first) = share(&client, "first").await;
    let (mut b, second) = share(&client, "second").await;
    fleet.replace(vec![a.clone(), b.clone()]).await;
    let previous = fleet.driver("first").unwrap();
    let kept = fleet.driver("second").unwrap();
    for driver in [&previous, &kept] {
        driver
            .screenshot(Default::default(), Via::Desktop)
            .await
            .unwrap();
    }
    assert_eq!(first.status().viewer.unwrap().path, HostPath::Direct);
    assert_eq!(second.status().viewer.unwrap().path, HostPath::Direct);
    b.name = "renamed".into();
    fleet
        .replace_with_policies([(a.clone(), RelayOnly), (b, Auto)])
        .await;
    assert!(!previous.connected());
    assert!(
        previous
            .screenshot(Default::default(), Via::Desktop)
            .await
            .is_err()
    );
    assert!(Arc::ptr_eq(&kept, &fleet.driver("renamed").unwrap()));
    assert!(kept.connected());
    let before = client.sessions().await.unwrap().len();
    let current = fleet.driver("first").unwrap();
    current
        .screenshot(Default::default(), Via::Desktop)
        .await
        .unwrap();
    assert_eq!(first.status().viewer.unwrap().path, HostPath::Relay);
    let active = fleet.session_state("first").unwrap();
    assert_eq!(
        active.participants[0].path.unwrap().direct.skipped,
        Some("policy")
    );
    let direct = fleet.session_state("second").unwrap();
    assert_eq!(direct.participants[0].path.unwrap().path, Some("direct"));
    assert!(fleet.check("first").await.unwrap().desktop.is_ok());
    assert_eq!(
        fleet.preview("first", 640).await.unwrap().tier,
        Tier::Desktop
    );
    assert_eq!(client.sessions().await.unwrap().len(), before);
    assert_eq!(second.status().viewer.unwrap().path, HostPath::Direct);
    // An automatic device also respects a stricter fleet.
    fleet
        .set_relay(
            client,
            ConnectOptions {
                path: RelayOnly,
                ..Default::default()
            },
        )
        .await;
    fleet.replace(vec![a]).await;
    fleet
        .driver("first")
        .unwrap()
        .screenshot(Default::default(), Via::Desktop)
        .await
        .unwrap();
    assert_eq!(first.status().viewer.unwrap().path, HostPath::Relay);
    fleet.close().await;
    first.stop().await.unwrap();
    second.stop().await.unwrap();
}

/// Each participant owns its decision, even when the next one shares a
/// cooldown. Reading these decisions must never join or renew a session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn passive_observations_keep_the_human_and_agent_separate() {
    use pb_mapper_client::sdk::FallbackReason;
    use pb_mapper_desktop_viewer::{
        VideoCodec, ViewerConfig,
        test_support::{present, status_until},
    };
    use std::sync::atomic::{AtomicBool, Ordering};
    let relay = TestRelay::start("fleet-watch").await;
    let client = Client::from_credential(relay.addr().to_string(), admin_credential(), true, None);
    let fleet = Fleet::new();
    let (computer, host) = share(&client, "watch").await;
    fleet.replace(vec![computer]).await;
    assert_eq!(fleet.session_state("watch").unwrap().state, "idle");
    fleet
        .set_relay(client.clone(), ConnectOptions::default())
        .await;
    let viewer = Arc::new(
        Viewer::connect(
            &client,
            host.invitation(),
            ConnectOptions::default(),
            ViewerConfig::new(vec![VideoCodec::Jpeg]),
        )
        .await
        .unwrap(),
    );
    let stop = Arc::new(AtomicBool::new(false));
    let renderer = present(&viewer, stop.clone());
    status_until(&viewer, |s| s.fresh && s.stats.network.active.is_some()).await;
    viewer.request_control(true).unwrap();
    status_until(&viewer, |s| s.controlling).await;
    fleet.observe_viewer(client.credential_namespace(), host.invitation(), &viewer);
    for _ in 0..100 {
        let state = fleet.session_state("watch").unwrap();
        assert_eq!(state.participants.len(), 1);
        assert_eq!(state.state, "idle");
    }
    assert!(fleet.state().slots[0].driver.is_none());
    let driver = fleet.driver("watch").unwrap();
    driver
        .screenshot(Default::default(), Via::Desktop)
        .await
        .unwrap();
    // A caller reporting a slow application never invalidates an
    // established transport, triggers a probe or refreshes a picture.
    use pb_mapper_computer_sessions::{ApplicationState, PictureState};
    driver.report_application(Some(ApplicationState::Timeout));
    let before = host.metrics().sessions;
    let state = fleet.session_state("watch").unwrap();
    assert_eq!(state.participants.len(), 2);
    let recovery = fleet.inventory().remove(0).recovery.unwrap();
    assert_eq!(
        recovery.application.unwrap().state,
        ApplicationState::Timeout
    );
    assert_eq!(recovery.picture, PictureState::Recent);
    assert_eq!(state.state, "connected");
    let human = state.participants[0].path.unwrap();
    let agent = state.participants[1].path.unwrap();
    assert_eq!(human.path, Some("relay"));
    assert_eq!(human.direct.reason, Some(FallbackReason::NotOffered));
    assert_eq!(agent.path, Some("relay"));
    assert_ne!(human.attempt, agent.attempt);
    assert_eq!(agent.direct.skipped, Some("cooldown"));
    assert_eq!(agent.direct.origin, Some(human.attempt));
    assert!(agent.direct.reason.is_none());
    assert!(
        agent
            .direct
            .retry_in_ms
            .is_some_and(|ms| ms > 0 && ms <= 10_000)
    );
    let text = serde_json::to_string(&state).unwrap();
    for private in [
        "desktop:watch",
        "127.0.0.1",
        "synthetic",
        &host.invitation().token_text(),
    ] {
        assert!(!text.contains(private));
    }
    for _ in 0..100 {
        let state = fleet.session_state("watch").unwrap();
        assert_eq!(state.participants.len(), 2);
        assert_eq!(state.participants[0].path.unwrap().attempt, human.attempt);
        assert_eq!(state.participants[1].path.unwrap().attempt, agent.attempt);
    }
    assert_eq!(host.metrics().sessions, before);
    assert_eq!(host.status().viewers.len(), 2);
    assert!(viewer.status().controlling);
    fleet.release_idle(Duration::ZERO).await;
    let idle = fleet.session_state("watch").unwrap();
    assert_eq!(idle.participants.len(), 1);
    assert_eq!(idle.recovery.unwrap().picture, PictureState::LastPicture);
    viewer.stop().await.unwrap();
    stop.store(true, Ordering::Release);
    renderer.join().unwrap();
    driver
        .screenshot(Default::default(), Via::Desktop)
        .await
        .unwrap();
    let again = fleet.session_state("watch").unwrap();
    assert_eq!(again.participants.len(), 1);
    assert_ne!(again.participants[0].path.unwrap().attempt, agent.attempt);
    assert!(again.history.iter().any(|c| {
        c.closed
            && c.participant
                .path
                .is_some_and(|p| p.attempt == human.attempt)
    }));
    fleet.close().await;
    host.stop().await.unwrap();
}
