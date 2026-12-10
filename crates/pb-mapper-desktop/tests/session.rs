//! End to end over a real relay, TLS and both v2 ends: the host's session on
//! receipt credit and thread C, and the viewer with a native-style consumer.
#![allow(clippy::unwrap_used)]
use pb_mapper_client::sdk::{Client, ConnectOptions, PathPolicy};
use pb_mapper_desktop::{
    Backend, ConnectError, Display, Host, HostOptions, HostState, Input, InputError, Invitation,
    Key, Pull, QualityPreset, Result, VideoCodec, VideoLimits, Viewer, ViewerConfig, ViewerStatus,
};
use pb_mapper_server::DirectServerConfig;
use pb_mapper_testkit::{Relay, admin_credential};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    thread::JoinHandle,
    time::Duration,
};

/// What a test backend saw, shared with the test.
#[derive(Default)]
struct Observation {
    captures: AtomicU32,
    inputs: AtomicU32,
    releases: AtomicU32,
    dropped: AtomicU32,
}

/// A JPEG desktop on a secondary display.
struct Desktop(Arc<Observation>);
impl Backend for Desktop {
    fn display(&mut self) -> Result<Display> {
        Ok(Display {
            id: 1,
            name: "Test display".into(),
            x: -1920,
            y: 0,
            width: 1920,
            height: 1080,
        })
    }
    fn capture(&mut self) -> Result<Vec<u8>> {
        self.0.captures.fetch_add(1, Ordering::Relaxed);
        Ok(vec![10, 20, 30, 40])
    }
    fn input(&mut self, _: &Input) -> Result<()> {
        self.0.inputs.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }
    fn release(&mut self) {
        self.0.releases.fetch_add(1, Ordering::AcqRel);
    }
}
impl Drop for Desktop {
    fn drop(&mut self) {
        self.0.dropped.fetch_add(1, Ordering::Relaxed);
    }
}

/// The same host and pin with another bearer token, as a well-formed `pbd1`.
fn forged(invitation: &Invitation) -> Invitation {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    let text = invitation.encode();
    let mut payload = URL_SAFE_NO_PAD.decode(&text["pbd1.".len()..]).unwrap();
    let check = payload.len() - 4;
    payload[check - 32..check].fill(b'x');
    let digest = ring::digest::digest(&ring::digest::SHA256, &payload[..check]);
    payload[check..].copy_from_slice(&digest.as_ref()[..4]);
    Invitation::decode(&format!("pbd1.{}", URL_SAFE_NO_PAD.encode(payload))).unwrap()
}

fn config(codec: VideoCodec) -> ViewerConfig {
    ViewerConfig {
        codecs: vec![codec],
        limits: VideoLimits::for_viewer(60.0),
        fps_override: false,
        quality: QualityPreset::Balanced,
        progress: None,
    }
}

/// A renderer on its own thread, as a native consumer runs: it pulls every
/// unit and, while presenting, presents it at once.
struct Renderer {
    presenting: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}
impl Renderer {
    fn start(viewer: &Viewer) -> Self {
        let consumer = viewer.video_sink().attach().unwrap();
        let presenting = Arc::new(AtomicBool::new(true));
        let stop = Arc::new(AtomicBool::new(false));
        let (present, done) = (presenting.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            let mut capacity = 4 << 20;
            while !done.load(Ordering::Acquire) {
                match consumer.next(Duration::from_millis(50), capacity) {
                    Pull::Unit(unit) => {
                        if present.load(Ordering::Acquire) {
                            consumer.presented(unit.generation, unit.frame_id);
                        }
                    }
                    Pull::NeedCapacity(needed) => capacity = needed,
                    Pull::Timeout | Pull::Paused => {}
                    Pull::Closed => break,
                }
            }
        });
        Self {
            presenting,
            stop,
            thread: Some(thread),
        }
    }
    fn present(&self, presenting: bool) {
        self.presenting.store(presenting, Ordering::Release);
    }
}
impl Drop for Renderer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap();
        }
    }
}

/// What `probe` first returns, checking every 10 ms for up to `limit`.
async fn poll<T>(limit: Duration, mut probe: impl FnMut() -> Option<T>) -> T {
    tokio::time::timeout(limit, async {
        loop {
            if let Some(value) = probe() {
                return value;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}

/// The viewer's status once `condition` holds, within 10 s.
async fn wait(viewer: &Viewer, condition: impl Fn(&ViewerStatus) -> bool) -> ViewerStatus {
    poll(Duration::from_secs(10), || {
        let status = viewer.status();
        condition(&status).then_some(status)
    })
    .await
}

/// Poll `condition` for up to `limit`.
async fn until(limit: Duration, mut condition: impl FnMut() -> bool) {
    poll(limit, || condition().then_some(())).await;
}

const SHIFT: [Input; 1] = [Input::Key {
    key: Key::Shift,
    down: true,
}];

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn encrypted_desktop_direct_and_relay_enforce_grants_and_owned_teardown() {
    let mut relay = Relay::start_with_direct(
        "desktop-session",
        Some(DirectServerConfig {
            listen: "127.0.0.1:0".parse().unwrap(),
            advertise: "127.0.0.1:0".parse().unwrap(),
        }),
    )
    .await;
    let client = Client::from_credential(relay.addr().to_string(), admin_credential(), true, None);
    for path in [PathPolicy::RelayOnly, PathPolicy::Auto] {
        let options = || ConnectOptions {
            path,
            ..Default::default()
        };
        let observed = Arc::new(Observation::default());
        let backend = observed.clone();
        let mut host_options = HostOptions::new("desktop:test");
        host_options.allow_control = true;
        let host = Host::builder(host_options)
            .backend(move || Ok(Desktop(backend.clone())))
            .start(&client)
            .await
            .unwrap();
        // A valid relay credential does not grant desktop access.
        let intruder = Viewer::connect(
            &client,
            &forged(host.invitation()),
            options(),
            config(VideoCodec::Jpeg),
        )
        .await;
        assert!(matches!(intruder, Err(ConnectError::Denied)));
        assert_eq!(observed.captures.load(Ordering::Relaxed), 0);

        let viewer = Viewer::connect(
            &client,
            host.invitation(),
            options(),
            config(VideoCodec::Jpeg),
        )
        .await
        .unwrap();
        let renderer = Renderer::start(&viewer);
        let viewed = wait(&viewer, |status| status.fresh).await;
        assert_eq!(
            viewed.stats.path,
            if path == PathPolicy::Auto {
                "direct"
            } else {
                "relay"
            }
        );
        // A direct path's link reaches the status, under the names the app
        // reads; the relay has none.
        let stats = serde_json::to_value(&viewed.stats).unwrap();
        let link = &stats["link"];
        if path == PathPolicy::Auto {
            for key in [
                "kind",
                "family",
                "via",
                "peer",
                "transport",
                "rtt_ms",
                "min_rtt_ms",
                "setup_ms",
            ] {
                assert!(!link[key].is_null(), "{key} missing: {link}");
            }
            for key in ["local_ip", "same_lan"] {
                assert!(link.get(key).is_some(), "{key} missing: {link}");
            }
        } else {
            assert!(link.is_null(), "{link}");
        }
        assert!(matches!(
            viewer.input(viewed.generation, &SHIFT),
            Err(InputError::NotControlling)
        ));

        // Control starts a new generation: input needs one of its frames
        // presented through the consumer, not the frame shown before.
        renderer.present(false);
        viewer.request_control(true).unwrap();
        let granted = wait(&viewer, |status| status.controlling).await;
        assert!(granted.generation > viewed.generation);
        assert!(matches!(
            viewer.input(granted.generation, &SHIFT),
            Err(InputError::NotFresh)
        ));
        renderer.present(true);
        let controlled = wait(&viewer, |status| status.controlling && status.fresh).await;
        viewer.input(controlled.generation, &SHIFT).unwrap();
        until(Duration::from_secs(3), || {
            observed.inputs.load(Ordering::Acquire) == 1
        })
        .await;

        // Repeated releases coalesce on the way to the host.
        let releases = observed.releases.load(Ordering::Acquire);
        for _ in 0..1000 {
            viewer.release_input().unwrap();
        }
        until(Duration::from_secs(3), || {
            observed.releases.load(Ordering::Acquire) > releases
        })
        .await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        let released = observed.releases.load(Ordering::Acquire) - releases;
        assert!(released < 100, "{released} releases reached the backend");

        host.set_control_allowed(false);
        let revoked = wait(&viewer, |status| {
            !status.controlling && !status.control_allowed
        })
        .await;
        assert!(viewer.input(revoked.generation, &SHIFT).is_err());
        assert_eq!(observed.inputs.load(Ordering::Acquire), 1);
        // Direct ownership survives coordinator loss; relay transport need not.
        if path == PathPolicy::Auto {
            relay.stop_server().await;
            let frame = revoked.presented.unwrap().frame_id;
            wait(&viewer, |status| {
                status
                    .presented
                    .is_some_and(|presented| presented.frame_id > frame)
            })
            .await;
        }
        viewer.stop().await.unwrap();
        drop(renderer);
        until(Duration::from_secs(5), || {
            host.status().state == HostState::Waiting
        })
        .await;
        let stopped = host.status();
        assert!(stopped.message.is_empty(), "{}", stopped.message);
        host.stop().await.unwrap();
        assert_eq!(observed.dropped.load(Ordering::Relaxed), 1);
    }
}
