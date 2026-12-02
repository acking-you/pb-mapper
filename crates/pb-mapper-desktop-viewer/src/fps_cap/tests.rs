use super::*;
use crate::QualityPreset::{Balanced, Quality, Smooth};

/// An fps cap on a 250 ms tick, and the consumer the sink reports to it.
struct Ticks {
    cap: FpsCap,
    now: Instant,
    quality: QualityPreset,
}
impl Ticks {
    /// Under Balanced: a ceiling of 60, or `max_fps` with `fps_override`.
    fn new(max_fps: u32, fps_override: bool) -> Self {
        let now = Instant::now();
        Self {
            cap: FpsCap::new(now, max_fps, fps_override),
            now,
            quality: Balanced,
        }
    }
    fn observe(&mut self, observed: Observed, direct: bool) -> Option<u32> {
        self.now += Duration::from_millis(250);
        self.cap.tick(self.now, observed, direct, self.quality)
    }
    fn tick(&mut self, fps: f32, queued: usize, direct: bool) -> Option<u32> {
        let observed = Observed {
            presented_fps: fps,
            queued,
            head_wait: Duration::ZERO,
            idr_recent: false,
        };
        self.observe(observed, direct)
    }
    /// What the consumer did before the next tick: took `pulls` units,
    /// without ever finding the queue empty (busy) or not.
    fn consumer(&mut self, pulls: u32, busy: bool) {
        for _ in 0..pulls {
            self.cap.on_pull();
        }
        if !busy {
            self.cap.on_starved();
        }
    }
    /// `n` ticks that change nothing.
    fn quiet(&mut self, n: usize, fps: f32, queued: usize, direct: bool) {
        for _ in 0..n {
            assert_eq!(self.tick(fps, queued, direct), None);
        }
    }
    /// `n` ticks on the relay of a consumer taking `pulls` a tick that
    /// change nothing.
    fn quiet_consumer(&mut self, n: usize, pulls: u32, busy: bool, queued: usize) {
        for _ in 0..n {
            self.consumer(pulls, busy);
            assert_eq!(self.tick(pulls as f32 * 4.0, queued, false), None);
        }
    }
    /// `per_tick` presentations before the next tick, spread over it,
    /// each `lag` after its hand-off.
    fn presented(&mut self, per_tick: u32, lag: Duration) {
        let spacing = Duration::from_millis(250) / per_tick;
        for n in 1..=per_tick {
            self.cap
                .on_presented(self.now + spacing * n - spacing / 2, lag);
        }
    }
    /// A relayed session whose consumer, busy behind a queue, took 16
    /// units a second: the cap is lowered to 80% of that at once, not
    /// halved from the ceiling.
    fn measured_16() -> Self {
        let mut ticks = Self::new(60, false);
        ticks.quiet_consumer(1, 4, false, 0);
        ticks.quiet_consumer(3, 4, true, 2);
        ticks.quiet_consumer(1, 4, true, 3);
        ticks.consumer(4, true);
        assert_eq!(ticks.tick(16.0, 3, false), Some(12));
        ticks
    }
}

/// Far from any measured capacity, as before: lowered only under
/// backlog, to a share of what was presented and at most halved at once;
/// raised once the queue stayed short for 3 s, one change a second, now
/// in steps scaled to the ceiling.
#[test]
fn fps_cap_lowers_only_under_backlog_and_raises_in_scaled_steps() {
    let mut ticks = Ticks::new(120, false);

    // Presentation limited by what the host sends keeps the ceiling, and
    // so does a single tick of backlog.
    ticks.quiet(40, 24.0, 1, true);
    ticks.quiet(1, 24.0, 3, true);
    ticks.quiet(2, 24.0, 1, true);

    // Two ticks of backlog: 90% of presentation on a direct path, but at
    // most half the ceiling at once; then one change a second.
    ticks.quiet(1, 24.0, 3, true);
    assert_eq!(ticks.tick(24.0, 3, true), Some(30));
    ticks.quiet(3, 24.0, 3, true);
    assert_eq!(ticks.tick(24.0, 3, true), Some(21));
    // A backlog episode lowers it with no backlog left: 80% of
    // presentation on the relay.
    ticks.quiet(3, 20.0, 0, false);
    ticks.cap.on_backlog();
    assert_eq!(ticks.tick(20.0, 0, false), Some(16));

    // A new picture size forgets the 20 fps it presented, so raises are
    // far from any capacity: +10 at a ceiling of 60 once the queue stayed
    // short for 3 s, then every second, and a quarter of the cap once
    // that is more.
    ticks.cap.forget();
    ticks.quiet(12, 16.0, 1, false);
    assert_eq!(ticks.tick(16.0, 1, false), Some(26));
    ticks.quiet(3, 26.0, 0, false);
    assert_eq!(ticks.tick(26.0, 0, false), Some(36));

    // Paused: nothing is judged however long, and the hold starts over.
    for _ in 0..40 {
        ticks.now += Duration::from_millis(250);
        assert_eq!(ticks.cap.freeze(ticks.now), None);
    }
    ticks.quiet(12, 36.0, 0, false);
    assert_eq!(ticks.tick(36.0, 0, false), Some(46));
    ticks.quiet(3, 46.0, 0, false);
    assert_eq!(ticks.tick(46.0, 0, false), Some(58));

    // At the ceiling the cap goes, by sending the session's maximum,
    // which clears the host's cap whatever the preset.
    ticks.quiet(3, 58.0, 0, false);
    assert_eq!(ticks.tick(58.0, 0, false), Some(120));
    ticks.quiet(20, 60.0, 0, false);

    // The preset's ceiling is what a cap lowers from: 90% of 40 is above
    // Quality's 30, so nothing changes.
    let start = Instant::now();
    let observed = Observed {
        presented_fps: 40.0,
        queued: 0,
        head_wait: Duration::ZERO,
        idr_recent: false,
    };
    let mut cap = FpsCap::new(start, 120, false);
    cap.on_backlog();
    assert_eq!(cap.tick(start, observed, true, Quality), None);
    // Unless the user chose the session's rate, which is every preset's
    // ceiling then.
    let mut cap = FpsCap::new(start, 120, true);
    cap.on_backlog();
    assert_eq!(cap.tick(start, observed, true, Quality), Some(60));
}

/// The step scales with the ceiling: a 120 fps session halved to 60 is
/// back at the ceiling 3 s and three changes later, not after twelve.
#[test]
fn the_raise_step_scales_with_the_ceiling() {
    let mut ticks = Ticks::new(120, true);
    ticks.quiet(4, 100.0, 1, true);
    ticks.cap.on_backlog();
    assert_eq!(ticks.tick(50.0, 0, true), Some(60));
    // A preset change, like a new generation, forgets what it presented.
    ticks.quality = Quality;
    ticks.quiet(12, 60.0, 0, true);
    for raised in [80, 100] {
        assert_eq!(ticks.tick(60.0, 0, true), Some(raised));
        ticks.quiet(3, 60.0, 0, true);
    }
    assert_eq!(ticks.tick(100.0, 0, true), Some(120));

    assert_eq!(
        [30, 45, 60, 120].map(|ceiling| raise_step(ceiling, 10)),
        [5, 10, 10, 20]
    );
    // At least a quarter of the cap.
    assert_eq!(raise_step(60, 50), 13);
}

/// Raises stop at 95% of a measured capacity; above that only probes of
/// a tenth of it go. A probe the consumer cannot take is taken back at
/// once, within a second of it, and the next waits 3, 6, 12, then 24 s;
/// one it takes for its 3 s watch resets that.
#[test]
fn probes_above_the_capacity_back_off_and_are_taken_back_at_once() {
    let mut ticks = Ticks::measured_16();

    // To 95% of 16 after 3 s of a short queue.
    ticks.quiet_consumer(12, 3, false, 0);
    ticks.consumer(3, false);
    assert_eq!(ticks.tick(12.0, 0, false), Some(15));
    ticks.quiet_consumer(3, 4, false, 0);
    // A probe: a tenth of the capacity above.
    ticks.consumer(4, false);
    assert_eq!(ticks.tick(15.0, 0, false), Some(17));
    // The consumer is busy for four ticks: back to 15 at once.
    ticks.quiet_consumer(3, 4, true, 1);
    ticks.consumer(4, true);
    assert_eq!(ticks.tick(16.0, 1, false), Some(15));

    // The next probe waits for the hold (3 s after the queue is short
    // again) and for the backoff, which doubles with each failure.
    let mut gaps = Vec::new();
    let mut since_failure = 0;
    while gaps.len() < 4 {
        since_failure += 1;
        assert!(since_failure < 1000, "no probe after {gaps:?}");
        ticks.consumer(4, false);
        if let Some(cap) = ticks.tick(15.0, 0, false) {
            assert_eq!(cap, 17, "only probes");
            gaps.push(since_failure);
            ticks.quiet_consumer(3, 4, true, 1);
            ticks.consumer(4, true);
            assert_eq!(ticks.tick(16.0, 1, false), Some(15));
            since_failure = 0;
        }
    }
    // In ticks of 250 ms: the hold, then 6, 12 and 24 s.
    assert_eq!(gaps, [13, 24, 48, 96]);

    // Two queued with the head waiting longer than two frame intervals
    // at the probe's cap fail it in one tick, too; the backoff is 48 s.
    ticks.quiet_consumer(191, 4, false, 0);
    ticks.consumer(4, false);
    assert_eq!(ticks.tick(15.0, 0, false), Some(17));
    ticks.consumer(4, false);
    let late = Observed {
        presented_fps: 16.0,
        queued: 2,
        head_wait: Duration::from_millis(150),
        idr_recent: false,
    };
    assert_eq!(ticks.observe(late, false), Some(15));

    // A probe the consumer takes for its 3 s watch resets the backoff,
    // and the next follows at once. The backoff after a failure is 3 s
    // again.
    ticks.quiet_consumer(239, 4, false, 0);
    ticks.consumer(4, false);
    assert_eq!(ticks.tick(15.0, 0, false), Some(17));
    ticks.quiet_consumer(11, 4, false, 0);
    ticks.consumer(4, false);
    assert_eq!(ticks.tick(17.0, 0, false), Some(19));
    ticks.quiet_consumer(3, 4, true, 1);
    ticks.consumer(4, true);
    assert_eq!(ticks.tick(16.0, 1, false), Some(17));
    ticks.quiet_consumer(12, 4, false, 0);
    ticks.consumer(4, false);
    assert_eq!(ticks.tick(17.0, 0, false), Some(19));
}

/// A slow IDR decode is no verdict on a probe: while the consumer took
/// one within the sink's grace, the queue behind it and a busy consumer do
/// not take the probe back; past the grace they do. A pause during the
/// watch takes the probe back at once without counting it as failed, so
/// the host does not stay above the 15 the consumer was seen to take.
#[test]
fn a_probe_is_spared_an_idr_decode_and_taken_back_by_a_pause() {
    /// Raised to 95% of the 16 measured, then probed to 17.
    fn probing() -> Ticks {
        let mut ticks = Ticks::measured_16();
        ticks.quiet_consumer(12, 3, false, 0);
        ticks.consumer(3, false);
        assert_eq!(ticks.tick(12.0, 0, false), Some(15));
        ticks.quiet_consumer(3, 4, false, 0);
        ticks.consumer(4, false);
        assert_eq!(ticks.tick(15.0, 0, false), Some(17));
        ticks
    }

    // Two queued behind an IDR the consumer is still decoding, the head
    // late and the consumer busy: the probe stands, and only the same
    // queue past the grace takes it back.
    let mut ticks = probing();
    let decoding = Observed {
        presented_fps: 16.0,
        queued: 2,
        head_wait: Duration::from_millis(150),
        idr_recent: true,
    };
    for _ in 0..2 {
        ticks.consumer(4, true);
        assert_eq!(ticks.observe(decoding, false), None);
    }
    ticks.consumer(4, true);
    let late = Observed {
        idr_recent: false,
        ..decoding
    };
    assert_eq!(ticks.observe(late, false), Some(15));

    // A pause in the watch: back to 15 at once, and nothing judged while
    // it lasts.
    let mut ticks = probing();
    ticks.now += Duration::from_millis(250);
    assert_eq!(ticks.cap.freeze(ticks.now), Some(15));
    for _ in 0..8 {
        ticks.now += Duration::from_millis(250);
        assert_eq!(ticks.cap.freeze(ticks.now), None);
    }
    // No verdict, so no backoff: the next probe waits only for the hold.
    ticks.quiet_consumer(12, 4, false, 0);
    ticks.consumer(4, false);
    assert_eq!(ticks.tick(15.0, 0, false), Some(17));
}

/// A capacity measured while the consumer was briefly slow does not hold
/// the cap down: once it is fast, the probe after one backoff holds, the
/// next, at 1.1 times the capacity, forgets it, and raises go on in full
/// steps. Where the consumer's turnaround shows it is fast, the capacity
/// goes at once.
#[test]
fn a_transient_low_capacity_recovers_within_one_backoff() {
    /// Busy at 8 a second: lowered to 6 on the relay.
    fn slow() -> Ticks {
        let mut ticks = Ticks::new(60, false);
        ticks.quiet_consumer(1, 2, false, 0);
        ticks.quiet_consumer(3, 2, true, 2);
        ticks.quiet_consumer(1, 2, true, 3);
        ticks.consumer(2, true);
        assert_eq!(ticks.tick(8.0, 3, false), Some(6));
        ticks
    }
    let mut ticks = slow();
    // Still slow at the first probe, which fails.
    ticks.quiet_consumer(12, 2, false, 0);
    ticks.consumer(2, false);
    assert_eq!(ticks.tick(8.0, 0, false), Some(7));
    ticks.quiet_consumer(3, 2, false, 0);
    ticks.consumer(2, false);
    assert_eq!(ticks.tick(8.0, 0, false), Some(8));
    ticks.quiet_consumer(3, 2, true, 1);
    ticks.consumer(2, true);
    assert_eq!(ticks.tick(8.0, 1, false), Some(7));

    // Fast from here, with no turnaround to tell.
    let mut caps = Vec::new();
    for tick in 1..=60 {
        ticks.consumer(1, false);
        if let Some(cap) = ticks.tick(7.0, 0, false) {
            caps.push((tick, cap));
        }
    }
    assert_eq!(
        caps,
        [
            (13, 8),
            (25, 9),
            (37, 19),
            (41, 29),
            (45, 39),
            (49, 49),
            (53, 60)
        ]
    );

    // Presentations 5 ms after their hand-off show a consumer that could
    // take far more than 8 a second.
    let mut ticks = slow();
    ticks.presented(4, Duration::from_millis(5));
    ticks.quiet_consumer(12, 1, false, 0);
    ticks.consumer(1, false);
    assert_eq!(ticks.tick(6.0, 0, false), Some(16));
}

/// What only presentations measured gives way to what the turnaround
/// shows: a consumer that presents each unit 13 ms after its hand-off
/// takes about 77 a second, so the cap rises to 95% of that and probes
/// above it, instead of probing from 95% of the 50 it presented, or
/// jumping a full step past it.
#[test]
fn the_turnaround_raises_a_capacity_presentations_underestimated() {
    let mut ticks = Ticks::new(120, true);
    ticks.quiet(4, 100.0, 1, true);
    ticks.cap.on_backlog();
    assert_eq!(ticks.tick(50.0, 0, true), Some(60));
    let mut caps = Vec::new();
    for tick in 1..=24 {
        ticks.presented(16, Duration::from_millis(13));
        if let Some(cap) = ticks.tick(64.0, 0, true) {
            caps.push((tick, cap));
        }
    }
    assert_eq!(caps, [(13, 73), (17, 81)]);
}

/// A consumer that queues inside itself shows a backlog only in its
/// turnaround: risen more than two frame intervals above its floor on two
/// ticks, it lowers the cap; on one tick of a probe's watch, it takes the
/// probe back.
#[test]
fn consumer_lag_lowers_the_cap() {
    let mut ticks = Ticks::new(60, false);
    for _ in 0..8 {
        ticks.presented(4, Duration::from_millis(67));
        ticks.quiet(1, 16.0, 0, false);
    }
    // Four units held inside: the median over a second rises after two
    // ticks of them, and only its second late tick lowers the cap, from
    // what was presented and at most by half.
    for _ in 0..2 {
        ticks.presented(4, Duration::from_millis(268));
        ticks.quiet(1, 16.0, 0, false);
    }
    ticks.presented(4, Duration::from_millis(268));
    assert_eq!(ticks.tick(16.0, 0, false), Some(30));
    for _ in 0..3 {
        ticks.presented(4, Duration::from_millis(268));
        ticks.quiet(1, 16.0, 0, false);
    }
    ticks.presented(4, Duration::from_millis(268));
    assert_eq!(ticks.tick(16.0, 0, false), Some(15));

    // Back at its floor, the hold runs, and the cap, already at 95% of
    // the 16 presented, rises only by probes.
    let mut caps = Vec::new();
    for tick in 1..=30 {
        ticks.presented(4, Duration::from_millis(67));
        if let Some(cap) = ticks.tick(16.0, 0, false) {
            caps.push((tick, cap));
        }
    }
    assert_eq!(caps[..2], [(15, 17), (27, 19)]);

    // A probe whose units wait inside: taken back on its first late tick.
    let mut ticks = Ticks::measured_16();
    let mut probed = false;
    for _ in 0..40 {
        ticks.presented(3, Duration::from_millis(67));
        ticks.consumer(3, false);
        if ticks.tick(12.0, 0, false) == Some(17) {
            probed = true;
            break;
        }
    }
    assert!(probed);
    ticks.presented(4, Duration::from_millis(200));
    ticks.consumer(4, false);
    assert_eq!(ticks.tick(16.0, 0, false), None);
    ticks.presented(4, Duration::from_millis(200));
    ticks.consumer(4, false);
    assert_eq!(ticks.tick(16.0, 0, false), Some(15));
}

/// The display the window is on bounds a Smooth session: moved to a
/// slower display the host is lowered at the next tick, and moved back
/// it is raised at the next tick, with no hold; a change undone before
/// that tick sends nothing. Inside the second between backlog changes a
/// move still goes at once, and backlog goes on lowering beneath it.
#[test]
fn a_display_change_goes_at_once_and_backlog_lowers_beneath_it() {
    let mut ticks = Ticks::new(120, false);
    ticks.quality = Smooth;
    ticks.quiet(4, 120.0, 0, true);
    ticks.cap.set_display(100);
    assert_eq!(ticks.tick(120.0, 0, true), Some(100));
    ticks.quiet(4, 100.0, 0, true);
    ticks.cap.set_display(120);
    assert_eq!(ticks.tick(100.0, 0, true), Some(120));
    ticks.cap.set_display(60);
    ticks.cap.set_display(120);
    ticks.quiet(4, 120.0, 0, true);

    // From the display's 100, at most halved at once by backlog.
    ticks.cap.set_display(100);
    assert_eq!(ticks.tick(120.0, 0, true), Some(100));
    ticks.quiet(1, 80.0, 3, true);
    assert_eq!(ticks.tick(80.0, 3, true), Some(72));
    // A quarter-second later the window is on a 60 Hz display.
    ticks.cap.set_display(60);
    assert_eq!(ticks.tick(72.0, 0, true), Some(60));
    // Backlog beneath the display's 60, once a second has passed since
    // the last backlog change.
    ticks.quiet(2, 55.0, 3, true);
    assert_eq!(ticks.tick(55.0, 3, true), Some(49));
    // The backlog cap stays beneath a faster display.
    ticks.cap.set_display(120);
    ticks.quiet(4, 49.0, 1, true);
}

/// Recovered from backlog, raises stop at the display's rate and send
/// it, never the session's maximum, which would clear the host's limit
/// and let it send what the display cannot show. The cap stays there:
/// back on a faster display, raises go on from the display's rate, the
/// first at once as the queue stayed short, and only reaching the
/// preset's ceiling clears it.
#[test]
fn a_backlog_recovery_sends_the_display_rate_not_the_maximum() {
    let mut ticks = Ticks::new(120, false);
    ticks.quality = Smooth;
    ticks.cap.set_display(60);
    assert_eq!(ticks.tick(60.0, 0, true), Some(60));
    ticks.cap.on_backlog();
    assert_eq!(ticks.tick(40.0, 0, true), Some(36));
    ticks.cap.forget();
    let mut caps = Vec::new();
    for tick in 1..=40 {
        if let Some(cap) = ticks.tick(40.0, 0, true) {
            caps.push((tick, cap));
        }
    }
    assert_eq!(caps, [(13, 46), (17, 58), (21, 60)]);
    ticks.cap.set_display(120);
    assert_eq!(ticks.tick(60.0, 0, true), Some(80));
    ticks.quiet(3, 80.0, 0, true);
    assert_eq!(ticks.tick(80.0, 0, true), Some(100));
    ticks.quiet(3, 100.0, 0, true);
    assert_eq!(ticks.tick(100.0, 0, true), Some(120));

    // A recovery step whose unclamped target reaches the preset ceiling
    // beneath a 100 Hz display (96 -> 120, clamped to 100) still keeps
    // the backlog cap at 100 rather than clearing it, so moving onto a
    // 120 Hz display waits out the recovery spacing instead of sending
    // 120 immediately.
    let mut ticks = Ticks::new(120, false);
    ticks.quality = Smooth;
    ticks.cap.set_display(100);
    assert_eq!(ticks.tick(100.0, 0, true), Some(100));
    ticks.cap.on_backlog();
    assert_eq!(ticks.tick(107.0, 0, true), Some(96));
    ticks.cap.forget();
    ticks.quiet(12, 96.0, 0, true);
    assert_eq!(ticks.tick(96.0, 0, true), Some(100));
    assert_eq!(ticks.cap.cap, Some(100));
    ticks.cap.set_display(120);
    assert_eq!(ticks.tick(100.0, 0, true), None);
    ticks.quiet(2, 100.0, 0, true);
    assert_eq!(ticks.tick(100.0, 0, true), Some(120));
    assert_eq!(ticks.cap.cap, None);
}

/// A backlog cap a measured capacity set outlasts a slower display:
/// there it is neither raised past the display's rate, probed nor
/// removed, however long the queue stays short, and back on a faster
/// display raises go on from it, to 95% of the capacity and then by
/// probes, never to the session's maximum at once.
#[test]
fn a_known_capacity_outlasts_a_slower_display() {
    let mut ticks = Ticks::new(120, false);
    ticks.quality = Smooth;
    // Busy behind a queue at 80 a second on the relay: lowered to 64.
    ticks.quiet_consumer(1, 20, false, 0);
    ticks.quiet_consumer(3, 20, true, 2);
    ticks.quiet_consumer(1, 20, true, 3);
    ticks.consumer(20, true);
    assert_eq!(ticks.tick(80.0, 3, false), Some(64));
    // Ten seconds on a 60 Hz display, keeping up.
    ticks.cap.set_display(60);
    ticks.consumer(15, false);
    assert_eq!(ticks.tick(60.0, 0, false), Some(60));
    ticks.quiet_consumer(40, 15, false, 0);
    // Back on 120: 95% of the 80 measured, then a probe above it.
    ticks.cap.set_display(120);
    ticks.consumer(15, false);
    assert_eq!(ticks.tick(60.0, 0, false), Some(76));
    ticks.quiet_consumer(3, 19, false, 0);
    ticks.consumer(19, false);
    assert_eq!(ticks.tick(76.0, 0, false), Some(84));
}

/// A frame rate the user chose is theirs on any display: a slower one
/// sends nothing, backlog lowers from the chosen rate, and recovery
/// clears the cap with the session's maximum.
#[test]
fn a_chosen_frame_rate_ignores_the_display() {
    let mut ticks = Ticks::new(120, true);
    ticks.cap.set_display(60);
    ticks.quiet(4, 120.0, 0, true);
    ticks.cap.on_backlog();
    assert_eq!(ticks.tick(100.0, 0, true), Some(90));
    ticks.cap.forget();
    let mut caps = Vec::new();
    for tick in 1..=30 {
        if let Some(cap) = ticks.tick(90.0, 0, true) {
            caps.push((tick, cap));
        }
    }
    assert_eq!(caps, [(13, 113), (17, 120)]);
}

/// Paused, or before the consumer is judged, a display change goes at
/// the next tick all the same, under every preset: a Balanced session
/// is held to a 50 Hz display, and one that switches to Smooth stays
/// within a 60 Hz one. A display faster than a probe under watch leaves
/// it be: a pause still takes it back.
#[test]
fn a_display_change_goes_while_frozen_too() {
    fn freeze(ticks: &mut Ticks) -> Option<u32> {
        ticks.now += Duration::from_millis(250);
        ticks.cap.freeze(ticks.now)
    }
    let mut ticks = Ticks::new(120, false);
    ticks.cap.set_display(50);
    assert_eq!(freeze(&mut ticks), Some(50));
    assert_eq!(freeze(&mut ticks), None);
    ticks.cap.set_display(60);
    assert_eq!(freeze(&mut ticks), Some(60));
    ticks.quality = Smooth;
    ticks.quiet(20, 60.0, 0, true);

    // Raised to 15 by the 16 measured, then probed to 17, while the
    // window moves to a 30 Hz display.
    let mut ticks = Ticks::measured_16();
    ticks.quiet_consumer(12, 3, false, 0);
    ticks.consumer(3, false);
    assert_eq!(ticks.tick(12.0, 0, false), Some(15));
    ticks.quiet_consumer(3, 4, false, 0);
    ticks.consumer(4, false);
    assert_eq!(ticks.tick(15.0, 0, false), Some(17));
    ticks.cap.set_display(30);
    ticks.consumer(4, false);
    assert_eq!(ticks.tick(17.0, 0, false), None);
    assert_eq!(freeze(&mut ticks), Some(15));
    assert_eq!(freeze(&mut ticks), None);
}
