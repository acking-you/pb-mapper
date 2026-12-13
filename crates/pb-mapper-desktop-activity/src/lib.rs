//! Feedback on successful GUI input. Only the most recent action is kept.
//! No input strings, key codes, window names, targets or screen contents.
//! An activity report does not confer a permission or verify an app effect.
use serde::{Deserialize, Serialize};
use std::time::Instant;

/// Keep the label for long enough to read a short action. A stalled link
/// must never keep a stale pointer on screen indefinitely.
pub const LIFETIME_MS: u32 = 2400;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Desktop,
    Native,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Move,
    Click,
    Drag,
    Scroll,
    Typing,
    Keys,
    Accessibility,
    Focus,
}

/// Physical pixels measured from the selected display's top left.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Position {
    pub display: u32,
    pub width: u32,
    pub height: u32,
    pub x: u32,
    pub y: u32,
}

impl Position {
    pub fn on_display(self, display: u32, width: u32, height: u32) -> bool {
        self.display == display
            && self.width == width
            && self.height == height
            && self.x < width
            && self.y < height
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Activity {
    /// Changes even when two clicks land on the same pixel.
    pub seq: u64,
    pub source: Source,
    pub kind: Kind,
    pub position: Option<Position>,
    pub participant: Option<u32>,
    pub access_revision: Option<u64>,
    pub age_ms: u32,
}

/// A local monotonic timestamp. Clock changes on either end cannot extend
/// the visibility of a received sample.
#[derive(Clone, Copy, Debug)]
pub struct Sample {
    activity: Activity,
    at: Instant,
}

impl Sample {
    pub fn received(activity: Activity, at: Instant) -> Self {
        Self { activity, at }
    }

    pub fn current(self, now: Instant) -> Option<Activity> {
        let mut activity = self.activity;
        let elapsed = now.saturating_duration_since(self.at).as_millis();
        activity.age_ms = activity.age_ms.checked_add(u32::try_from(elapsed).ok()?)?;
        (activity.seq > 0 && activity.age_ms < LIFETIME_MS).then_some(activity)
    }
}

/// One latest value per sharing run. Native GUI and desktop threads
/// publish synchronously after input succeeds. A slow reader loses only
/// superseded positions and cannot hold up input with pending writes.
#[cfg(feature = "publisher")]
#[derive(Clone)]
pub struct Publisher(tokio::sync::watch::Sender<(u64, Option<Sample>)>);

#[cfg(feature = "publisher")]
impl Default for Publisher {
    fn default() -> Self {
        Self(tokio::sync::watch::Sender::new((0, None)))
    }
}

#[cfg(feature = "publisher")]
impl Publisher {
    pub fn subscribe(&self) -> tokio::sync::watch::Receiver<(u64, Option<Sample>)> {
        self.0.subscribe()
    }

    pub fn latest(&self) -> Option<Activity> {
        self.0.borrow().1?.current(Instant::now())
    }

    pub fn publish(
        &self,
        source: Source,
        kind: Kind,
        position: Option<Position>,
        scope: Option<(u32, u64)>,
    ) -> Activity {
        let mut activity = Activity {
            seq: 0,
            source,
            kind,
            position,
            participant: scope.map(|s| s.0),
            access_revision: scope.map(|s| s.1),
            age_ms: 0,
        };
        self.0.send_modify(|(sequence, value)| {
            *sequence = sequence.wrapping_add(1).max(1);
            activity.seq = *sequence;
            *value = Some(Sample::received(activity, Instant::now()));
        });
        activity
    }

    /// Correct the last injected position when the host clamps it.
    /// Only this event may change. Keep its original expiration time.
    pub fn correct_position(&self, expected: u64, x: u32, y: u32) -> u64 {
        let mut corrected = expected;
        self.0.send_if_modified(|(sequence, value)| {
            let Some(sample) = value else {
                return false;
            };
            if sample.activity.seq != expected || sample.current(Instant::now()).is_none() {
                return false;
            }
            let Some(position) = &mut sample.activity.position else {
                return false;
            };
            if x >= position.width || y >= position.height {
                return false;
            }
            position.x = x;
            position.y = y;
            *sequence = sequence.wrapping_add(1).max(1);
            sample.activity.seq = *sequence;
            corrected = *sequence;
            true
        });
        corrected
    }

    pub fn clear(&self) {
        self.0.send_if_modified(|(_, value)| value.take().is_some());
    }

    /// A departing source never clears a newer event from the other lane.
    pub fn clear_source(&self, source: Source) {
        self.0.send_if_modified(|(_, value)| {
            if value.is_some_and(|s| s.activity.source == source) {
                *value = None;
                return true;
            }
            false
        });
    }
}
