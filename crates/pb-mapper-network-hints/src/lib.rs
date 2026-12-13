//! Process-shared network hints: a generation that rises when this machine's
//! interface addresses change, which pb-mapper's tunnels wait on to set up
//! again, discover their addresses again or refresh a router mapping. One
//! watcher serves every tunnel and runtime in the process
//! ([`NetworkHints::shared`]). A hint never declares a tunnel healthy.
//!
//! Linux and Windows are told of address changes (`if-watch`); macOS and
//! iOS read the kernel's routing socket to know when to look; elsewhere, and
//! where that socket cannot be read, the addresses are polled.
//!
//! Its events keep the target they had inside `pb-mapper-client`
//! (`pb_mapper_client::network`), so log filters that named it still match.

use std::sync::{Arc, Mutex, Weak};
use tokio::sync::watch;
use tokio::time::Duration;
#[cfg(any(target_os = "linux", target_os = "windows"))]
use tokio::time::Instant;
use tokio_util::task::AbortOnDropHandle;

/// macOS and iOS: the kernel's routing socket says when to read the
/// addresses, instead of a poll.
#[cfg(any(target_os = "macos", target_os = "ios"))]
mod routes;

// The fixed interface source can feed the same comparison on any OS.
#[doc(hidden)]
pub mod egress;
#[cfg(windows)]
mod windows_routes;

/// The hints, and the watcher that raises them.
pub struct NetworkHints {
    changes: watch::Sender<u64>,
    #[cfg(any(windows, test))]
    egress: Arc<egress::Egress>,
    #[cfg(windows)]
    routes: Mutex<Option<AbortOnDropHandle<()>>>,
    task: Mutex<Option<AbortOnDropHandle<()>>>,
    /// When [`Self::notify`] last raised a hint. On the process clock, not
    /// tokio's: the shared hints serve every runtime in the process, and a
    /// tokio clock belongs to one.
    last_manual_hint: Mutex<Option<std::time::Instant>>,
}

impl NetworkHints {
    fn new() -> Arc<Self> {
        let (changes, _) = watch::channel(0);
        Arc::new(Self {
            changes,
            #[cfg(any(windows, test))]
            egress: Arc::default(),
            #[cfg(windows)]
            routes: Mutex::new(None),
            task: Mutex::new(None),
            last_manual_hint: Mutex::new(None),
        })
    }

    /// The process's hints: the same for every caller while any holds them.
    pub fn shared() -> Arc<Self> {
        static SHARED: Mutex<Weak<NetworkHints>> = Mutex::new(Weak::new());
        let mut slot = SHARED.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(shared) = slot.upgrade() {
            return shared;
        }
        let shared = Self::new();
        *slot = Arc::downgrade(&shared);
        shared
    }

    /// Watch the addresses on the current tokio runtime, unless a watcher
    /// still runs. It stops when these hints drop.
    pub fn start(&self) {
        let mut slot = self.task.lock().unwrap_or_else(|e| e.into_inner());
        if slot.as_ref().is_some_and(|task| !task.is_finished()) {
            return;
        }
        let changes = self.changes.clone();
        *slot = Some(AbortOnDropHandle::new(tokio::spawn(async move {
            if let Err(error) = watch_changes(changes).await {
                tracing::debug!(
                    target: "pb_mapper_client::network",
                    event = "network_hints_unavailable",
                    %error,
                    "protocol probes remain active",
                );
            }
        })));
    }

    /// A receiver that sees the generation rise.
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }
    /// The generation now.
    pub fn generation(&self) -> u64 {
        *self.changes.borrow()
    }
    /// Start observing changes to the effective default exits for direct
    /// setups. Relay-only consumers do not need a route watcher.
    pub fn watch_direct(&self) {
        #[cfg(windows)]
        {
            let mut slot = self.routes.lock().unwrap_or_else(|e| e.into_inner());
            if slot.as_ref().is_some_and(|task| !task.is_finished()) {
                return;
            }
            let egress = self.egress.clone();
            *slot = Some(AbortOnDropHandle::new(tokio::spawn(async move {
                if let Err(error) = windows_routes::watch(egress).await {
                    tracing::debug!(target: "pb_mapper_client::network", %error, "route hints unavailable");
                }
            })));
        }
    }

    /// The epoch of candidate discovery and punch cooldowns. A route
    /// change alone never wakes the address subscription, so no relay
    /// pool, live session or DNS lookup is torn down for it.
    pub fn direct_generation(&self) -> u64 {
        let generation = self.generation();
        #[cfg(any(windows, test))]
        let generation = generation.wrapping_add(self.egress.generation());
        generation
    }

    /// Wait for the address set or the effective exit to change since a
    /// direct attempt. Subscribe first so a change as the attempt finished
    /// cannot leave the standby sleeping on the old network's cooldown.
    pub async fn direct_changed(&self, since: u64) {
        let mut changes = self.subscribe();
        #[cfg(any(windows, test))]
        let exit = self.egress.generation();
        if self.direct_generation() != since {
            return;
        }
        #[cfg(any(windows, test))]
        tokio::select! {
            _ = changes.changed() => {}
            () = self.egress.changed(exit) => {}
        }
        #[cfg(not(any(windows, test)))]
        let _ = changes.changed().await;
    }

    /// Raise a hint as an address change would, at most once every 250 ms.
    pub fn notify(&self) {
        let mut last = self
            .last_manual_hint
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|time| time.elapsed() < Duration::from_millis(250)) {
            return;
        }
        *last = Some(std::time::Instant::now());
        self.changes
            .send_modify(|generation| *generation = generation.wrapping_add(1));
    }
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
async fn watch_changes(changes: watch::Sender<u64>) -> std::io::Result<()> {
    let mut watcher = if_watch::tokio::IfWatcher::new()?;
    // IfWatcher emits the initial address dump as Up events. Seed the set so
    // starting a watcher cannot cancel an otherwise healthy first handshake.
    let mut known: std::collections::HashSet<_> = tokio::task::spawn_blocking(|| {
        if_addrs::get_if_addrs().map(|items| items.into_iter().map(|item| item.ip()).collect())
    })
    .await
    .map_err(std::io::Error::other)??;
    let mut debounce = Debounce::default();
    let hint = || changes.send_modify(|generation| *generation = generation.wrapping_add(1));
    loop {
        let due = debounce.due();
        let event = tokio::select! {
            event = std::future::poll_fn(|cx| watcher.poll_if_event(cx)) => event?,
            () = async {
                match due {
                    Some(due) => tokio::time::sleep_until(due).await,
                    None => std::future::pending().await,
                }
            } => {
                tracing::debug!(
                    target: "pb_mapper_client::network",
                    event = "network_address_burst_ended",
                );
                hint();
                debounce.raised(Instant::now());
                continue;
            }
        };
        let (address, changed) = match event {
            if_watch::IfEvent::Up(address) => (address, known.insert(address.addr())),
            if_watch::IfEvent::Down(address) => (address, known.remove(&address.addr())),
        };
        if address.addr().is_loopback() || !changed {
            continue;
        }
        if debounce.changed(Instant::now()) {
            tracing::debug!(
                target: "pb_mapper_client::network",
                event = "network_address_changed",
                %address,
            );
            hint();
        }
    }
}

/// How long after a hint further address changes belong to the same burst.
#[cfg(any(target_os = "linux", target_os = "windows"))]
const BURST: Duration = Duration::from_millis(250);

/// Which address changes raise a hint: one at the start of a burst, such as
/// an initial address dump or a run of DHCP changes, and one more at its end
/// if it went on. A hint wakes every tunnel, and the trailing one makes what
/// follows the network (discovery, the direct pause, a router mapping) react
/// to where it settled: a switch from one network to another is a Down
/// then, a moment later, an Up.
#[cfg(any(target_os = "linux", target_os = "windows"))]
#[derive(Default)]
struct Debounce {
    /// When the last hint was raised.
    last_hint: Option<Instant>,
    /// Whether a change came after it, inside its burst.
    held: bool,
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
impl Debounce {
    /// A route burst needs only the trailing read. An immediate read
    /// could see the gap between deleting the old route and adding its replacement.
    #[cfg(windows)]
    fn hold(&mut self, now: Instant) {
        self.last_hint = Some(now);
        self.held = true;
    }

    /// An address changed at `now`: whether to raise a hint for it now.
    fn changed(&mut self, now: Instant) -> bool {
        if self
            .last_hint
            .is_some_and(|last| now.duration_since(last) < BURST)
        {
            self.held = true;
            return false;
        }
        self.raised(now);
        true
    }

    /// When a hint is due for changes held back, if any are.
    fn due(&self) -> Option<Instant> {
        self.last_hint
            .filter(|_| self.held)
            .map(|last| last + BURST)
    }

    /// A hint was raised at `now`.
    fn raised(&mut self, now: Instant) {
        self.last_hint = Some(now);
        self.held = false;
    }
}

/// How often the addresses are read where nothing says when they change:
/// on Android, which does not let an app listen on a netlink route socket,
/// and on macOS or iOS if the routing socket cannot be opened or read.
#[cfg(not(any(target_os = "linux", target_os = "windows")))]
const POLL: Duration = Duration::from_secs(2);

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
async fn watch_changes(changes: watch::Sender<u64>) -> std::io::Result<()> {
    let mut addresses = Addresses::new(Addresses::system);
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        let error = match routes::Routes::open() {
            Ok(routes) => {
                let Err(error) = routes::watch(&routes, &changes, &mut addresses).await;
                error
            }
            Err(error) => error,
        };
        tracing::debug!(
            target: "pb_mapper_client::network",
            event = "network_route_socket_unavailable",
            %error,
            "polling interface addresses instead",
        );
    }
    poll(&changes, &mut addresses).await
}

/// Read the addresses every [`POLL`], and raise a hint when they changed.
#[cfg(not(any(target_os = "linux", target_os = "windows")))]
async fn poll(changes: &watch::Sender<u64>, addresses: &mut Addresses) -> std::io::Result<()> {
    // A single owned poller avoids an unjoinable platform callback thread.
    let mut interval = tokio::time::interval(POLL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        interval.tick().await;
        if addresses.read().await? {
            raise(changes);
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn raise(changes: &watch::Sender<u64>) {
    changes.send_modify(|generation| *generation = generation.wrapping_add(1));
}

/// Every interface address but loopback, with its interface's name, sorted.
#[cfg(not(any(target_os = "linux", target_os = "windows")))]
type Snapshot = Vec<(String, std::net::IpAddr)>;

/// Where addresses are read rather than reported, what a change is: the
/// addresses differ from the last reading's.
#[cfg(not(any(target_os = "linux", target_os = "windows")))]
struct Addresses {
    last: Option<Snapshot>,
    /// What reads them: [`Addresses::system`], or a test's own list.
    source: fn() -> std::io::Result<Snapshot>,
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
impl Addresses {
    fn new(source: fn() -> std::io::Result<Snapshot>) -> Self {
        Self { last: None, source }
    }

    /// The system's addresses.
    fn system() -> std::io::Result<Snapshot> {
        let mut addresses: Snapshot = if_addrs::get_if_addrs()?
            .into_iter()
            .filter(|item| !item.is_loopback())
            .map(|item| {
                let ip = item.ip();
                (item.name, ip)
            })
            .collect();
        addresses.sort();
        Ok(addresses)
    }

    /// Read the addresses, and say whether they changed since the last
    /// reading. The first reading only sets what later ones compare with.
    async fn read(&mut self) -> std::io::Result<bool> {
        let now = tokio::task::spawn_blocking(self.source)
            .await
            .map_err(std::io::Error::other)??;
        Ok(self.update(now))
    }

    fn update(&mut self, now: Snapshot) -> bool {
        let changed = self.last.as_ref().is_some_and(|last| *last != now);
        self.last = Some(now);
        changed
    }
}
