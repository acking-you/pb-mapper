//! A status as a stream: read on a timer, and sent only when it changed.
use std::{future::Future, time::Duration};
use tokio::sync::watch;

/// A receiver of `first`, then of `status()` whenever it is not the `same`
/// as the last one sent, read every `every` (at least 1 ms). The task ends
/// after sending a status that is `last`; once `done` resolves, after sending
/// the status it gives, or else the one `status()` reads then; when
/// `status()` has nothing left to read; or once every receiver is gone.
/// Needs a Tokio runtime.
pub fn sampled<S: Send + Sync + 'static>(
    every: Duration,
    first: S,
    status: impl Fn() -> Option<S> + Send + 'static,
    done: impl Future<Output = Option<S>> + Send + 'static,
    last: fn(&S) -> bool,
    same: fn(&S, &S) -> bool,
) -> watch::Receiver<S> {
    let (sender, receiver) = watch::channel(first);
    tokio::spawn(async move {
        let mut ticks = tokio::time::interval(every.max(Duration::from_millis(1)));
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ticks.tick().await;
        tokio::pin!(done);
        loop {
            let (finished, status) = tokio::select! {
                biased;
                () = sender.closed() => return,
                final_status = &mut done => (true, final_status.or_else(&status)),
                _ = ticks.tick() => (false, status()),
            };
            let Some(status) = status else {
                return;
            };
            let end = finished || last(&status);
            // Only this task sends, so the channel holds the last status sent.
            let unchanged = same(&sender.borrow(), &status);
            if !unchanged && sender.send(status).is_err() {
                return;
            }
            if end {
                return;
            }
        }
    });
    receiver
}
