//! Status as a stream: `Host::watch` publishes a status when it changes,
//! and ends with the host; `Host::changes` only says that a host's status
//! may have changed, with nothing sampled.
use crate::{Host, HostStatus, HostViewer};
use std::{sync::Arc, time::Duration};
use tokio::sync::watch;

/// What wakes a host's [`HostChanges`]: the host and each of its sessions
/// hold one and bump it where something its status shows may have changed.
/// Bumps that no receiver has seen yet wake it once.
#[derive(Clone)]
pub(crate) struct ChangeSignal(Arc<watch::Sender<u64>>);
impl ChangeSignal {
    pub(crate) fn new() -> Self {
        Self(Arc::new(watch::Sender::new(0)))
    }
    /// Never awaits or allocates, so it is safe under a lock and in `Drop`;
    /// with no receiver it only counts.
    pub(crate) fn bump(&self) {
        self.0.send_modify(|count| *count = count.wrapping_add(1));
    }
    pub(crate) fn subscribe(&self) -> HostChanges {
        HostChanges(self.0.subscribe())
    }
}

/// Wakes when a host's status may have changed: see [`Host::changes`].
pub struct HostChanges(watch::Receiver<u64>);
impl HostChanges {
    /// Resolves at the next change after the last one this saw, at once if
    /// one came since; however many came, once. False once the host and
    /// every task it ran are gone, after which nothing changes.
    pub async fn changed(&mut self) -> bool {
        self.0.changed().await.is_ok()
    }
}

impl Host {
    /// This host's status now, then each time it changes, sampled every
    /// `every`; a viewer's `since_ms` alone is no change. The stream ends,
    /// `changed()` failing, once a stop has finished, its last status
    /// `Stopped` even when the host is dropped at once after, or once the
    /// host was dropped without a stop. It never keeps the host or
    /// its registration alive, and dropping every receiver ends its task.
    /// Needs a Tokio runtime.
    pub fn watch(&self, every: Duration) -> watch::Receiver<HostStatus> {
        let handle = self.status_handle();
        let done = handle.clone().stopped();
        pb_mapper_core::watch::sampled(
            every,
            self.status(),
            move || handle.status(),
            done,
            |_| false,
            same_host,
        )
    }
}

/// The same host status, a viewer's `since_ms` aside.
fn same_host(a: &HostStatus, b: &HostStatus) -> bool {
    let HostStatus {
        state,
        reason,
        message,
        control_allowed,
        viewer,
        viewers,
        display,
        desktop,
        capabilities,
        display_mode,
    } = a;
    *state == b.state
        && *reason == b.reason
        && *message == b.message
        && *control_allowed == b.control_allowed
        && match (viewer, &b.viewer) {
            (Some(a), Some(b)) => same_host_viewer(a, b),
            (a, b) => a.is_none() && b.is_none(),
        }
        && viewers.len() == b.viewers.len()
        && viewers
            .iter()
            .zip(&b.viewers)
            .all(|(a, b)| same_host_viewer(a, b))
        && *display == b.display
        && *desktop == b.desktop
        && *capabilities == b.capabilities
        && *display_mode == b.display_mode
}

fn same_host_viewer(a: &HostViewer, b: &HostViewer) -> bool {
    let HostViewer {
        since_ms: _,
        started_unix_ms,
        path,
        controlling,
        control_requested,
        paused,
        quality,
    } = a;
    *started_unix_ms == b.started_unix_ms
        && *path == b.path
        && *controlling == b.controlling
        && *control_requested == b.control_requested
        && *paused == b.paused
        && *quality == b.quality
}
