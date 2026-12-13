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

    pub async fn wait_for_direct(&self, mut addresses: watch::Receiver<u64>, since: u64) {
        let exit = self.generation();
        if addresses.borrow().wrapping_add(exit) != since {
            return;
        }
        tokio::select! {
            _ = addresses.changed() => {}
            () = self.changed(exit) => {}
        }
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

/// The two subscriptions have different lifetimes. A standby waits on
/// both, but DNS and an established relay only follow the address set.
#[tokio::test]
async fn only_an_effective_exit_change_advances_direct() {
    let hints = crate::NetworkHints::new();
    let exits = Egress::default();
    let mut relay = hints.subscribe();
    let mut initial = Best::default();
    initial.consider(
        0,
        10,
        Exit {
            interface: 7,
            next_hop: [192, 0, 2, 1].into(),
        },
    );
    exits.update(initial);
    let standby = exits.wait_for_direct(hints.subscribe(), 0);
    tokio::pin!(standby);
    tokio::select! {
        biased;
        () = &mut standby => panic!("initial snapshot woke the standby"),
        () = std::future::ready(()) => {}
    }
    let mut connected = Best::default();
    connected.consider(
        0,
        10,
        Exit {
            interface: 7,
            next_hop: [192, 0, 2, 1].into(),
        },
    );
    connected.consider_route(
        [0, 0, 0, 0].into(),
        1,
        60,
        Exit {
            interface: 9,
            next_hop: [198, 51, 100, 1].into(),
        },
    );
    exits.update(connected);
    tokio::time::timeout(std::time::Duration::from_secs(2), standby)
        .await
        .unwrap();
    assert!(!relay.has_changed().unwrap());
    // A real address hint reaches both, including a standby whose wait
    // starts just after the change.
    let since = exits.generation();
    hints.notify();
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        relay.changed().await.unwrap();
        exits.wait_for_direct(hints.subscribe(), since).await;
    })
    .await
    .unwrap();
}
