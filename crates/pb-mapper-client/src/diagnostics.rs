//! Bounded, credential-free recovery counters exposed separately from lifecycle status.
//!
//! Besides counters, a tunnel keeps the direct attempt it is making right now
//! and a short history of what happened to it ([`TunnelEvent`]), so a caller can
//! show recovery as it unfolds instead of a bare "retrying"; [`TunnelEvents`]
//! delivers each event as it happens. All are written only on control-path
//! transitions, never per packet: the one per-packet figure, a session's
//! bytes, is a relaxed atomic its forwarding loop adds to and a read sums.
//! [`TunnelMetrics`] is the part that keeps changing, for sampling.

use crate::endpoint::RelayEndpoint;
use crate::relay::RelayTransport;
// Short, for the dozens of `*_ms` figures the crate's diagnostics fill in.
pub(crate) use pb_mapper_core::time::saturating_millis as ms;
#[cfg(feature = "p2p")]
use pb_mapper_protocol::direct::DirectTransport;
use pb_mapper_protocol::direct::{LinkSummary, SessionPath};
use pb_mapper_protocol::forward::ByteMeter;
use std::sync::{Arc, Mutex};
use tokio::sync::{broadcast, watch};
use tokio::time::{Duration, Instant};

mod events;
mod guards;
mod link;
mod metrics;
mod port_mapping;
mod report;
mod state;
use events::STREAM_CAPACITY;
pub use events::{
    DirectStage, EventsLagged, FallbackReason, LanTcpMiss, RecoveryFailure, RecoveryPhase,
    TunnelEvent, TunnelEventKind, TunnelEvents,
};
#[cfg(feature = "port-mapping")]
pub(crate) use guards::DeferClose;
pub(crate) use guards::SessionGuard;
#[cfg(feature = "p2p")]
pub(crate) use guards::{DirectAttemptGuard, LinkGuard};
#[cfg(feature = "p2p")]
pub(crate) use link::LinkProbe;
#[cfg(feature = "p2p")]
use link::LiveLink;
pub use link::{
    AddressFamily, CandidateCounts, CongestionControl, DirectLink, InterfaceTier, LanEvidence,
    LinkKind, LinkStats, LinkVia, SetupTimings, StunOutcome,
};
use metrics::Bucket;
pub(crate) use metrics::sample_period;
pub use metrics::{
    AttemptId, ByteCount, DirectDecision, LanCounts, LinkSample, PathSnapshot, PathTraffic,
    RelayHealth, SessionCounts, TunnelMetrics, TunnelMetricsStream,
};
pub use port_mapping::{
    PortMappingDiagnostics, PortMappingProtocol, PortMappingStage, PortMappingStatus,
};
pub use report::{DirectAttempt, PathDiagnostics, TunnelDiagnostics};
use state::{Lifecycle, OpenSession, State};

/// Fold `sample` into the smoothed round trip `smoothed`, as TCP does
/// (RFC 6298): an eighth of each new sample.
pub(crate) fn smooth(smoothed: Option<Duration>, sample: Duration) -> Duration {
    match smoothed {
        None => sample,
        Some(smoothed) => (smoothed * 7 + sample) / 8,
    }
}

/// How many open direct sessions a tunnel keeps the link of. A provider holds
/// no more sessions than that; a consumer has no such cap, and the newest is
/// what is shown.
#[cfg(feature = "p2p")]
const MAX_LIVE_LINKS: usize = 64;
#[cfg(feature = "p2p")]
const _: () = assert!(
    MAX_LIVE_LINKS >= crate::direct::MAX_PROVIDER_SESSIONS,
    "a provider's open sessions all keep their link"
);

#[derive(Clone)]
pub(crate) struct Diagnostics(Arc<Mutex<State>>);

impl Default for Diagnostics {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(State::new())))
    }
}

impl Diagnostics {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    /// The history kept so far, then every event from now on, with nothing
    /// lost or repeated between the two.
    pub(crate) fn subscribe(&self) -> TunnelEvents {
        let mut state = self.state();
        let receiver = match state.lifecycle {
            // Its sender is gone at once: the history, then the end.
            Lifecycle::Closed => broadcast::channel(1).1,
            Lifecycle::Running | Lifecycle::Stopping => state
                .stream
                .get_or_insert_with(|| broadcast::channel(STREAM_CAPACITY).0)
                .subscribe(),
        };
        TunnelEvents {
            replay: state.events.iter().cloned().collect(),
            receiver,
        }
    }
    /// What changes with every recorded event; `None` once the tunnel has
    /// stopped and its cleanup has reported.
    fn revision(&self) -> Option<watch::Receiver<u64>> {
        self.state().revision.as_ref().map(watch::Sender::subscribe)
    }
    /// The figures that keep changing, sampled now.
    pub(crate) fn metrics(&self, transport: RelayTransport) -> TunnelMetrics {
        self.state().metrics(transport, Instant::now())
    }
    /// Only an owned stream has a single decision and a single carrier.
    pub(crate) fn track_path(&self, policy: crate::sdk::PathPolicy) {
        self.state().owned = Some(Box::new(PathSnapshot::new(policy)));
    }
    pub(crate) fn sample(
        &self,
        transport: RelayTransport,
    ) -> (TunnelMetrics, Option<PathSnapshot>) {
        let state = self.state();
        let metrics = state.metrics(transport, Instant::now());
        (
            metrics,
            state.owned.as_deref().map(|path| path.sample(&metrics)),
        )
    }
    #[cfg(feature = "p2p")]
    pub(crate) fn attempt_id(&self) -> Option<AttemptId> {
        self.state().owned.as_ref().map(|path| path.attempt)
    }
    /// Sample [`Self::metrics`] every `every`, and as the tunnel changes.
    pub(crate) fn subscribe_metrics(
        &self,
        transport: RelayTransport,
        every: Duration,
    ) -> TunnelMetricsStream {
        TunnelMetricsStream::new(self.clone(), transport, every)
    }
    /// The tunnel stopped. Later reports from its workers are ignored, and the
    /// stream ends once every cleanup still running has reported.
    pub(crate) fn stop(&self) {
        let mut state = self.state();
        if state.running() {
            state.lifecycle = Lifecycle::Stopping;
            state.phase = RecoveryPhase::Stopped;
        }
        state.close_if_drained();
    }
    /// Hold the stream open past [`Self::stop`] until the guard drops, so a
    /// cleanup can say how it went.
    #[cfg(feature = "port-mapping")]
    pub(crate) fn defer_close(&self) -> DeferClose {
        self.state().cleanups += 1;
        DeferClose(self.clone())
    }
    /// Whether this tunnel's direct setups try a shared local network first,
    /// and what they ask it to carry.
    pub(crate) fn prefer_lan(&self, prefer: bool, transport: crate::sdk::LanTransport) {
        let mut state = self.state();
        state.lan_first = prefer;
        state.lan_transport = transport;
    }
    /// This tunnel may map its direct endpoint's port: once that opens, or
    /// (`Auto`) once punching through has failed.
    pub(crate) fn port_mapping_requested(
        &self,
        mode: crate::sdk::PortMapping,
        network_generation: u64,
    ) {
        let stage = match mode {
            crate::sdk::PortMapping::Auto => PortMappingStage::Standby,
            crate::sdk::PortMapping::Always | crate::sdk::PortMapping::Off => {
                PortMappingStage::WaitingForDirect
            }
        };
        self.state().port_mapping.get_or_insert_with(|| {
            PortMappingDiagnostics::new(PortMappingStatus::new(stage, network_generation))
        });
    }
    #[cfg(feature = "port-mapping")]
    pub(crate) fn port_mapping_changed(&self, mut status: PortMappingStatus) {
        if let Some(error) = &mut status.error
            && let Some((cut, _)) = error.char_indices().nth(256)
        {
            error.truncate(cut);
        }
        let mut state = self.state();
        if state.lifecycle == Lifecycle::Closed {
            return;
        }
        let mapping = state
            .port_mapping
            .get_or_insert_with(|| PortMappingDiagnostics::new(status.clone()));
        match status.stage {
            PortMappingStage::Requesting => mapping.attempts += 1,
            PortMappingStage::Renewing => mapping.renewals += 1,
            PortMappingStage::Failed | PortMappingStage::ReleaseFailed => mapping.failures += 1,
            PortMappingStage::Standby
            | PortMappingStage::WaitingForDirect
            | PortMappingStage::Discovering
            | PortMappingStage::GatewayFound
            | PortMappingStage::Discovered
            | PortMappingStage::Active
            | PortMappingStage::Expired
            | PortMappingStage::Retrying
            | PortMappingStage::NetworkChanged
            | PortMappingStage::Releasing
            | PortMappingStage::Released
            | PortMappingStage::ReleaseSent
            | PortMappingStage::Cancelled
            | PortMappingStage::Stopped => {}
        }
        mapping.current = status.clone();
        state.record(TunnelEventKind::PortMappingChanged {
            mapping: Box::new(status),
        });
    }
    pub(crate) fn has_active_direct(&self) -> bool {
        self.state()
            .direct
            .as_ref()
            .is_some_and(|p| p.active_direct != 0)
    }
    /// A session opened on `path`, a direct one across `link`: counted
    /// until the guard drops, its bytes through the guard's meter.
    pub(crate) fn session_opened(
        &self,
        path: SessionPath,
        link: Option<LinkSummary>,
    ) -> SessionGuard {
        let meter = Arc::new(ByteMeter::default());
        let mut state = self.state();
        state.next_session += 1;
        let id = state.next_session;
        let session = OpenSession::new(path, link, meter.clone());
        let p = state.direct.get_or_insert_default();
        match path {
            SessionPath::Direct => {
                p.direct_sessions += 1;
                p.active_direct += 1;
            }
            SessionPath::Relay => {
                p.relay_sessions += 1;
                p.active_relay += 1;
            }
        }
        if session.bucket == Bucket::DirectLan {
            p.lan_sessions += 1;
            p.active_lan += 1;
        }
        if session.tcp {
            p.lan_tcp_sessions += 1;
            p.active_lan_tcp += 1;
        }
        state.sessions.insert(id, session);
        state.record(TunnelEventKind::SessionOpened {
            session: id,
            path,
            link: link.map(|link| link.kind),
        });
        SessionGuard {
            diagnostics: self.clone(),
            id,
            meter,
        }
    }
    fn session_closed(&self, id: u64) {
        let mut state = self.state();
        let Some(session) = state.sessions.remove(&id) else {
            return;
        };
        let totals = session.meter.totals();
        state.closed.add(session.bucket, totals);
        let p = state.direct.get_or_insert_default();
        match session.path {
            SessionPath::Direct => p.active_direct = p.active_direct.saturating_sub(1),
            SessionPath::Relay => p.active_relay = p.active_relay.saturating_sub(1),
        }
        if session.bucket == Bucket::DirectLan {
            p.active_lan = p.active_lan.saturating_sub(1);
        }
        if session.tcp {
            p.active_lan_tcp = p.active_lan_tcp.saturating_sub(1);
        }
        state.record(TunnelEventKind::SessionClosed {
            session: id,
            path: session.path,
            link: session.link.map(|link| link.kind),
            duration_ms: ms(session.opened.elapsed()),
            sent_bytes: totals.sent,
            received_bytes: totals.received,
        });
    }
    /// A setup found the peer on one of this end's local networks.
    #[cfg(feature = "p2p")]
    pub(crate) fn lan_detected(&self, evidence: LanEvidence, preferred: bool) {
        let mut state = self.state();
        state.direct.get_or_insert_default().lan_detected += 1;
        state.record(TunnelEventKind::LanDetected {
            evidence,
            preferred,
        });
    }
    /// A setup that found the peer on a local network, by `evidence`, took
    /// a path across `took` instead, or the relay.
    #[cfg(feature = "p2p")]
    pub(crate) fn lan_missed(&self, evidence: LanEvidence, took: Option<LinkKind>) {
        let mut state = self.state();
        state.direct.get_or_insert_default().lan_missed += 1;
        state.record(TunnelEventKind::LanMissed { evidence, took });
    }
    /// A setup that asked for TCP within a local network did not get it,
    /// for `reason`, and took `took` instead, or the relay.
    #[cfg(feature = "p2p")]
    pub(crate) fn lan_tcp_missed(&self, reason: LanTcpMiss, took: Option<DirectTransport>) {
        self.state()
            .record(TunnelEventKind::LanTcpMissed { reason, took });
    }
    /// Direct is paused after a fallback until `until`, or no longer.
    #[cfg(feature = "p2p")]
    pub(crate) fn direct_cooldown(&self, until: Option<Instant>) {
        self.state().cooldown = until;
    }
    /// A session went straight to the relay because direct is paused.
    #[cfg(feature = "p2p")]
    pub(crate) fn cooldown_skip(&self, until: Instant, origin: Option<AttemptId>) {
        let mut state = self.state();
        state.cooldown = Some(until);
        state.cooldown_skips += 1;
        if let Some(path) = &mut state.owned {
            path.direct = DirectDecision {
                skipped: Some("cooldown"),
                origin,
                ..Default::default()
            };
        }
    }
    /// A control exchange with `endpoint` took `rtt`, there and back: this
    /// tunnel's figure, and the endpoint's, which its other tunnels share.
    pub(crate) fn relay_rtt(&self, endpoint: &RelayEndpoint, rtt: Duration) {
        endpoint.control_rtt(rtt);
        let mut state = self.state();
        state.relay_rtt = Some(smooth(state.relay_rtt, rtt));
    }
    /// A direct session is open on `link`: kept, with `probe` for its live
    /// figures, until the guard drops.
    #[cfg(feature = "p2p")]
    pub(crate) fn link_opened(&self, link: DirectLink, probe: LinkProbe) -> LinkGuard {
        let mut state = self.state();
        state.next_link += 1;
        let id = state.next_link;
        state.record(TunnelEventKind::PathSelected {
            link: link.kind,
            family: link.family,
            via: link.via,
            transport: link.transport,
        });
        if state.links.len() == MAX_LIVE_LINKS {
            state.links.remove(0);
        }
        state.links.push(LiveLink { id, link, probe });
        LinkGuard {
            diagnostics: self.clone(),
            id,
        }
    }
    /// Begin a direct attempt; the guard reports its stages and outcome.
    #[cfg(feature = "p2p")]
    pub(crate) fn direct_attempt(&self) -> DirectAttemptGuard {
        let started = Instant::now();
        let mut state = self.state();
        // The attempt rides on the path view, so it shows from the first one.
        state.direct.get_or_insert_default();
        state.in_flight = state.in_flight.saturating_add(1);
        state.attempt = Some((DirectStage::Negotiating, started));
        state.record(TunnelEventKind::DirectStageChanged {
            stage: DirectStage::Negotiating,
        });
        DirectAttemptGuard {
            diagnostics: self.clone(),
            stage: DirectStage::Negotiating,
            started,
            settled: false,
        }
    }

    pub(crate) fn heard(&self) {
        self.state().success = Some(Instant::now());
    }
    pub(crate) fn responded(&self, elapsed: Duration) {
        let mut state = self.state();
        state.success = Some(Instant::now());
        state.latency = Some(elapsed);
    }
    pub(crate) fn phase(&self, phase: RecoveryPhase) {
        let mut state = self.state();
        if state.running() {
            state.enter(phase);
        }
    }
    pub(crate) fn attempt(&self) {
        let mut state = self.state();
        if !state.running() {
            return;
        }
        state.attempts = state.attempts.saturating_add(1);
        state.retry = None;
        state.enter(RecoveryPhase::Capacity);
    }
    pub(crate) fn succeeded(&self, elapsed: Duration) {
        let mut state = self.state();
        if !state.running() {
            return;
        }
        state.enter(RecoveryPhase::Ready);
        state.failures = 0;
        state.success = Some(Instant::now());
        state.latency = Some(elapsed);
        state.retry = None;
        if !state.ready {
            state.ready = true;
            state.record(TunnelEventKind::RelayReady {
                latency_ms: ms(elapsed),
            });
        }
    }
    pub(crate) fn failed(&self, failure: RecoveryFailure, retry: Duration) -> bool {
        let mut state = self.state();
        if !state.running() {
            return false;
        }
        state.failures = state.failures.saturating_add(1);
        let emit = state.failure != Some(failure) || state.failures.is_power_of_two();
        state.enter(RecoveryPhase::Backoff);
        state.failure = Some(failure);
        state.retry = Some(Instant::now() + retry);
        state.ready = false;
        // A network change is recorded once, by whoever observes it first.
        if failure != RecoveryFailure::NetworkChanged {
            state.record(TunnelEventKind::RelayFailed {
                failure,
                retry_in_ms: ms(retry),
            });
        }
        emit
    }
    /// Note the network generation a worker starts on.
    pub(crate) fn network_seen(&self, generation: u64) {
        self.state().network.get_or_insert(generation);
    }
    /// Record a change of the local network to `generation`, once however
    /// many parts of this tunnel observe it.
    pub(crate) fn network_changed(&self, generation: u64) {
        let mut state = self.state();
        if state.network != Some(generation) {
            state.network = Some(generation);
            state.record(TunnelEventKind::NetworkChanged);
        }
    }
    pub(crate) fn snapshot(&self, endpoint: &RelayEndpoint) -> TunnelDiagnostics {
        let state = self.state();
        let now = Instant::now();
        let (active_control_setups, active_data_setups) = endpoint.active_setups();
        let attempt = state.attempt.map(|(stage, started)| DirectAttempt {
            stage,
            elapsed_ms: ms(now.saturating_duration_since(started)),
            in_flight: state.in_flight,
        });
        #[cfg(feature = "p2p")]
        let link = state.links.last().map(LiveLink::sample);
        #[cfg(not(feature = "p2p"))]
        let link = None;
        TunnelDiagnostics {
            relay_transport: endpoint.transport(),
            lan_first: state.lan_first,
            lan_transport: state.lan_transport,
            direct: state.direct.clone().map(|direct| PathDiagnostics {
                attempt,
                link,
                ..direct
            }),
            traffic: state.traffic(),
            relay_rtt_ms: state.relay_rtt.map(ms),
            port_mapping: state.port_mapping.clone(),
            sdk_version: crate::sdk::SDK_VERSION,
            last_attempt_phase: state.phase,
            attempts: state.attempts,
            consecutive_failures: state.failures,
            last_failure: state.failure,
            last_success_age_ms: state
                .success
                .map(|time| ms(now.saturating_duration_since(time))),
            last_setup_latency_ms: state.latency.map(ms),
            next_retry_in_ms: state
                .retry
                .map(|time| ms(time.saturating_duration_since(now))),
            dns_age_ms: endpoint.dns_age().map(ms),
            network_generation: endpoint.network_generation(),
            active_control_setups,
            active_data_setups,
            events: state.events.iter().map(|event| event.public(now)).collect(),
        }
    }
}
