//! The effective IPv4 and IPv6 exits, without route lifetimes, counters,
//! metric churn, non-winning adapters or individual host routes.
use std::{
    net::IpAddr,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Exit {
    pub interface: u32,
    pub next_hop: IpAddr,
}

#[derive(Default)]
pub struct Best {
    v4: Option<(u64, Exit)>,
    v6: Option<(u64, Exit)>,
}

impl Best {
    pub fn consider(&mut self, prefix: u8, metric: u64, exit: Exit) {
        if prefix != 0 {
            return;
        }
        let best = if exit.next_hop.is_ipv4() {
            &mut self.v4
        } else {
            &mut self.v6
        };
        // Break ties deterministically even when the table was reordered.
        if best.is_none_or(|old| (metric, exit) < old) {
            *best = Some((metric, exit));
        }
    }

    fn snapshot(self) -> [Option<Exit>; 2] {
        [self.v4.map(|(_, exit)| exit), self.v6.map(|(_, exit)| exit)]
    }
}

#[derive(Default)]
pub struct Egress {
    last: Mutex<Option<[Option<Exit>; 2]>>,
    epoch: AtomicU64,
}

impl Egress {
    pub fn generation(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    pub fn update(&self, routes: Best) {
        let next = routes.snapshot();
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if last.replace(next).is_some_and(|previous| previous != next) {
            self.epoch.fetch_add(1, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NetworkHints;

    /// Host route churn cannot wake relay subscribers or clear any
    /// service's direct pause. Changing a winning next hop does the latter.
    #[test]
    fn only_an_effective_exit_change_advances_direct() {
        let hints = NetworkHints::new();
        let relay = hints.subscribe();
        let snapshot = |interface, gateway, extra| {
            let mut routes = Best::default();
            let v4 = Exit {
                interface,
                next_hop: "192.0.2.1".parse().unwrap(),
            };
            routes.consider(0, 10, v4);
            routes.consider(0, 30, Exit { interface: 7, ..v4 });
            routes.consider(
                0,
                4,
                Exit {
                    interface: 9,
                    next_hop: IpAddr::V6(gateway),
                },
            );
            if extra {
                routes.consider(
                    32,
                    1,
                    Exit {
                        interface: 11,
                        ..v4
                    },
                );
            }
            routes
        };
        let initial = "2001:db8::1".parse().unwrap();
        for extra in [false, true, false] {
            hints.egress.update(snapshot(1, initial, extra));
        }
        assert_eq!(hints.direct_generation(), 0);
        for _ in 0..3 {
            hints.egress.update(snapshot(2, initial, false));
        }
        assert_eq!(hints.direct_generation(), 1);
        hints
            .egress
            .update(snapshot(2, "2001:db8::2".parse().unwrap(), false));
        assert_eq!(hints.direct_generation(), 2);
        assert!(!relay.has_changed().unwrap());
        hints.notify();
        assert!(relay.has_changed().unwrap());
        assert_eq!(hints.direct_generation(), 3);
    }
}
