//! The effective IPv4 and IPv6 exits, without route lifetimes, counters,
//! metric churn, non-winning adapters or individual host routes.
use std::{net::IpAddr, sync::Mutex};
use tokio::sync::watch;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Exit {
    pub interface: u32,
    pub next_hop: IpAddr,
}

type Candidate = Option<(u64, Exit)>;
type Snapshot = [Option<Exit>; 3];

#[derive(Default)]
pub struct Best {
    v4: Candidate,
    halves: [Candidate; 2],
    v6: Candidate,
}

impl Best {
    /// A default route. Non-defaults need a destination to locate their half.
    pub fn consider(&mut self, prefix: u8, metric: u64, exit: Exit) {
        if prefix == 0 {
            self.consider_route(exit.next_hop, prefix, metric, exit);
        }
    }

    /// Compare costs only within one prefix. IPv4 split defaults win
    /// their half of the address space even over a cheaper default.
    pub fn consider_route(&mut self, destination: IpAddr, prefix: u8, metric: u64, exit: Exit) {
        let best = match (destination, exit.next_hop, prefix) {
            (IpAddr::V4(_), IpAddr::V4(_), 0) => &mut self.v4,
            (IpAddr::V6(_), IpAddr::V6(_), 0) => &mut self.v6,
            (IpAddr::V4(addr), IpAddr::V4(_), 1) => {
                &mut self.halves[usize::from(addr.octets()[0] >> 7)]
            }
            _ => return,
        };
        // Break ties deterministically even when the table was reordered.
        if best.is_none_or(|old| (metric, exit) < old) {
            *best = Some((metric, exit));
        }
    }

    fn snapshot(self) -> Snapshot {
        [
            self.halves[0].or(self.v4),
            self.halves[1].or(self.v4),
            self.v6,
        ]
        .map(|winner| winner.map(|(_, exit)| exit))
    }
}

#[derive(Default)]
pub struct Egress {
    last: Mutex<Option<Snapshot>>,
    epoch: watch::Sender<u64>,
}

impl Egress {
    pub fn generation(&self) -> u64 {
        *self.epoch.borrow()
    }

    pub async fn changed(&self, since: u64) {
        let mut changes = self.epoch.subscribe();
        let _ = changes.wait_for(|epoch| *epoch != since).await;
    }

    pub fn update(&self, routes: Best) {
        let next = routes.snapshot();
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if last.replace(next).is_some_and(|previous| previous != next) {
            self.epoch
                .send_modify(|epoch| *epoch = epoch.wrapping_add(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NetworkHints;

    /// Direct discovery must wake on a split-default change while the
    /// active relay stays subscribed to the unchanged address set.
    #[tokio::test]
    async fn only_an_effective_exit_change_advances_direct() {
        let hints = NetworkHints::new();
        let relay = hints.subscribe();
        let physical = Exit {
            interface: 7,
            next_hop: [192, 0, 2, 1].into(),
        };
        let tun = Exit {
            interface: 9,
            next_hop: [198, 51, 100, 1].into(),
        };
        let sample = |default: Exit, host: bool, halves: &[u8], cost| {
            let mut routes = Best::default();
            routes.consider(0, 10, default);
            if host {
                routes.consider_route([203, 0, 113, 1].into(), 32, 1, tun);
            }
            if !halves.is_empty() {
                routes.consider(0, cost, tun);
            }
            for &half in halves {
                routes.consider_route([half, 0, 0, 0].into(), 1, cost, tun);
            }
            hints.egress.update(routes);
            hints.direct_generation()
        };
        let changed = hints.direct_changed(0);
        tokio::pin!(changed);
        let baseline = sample(physical, false, &[], 60);
        let host = sample(physical, true, &[], 60);
        tokio::select! {
            biased;
            () = &mut changed => panic!("host route woke direct"),
            () = std::future::ready(()) => {}
        }
        let on = sample(physical, true, &[0, 128], 60);
        tokio::time::timeout(std::time::Duration::from_secs(2), changed)
            .await
            .unwrap();
        for _ in 0..3 {
            assert_eq!(sample(physical, true, &[128, 0], 65), on);
        }
        let off = sample(physical, true, &[], 60);
        let gateway = Exit {
            next_hop: [192, 0, 2, 2].into(),
            ..physical
        };
        let moved = sample(gateway, true, &[], 60);
        assert_eq!([baseline, host, on, off, moved], [0, 0, 1, 2, 3]);
        assert_eq!(sample(gateway, true, &[0], 60), 4);
        // The lower half is masked. Switching only the physical default
        // must still wake discovery through the upper half.
        assert_eq!(sample(physical, true, &[0], 60), 5);
        assert_eq!(sample(physical, true, &[0, 128], 60), 6);
        assert_eq!(sample(tun, true, &[], 60), 6);
        assert!(!relay.has_changed().unwrap());
    }
}
