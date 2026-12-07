//! The connections the gateway serves at once, and which gives way. A
//! connection holds a place from the moment it is accepted. When every
//! place is taken, an idle connection is closed to make room for the new
//! one: one that never sent a request first, else the one idle longest. A
//! connection is idle while it has no request under way and all it answered
//! has gone out to its socket, so connections that never speak, or stopped
//! speaking, lock out no one, and an answer still being sent is never cut
//! off. Only while no connection is idle does a new one wait.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;
use tokio::sync::watch;
use tokio_util::sync::{CancellationToken, WaitForCancellationFuture};

/// The places, at most `max` taken.
pub(crate) struct Places {
    max: usize,
    taken: Mutex<Taken>,
    /// Bumped whenever a place is given back or its connection goes idle.
    freed: watch::Sender<u64>,
}

#[derive(Default)]
struct Taken {
    next: u64,
    held: Vec<Held>,
}

/// A taken place, as the others see it.
struct Held {
    id: u64,
    /// Requests under way on its connection, each until its whole answer
    /// was handed to hyper.
    busy: usize,
    /// An answer handed to hyper has not all gone out to the socket yet.
    unsent: bool,
    /// A request came on its connection.
    spoke: bool,
    /// Since when it has been idle: since it was accepted, or since its
    /// last answer went out.
    idle_since: Instant,
    /// Cancelled when it gives way to a new connection.
    give_way: CancellationToken,
}

impl Held {
    fn idle(&self) -> bool {
        self.busy == 0 && !self.unsent
    }
}

/// A connection's place, given back when the last of it is dropped.
pub(crate) struct Place {
    places: Arc<Places>,
    id: u64,
    give_way: CancellationToken,
    /// A request came on the connection.
    spoke: AtomicBool,
    /// What [`Self::sent`] looks at first: an answer may be going out.
    unsent: AtomicBool,
}

/// A request under way, until its whole answer has been handed to hyper:
/// held by the answer's body. Its connection keeps its place meanwhile, and
/// until a flush has sent the answer out ([`Place::sent`]).
pub(crate) struct Busy {
    place: Arc<Place>,
}

impl Places {
    pub(crate) fn new(max: usize) -> Arc<Self> {
        Arc::new(Self {
            max: max.max(1),
            taken: Mutex::default(),
            freed: watch::Sender::new(0),
        })
    }

    fn taken(&self) -> MutexGuard<'_, Taken> {
        self.taken.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn freed(&self) {
        self.freed
            .send_modify(|count| *count = count.wrapping_add(1));
    }

    /// A place for a connection just accepted: a free one, else that of an
    /// idle connection, which gives way: one that never sent a request
    /// first, else the one idle longest. While no connection is idle, it
    /// waits for one to end or go idle.
    pub(crate) async fn admit(self: &Arc<Self>) -> Arc<Place> {
        // Subscribed before looking, so a place freed meanwhile is seen.
        let mut freed = self.freed.subscribe();
        loop {
            if let Some(place) = self.try_admit() {
                return place;
            }
            // The sender lives in `self`: this ends only by a change.
            let _ = freed.changed().await;
        }
    }

    fn try_admit(self: &Arc<Self>) -> Option<Arc<Place>> {
        let mut taken = self.taken();
        if taken.held.len() >= self.max {
            let idlest = taken
                .held
                .iter()
                .enumerate()
                .filter(|(_, held)| held.idle())
                .min_by_key(|(_, held)| (held.spoke, held.idle_since))
                .map(|(at, _)| at)?;
            taken.held.swap_remove(idlest).give_way.cancel();
        }
        let id = taken.next;
        taken.next += 1;
        let give_way = CancellationToken::new();
        taken.held.push(Held {
            id,
            busy: 0,
            unsent: false,
            spoke: false,
            idle_since: Instant::now(),
            give_way: give_way.clone(),
        });
        Some(Arc::new(Place {
            places: Arc::clone(self),
            id,
            give_way,
            spoke: AtomicBool::new(false),
            unsent: AtomicBool::new(false),
        }))
    }
}

impl Place {
    /// `f` on this place as the others see it; nothing once it gave way.
    fn held<T>(&self, f: impl FnOnce(&mut Held) -> T) -> Option<T> {
        self.places
            .taken()
            .held
            .iter_mut()
            .find(|held| held.id == self.id)
            .map(f)
    }

    /// A request under way on the connection, until the guard drops.
    pub(crate) fn busy(self: &Arc<Self>) -> Busy {
        self.spoke.store(true, Ordering::Relaxed);
        self.held(|held| {
            held.busy += 1;
            held.spoke = true;
        });
        Busy {
            place: Arc::clone(self),
        }
    }

    /// Everything written to the connection so far has gone out to its
    /// socket: hyper flushes it only once its own buffer is empty. The
    /// connection is idle from then on unless a request is under way.
    pub(crate) fn sent(&self) {
        if !self.unsent.swap(false, Ordering::Relaxed) {
            return;
        }
        let idle = self.held(|held| {
            held.unsent = false;
            if held.idle() {
                held.idle_since = Instant::now();
            }
            held.idle()
        });
        if idle == Some(true) {
            self.places.freed();
        }
    }

    /// Whether a request came on the connection.
    pub(crate) fn spoke(&self) -> bool {
        self.spoke.load(Ordering::Relaxed)
    }

    /// Ends when the connection is to give its place to a new one.
    pub(crate) fn gave_way(&self) -> WaitForCancellationFuture<'_> {
        self.give_way.cancelled()
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        // Gone already when it gave way.
        self.places.taken().held.retain(|held| held.id != self.id);
        self.places.freed();
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        // The answer is hyper's now, not yet the socket's.
        self.place.held(|held| {
            held.busy = held.busy.saturating_sub(1);
            held.unsent = true;
        });
        self.place.unsent.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// Full, a new connection takes the place of one that never asked
    /// anything, else of the one idle longest; never of one answering, or
    /// whose answer has not all gone out. While no place is idle, it waits
    /// until one is.
    #[tokio::test]
    async fn an_idle_place_gives_way_and_one_answering_never_does() {
        let places = Places::new(2);
        let first = places.admit().await;
        drop(first.busy());
        first.sent();
        let second = places.admit().await;
        let third = places.admit().await;
        assert!(second.give_way.is_cancelled(), "never asked anything");
        assert!(!first.give_way.is_cancelled());
        let answering = third.busy();
        let fourth = places.admit().await;
        assert!(first.give_way.is_cancelled(), "idle longest");
        assert!(!third.give_way.is_cancelled(), "answering");
        drop(fourth.busy());

        let waiting = tokio::spawn({
            let places = Arc::clone(&places);
            async move { places.admit().await }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            !waiting.is_finished(),
            "one answers, one's answer is going out"
        );
        drop(answering);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!waiting.is_finished(), "both answers are still going out");
        fourth.sent();
        let fifth = tokio::time::timeout(Duration::from_secs(5), waiting)
            .await
            .unwrap()
            .unwrap();
        assert!(fourth.give_way.is_cancelled() && !third.give_way.is_cancelled());
        assert!(!fifth.spoke() && third.spoke());

        // A connection gone gives its place back.
        drop(fifth);
        let _sixth = places.admit().await;
        assert!(!third.give_way.is_cancelled());
    }
}
