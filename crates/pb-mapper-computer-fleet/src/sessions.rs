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
    let host = Host::builder(HostOptions::new(format!("desktop:{id}")))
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
