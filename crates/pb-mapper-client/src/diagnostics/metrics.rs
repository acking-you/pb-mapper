//! What a running tunnel keeps measuring — its sessions, the bytes they
//! carry on each path, the relay's health, the direct link — as one compact
//! [`TunnelMetrics`], read with `metrics()` or followed with
//! `subscribe_metrics()`.
//!
//! [`TunnelDiagnostics`](super::TunnelDiagnostics) is the full snapshot; this
//! is the part of it that changes all the time, cheap enough to sample every
//! second. Both are read from the same state, so they always agree.

use super::{Diagnostics, LanEvidence, LinkStats, LinkVia, RecoveryPhase};
use crate::relay::RelayTransport;
use pb_mapper_protocol::direct::{AddressFamily, DirectTransport, LinkKind, SessionPath};
use pb_mapper_protocol::forward::ForwardTotals;
use serde::Serialize;
use std::net::{IpAddr, SocketAddr};
use tokio::sync::watch;
use tokio::time::{Duration, Instant};

/// Application bytes: what the local service and the peer exchanged, after
/// decryption and without framing. `sent` went from this end's local side
/// to the remote one, `received` came back.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ByteCount {
    pub sent: u64,
    pub received: u64,
}

impl ByteCount {
    pub(super) fn add(self, other: ForwardTotals) -> Self {
        Self {
            sent: self.sent.saturating_add(other.sent),
            received: self.received.saturating_add(other.received),
        }
    }

    fn plus(self, other: Self) -> Self {
        self.add(ForwardTotals {
            sent: other.sent,
            received: other.received,
        })
    }
}

/// A tunnel's application bytes by path, over its life: those of its
/// sessions that closed, and so far of those open now. `direct` includes
/// `lan`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct PathTraffic {
    pub relay: ByteCount,
    pub direct: ByteCount,
    /// Direct sessions within one local network.
    pub lan: ByteCount,
}

/// Where a session's bytes are counted: each session in exactly one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Bucket {
    Relay,
    DirectLan,
    /// A direct path across the internet, a private network, or one of a
    /// kind this end does not know.
    DirectOther,
}

impl Bucket {
    pub(super) fn of(path: SessionPath, link: Option<LinkKind>) -> Self {
        match (path, link) {
            (SessionPath::Relay, _) => Self::Relay,
            (SessionPath::Direct, Some(LinkKind::Lan)) => Self::DirectLan,
            (
                SessionPath::Direct,
                Some(LinkKind::Internet | LinkKind::Private | LinkKind::Unknown) | None,
            ) => Self::DirectOther,
        }
    }
}

/// Application bytes by [`Bucket`].
#[derive(Clone, Copy, Default)]
pub(super) struct BucketBytes {
    relay: ByteCount,
    lan: ByteCount,
    other: ByteCount,
}

impl BucketBytes {
    /// Count `totals` in `bucket`.
    pub(super) fn add(&mut self, bucket: Bucket, totals: ForwardTotals) {
        let count = match bucket {
            Bucket::Relay => &mut self.relay,
            Bucket::DirectLan => &mut self.lan,
            Bucket::DirectOther => &mut self.other,
        };
        *count = count.add(totals);
    }

    /// The buckets, summed into the paths they make up.
    pub(super) fn traffic(self) -> PathTraffic {
        let Self { relay, lan, other } = self;
        PathTraffic {
            relay,
            direct: lan.plus(other),
            lan,
        }
    }
}

/// A tunnel's sessions on each path: open now, and since it started.
/// Each TCP connection or UDP flow through it is one session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct SessionCounts {
    pub active_relay: u64,
    pub active_direct: u64,
    /// Of the direct sessions, those within one local network.
    pub active_lan: u64,
    pub relay: u64,
    pub direct: u64,
    pub lan: u64,
}

/// How this tunnel's relay is doing, as its own attempts and probes see it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct RelayHealth {
    /// The carrier, fixed when the tunnel started.
    pub transport: RelayTransport,
    pub phase: RecoveryPhase,
    pub consecutive_failures: u64,
    /// The smoothed round trip of the tunnel's control exchanges with the
    /// relay: a share's heartbeat, a connection's service probe. It includes
    /// the relay's own handling, so it is the control path's round trip, not
    /// the network's alone; `None` until one is answered.
    pub rtt_ms: Option<u64>,
    /// Time since the relay last answered, even with a refusal.
    pub last_success_age_ms: Option<u64>,
}

/// The newest direct session open now: where its path runs, how it was
/// found, and QUIC's view of it as of this sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct LinkSample {
    pub kind: LinkKind,
    pub family: AddressFamily,
    pub via: LinkVia,
    pub transport: DirectTransport,
    pub peer: SocketAddr,
    pub local_ip: Option<IpAddr>,
    /// What suggested a shared network before the setup, if anything.
    pub same_lan: Option<LanEvidence>,
    /// How long its setup took.
    pub setup_ms: u64,
    pub stats: LinkStats,
}

/// Direct setups that found the peer on one of this end's local networks,
/// and those of them that ended on another path or on the relay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct LanCounts {
    pub detected: u64,
    pub missed: u64,
}

/// A running tunnel's figures, sampled at once: see the module docs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct TunnelMetrics {
    /// Time since the tunnel started.
    pub uptime_ms: u64,
    /// The `seq` of the tunnel's latest [`TunnelEvent`](super::TunnelEvent),
    /// so a sample can be lined up with its event stream.
    pub event_seq: u64,
    pub sessions: SessionCounts,
    pub traffic: PathTraffic,
    pub relay: RelayHealth,
    pub link: Option<LinkSample>,
    pub lan: LanCounts,
    /// How long new sessions still go straight to the relay after a direct
    /// attempt fell back; see [`Self::cooldown_skips`].
    pub direct_cooldown_ms: Option<u64>,
    /// Sessions that went straight to the relay without trying direct,
    /// because a recent attempt had fallen back.
    pub cooldown_skips: u64,
    /// Whether direct setups try a shared local network first; see
    /// [TunnelDiagnostics::lan_first](super::TunnelDiagnostics::lan_first).
    pub lan_first: bool,
}

/// The closest two samples of a stream may be.
const MIN_GAP: Duration = Duration::from_millis(100);
/// The longest a stream's period may be.
const MAX_EVERY: Duration = Duration::from_secs(60 * 60);

/// The period a stream asked to sample `every` samples at: 100 ms to an hour.
pub(crate) fn sample_period(every: Duration) -> Duration {
    every.clamp(MIN_GAP, MAX_EVERY)
}

/// A running tunnel's [`TunnelMetrics`], sampled as time passes and as it
/// changes: from `subscribe_metrics` on a
/// [`Registration`](crate::sdk::Registration) or a
/// [`Connection`](crate::sdk::Connection).
///
/// [`Self::recv`] returns a sample at once, then one every period and one
/// whenever a session opens or closes or the tunnel's state otherwise
/// changes, never two within 100 ms. Nothing samples in the background and
/// nothing queues: each sample is taken when it is returned, so a reader
/// that falls behind gets fewer, fresher samples. Once the tunnel has stopped
/// and its cleanup has reported, it returns one last sample, then `None`. It
/// holds no connection open and does not keep its tunnel running.
pub struct TunnelMetricsStream {
    diagnostics: Diagnostics,
    transport: RelayTransport,
    /// Gone once the tunnel has stopped.
    revision: Option<watch::Receiver<u64>>,
    every: Duration,
    /// When the latest sample was taken: the period and the gap run from
    /// it, whatever made it due.
    last: Option<Instant>,
    next: Next,
}

/// What [`TunnelMetricsStream::recv`] returns next.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Next {
    /// A sample at once: the first.
    First,
    /// A sample once the period passes or the tunnel changes.
    Wait,
    /// A sample as soon as the gap allows.
    Due,
    /// Nothing: the last sample was taken after the tunnel stopped.
    End,
}

impl TunnelMetricsStream {
    pub(crate) fn new(
        diagnostics: Diagnostics,
        transport: RelayTransport,
        every: Duration,
    ) -> Self {
        // No timer is made here: this may be called outside a runtime.
        let revision = diagnostics.revision();
        Self {
            diagnostics,
            transport,
            revision,
            every: sample_period(every),
            last: None,
            next: Next::First,
        }
    }

    /// The next sample, or `None` once the stream has ended. Cancel-safe: a
    /// sample made due is returned by the next call.
    pub async fn recv(&mut self) -> Option<TunnelMetrics> {
        loop {
            match self.next {
                Next::First => return Some(self.sample()),
                Next::Wait => {
                    let Some(revision) = &mut self.revision else {
                        self.next = Next::Due;
                        continue;
                    };
                    let period = self.last.map_or_else(Instant::now, |at| at + self.every);
                    // The tunnel's end is a change too: it drops the sender.
                    tokio::select! {
                        () = tokio::time::sleep_until(period) => {}
                        changed = revision.changed() => {
                            if changed.is_err() {
                                self.revision = None;
                            }
                        }
                    }
                    self.next = Next::Due;
                }
                Next::Due => {
                    if let Some(at) = self.last.map(|at| at + MIN_GAP) {
                        tokio::time::sleep_until(at).await;
                    }
                    return Some(self.sample());
                }
                Next::End => return None,
            }
        }
    }

    /// Sample now, and decide what comes next: nothing more once the tunnel
    /// has stopped, so the first sample taken after that is the last.
    fn sample(&mut self) -> TunnelMetrics {
        let now = Instant::now();
        self.last = Some(now);
        if let Some(revision) = &mut self.revision {
            revision.borrow_and_update();
        }
        let (metrics, stopped) = {
            let state = self.diagnostics.state();
            (state.metrics(self.transport, now), state.stream_ended())
        };
        self.next = if stopped { Next::End } else { Next::Wait };
        metrics
    }
}

/// A local, short-lived label. Never a wire session id or a grant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AttemptId(u128);

impl AttemptId {
    pub(crate) fn random() -> Self {
        Self(u128::from_ne_bytes(
            pb_mapper_protocol::direct::random_session_id(),
        ))
    }
}

impl Serialize for AttemptId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&format_args!("{:032x}", self.0))
    }
}

/// The direct decision that led to this stream. A skipped attempt never
/// inherits a different stream's failure.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct DirectDecision {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lan_tcp_miss: Option<super::LanTcpMiss>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stage: Option<super::DirectStage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<super::FallbackReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<AttemptId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_in_ms: Option<u64>,
}

/// The carrier of one owned stream. Explicitly excludes service names,
/// addresses, credentials and the relay's session identifiers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct PathSnapshot {
    pub attempt: AttemptId,
    pub policy: &'static str,
    pub path: Option<&'static str>,
    pub transport: Option<&'static str>,
    pub family: Option<AddressFamily>,
    /// A non-local peer with a loopback source, without an attribution.
    pub local_loopback: bool,
    pub direct: DirectDecision,
}

impl PathSnapshot {
    pub(super) fn new(policy: crate::sdk::PathPolicy) -> Self {
        Self {
            attempt: AttemptId::random(),
            policy: policy.as_str(),
            path: None,
            transport: None,
            family: None,
            local_loopback: false,
            direct: DirectDecision {
                skipped: (policy == crate::sdk::PathPolicy::RelayOnly).then_some("policy"),
                ..Default::default()
            },
        }
    }

    pub(super) fn sample(mut self, metrics: &TunnelMetrics) -> Self {
        if metrics.sessions.active_direct > 0 {
            self.path = Some("direct");
            self.local_loopback = metrics.link.is_some_and(|link| {
                !link.peer.ip().to_canonical().is_loopback()
                    && link
                        .local_ip
                        .is_some_and(|ip| ip.to_canonical().is_loopback())
            });
            self.family = metrics.link.map(|link| link.family);
            self.transport = metrics.link.map(|link| link.transport.as_str());
        } else if metrics.sessions.active_relay > 0 {
            self.path = Some("relay");
            self.transport = Some(metrics.relay.transport.as_str());
        }
        self.direct.retry_in_ms = metrics.direct_cooldown_ms;
        self
    }
}
