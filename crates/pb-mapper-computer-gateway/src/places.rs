//! The connections the gateway serves at once, and which gives way. A
//! connection holds a place from the moment it is accepted. When every
//! place is taken, a connection with no request under way is closed to
//! make room for the new one: one that never sent a request first, else the
//! one idle longest. So connections that never speak, or stopped speaking,
//! lock out no one. Only while every connection has a request under way
//! does a new one wait.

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
    /// Requests under way on its connection.
    busy: usize,
    /// A request came on its connection.
    spoke: bool,
    /// Since when it has had none: since it was accepted, or since its last
    /// request ended.
    idle_since: Instant,
    /// Cancelled when it gives way to a new connection.
    give_way: CancellationToken,
}

/// A connection's place, given back when it is dropped.
pub(crate) struct Place {
    places: Arc<Places>,
    id: u64,
    give_way: CancellationToken,
    /// A request came on the connection.
    spoke: AtomicBool,
}

/// A request under way: its connection keeps its place meanwhile.
pub(crate) struct Busy<'a> {
    place: &'a Place,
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

    /// A place for a connection just accepted: a free one, else that of a
    /// connection with no request under way, which gives way: one that never
    /// sent a request first, else the one idle longest. While every
    /// connection has a request under way, it waits for one to end or go
    /// idle.
    pub(crate) async fn admit(self: &Arc<Self>) -> Place {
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

    fn try_admit(self: &Arc<Self>) -> Option<Place> {
        let mut taken = self.taken();
        if taken.held.len() >= self.max {
            let idlest = taken
                .held
                .iter()
                .enumerate()
                .filter(|(_, held)| held.busy == 0)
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
            spoke: false,
            idle_since: Instant::now(),
            give_way: give_way.clone(),
        });
        Some(Place {
            places: Arc::clone(self),
            id,
            give_way,
            spoke: AtomicBool::new(false),
        })
    }
}

impl Place {
    /// A request under way on the connection, until the guard drops.
    pub(crate) fn busy(&self) -> Busy<'_> {
        self.spoke.store(true, Ordering::Relaxed);
        if let Some(held) = self
            .places
            .taken()
            .held
            .iter_mut()
            .find(|held| held.id == self.id)
        {
            held.busy += 1;
            held.spoke = true;
        }
        Busy { place: self }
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

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        let place = self.place;
        let idle = place
            .places
            .taken()
            .held
            .iter_mut()
            .find(|held| held.id == place.id)
            .is_some_and(|held| {
                held.busy = held.busy.saturating_sub(1);
                if held.busy == 0 {
                    held.idle_since = Instant::now();
                }
                held.busy == 0
            });
        if idle {
            place.places.freed();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// Full, a new connection takes the place of one that never asked
    /// anything, else of the one idle longest, never of one answering;
    /// while every place answers, it waits until one is idle again.
    #[tokio::test]
    async fn an_idle_place_gives_way_and_one_answering_never_does() {
        let places = Places::new(2);
        let first = places.admit().await;
        drop(first.busy());
        let second = places.admit().await;
        let third = places.admit().await;
        assert!(second.give_way.is_cancelled(), "never asked anything");
        assert!(!first.give_way.is_cancelled());
        let answering = third.busy();
        let fourth = places.admit().await;
        assert!(first.give_way.is_cancelled(), "idle longest");
        assert!(!third.give_way.is_cancelled(), "answering");
        let _also_answering = fourth.busy();

        let waiting = tokio::spawn({
            let places = Arc::clone(&places);
            async move { places.admit().await }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!waiting.is_finished(), "every place answers");
        drop(answering);
        let fifth = tokio::time::timeout(Duration::from_secs(5), waiting)
            .await
            .unwrap()
            .unwrap();
        assert!(third.give_way.is_cancelled() && !fourth.give_way.is_cancelled());
        assert!(!fifth.spoke() && fourth.spoke());

        // A connection gone gives its place back.
        drop(fifth);
        let _sixth = places.admit().await;
        assert!(!fourth.give_way.is_cancelled());
    }
}
