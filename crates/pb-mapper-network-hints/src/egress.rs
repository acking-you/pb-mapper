//! The effective IPv4 and IPv6 exits, without route lifetimes, counters,
//! metric churn, non-winning adapters or individual host routes.
use std::{net::IpAddr, sync::Mutex};
use tokio::sync::watch;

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
