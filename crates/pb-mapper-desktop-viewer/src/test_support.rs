//! What the tests of a viewer share, here and in the crates that host one:
//! a wait on a condition, and a renderer that presents every unit at once.
//!
//! Unconditionally `pub` rather than `#[cfg(test)]`: a test-only item is not
//! visible to another crate's tests.
use crate::{Pull, Viewer, ViewerStatus};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::Duration,
};

/// Wait until `condition` holds, looking every 10 ms; fail after 10 s.
pub async fn until(condition: impl FnMut() -> bool) {
    until_within(Duration::from_secs(10), condition).await;
}

/// [`until`], failing after `limit`.
pub async fn until_within(limit: Duration, mut condition: impl FnMut() -> bool) {
    let held = tokio::time::timeout(limit, async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(held.is_ok(), "the condition did not hold within {limit:?}");
}

/// `viewer`'s status once `condition` holds of it, looking as [`until`]
/// does: the status that met it.
pub async fn status_until(
    viewer: &Viewer,
    condition: impl Fn(&ViewerStatus) -> bool,
) -> ViewerStatus {
    let mut status = viewer.status();
    until(|| {
        status = viewer.status();
        condition(&status)
    })
    .await;
    status
}

/// A renderer on its own thread that presents every unit `viewer` hands
/// it at once, until its sink closes or `stop` is set.
pub fn present(viewer: &Viewer, stop: Arc<AtomicBool>) -> JoinHandle<()> {
    let consumer = match viewer.video_sink().attach() {
        Ok(consumer) => consumer,
        Err(failure) => panic!("the renderer could not attach: {failure:?}"),
    };
    std::thread::spawn(move || {
        while !stop.load(Ordering::Acquire) {
            match consumer.next(Duration::from_millis(20), 4 << 20) {
                Pull::Unit(unit) => {
                    consumer.presented(unit.generation, unit.frame_id);
                }
                Pull::Closed => break,
                Pull::Timeout | Pull::Paused | Pull::NeedCapacity(_) => {}
            }
        }
    })
}
