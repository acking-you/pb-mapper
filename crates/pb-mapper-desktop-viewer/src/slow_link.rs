//! Explicit acceptance over a real relay and TLS, with a synthetic
//! asynchronous encoder and a simulated decoder: pipeline observations, not a
//! GPU benchmark or real rendered fps. Each case shapes the viewer's link to
//! the relay and reads the host's once-a-second `desktop_feedback_interval`
//! trace; `direct_quic_on_lossy_links` instead carries the session over one
//! QUIC connection with the direct transport, through a lossy hop. The cases
//! run one at a time. Run with:
//! cargo test -p pb-mapper-desktop-viewer -- --ignored --nocapture slow_link
use crate::*;
use pb_mapper_client::sdk::{
    Client, CongestionControl, ConnectOptions, PathPolicy, direct_transport_config,
};
use pb_mapper_testkit::{
    LossyQuicPair, LossyShape, Relay, Shape, ShapedLink, admin_credential, lossy_quic_pair,
    shaped_link_each_way,
};
use std::{
    collections::{BTreeSet, VecDeque},
    future::Future,
    net::SocketAddr,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use tracing_subscriber::{Layer, filter::Targets, layer::SubscriberExt};

mod trace;
use trace::*;
mod pipeline;
use pipeline::*;

/// Balanced's start at 1080p and 60 fps: 66 667 bits per frame (perf 5.9.1).
const START_BPS: u64 = 4_000_000;
/// Balanced's most and fewest bits per frame at 1080p.
const BPF_MAX: u64 = 133_333;
const BPF_FLOOR: u64 = 16_667;
/// Balanced's ceiling under the viewer's 60 fps limit.
const CEILING_FPS: u64 = 60;
/// The synthetic encoder's usual latency, and when an output left in it is
/// lost.
const ENCODE_TIME: Duration = Duration::from_millis(8);
const ENCODER_EXPIRY: Duration = Duration::from_millis(250);
/// A LAN or nearby direct path, one way.
const SHORT_PATH_MS: u64 = 18;
const FEEDBACK: &str = "pb_mapper_desktop::feedback";
/// The highest pace the rate-model latch looks at: 0.75 × the nominal 60.
const LATCH_PACE: u64 = (qos::LATCH_PACE_RATIO * CEILING_FPS as f64) as u64;
/// How soon after the pace falls to `LATCH_PACE` an encoder that budgets per
/// second must be latched to the timestamp model.
const LATCH_WITHIN: Duration = Duration::from_millis(2500);
const FRAMES: &str = "pb_mapper_desktop::frames";

/// A relay, a host of the synthetic encoder, and a viewer that reaches it
/// through the relay, over a shaped link when there is a `shape`.
struct Rig {
    host: Host,
    viewer: Viewer,
    /// When the viewer began `Viewer::connect`.
    connecting: Instant,
    probe: Arc<Probe>,
    /// The host's client, on the relay itself, and the viewer's.
    clients: [Client; 2],
    /// The shaped hop the viewer reaches the relay through, if any, held
    /// while the rig lives. The testkit does not name its type.
    _link: Option<ShapedLink>,
    _relay: Relay,
}
impl Rig {
    async fn start(name: &str, shape: Option<Arc<Shape>>, sizes: Sizes) -> Self {
        Self::with_encoder(name, shape, sizes, ENCODE_TIME).await
    }
    async fn with_encoder(
        name: &str,
        shape: Option<Arc<Shape>>,
        sizes: Sizes,
        latency: Duration,
    ) -> Self {
        Self::at_fps(name, shape, sizes, latency, CEILING_FPS as u32).await
    }
    /// A rig whose viewer asks for `fps`: its display's rate at 60, otherwise
    /// the user's own choice, which is every preset's ceiling.
    async fn at_fps(
        name: &str,
        shape: Option<Arc<Shape>>,
        sizes: Sizes,
        latency: Duration,
        fps: u32,
    ) -> Self {
        let link = shape.map(|shape| (shape.clone(), shape));
        Self::build(name, link, sizes, (latency, false), fps).await
    }
    /// `at_fps` with an encoder that, when `serial`, serves its pictures one
    /// at a time, `latency` each.
    async fn with_serial(
        name: &str,
        shape: Option<Arc<Shape>>,
        latency: Duration,
        serial: bool,
        fps: u32,
    ) -> Self {
        let link = shape.map(|shape| (shape.clone(), shape));
        Self::build(name, link, TYPICAL, (latency, serial), fps).await
    }
    /// A rig whose viewer's link is shaped `up`, toward the relay, apart from
    /// `down`, toward the viewer.
    async fn each_way(name: &str, up: Arc<Shape>, down: Arc<Shape>, sizes: Sizes) -> Self {
        Self::build(
            name,
            Some((up, down)),
            sizes,
            (ENCODE_TIME, false),
            CEILING_FPS as u32,
        )
        .await
    }
    /// `encoder` is the latency and whether the encoder is serial.
    async fn build(
        name: &str,
        link: Option<(Arc<Shape>, Arc<Shape>)>,
        sizes: Sizes,
        encoder: (Duration, bool),
        fps: u32,
    ) -> Self {
        Self::build_with(name, link, sizes, encoder, viewer_config(fps)).await
    }
    /// A rig on the relay's unshaped link whose viewer connects with
    /// `config`.
    async fn with_config(name: &str, config: ViewerConfig) -> Self {
        Self::build_with(name, None, TYPICAL, (ENCODE_TIME, false), config).await
    }
    async fn build_with(
        name: &str,
        link: Option<(Arc<Shape>, Arc<Shape>)>,
        sizes: Sizes,
        encoder: (Duration, bool),
        config: ViewerConfig,
    ) -> Self {
        let (latency, serial) = encoder;
        let relay = Relay::start(&format!("desktop-{name}")).await;
        let client = |addr: SocketAddr| {
            Client::from_credential(addr.to_string(), admin_credential(), true, None)
        };
        let local = client(relay.addr());
        let probe = Arc::new(Probe::default());
        let source = probe.clone();
        let mut options = HostOptions::new(format!("desktop:{name}"));
        options.allow_control = true;
        options.allow_direct = false;
        let host = Host::builder(options)
            .backend(move || {
                Ok(SyntheticEncoder {
                    probe: source.clone(),
                    sizes,
                    latency,
                    serial,
                    nominal_fps: 0,
                    frames: 0,
                    last_capture: None,
                    pending: VecDeque::new(),
                })
            })
            .start(&local)
            .await
            .unwrap();
        let (remote, link) = match link {
            Some((up, down)) => {
                let link = shaped_link_each_way(relay.addr(), up, down).await;
                (client(link.addr()), Some(link))
            }
            None => (client(relay.addr()), None),
        };
        let connecting = Instant::now();
        let viewer = connect_viewer_with(&remote, &host, config).await;
        Self {
            host,
            viewer,
            connecting,
            probe,
            clients: [local, remote],
            _link: link,
            _relay: relay,
        }
    }
    /// Another viewer of the host, on the relay's unshaped link.
    async fn second_viewer(&self) -> Viewer {
        connect_viewer(&self.clients[0], &self.host).await
    }
    fn expired(&self) -> u32 {
        self.probe.expired.load(Ordering::Relaxed)
    }
    async fn stop(&self) {
        self.viewer.stop().await.unwrap();
        self.host.stop().await.unwrap();
    }
}

/// A viewer of `host` through `client`, on the relay.
async fn connect_viewer(client: &Client, host: &Host) -> Viewer {
    connect_viewer_at(client, host, CEILING_FPS as u32).await
}

/// A viewer of `host` through `client`, on the relay, asking for `fps`.
async fn connect_viewer_at(client: &Client, host: &Host, fps: u32) -> Viewer {
    connect_viewer_with(client, host, viewer_config(fps)).await
}

/// A Balanced viewer asking for `fps`: its display's rate at 60, otherwise
/// the user's own choice.
fn viewer_config(fps: u32) -> ViewerConfig {
    ViewerConfig {
        codecs: vec![VideoCodec::H264],
        limits: VideoLimits::for_viewer(f64::from(fps)),
        fps_override: u64::from(fps) != CEILING_FPS,
        quality: QualityPreset::Balanced,
        progress: None,
    }
}

/// A viewer of `host` through `client`, on the relay.
async fn connect_viewer_with(client: &Client, host: &Host, config: ViewerConfig) -> Viewer {
    Viewer::connect(
        client,
        host.invitation(),
        ConnectOptions {
            path: PathPolicy::RelayOnly,
            ..Default::default()
        },
        config,
    )
    .await
    .unwrap()
}

fn ms(since: Instant) -> f64 {
    since.elapsed().as_secs_f64() * 1000.0
}

/// The viewer's received fps, sampled once a second for `seconds`.
async fn received_fps(viewer: &Viewer, seconds: u64) -> Vec<f32> {
    let mut samples = Vec::new();
    for _ in 0..seconds {
        tokio::time::sleep(Duration::from_secs(1)).await;
        samples.push(viewer.status().stats.received_fps);
    }
    samples
}

fn mean(samples: &[f32]) -> f32 {
    samples.iter().sum::<f32>() / samples.len().max(1) as f32
}

fn mean_pace(intervals: &[Interval]) -> f64 {
    intervals
        .iter()
        .map(|interval| interval.pace_fps)
        .sum::<u64>() as f64
        / intervals.len().max(1) as f64
}

fn caps(intervals: &[Interval]) -> Vec<Option<u64>> {
    intervals
        .iter()
        .map(|interval| interval.viewer_cap)
        .collect()
}

/// The 95th percentile, by rank.
fn p95(mut values: Vec<u64>) -> Option<u64> {
    values.sort_unstable();
    let rank = (values.len() * 95).div_ceil(100);
    values.get(rank.checked_sub(1)?).copied()
}

/// The first interval in `from..` that `found` accepts, waiting up to `limit`
/// for it; how long after `from` it was traced.
async fn first_after(
    trace: &Trace,
    from: Instant,
    limit: Duration,
    found: impl Fn(&Interval) -> bool,
) -> Option<Duration> {
    loop {
        let first = trace
            .between(from, Instant::now())
            .into_iter()
            .find(|interval| found(interval));
        if first.is_some() || from.elapsed() > limit {
            return first.map(|interval| interval.at - from);
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

const RESYNC_ROUNDS: usize = 8;
/// Far longer than the viewer's least interval between two requests, so the
/// limiter holds a round's request back only for one the viewer sent itself.
const RESYNC_SPACING: Duration = Duration::from_secs(2);
const RESYNC_LIMIT: Duration = Duration::from_secs(5);

/// The counters a resync case reads before and after its rounds.
struct Counters {
    status: ViewerStatus,
    /// The host's dropped frames and the units the viewer's sink discarded.
    drops: (u64, u64),
}
impl Counters {
    fn read(viewer: &Viewer) -> Self {
        Self {
            status: viewer.status(),
            drops: viewer.drops(),
        }
    }
}

/// The longest a measured run waits for anything.
const STANDBY_LIMIT: Duration = Duration::from_secs(15);

/// Poll `probe` every 5 ms until it answers, for up to `STANDBY_LIMIT`.
async fn first<T>(mut probe: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + STANDBY_LIMIT;
    while Instant::now() < deadline {
        if let Some(value) = probe() {
            return Some(value);
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    None
}

mod consumer;
mod direct;
mod keyframes;
mod latency;
mod limits;
mod reconnect;
mod reverse;
mod standby;
