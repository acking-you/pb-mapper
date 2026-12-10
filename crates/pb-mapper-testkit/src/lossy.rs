//! A UDP hop that loses, delays and polices datagrams, adjustable while
//! traffic runs: a lossy long path for QUIC, in one process, and a QUIC
//! connection across one with the transports a case names.
//!
//! Each direction is one ordered queue, as airhand's `lossy_quic_pair` has
//! it: datagrams leave in the order they came, each `delay` after it came,
//! so a late timer releases a batch late rather than reordering it. Every
//! datagram is copied; this is test support and never sits on a data path.

use std::net::{SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::Instant;

/// The socket buffers every socket of a lossy path asks for: one IDR's
/// burst of datagrams must not overflow them, or a path meant to be
/// lossless loses too. Platforms may grant less.
pub const LOSSY_SOCKET_BUFFER: usize = 4 << 20;

/// How much a policer lets through at once: this long at its rate.
pub const POLICER_BURST: Duration = Duration::from_millis(50);

/// The fewest bytes a policer's bucket holds, whatever its rate: two
/// full-size datagrams.
const POLICER_BURST_MIN: f64 = 3000.0;

/// Datagrams one direction holds; past it, one is dropped, as a full
/// router queue drops.
const QUEUE: usize = 1 << 16;

/// How a [`lossy_udp`] hop treats each direction alike, changeable while
/// it runs.
#[derive(Default)]
pub struct LossyShape {
    /// Datagrams dropped at random, in parts per million.
    pub loss_ppm: AtomicU32,
    /// How long each datagram is held, one way, in microseconds.
    pub delay_us: AtomicU64,
    /// The policer's rate in bits per second; 0 is none. Its token bucket
    /// holds [`POLICER_BURST`] of the rate, and a datagram the bucket cannot
    /// pay for is dropped, not queued.
    pub rate_bps: AtomicU64,
}

impl LossyShape {
    /// `loss` as a fraction (0.01 is 1%), `delay` one way, and the
    /// policer's `rate_bps` (0 for none).
    pub fn new(loss: f64, delay: Duration, rate_bps: u64) -> Arc<Self> {
        let shape = Self::default();
        shape.set_loss(loss);
        shape
            .delay_us
            .store(delay.as_micros() as u64, Ordering::Relaxed);
        shape.rate_bps.store(rate_bps, Ordering::Relaxed);
        Arc::new(shape)
    }

    /// Lose `loss` of the datagrams from now on, as a fraction.
    pub fn set_loss(&self, loss: f64) {
        let ppm = (loss.clamp(0.0, 1.0) * 1e6).round() as u32;
        self.loss_ppm.store(ppm, Ordering::Relaxed);
    }
}

/// What one direction of a [`lossy_udp`] hop did with its datagrams.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LossyCounts {
    pub forwarded: u64,
    /// Dropped at random.
    pub lost: u64,
    /// Dropped by the policer.
    pub policed: u64,
    /// Dropped with the queue full.
    pub overflowed: u64,
}

#[derive(Default)]
struct Counters {
    forwarded: AtomicU64,
    lost: AtomicU64,
    policed: AtomicU64,
    overflowed: AtomicU64,
}

impl Counters {
    fn read(&self) -> LossyCounts {
        LossyCounts {
            forwarded: self.forwarded.load(Ordering::Relaxed),
            lost: self.lost.load(Ordering::Relaxed),
            policed: self.policed.load(Ordering::Relaxed),
            overflowed: self.overflowed.load(Ordering::Relaxed),
        }
    }
}

/// A running [`lossy_udp`] hop. Dropping it stops the hop.
pub struct LossyUdp {
    addr: SocketAddr,
    /// Toward the target, and back toward whoever sent to the hop.
    counters: [Arc<Counters>; 2],
    _tasks: JoinSet<()>,
}

impl LossyUdp {
    /// Where to send in place of the target.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// What the hop did toward the target, and back.
    pub fn counts(&self) -> [LossyCounts; 2] {
        [self.counters[0].read(), self.counters[1].read()]
    }
}

/// A UDP socket bound to `addr`, nonblocking, asking for
/// [`LOSSY_SOCKET_BUFFER`] each way: what each end of a lossy path binds.
fn lossy_udp_socket(addr: SocketAddr) -> std::io::Result<UdpSocket> {
    let socket = socket2::Socket::new(
        socket2::Domain::for_address(addr),
        socket2::Type::DGRAM,
        Some(socket2::Protocol::UDP),
    )?;
    // Best effort: a platform that grants less still forwards.
    let _ = socket.set_recv_buffer_size(LOSSY_SOCKET_BUFFER);
    let _ = socket.set_send_buffer_size(LOSSY_SOCKET_BUFFER);
    socket.set_nonblocking(true)?;
    socket.bind(&addr.into())?;
    Ok(socket.into())
}

/// A UDP hop on loopback in front of `target`, shaped by `shape` each way
/// while it runs. Datagrams from `target` go to whoever last sent to the
/// hop. The random losses come from a fixed seed, so a run loses the same
/// datagrams as the last at the same loss.
pub async fn lossy_udp(target: SocketAddr, shape: Arc<LossyShape>) -> LossyUdp {
    let socket = Arc::new(
        tokio::net::UdpSocket::from_std(
            lossy_udp_socket(SocketAddr::from(([127, 0, 0, 1], 0))).unwrap(),
        )
        .unwrap(),
    );
    let addr = socket.local_addr().unwrap();
    let counters: [Arc<Counters>; 2] = [Arc::default(), Arc::default()];
    let mut tasks = JoinSet::new();
    let (to_target, up) = mpsc::channel(QUEUE);
    let (to_client, down) = mpsc::channel(QUEUE);
    tasks.spawn(release(socket.clone(), up));
    tasks.spawn(release(socket.clone(), down));
    let directions = [
        Direction::new(to_target, counters[0].clone(), 0x2545_f491_4f6c_dd1d),
        Direction::new(to_client, counters[1].clone(), 0x9e37_79b9_7f4a_7c15),
    ];
    tasks.spawn(receive(socket, target, shape, directions));
    LossyUdp {
        addr,
        counters,
        _tasks: tasks,
    }
}

/// The name a [`lossy_quic_pair`]'s certificate carries.
const LOSSY_QUIC_NAME: &str = "localhost";

/// One QUIC connection on loopback whose datagrams cross a [`lossy_udp`]
/// hop, from [`lossy_quic_pair`]. Dropping it stops the hop.
pub struct LossyQuicPair {
    /// The end that accepted, behind the hop.
    pub accepted: quinn::Connection,
    /// The end that dialed the hop.
    pub dialed: quinn::Connection,
    pub hop: LossyUdp,
    endpoints: [quinn::Endpoint; 2],
}

impl LossyQuicPair {
    /// Close both ends' endpoints, and the connection with them.
    pub fn close(&self) {
        for endpoint in &self.endpoints {
            endpoint.close(0u32.into(), b"done");
        }
    }
}

/// Two quinn endpoints on loopback and one connection between them through
/// a [`lossy_udp`] hop shaped by `shape`: the accepting end under the
/// `accepting` transport, the dialing end under `dialing`. TLS 1.3 on ring
/// with a self-signed certificate; each endpoint binds a socket asking for
/// [`LOSSY_SOCKET_BUFFER`] and does not grease the QUIC bit, as pb-mapper's
/// direct endpoints do not. A case that measures after the handshake starts
/// `shape` lossless and sets its loss once this returns.
pub async fn lossy_quic_pair(
    accepting: quinn::TransportConfig,
    dialing: quinn::TransportConfig,
    shape: Arc<LossyShape>,
) -> LossyQuicPair {
    use quinn::rustls;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let (rcgen::CertifiedKey { cert, .. }, key) =
        rcgen::generate_simple_self_signed(vec![LOSSY_QUIC_NAME.into()]).unwrap();
    let cert = rustls::pki_types::CertificateDer::from(cert.der().to_vec());
    let server = rustls::ServerConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert.clone()], key)
        .unwrap();
    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert).unwrap();
    let client = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let mut server = quinn::ServerConfig::with_crypto(Arc::new(
        quinn::crypto::rustls::QuicServerConfig::try_from(server).unwrap(),
    ));
    server.transport_config(Arc::new(accepting));
    let mut client = quinn::ClientConfig::new(Arc::new(
        quinn::crypto::rustls::QuicClientConfig::try_from(client).unwrap(),
    ));
    client.transport_config(Arc::new(dialing));
    let endpoint = |server: Option<quinn::ServerConfig>| {
        let socket = lossy_udp_socket(SocketAddr::from(([127, 0, 0, 1], 0))).unwrap();
        let mut config = quinn::EndpointConfig::default();
        config.grease_quic_bit(false);
        quinn::Endpoint::new(config, server, socket, Arc::new(quinn::TokioRuntime)).unwrap()
    };
    let (accepting, dialing) = (endpoint(Some(server)), endpoint(None));
    let hop = lossy_udp(accepting.local_addr().unwrap(), shape).await;
    let connecting = dialing
        .connect_with(client, hop.addr(), LOSSY_QUIC_NAME)
        .unwrap();
    let (dialed, accepted) = tokio::join!(connecting, async {
        accepting.accept().await.unwrap().await
    });
    LossyQuicPair {
        accepted: accepted.unwrap(),
        dialed: dialed.unwrap(),
        hop,
        endpoints: [accepting, dialing],
    }
}

/// A datagram, when it may leave and where to.
type Held = (Instant, Vec<u8>, SocketAddr);

/// One direction's loss, policer and queue.
struct Direction {
    queue: mpsc::Sender<Held>,
    counters: Arc<Counters>,
    seed: u64,
    /// The policer's bytes in hand, and when they were last topped up.
    tokens: f64,
    filled: Instant,
}

impl Direction {
    fn new(queue: mpsc::Sender<Held>, counters: Arc<Counters>, seed: u64) -> Self {
        Self {
            queue,
            counters,
            seed,
            tokens: f64::MAX,
            filled: Instant::now(),
        }
    }

    /// The next draw of the fixed-seed xorshift, in [0, 1e6).
    fn draw_ppm(&mut self) -> u32 {
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 7;
        self.seed ^= self.seed << 17;
        ((self.seed >> 11) % 1_000_000) as u32
    }

    /// Whether the policer at `rate_bps` lets `len` bytes through at `now`.
    fn police(&mut self, rate_bps: u64, len: usize, now: Instant) -> bool {
        if rate_bps == 0 {
            return true;
        }
        let rate = rate_bps as f64 / 8.0;
        let depth = (rate * POLICER_BURST.as_secs_f64()).max(POLICER_BURST_MIN);
        let elapsed = now.saturating_duration_since(self.filled).as_secs_f64();
        self.tokens = (self.tokens.min(depth) + elapsed * rate).min(depth);
        self.filled = now;
        if self.tokens < len as f64 {
            return false;
        }
        self.tokens -= len as f64;
        true
    }

    fn admit(&mut self, shape: &LossyShape, datagram: &[u8], to: SocketAddr, now: Instant) {
        let loss = shape.loss_ppm.load(Ordering::Relaxed);
        // Draw for every datagram, lost or not, so a seed's sequence of
        // losses does not depend on the policer.
        if self.draw_ppm() < loss {
            self.counters.lost.fetch_add(1, Ordering::Relaxed);
            return;
        }
        if !self.police(shape.rate_bps.load(Ordering::Relaxed), datagram.len(), now) {
            self.counters.policed.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let delay = Duration::from_micros(shape.delay_us.load(Ordering::Relaxed));
        match self.queue.try_send((now + delay, datagram.to_vec(), to)) {
            Ok(()) => {
                self.counters.forwarded.fetch_add(1, Ordering::Relaxed);
            }
            Err(_) => {
                self.counters.overflowed.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

async fn receive(
    socket: Arc<tokio::net::UdpSocket>,
    target: SocketAddr,
    shape: Arc<LossyShape>,
    directions: [Direction; 2],
) {
    let [mut up, mut down] = directions;
    let mut client = None;
    let mut buffer = vec![0u8; 65536];
    loop {
        let (len, from) = match socket.recv_from(&mut buffer).await {
            Ok(received) => received,
            // Windows reports a datagram an end no longer took (ICMP port
            // unreachable) on the next receive; the hop goes on.
            Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => continue,
            Err(_) => return,
        };
        let now = Instant::now();
        let datagram = &buffer[..len];
        if from == target {
            if let Some(to) = client {
                down.admit(&shape, datagram, to, now);
            }
        } else {
            client = Some(from);
            up.admit(&shape, datagram, target, now);
        }
    }
}

/// Send each held datagram when it may leave, in the order they came.
async fn release(socket: Arc<tokio::net::UdpSocket>, mut queue: mpsc::Receiver<Held>) {
    while let Some((at, datagram, to)) = queue.recv().await {
        tokio::time::sleep_until(at).await;
        let _ = socket.send_to(&datagram, to).await;
    }
}
