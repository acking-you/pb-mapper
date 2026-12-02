use super::*;

const BASE: Duration = Duration::from_millis(20);
/// 60 fps: a frame interval of 16.7 ms.
const PACE: u32 = 60;

/// Receipts fed at chosen times, timed by the host, as the QoS controller
/// feeds them.
struct Feed {
    t0: Instant,
    rate: ReceiptRate,
    now: Instant,
    /// What the controller expects the viewer to receive.
    expected: f64,
    blocked: bool,
    /// The receipts' pace cap is set.
    capped: bool,
    /// Where a lowered start climbs back to.
    restore: Option<f64>,
    verdicts: Vec<Verdict>,
}
impl Feed {
    fn new(expected: f64) -> Self {
        let t0 = Instant::now();
        Self {
            t0,
            rate: ReceiptRate::new(),
            now: t0,
            expected,
            blocked: false,
            capped: false,
            restore: None,
            verdicts: Vec::new(),
        }
    }

    fn at(&self, ms: u64) -> Instant {
        self.t0 + Duration::from_millis(ms)
    }

    /// An encoder that sends what it is asked for, above the floor.
    fn inputs(&self) -> Inputs {
        Inputs {
            base: Some(BASE),
            pace: PACE,
            expected_bps: self.expected,
            sent_bps: self.expected,
            floor_bps: 0.0,
            rtt: Some(BASE),
            blocked: self.blocked,
            capped: self.capped,
            restore_bps: self.restore,
        }
    }

    /// A receipt at `at_ms` of `bytes` whose unit took `queue_ms` more
    /// than the base RTT. A cut is applied to `expected`.
    fn receipt(&mut self, at_ms: u64, queue_ms: u64, bytes: u64) -> Verdict {
        self.receipt_with(at_ms, queue_ms, bytes, false)
    }

    fn receipt_with(&mut self, at_ms: u64, queue_ms: u64, bytes: u64, behind_idr: bool) -> Verdict {
        self.now = self.at(at_ms);
        let receipt = Receipt {
            delay: BASE + Duration::from_millis(queue_ms),
            bytes,
            behind_idr,
            arrival: None,
        };
        let verdict = self.rate.on_receipt(receipt, self.now, self.inputs());
        if let Verdict::Cut(target) = verdict {
            self.expected = self.expected.min(target);
        }
        self.verdicts.push(verdict);
        verdict
    }

    /// `count` receipts every `every_ms` from `from_ms`.
    fn steady(&mut self, from_ms: u64, count: u64, every_ms: u64, queue_ms: u64, bytes: u64) {
        for n in 0..count {
            self.receipt(from_ms + n * every_ms, queue_ms, bytes);
        }
    }

    /// The QoS tick at `at_ms`: a raise is applied to `expected`.
    fn tick(&mut self, at_ms: u64) -> Option<f64> {
        let lift = self.lift(at_ms)?;
        assert!(!lift.pace_only, "{lift:?}");
        Some(lift.to)
    }

    /// The QoS tick at `at_ms`, whatever it raises.
    fn lift(&mut self, at_ms: u64) -> Option<Lift> {
        self.now = self.at(at_ms);
        let lift = self.rate.raise(self.now, self.inputs())?;
        self.expected = lift.to;
        Some(lift)
    }

    fn cuts(&self) -> Vec<f64> {
        self.verdicts
            .iter()
            .filter_map(|verdict| match verdict {
                Verdict::Cut(target) => Some(*target),
                _ => None,
            })
            .collect()
    }

    fn view(&self) -> ReceiptRateView {
        self.rate.view(self.now, Some(BASE), PACE)
    }
}

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

#[test]
fn a_standing_queue_cuts_to_85_percent_of_the_busy_rate_within_a_round_trip() {
    // A 2 Mbit/s link with 100 ms of queue: a 4250-byte unit every 17 ms.
    let mut feed = Feed::new(4_000_000.0);
    feed.steady(0, 5, 17, 100, 4250);
    // The fourth receipt shows three busy pairs: 85% of 2 Mbit/s.
    assert_eq!(feed.cuts(), [1_700_000.0]);
    assert!(
        matches!(feed.verdicts[3], Verdict::Cut(_)),
        "{:?}",
        feed.verdicts
    );
    let view = feed.view();
    assert_eq!(view.busy_bps, Some(2_000_000));
    // Its own transfer, a frame interval at most, is no queue.
    assert!(
        view.standing
            .is_some_and(|standing| standing > ms(80) && standing < ms(85)),
        "{view:?}"
    );
    assert_eq!((view.cuts, view.episode), (1, true));
    // The byte window follows the busy rate, and the probes yield.
    assert_eq!(feed.rate.clamp_rate(feed.now), Some(2_000_000));
    assert!(feed.rate.owns(feed.now));

    // Units behind an IDR in the window decide nothing.
    let mut feed = Feed::new(4_000_000.0);
    for n in 0..20 {
        feed.receipt_with(17 * n, 100, 4250, true);
    }
    assert!(feed.cuts().is_empty());

    // 50 ms of queue is above 40, but not once each unit's own transfer
    // (17 ms at this rate, at most a frame interval) is taken off.
    let mut feed = Feed::new(4_000_000.0);
    feed.steady(0, 80, 17, 50, 4250);
    assert!(feed.cuts().is_empty());
    // ... unless a clamped window refused a unit meanwhile: above 10 ms,
    // that is congestion too.
    feed.blocked = true;
    feed.receipt(80 * 17, 50, 4250);
    assert_eq!(feed.cuts(), [1_700_000.0]);
    // A queue under 10 ms is none, blocked or not.
    let mut feed = Feed::new(4_000_000.0);
    feed.blocked = true;
    feed.steady(0, 80, 17, 20, 4250);
    assert!(feed.cuts().is_empty());
}

#[test]
fn an_idle_link_has_no_busy_rate_and_never_cuts() {
    // A fast link carrying 4 KiB at 60 fps: each unit crosses in 2 ms, so
    // no pair shows the link busy between two receipts.
    let mut feed = Feed::new(2_000_000.0);
    feed.steady(0, 60, 17, 2, 4096);
    // One receipt a Wi-Fi hold kept 300 ms is no standing queue.
    feed.receipt(60 * 17, 300, 4096);
    feed.steady(61 * 17, 10, 17, 2, 4096);
    let view = feed.view();
    assert_eq!((view.standing, view.busy_bps), (Some(Duration::ZERO), None));
    assert!(
        view.used_bps
            .is_some_and(|used| (1_900_000..2_000_000).contains(&used))
    );
    assert!(
        feed.verdicts
            .iter()
            .all(|verdict| *verdict == Verdict::None)
    );

    // A second without receipts leaves only the counts ...
    let later = feed.now + HISTORY + ms(1);
    assert_eq!(
        feed.rate.view(later, Some(BASE), PACE),
        ReceiptRateView::default()
    );
    assert!(!feed.rate.owns(later));
    // ... and without a base RTT there is no queue to judge.
    let mut blind = ReceiptRate::new();
    let t0 = Instant::now();
    for n in 0..30 {
        let receipt = Receipt {
            delay: ms(400),
            bytes: 4250,
            behind_idr: false,
            arrival: None,
        };
        let inputs = Inputs {
            base: None,
            ..feed.inputs()
        };
        let verdict = blind.on_receipt(receipt, t0 + ms(n * 17), inputs);
        assert_eq!(verdict, Verdict::None);
    }
    let view = blind.view(t0 + ms(29 * 17), None, PACE);
    assert_eq!((view.standing, view.busy_bps), (None, None));
    assert!(view.used_bps.is_some());
}

#[test]
fn a_stall_burst_never_cuts() {
    // A 2 Mbit/s link near capacity: 4250 bytes every 17 ms, 20 ms each.
    let mut feed = Feed::new(2_000_000.0);
    feed.steady(0, 60, 17, 20, 4250);
    assert_eq!(feed.view().busy_bps, Some(2_000_000));
    // The link holds everything for 600 ms, then delivers the 36 units
    // sent meanwhile 3 ms apart: their delay falls 14 ms a receipt, and
    // past 50 ms into the burst its own receipts alone stand above 100 ms.
    let held = 59 * 17 + 600;
    for n in 0..36 {
        feed.receipt(held + 3 * n, 600 - 14 * n, 4250);
    }
    // The link carries on as before.
    let after = held + 3 * 35;
    for n in 1..=30 {
        feed.receipt(after + 17 * n, 20, 4250);
    }
    assert!(feed.cuts().is_empty(), "{:?}", feed.verdicts);
    // A backlog the link drains at its own pace, each receipt with less
    // delay than the one before, is the stall's too.
    let mut feed = Feed::new(2_000_000.0);
    feed.steady(0, 60, 17, 2, 4096);
    let held = 59 * 17 + 600;
    for n in 0..40 {
        feed.receipt(held + 8 * n, 600 - 15 * n, 4096);
    }
    feed.steady(held + 8 * 40, 30, 17, 2, 4096);
    assert!(feed.cuts().is_empty(), "{:?}", feed.verdicts);
    assert_eq!(feed.view().cuts, 0);
}

#[test]
fn stalls_that_recur_cut_twice_then_are_excused_and_idle_gaps_never_count() {
    // 300 ms stalls every second on a fast link: each burst is excused,
    // but stalls that recur are congestion.
    let mut feed = Feed::new(4_000_000.0);
    feed.steady(0, 60, 17, 2, 8333);
    let mut at = 60 * 17;
    for _ in 0..8 {
        // The units sent during the stall arrive at once after it; each
        // is as large as the rate the host asks for.
        let bytes = (feed.expected / 60.0 / 8.0) as u64;
        at += 300;
        for n in 0..18 {
            feed.receipt(at + n, 300 - 16 * n, bytes);
        }
        at += 18;
        for _ in 0..40 {
            at += 17;
            feed.receipt(at, 2, bytes);
        }
    }
    let cuts = feed.cuts();
    assert_eq!(cuts.len(), 2, "{:?}", feed.verdicts);
    // Each to 85% of what the receipts delivered, at most.
    assert!(cuts[0] <= 0.85 * 4_000_000.0 + 1.0, "{cuts:?}");
    assert!(feed.rate.stall_cuts.excused);

    // A still picture's idle gaps carry no delay: no stall at all.
    let mut feed = Feed::new(4_000_000.0);
    let mut at = 0;
    for _ in 0..20 {
        feed.steady(at, 5, 17, 2, 8333);
        at += 5 * 17 + 500;
    }
    assert!(feed.cuts().is_empty());
    assert!(
        feed.rate
            .stalls
            .iter()
            .all(|stall| stall.length == Duration::ZERO)
    );
}

#[test]
fn compressed_receipts_are_no_rate_sample() {
    // A 2 Mbit/s link whose receipts the return path bunches in threes:
    // 3750 bytes each, 1 ms apart, a group every 45 ms, 80 ms of queue.
    let mut feed = Feed::new(4_000_000.0);
    for group in 0..30 {
        for n in 0..3 {
            feed.receipt(group * 45 + n, 80, 3750);
        }
    }
    // Each pair 1 ms apart would claim 30 Mbit/s; each group is three
    // units delivered over the 45 ms since the one before.
    assert_eq!(feed.view().busy_bps, Some(2_000_000));
    // Bunching on a steady link is no stall: the queue still cuts.
    assert_eq!(feed.cuts().first(), Some(&1_700_000.0));
}

#[test]
fn a_cut_holds_then_a_draining_queue_holds_and_no_cut_repeats_the_last() {
    // 2 Mbit/s with 100 ms of queue, until the cut.
    let mut feed = Feed::new(4_000_000.0);
    feed.steady(0, 5, 17, 100, 4250);
    assert_eq!(feed.cuts(), [1_700_000.0]);
    // The link still delivers at 2 Mbit/s with the same queue: the cut
    // holds for up to a second while what it delivers is above 1.1 × the
    // target ...
    feed.steady(85, 55, 17, 100, 4250);
    assert_eq!(feed.cuts().len(), 1, "{:?}", feed.verdicts);
    // ... and after it, a cut to the rate already asked for only holds
    // again: it is no evidence that the host's rate is not the cause.
    feed.steady(85 + 55 * 17, 10, 17, 100, 4250);
    assert_eq!(feed.cuts().len(), 1, "{:?}", feed.verdicts);
    assert!(feed.verdicts.contains(&Verdict::Hold));
    // A queue that drains holds, whatever the busy rate.
    let mut feed = Feed::new(8_000_000.0);
    feed.steady(0, 10, 17, 200, 4250);
    let cuts = feed.cuts().len();
    let from = 10 * 17 + 1100;
    for n in 0..12 {
        feed.receipt(from + 17 * n, 190 - 12 * n, 4250);
    }
    assert_eq!(feed.cuts().len(), cuts, "{:?}", feed.verdicts);
    assert!(feed.verdicts.contains(&Verdict::Hold));
}

#[test]
fn two_cuts_that_leave_the_queue_rebase_onto_it() {
    // A longer route: every unit 120 ms later than the base, on a link
    // that is not otherwise full. The busy rate is what the host sends,
    // so each cut takes 15%, and the queue stays.
    let mut feed = Feed::new(4_000_000.0);
    feed.steady(0, 60, 17, 2, 8333);
    let mut at = 60 * 17;
    let mut rebased = None;
    for _ in 0..240 {
        at += 17;
        let bytes = (feed.expected / 60.0 / 8.0) as u64;
        if let Verdict::Rebased(level) = feed.receipt(at, 122, bytes) {
            rebased = Some(level);
        }
    }
    assert_eq!(feed.cuts().len(), 2, "{:?}", feed.verdicts);
    // The new baseline is the queue's least, less the units' transfer.
    let level = rebased.unwrap();
    assert!(
        level > BASE + ms(100) && level < BASE + ms(122),
        "{level:?}"
    );
    // The longer route then cuts nothing more.
    assert_eq!(feed.view().cuts, 2);
    assert!(
        feed.view()
            .standing
            .is_some_and(|standing| standing < QUEUE_LOW)
    );
    // A receipt below it lowers it: the route got shorter again.
    feed.receipt(at + 17, 2, 8333);
    assert_eq!(feed.rate.rebase, None);
}

#[test]
fn raises_follow_use_in_5_percent_steps_slower_near_capacity() {
    // A clear 4 Mbit/s session: used is what is expected.
    let mut feed = Feed::new(4_000_000.0);
    feed.steady(0, 60, 17, 2, 8333);
    // The first tick only starts the raise; then 15% a second plus
    // 100 kbit/s a second, applied once it adds 5%.
    assert_eq!(feed.tick(1000), None);
    assert_eq!(feed.tick(1250), None);
    let next = feed.tick(1500).unwrap();
    assert!(
        (next - (4_000_000.0 * 1.075 + 50_000.0)).abs() < 1.0,
        "{next}"
    );
    // A still picture uses less than half of what is expected: no raise
    // of bits per frame ...
    let mut feed = Feed::new(4_000_000.0);
    feed.steady(0, 60, 17, 2, 2000);
    assert!((0..8).all(|n| feed.tick(1000 + 250 * n).is_none()));
    // ... but a pace cap rises, which costs a light picture little.
    feed.capped = true;
    feed.steady(2000, 60, 17, 2, 2000);
    let lifts: Vec<Lift> = (0..4).filter_map(|n| feed.lift(3000 + 250 * n)).collect();
    assert!(
        !lifts.is_empty() && lifts.iter().all(|lift| lift.pace_only),
        "{lifts:?}"
    );
    // An encoder at its content floor spends four times what it is asked
    // for: the link carries it, so it is raised.
    let mut feed = Feed::new(1_000_000.0);
    feed.steady(0, 60, 17, 2, 8333);
    assert_eq!(feed.tick(1000), None);
    assert!(feed.tick(1250).is_some_and(|next| next > 1_000_000.0));
    // Near the capacity of the last cut, 4% a second, so the 5% takes a
    // second where it took half of one.
    let mut feed = Feed::new(4_000_000.0);
    feed.rate.capacity = Some(4_200_000.0);
    feed.steady(0, 60, 17, 2, 8333);
    let raises: Vec<(u64, f64)> = (0..5)
        .filter_map(|n| feed.tick(1000 + 250 * n).map(|next| (n, next)))
        .collect();
    assert_eq!(raises, [(4, 4_000_000.0 * 1.04 + 100_000.0)]);
    // No raise inside an episode or a hold.
    let mut feed = Feed::new(4_000_000.0);
    feed.steady(0, 5, 17, 100, 4250);
    assert!((0..4).all(|n| feed.tick(100 + 250 * n).is_none()));
}

#[test]
fn a_recovery_climbs_at_half_a_second_toward_where_congestion_began() {
    // 4 Mbit/s, then a 2 Mbit/s queue: a cut to 1.7 Mbit/s.
    let mut feed = Feed::new(4_000_000.0);
    feed.steady(0, 5, 17, 100, 4250);
    assert_eq!(feed.cuts(), [1_700_000.0]);
    // The queue clears and the link carries 1.7 Mbit/s with nothing
    // queued: the episode ends, and after 500 ms of a clear queue raises
    // climb at 50% a second toward 90% of the 4 Mbit/s it began at.
    let bytes = (1_700_000.0_f64 / 60.0 / 8.0) as u64;
    feed.steady(1200, 120, 17, 2, bytes);
    assert!(!feed.view().episode);
    let start = feed.expected;
    let mut at = 1200 + 17 * 120;
    let mut raises = Vec::new();
    for _ in 0..8 {
        let bytes = (feed.expected / 60.0 / 8.0) as u64;
        feed.steady(at, 15, 17, 2, bytes);
        at += 250;
        raises.extend(feed.tick(at));
    }
    assert!(feed.expected > 2.0 * start, "{raises:?}");
    assert!(feed.expected <= 3_600_000.0 + 1.0, "{raises:?}");
}

/// A start a closed session's rate lowered climbs back to the preset's
/// start at the recovery's rate once the queue has been quiet, a light
/// picture's bits per frame too, and no further.
#[test]
fn a_lowered_start_climbs_back_at_the_recovery_rate_a_light_picture_too() {
    // 1 Mbit/s expected of a picture that uses 240 kbit/s of it, which
    // would start at 4 Mbit/s but for the record.
    let mut feed = Feed::new(1_000_000.0);
    feed.restore = Some(4_000_000.0);
    feed.steady(0, 20, 17, 2, 500);
    // Not before the queue has been quiet for 500 ms.
    assert_eq!(feed.lift(340), None);
    let mut at = 340;
    let mut raises = Vec::new();
    for _ in 0..16 {
        feed.steady(at, 15, 17, 2, 500);
        at += 250;
        raises.extend(feed.tick(at));
    }
    // 50% a second plus 100 kbit/s a second, each tick's applied ...
    let first = raises.first().copied().unwrap_or_default();
    assert!(
        (first - (1_000_000.0 * 1.125 + 25_000.0)).abs() < 1.0,
        "{raises:?}"
    );
    // ... up to the start and no further: a light picture raises nothing
    // past it.
    assert!(raises.len() < 16, "{raises:?}");
    assert_eq!(feed.expected, 4_000_000.0, "{raises:?}");
    assert!(raises.iter().all(|raise| *raise <= 4_000_000.0));
}

#[test]
fn the_receipts_own_the_queue_for_two_seconds_after_a_cut() {
    let mut feed = Feed::new(4_000_000.0);
    feed.steady(0, 5, 17, 100, 4250);
    let cut = feed.now;
    // The queue clears: the episode ends, but the cut is recent.
    feed.steady(1200, 30, 17, 2, 4250);
    assert!(!feed.view().episode);
    assert!(feed.rate.owns(feed.now));
    assert_eq!(feed.rate.clamp_rate(feed.now), None);
    feed.steady(1200 + 30 * 17, 70, 17, 2, 4250);
    assert!(feed.now > cut + OWNED_AFTER);
    assert!(!feed.rate.owns(feed.now));
}

#[test]
fn an_episode_of_holds_yields_to_the_probes_two_seconds_after_the_cut() {
    // 2 Mbit/s with 100 ms of queue: a cut, then the link delivers as
    // before, so every decision after the hold asks for the rate already
    // asked for and only holds.
    let mut feed = Feed::new(4_000_000.0);
    feed.steady(0, 5, 17, 100, 4250);
    assert_eq!(feed.cuts().len(), 1);
    let cut = feed.now;
    feed.steady(85, 180, 17, 100, 4250);
    assert_eq!(feed.cuts().len(), 1, "{:?}", feed.verdicts);
    assert!(feed.verdicts.contains(&Verdict::Hold));
    // The episode lasts, and its clamp, but the probe controller has the
    // frame rate back once nothing acted for two seconds.
    assert!(feed.view().episode);
    assert!(feed.now > cut + OWNED_AFTER);
    assert!(!feed.rate.owns(feed.now));
    assert_eq!(feed.rate.clamp_rate(feed.now), Some(2_000_000));
}

#[test]
fn no_rebase_while_the_link_delivers_more_than_the_cuts_asked() {
    // A longer route, 122 ms, but an encoder that keeps sending 4 Mbit/s
    // whatever it is asked: the link delivers more than the cut asked
    // for, so the queue is the host's, and nothing rebases.
    let mut feed = Feed::new(4_000_000.0);
    feed.steady(0, 60, 17, 2, 8333);
    feed.steady(60 * 17, 240, 17, 122, 8333);
    assert!(!feed.cuts().is_empty());
    assert!(
        feed.verdicts
            .iter()
            .all(|verdict| !matches!(verdict, Verdict::Rebased(_))),
        "{:?}",
        feed.verdicts
    );
    assert_eq!(feed.rate.rebase, None);
}
