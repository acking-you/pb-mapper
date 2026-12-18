use super::*;
use crate::{
    Backend, DesktopContext, Display, EncodedFrame, Host, HostOptions, Input, Pull, QualityPreset,
    VideoFormat, VideoLimits, VideoRate, Viewer,
    test_support::{status_until, until_within},
};
use pb_mapper_testkit::{Relay, Shape, ShapedLink, admin_credential, shaped_link};
use std::sync::{
    Mutex as StdMutex,
    atomic::{AtomicBool, Ordering},
};

/// A 1080p H.264 desktop whose units are 64 bytes each.
struct Desktop;
impl Backend for Desktop {
    fn display(&mut self) -> crate::Result<Display> {
        Ok(Display {
            id: 1,
            name: "standby".into(),
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        })
    }
    fn capture(&mut self) -> crate::Result<Vec<u8>> {
        Ok(vec![1])
    }
    fn capture_video(
        &mut self,
        _: &DesktopContext,
        codec: VideoCodec,
        keyframe: bool,
        _: VideoRate,
    ) -> crate::Result<Option<EncodedFrame>> {
        Ok(Some(EncodedFrame {
            format: VideoFormat {
                codec,
                width: 1920,
                height: 1080,
                keyframe,
                ..VideoFormat::default()
            },
            bytes: vec![if keyframe { 0x65 } else { 0x41 }; 64],
        }))
    }
    fn input(&mut self, _: &Input) -> crate::Result<()> {
        Ok(())
    }
    fn release(&mut self) {}
}

/// When a renderer presented each unit, and when the unit was read.
#[derive(Default)]
struct Shown {
    units: StdMutex<Vec<(Instant, Instant, bool, bool)>>,
}
impl Shown {
    /// When the first IDR after a discontinuity read after `after` was
    /// presented.
    fn first_restart_after(&self, after: Instant) -> Option<Instant> {
        self.units
            .lock()
            .unwrap()
            .iter()
            .find(|(_, read, keyframe, discontinuity)| *read > after && *keyframe && *discontinuity)
            .map(|(shown, _, _, _)| *shown)
    }
}

/// A renderer that presents every unit at once, noting each.
fn render(viewer: &Viewer, stop: Arc<AtomicBool>) -> (Arc<Shown>, std::thread::JoinHandle<()>) {
    let consumer = viewer.video_sink().attach_decoder().unwrap();
    let shown = Arc::new(Shown::default());
    let log = shown.clone();
    let thread = std::thread::spawn(move || {
        // Native decoders reject generations older than the last one shown.
        let mut generation = 0;
        while !stop.load(Ordering::Acquire) {
            if let Pull::Unit(unit) = consumer.next(Duration::from_millis(20), 4 << 20) {
                if unit.generation < generation
                    || !consumer.presented(unit.generation, unit.frame_id)
                {
                    continue;
                }
                generation = unit.generation;
                log.units.lock().unwrap().push((
                    Instant::now(),
                    unit.received_at,
                    unit.keyframe,
                    unit.discontinuity,
                ));
            }
        }
    });
    (shown, thread)
}

/// A relay, a host of `Desktop` that allows control, and two shaped
/// links to the relay: the live session's, and its standby's.
struct Pair {
    host: Host,
    clients: [Client; 2],
    links: [Option<ShapedLink>; 2],
    _relay: Relay,
}
impl Pair {
    async fn start(name: &str) -> Self {
        let relay = Relay::start(&format!("desktop-{name}")).await;
        let client = |addr: std::net::SocketAddr| {
            Client::from_credential(addr.to_string(), admin_credential(), true, None)
        };
        let mut options = HostOptions::new(format!("desktop:{name}"));
        options.allow_control = true;
        options.allow_direct = false;
        let host = Host::builder(options)
            .backend(|| Ok(Desktop))
            .start(&client(relay.addr()))
            .await
            .unwrap();
        let links = [
            shaped_link(relay.addr(), Arc::new(Shape::default())).await,
            shaped_link(relay.addr(), Arc::new(Shape::default())).await,
        ];
        Self {
            host,
            clients: [client(links[0].addr()), client(links[1].addr())],
            links: links.map(Some),
            _relay: relay,
        }
    }
    /// The live session's link goes away, closing every connection it
    /// carries, both ways.
    fn cut_live(&mut self) {
        self.links[0] = None;
    }
    /// A viewer through the first link, relay only, with a standby
    /// through the second when `standby`.
    async fn viewer(&self, standby: bool) -> Viewer {
        let options = ConnectOptions {
            path: PathPolicy::RelayOnly,
            ..ConnectOptions::default()
        };
        let mut config = ViewerConfig::new(vec![VideoCodec::H264]);
        config.limits = VideoLimits::for_viewer(60.0);
        config.quality = QualityPreset::Balanced;
        let hooks = Hooks {
            relay: standby.then(|| self.clients[1].clone()),
        };
        Viewer::connect_with_hooks(
            &self.clients[0],
            self.host.invitation(),
            options,
            config,
            hooks,
        )
        .await
        .unwrap()
    }
    /// The host's relayed sessions: a viewer's live one and its
    /// standby's.
    fn relayed(&self) -> u64 {
        self.host.metrics().sessions.active_relay
    }
}

/// A live connection that fails gives way at once to a standby that
/// lives, without waiting out the silence: the picture comes back from
/// an IDR, and control with it, whether the host saw the failure before
/// the viewer's resume, and handed the standby the place paused, or
/// after.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_session_gives_way_at_once() {
    let mut pair = Pair::start("standby-failed").await;
    let viewer = pair.viewer(true).await;
    let stop = Arc::new(AtomicBool::new(false));
    let (shown, renderer) = render(&viewer, stop.clone());
    status_until(&viewer, |status| status.fresh).await;
    viewer.request_control(true).unwrap();
    // Releasing control advances the live session's generation. A newly
    // promoted host session starts its own counter from scratch.
    let live = status_until(&viewer, |status| status.controlling && status.fresh).await;
    viewer.request_control(false).unwrap();
    status_until(&viewer, |status| {
        status.generation > live.generation && status.fresh
    })
    .await;
    viewer.request_control(true).unwrap();
    status_until(&viewer, |status| status.controlling && status.fresh).await;
    until_within(Duration::from_secs(10), || pair.relayed() == 2).await;
    let ready = status_until(&viewer, |status| status.stats.network.standby.is_some()).await;
    let original = ready.stats.network.active.unwrap();
    let spare = ready.stats.network.standby.unwrap();
    assert_ne!(original.attempt, spare.attempt);
    tokio::time::sleep(Duration::from_millis(300)).await;

    let cut = Instant::now();
    pair.cut_live();
    // What the old connection still had in flight may come after the
    // cut; the new session starts with an IDR after a discontinuity.
    until_within(Duration::from_secs(3), || {
        shown.first_restart_after(cut).is_some()
    })
    .await;
    let back = shown.first_restart_after(cut).unwrap();
    assert!(
        back.duration_since(cut) < SILENCE_MIN,
        "{:?}",
        back.duration_since(cut)
    );
    let status = status_until(&viewer, |status| status.controlling && status.fresh).await;
    assert_ne!(status.state, crate::ViewerState::Stopped);
    let network = status.stats.network;
    assert_eq!(network.previous.unwrap().attempt, original.attempt);
    assert_eq!(network.active.unwrap().attempt, spare.attempt);
    assert_eq!(network.active.unwrap().direct.skipped, Some("failover"));
    assert_eq!(network.generation, 1);
    assert_eq!(pair.host.status().viewers.len(), 1);
    viewer.stop().await.unwrap();
    stop.store(true, Ordering::Release);
    renderer.join().unwrap();
    pair.host.stop().await.unwrap();
}
