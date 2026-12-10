//! STUN discovery and its cache: what this end offers for a setup.
use super::{InterfaceSource, Network};
use crate::{
    diagnostics::{StunOutcome, ms},
    direct::{
        candidates::{Candidates, Host},
        lan::{Interfaces, Local},
    },
};
use pb_mapper_protocol::direct::PeerInfo;
use std::{
    io,
    net::SocketAddr,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use tokio::time::Instant;

/// How long a discovery is reused for the same STUN server on the same
/// network.
const DISCOVERY_TTL: Duration = Duration::from_secs(10);

pub(super) struct Discovery {
    at: Instant,
    server: SocketAddr,
    generation: (u64, u64),
    candidates: Candidates,
    local: Arc<Local>,
}

/// What this end offers for one setup, and what that took.
pub(in crate::direct) struct Discovered {
    pub peer: PeerInfo,
    pub local: Arc<Local>,
    /// Of the candidates offered, those on a LAN interface.
    pub offered_lan: u32,
    /// Candidates left out past the limit.
    pub truncated: u32,
    pub stun: StunOutcome,
    pub stun_ms: Option<u64>,
}

impl Network {
    pub async fn peer(&self, stun: SocketAddr) -> Discovered {
        let mut cached = self.cached.lock().await;
        let generation = (
            self.generation.load(Ordering::Acquire),
            self.network.generation(),
        );
        let mapped = self.mapped_addr();
        if let Some(discovery) = &*cached
            && discovery.server == stun
            && discovery.generation == generation
            && discovery.at.elapsed() < DISCOVERY_TTL
        {
            return self.discovered(discovery, mapped, StunOutcome::Cached, None);
        }
        let mut reflexive = None;
        let mut stun_outcome = StunOutcome::Unavailable;
        let started = Instant::now();
        if let Some(transport) = self.transport_for(stun.is_ipv4()) {
            match transport.socket.mapped_addr(stun).await {
                Ok(addr) => {
                    reflexive = Some(addr);
                    stun_outcome = StunOutcome::Ok;
                }
                Err(error) => {
                    tracing::debug!(%error, "STUN discovery unavailable");
                    if error.kind() == io::ErrorKind::TimedOut {
                        stun_outcome = StunOutcome::Timeout;
                    }
                }
            }
        }
        let stun_ms = (stun_outcome != StunOutcome::Unavailable).then(|| ms(started.elapsed()));
        let interfaces = match &self.interfaces {
            InterfaceSource::System => Interfaces::system(self.network.generation()),
            #[cfg(test)]
            InterfaceSource::Fixed(table) => table.clone(),
        };
        let mut hosts = Vec::new();
        for (index, interface) in interfaces.iter().enumerate() {
            for &(ip, _) in &interface.addrs {
                if ip.is_loopback() && !stun.ip().is_loopback() {
                    continue;
                }
                if let Some(transport) = self.transport_for(ip.is_ipv4()) {
                    hosts.push(Host {
                        addr: SocketAddr::new(ip, transport.socket.local_addr().port()),
                        tier: interface.tier,
                        interface: index,
                    });
                }
            }
        }
        let candidates = Candidates::new(reflexive, hosts);
        let local = Arc::new(Local {
            interfaces,
            public: reflexive.map(|addr| addr.ip()).into_iter().collect(),
        });
        let discovery = Discovery {
            at: Instant::now(),
            server: stun,
            generation,
            candidates,
            local,
        };
        let discovered = self.discovered(&discovery, mapped, stun_outcome, stun_ms);
        tracing::debug!(%stun, candidates = ?discovered.peer.candidates, "direct candidates discovered");
        *cached = Some(discovery);
        discovered
    }
    fn discovered(
        &self,
        discovery: &Discovery,
        mapped: Option<SocketAddr>,
        stun: StunOutcome,
        stun_ms: Option<u64>,
    ) -> Discovered {
        let selected = discovery.candidates.select(mapped);
        let mut local = discovery.local.clone();
        // The router's address is where this end is seen from too.
        if let Some(mapped) = mapped.map(|addr| addr.ip())
            && !local.public.contains(&mapped)
        {
            Arc::make_mut(&mut local).public.push(mapped);
        }
        Discovered {
            offered_lan: selected.lan,
            truncated: selected.truncated,
            peer: PeerInfo {
                certificate: self.identity.certificate.clone(),
                candidates: selected.addrs,
                lan_tcp: None,
            },
            local,
            stun,
            stun_ms,
        }
    }
    pub fn invalidate(&self) {
        // Discovery holds the cache lock across STUN. A generation also
        // invalidates an in-flight result instead of losing the notification.
        self.generation.fetch_add(1, Ordering::AcqRel);
    }
    pub(super) fn mapped_addr(&self) -> Option<SocketAddr> {
        #[cfg(feature = "port-mapping")]
        if let Some(mapping) = self.mapper.as_ref().and_then(|m| m.started.get()) {
            return mapping.address();
        }
        None
    }
    /// A direct attempt failed to punch through: a sign that a NAT drops what
    /// it has not seen. A tunnel that maps its port when needed asks the
    /// router now, so that later sessions can offer the mapped address.
    pub fn punching_failed(&self) {
        #[cfg(feature = "port-mapping")]
        if let Some(mapper) = &self.mapper
            && mapper.started.get().is_none()
        {
            tracing::debug!(
                event = "port_mapping_started",
                "direct punching failed; asking the router for a port mapping"
            );
            mapper.start();
        }
    }
}
