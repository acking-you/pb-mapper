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
        paused,
        quality,
    } = a;
    *started_unix_ms == b.started_unix_ms
        && *path == b.path
        && *controlling == b.controlling
        && *paused == b.paused
        && *quality == b.quality
}

#[cfg(test)]
mod tests {
    use super::same_host;
    use crate::{
        Backend, Display, Host, HostOptions, HostState, HostStatus, Input, Pull, Result,
        VideoCodec, Viewer, ViewerConfig, ViewerState,
    };
    use pb_mapper_client::sdk::{Client, ConnectOptions, PathPolicy};
    use std::time::Duration;

    /// What moves with the clock is no change; anything else about the
    /// session is.
    #[test]
    fn what_moves_with_the_clock_is_no_change() {
        let host: HostStatus = serde_json::from_value(serde_json::json!({
            "state": "streaming",
            "message": "",
            "control_allowed": true,
            "viewer": {
                "since_ms": 0,
                "started_unix_ms": 1,
                "path": "relay",
                "controlling": false,
                "paused": false,
                "quality": "balanced",
            },
            "desktop": "ordinary",
            "capabilities": [],
        }))
        .unwrap();
        let mut later = host.clone();
        later.viewer.as_mut().unwrap().since_ms = 1000;
        assert!(same_host(&host, &later));
        later.viewer.as_mut().unwrap().paused = true;
        assert!(!same_host(&host, &later));
    }

    struct Still;
    impl Backend for Still {
        fn display(&mut self) -> Result<Display> {
            Ok(Display {
                id: 1,
                name: "watched".into(),
                x: 0,
                y: 0,
                width: 64,
                height: 64,
            })
        }
        fn capture(&mut self) -> Result<Vec<u8>> {
            Ok(vec![1; 64])
        }
        fn input(&mut self, _: &Input) -> Result<()> {
            Ok(())
        }
        fn release(&mut self) {}
    }
    /// A teardown slower than any grace a watch could allow a stop.
    impl Drop for Still {
        fn drop(&mut self) {
            std::thread::sleep(Duration::from_millis(2500));
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn watch_sends_changes_not_frames_and_ends_stopped() {
        let relay = pb_mapper_testkit::Relay::start("desktop-watch").await;
        let client = Client::from_credential(
            relay.addr().to_string(),
            pb_mapper_testkit::admin_credential(),
            true,
            None,
        );
        let mut options = HostOptions::new("desktop:watch");
        options.allow_direct = false;
        let start = || {
            Host::builder(options.clone())
                .backend(|| Ok(Still))
                .start(&client)
        };
        let host = start().await.unwrap();
        let viewer = Viewer::connect(
            &client,
            host.invitation(),
            ConnectOptions {
                path: PathPolicy::RelayOnly,
                ..Default::default()
            },
            ViewerConfig::new(vec![VideoCodec::Jpeg]),
        )
        .await
        .unwrap();
        // A renderer that shows every picture, so frames keep moving.
        let consumer = viewer.video_sink().attach().unwrap();
        let renderer = std::thread::spawn(move || {
            loop {
                match consumer.next(Duration::from_millis(50), 1 << 20) {
                    Pull::Unit(unit) => {
                        consumer.presented(unit.generation, unit.frame_id);
                    }
                    Pull::Closed => break,
                    _ => {}
                }
            }
        });
        let every = Duration::from_millis(20);
        let mut hosting = host.watch(every);
        let mut viewing = viewer.watch(every);
        tokio::time::timeout(Duration::from_secs(10), async {
            while viewing.borrow_and_update().state != ViewerState::Streaming {
                viewing.changed().await.unwrap();
            }
            while viewer.status().presented.is_none() {
                tokio::time::sleep(every).await;
            }
            viewing.borrow_and_update();
            assert!(
                tokio::time::timeout(Duration::from_millis(500), viewing.changed())
                    .await
                    .is_err(),
                "a status that only frames moved was sent"
            );
            host.stop().await.unwrap();
            while viewing.changed().await.is_ok() {}
            assert_eq!(viewing.borrow().state, ViewerState::Stopped);
            while hosting.changed().await.is_ok() {}
            assert_eq!(hosting.borrow().state, HostState::Stopped);
        })
        .await
        .unwrap();
        viewer.stop().await.unwrap();
        renderer.join().unwrap();

        // However slowly a dropped host is watched, its stream ends and its
        // service leaves the relay.
        let host = start().await.unwrap();
        let mut slow = host.watch(Duration::from_secs(3600));
        drop(host);
        tokio::time::timeout(Duration::from_secs(5), async {
            while slow.changed().await.is_ok() {}
        })
        .await
        .unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            while client
                .list_keys()
                .await
                .unwrap()
                .iter()
                .any(|key| key.contains("desktop:watch"))
            {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap();
    }

    /// A host dropped as soon as its stop returned, here before the watch
    /// task can run at all, still ends its stream on `Stopped`.
    #[tokio::test(flavor = "current_thread")]
    async fn a_host_dropped_after_its_stop_ends_its_watch_stopped() {
        let relay = pb_mapper_testkit::Relay::start("desktop-watch-stop").await;
        let client = Client::from_credential(
            relay.addr().to_string(),
            pb_mapper_testkit::admin_credential(),
            true,
            None,
        );
        let mut options = HostOptions::new("desktop:watch-stop");
        options.allow_direct = false;
        let host = Host::builder(options)
            .backend(|| Ok(Still))
            .start(&client)
            .await
            .unwrap();
        let mut hosting = host.watch(Duration::from_secs(3600));
        host.stop().await.unwrap();
        drop(host);
        tokio::time::timeout(Duration::from_secs(5), async {
            while hosting.changed().await.is_ok() {}
        })
        .await
        .unwrap();
        assert_eq!(hosting.borrow().state, HostState::Stopped);
    }
}
