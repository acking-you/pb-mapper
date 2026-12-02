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

/// When a backend encoded each IDR.
#[derive(Default)]
pub(crate) struct Keyframes(StdMutex<Vec<Instant>>);
impl Keyframes {
    pub(crate) fn count(&self) -> usize {
        self.0.lock().unwrap().len()
    }
    /// Those encoded from `from` up to `to`.
    pub(crate) fn between(&self, from: Instant, to: Instant) -> usize {
        let at = self.0.lock().unwrap();
        at.iter().filter(|at| **at >= from && **at < to).count()
    }
}

/// A 1080p H.264 desktop whose units are 64 bytes each, noting when it
/// encoded each IDR.
pub(crate) struct Counting(pub(crate) Arc<Keyframes>);
impl Backend for Counting {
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
        if keyframe {
            self.0.0.lock().unwrap().push(Instant::now());
        }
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
pub(crate) struct Shown {
    pub(crate) units: StdMutex<Vec<(Instant, Instant, bool, bool)>>,
}
impl Shown {
    /// The first unit read after `after`: when it was presented, and
    /// whether it was a keyframe after a discontinuity.
    pub(crate) fn first_read_after(&self, after: Instant) -> Option<(Instant, bool)> {
        self.units
            .lock()
            .unwrap()
            .iter()
            .find(|(_, read, _, _)| *read > after)
            .map(|(shown, _, keyframe, discontinuity)| (*shown, *keyframe && *discontinuity))
    }
    /// When the first IDR after a discontinuity read after `after` was
    /// presented.
    pub(crate) fn first_restart_after(&self, after: Instant) -> Option<Instant> {
        self.units
            .lock()
            .unwrap()
            .iter()
            .find(|(_, read, keyframe, discontinuity)| *read > after && *keyframe && *discontinuity)
            .map(|(shown, _, _, _)| *shown)
    }
}

/// A renderer that presents every unit at once, noting each.
pub(crate) fn render(
    viewer: &Viewer,
    stop: Arc<AtomicBool>,
) -> (Arc<Shown>, std::thread::JoinHandle<()>) {
    let consumer = viewer.video_sink().attach().unwrap();
    let shown = Arc::new(Shown::default());
    let log = shown.clone();
    let thread = std::thread::spawn(move || {
        while !stop.load(Ordering::Acquire) {
            if let Pull::Unit(unit) = consumer.next(Duration::from_millis(20), 4 << 20) {
                consumer.presented(unit.generation, unit.frame_id);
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

/// A relay, a host of `Counting` that allows control, and two shaped
/// links to the relay: the live session's, and its standby's.
pub(crate) struct Pair {
    pub(crate) host: Host,
    pub(crate) keyframes: Arc<Keyframes>,
    pub(crate) live: Arc<Shape>,
    pub(crate) clients: [Client; 2],
    links: [Option<ShapedLink>; 2],
    _relay: Relay,
}
impl Pair {
    pub(crate) async fn start(name: &str) -> Self {
        let relay = Relay::start(&format!("desktop-{name}")).await;
        let client = |addr: std::net::SocketAddr| {
            Client::from_credential(addr.to_string(), admin_credential(), true, None)
        };
        let keyframes = Arc::new(Keyframes::default());
        let counted = keyframes.clone();
        let mut options = HostOptions::new(format!("desktop:{name}"));
        options.allow_control = true;
        options.allow_direct = false;
        let host = Host::builder(options)
            .backend(move || Ok(Counting(counted.clone())))
            .start(&client(relay.addr()))
            .await
            .unwrap();
        let live = Arc::new(Shape::default());
        let links = [
            shaped_link(relay.addr(), live.clone()).await,
            shaped_link(relay.addr(), Arc::new(Shape::default())).await,
        ];
        Self {
            host,
            keyframes,
            live,
            clients: [client(links[0].addr()), client(links[1].addr())],
            links: links.map(Some),
            _relay: relay,
        }
    }
    /// The live session's link goes away, closing every connection it
    /// carries, both ways.
    pub(crate) fn cut_live(&mut self) {
        self.links[0] = None;
    }
    /// A viewer through the first link, relay only, with a standby
    /// through the second when `standby`.
    pub(crate) async fn viewer(&self, standby: bool) -> Viewer {
        let options = ConnectOptions {
            path: PathPolicy::RelayOnly,
            ..ConnectOptions::default()
        };
        let mut config = ViewerConfig::new(vec![VideoCodec::H264]);
        config.limits = VideoLimits::for_viewer(60.0);
        config.quality = QualityPreset::Balanced;
        let hooks = Hooks {
            relay: standby.then(|| self.clients[1].clone()),
            fell_back: false,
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
    pub(crate) fn relayed(&self) -> u64 {
        self.host.metrics().sessions.active_relay
    }
}

/// A live connection that goes silent while the relay lives gives way to
/// the standby on the other link within the silence it is allowed and
/// an IDR: the picture comes back, from a keyframe after a
/// discontinuity, before the read timeout would have ended the session,
/// control comes back with it, and the host still holds one viewer.
/// While the live connection is healthy, its standby takes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_standby_takes_over_a_silent_session_on_the_other_path() {
    let pair = Pair::start("standby-silent").await;
    let viewer = pair.viewer(true).await;
    let stop = Arc::new(AtomicBool::new(false));
    let (shown, renderer) = render(&viewer, stop.clone());
    status_until(&viewer, |status| status.fresh).await;
    viewer.request_control(true).unwrap();
    status_until(&viewer, |status| status.controlling && status.fresh).await;
    until_within(Duration::from_secs(10), || pair.relayed() == 2).await;
    let started = pair.host.status().viewers[0].started_unix_ms;
    tokio::time::sleep(SILENCE_MIN * 2).await;
    assert_eq!(pair.host.status().viewers[0].started_unix_ms, started);

    let blocked = Instant::now();
    pair.live.blocked.store(true, Ordering::Relaxed);
    until_within(Duration::from_secs(4), || {
        shown.first_read_after(blocked + SILENCE_MIN).is_some()
    })
    .await;
    let (back, keyframe) = shown.first_read_after(blocked + SILENCE_MIN).unwrap();
    assert!(keyframe, "the first picture after the switch is an IDR");
    assert!(
        back.duration_since(blocked) < super::super::session::VIEWER_HEADER_TIMEOUT,
        "{:?}",
        back.duration_since(blocked)
    );
    let status = status_until(&viewer, |status| status.controlling && status.fresh).await;
    assert_ne!(status.state, crate::ViewerState::Stopped);
    let host = pair.host.status();
    assert_eq!(host.viewers.len(), 1);
    assert_ne!(host.viewers[0].started_unix_ms, started);
    viewer.stop().await.unwrap();
    stop.store(true, Ordering::Release);
    renderer.join().unwrap();
    pair.host.stop().await.unwrap();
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
    status_until(&viewer, |status| status.controlling && status.fresh).await;
    until_within(Duration::from_secs(10), || pair.relayed() == 2).await;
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
    assert_eq!(pair.host.status().viewers.len(), 1);
    viewer.stop().await.unwrap();
    stop.store(true, Ordering::Release);
    renderer.join().unwrap();
    pair.host.stop().await.unwrap();
}

/// A relayed session whose direct fell back for a while gets a direct
/// standby, which takes its place as soon as it commits: the session
/// runs direct from then, its picture back from an IDR.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_committed_direct_standby_takes_a_relayed_sessions_place() {
    let relay = Relay::start_with_direct(
        "desktop-standby-upgrade",
        Some(pb_mapper_testkit::loopback_direct()),
    )
    .await;
    let client = Client::from_credential(relay.addr().to_string(), admin_credential(), true, None);
    let keyframes = Arc::new(Keyframes::default());
    let counted = keyframes.clone();
    let mut options = HostOptions::new("desktop:standby-upgrade");
    options.allow_control = true;
    let host = Host::builder(options)
        .backend(move || Ok(Counting(counted.clone())))
        .start(&client)
        .await
        .unwrap();
    let viewer = Viewer::connect_with_hooks(
        &client,
        host.invitation(),
        ConnectOptions {
            path: PathPolicy::RelayOnly,
            ..ConnectOptions::default()
        },
        ViewerConfig::new(vec![VideoCodec::H264]),
        Hooks {
            relay: None,
            fell_back: true,
        },
    )
    .await
    .unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let (_shown, renderer) = render(&viewer, stop.clone());
    let relayed = status_until(&viewer, |status| status.fresh).await;
    assert_eq!(relayed.stats.path, "relay");
    let direct = status_until(&viewer, |status| {
        status.fresh && status.stats.path == "direct"
    })
    .await;
    assert_ne!(direct.state, crate::ViewerState::Stopped);
    assert_eq!(host.status().viewers.len(), 1);
    assert_eq!(viewer.metrics().unwrap().sessions.active_direct, 1);
    viewer.stop().await.unwrap();
    stop.store(true, Ordering::Release);
    renderer.join().unwrap();
    host.stop().await.unwrap();
}
