//! When thread C captures: idle and still desktops, pull and push sources, and presents.
use super::*;

#[test]
fn an_idle_capture_drains_old_output_and_keeps_the_keyframe_tick_armed() {
    let mut h = Harness::new(true, None);
    let start = h.now();
    *h.fake.idle_until.lock() = Some(start + Duration::from_millis(250));
    // Model two async results ready before one worker wake. The submit finds
    // no fresh picture but can collect the first result.
    for keyframe in [true, false] {
        h.fake.encoding.lock().push_back((
            start,
            start,
            EncodedFrame {
                format: VideoFormat {
                    codec: VideoCodec::H264,
                    keyframe,
                    ..Default::default()
                },
                bytes: vec![1],
            },
        ));
    }

    assert_eq!(
        h.step(),
        start,
        "schedule the rest of the ready output immediately"
    );
    h.step();
    assert_eq!(h.sent().len(), 2);
    h.run(Duration::from_millis(5), true);

    // A callback 5 ms into the first tick submits immediately and carries the IDR.
    *h.fake.idle_until.lock() = None;
    h.step();
    assert_eq!(h.captures().len(), 2);
    assert!(h.sent()[0].keyframe);
}

#[test]
fn idle_capture_waits_through_cursor_wakes_but_repeats_for_a_deferred_keyframe() {
    let mut h = Harness::new(true, None);
    let start = h.now();
    h.step();
    assert!(h.sent()[0].keyframe);
    *h.fake.idle_until.lock() = Some(start + Duration::from_secs(1));
    h.shared
        .idr
        .lock()
        .request(IdrReason::Viewer(KeyframeReason::Gap));

    let interval = crate::idr::HOST_IDR_MIN_INTERVAL;
    h.run(interval - Duration::from_millis(1), true);
    assert_eq!(h.captures().len(), 1, "cursor wakes leave the capture idle");
    h.run(Duration::from_millis(1), false);
    assert_eq!(h.captures()[1].0, start + interval);
    assert!(h.sent()[0].keyframe);
}

/// The captures that started at `at` or later.
fn captures_since(h: &Harness, at: Instant) -> Vec<(Instant, bool, VideoRate)> {
    h.captures()
        .into_iter()
        .filter(|(started, ..)| *started >= at)
        .collect()
}

#[test]
fn a_pull_source_with_nothing_new_is_polled_while_active_and_once_a_period_while_still() {
    let mut h = Harness::new(true, None);
    let period = Duration::from_secs(1) / 60;
    h.step();
    assert!(h.sent()[0].keyframe);
    // A still desktop on a source that cannot wake thread C and names no time
    // to try again, as DXGI. Right after a new picture the desktop is active:
    // the armed tick is asked again every drain interval, never at once,
    // which would spin thread C.
    h.fake.still.store(true, Ordering::SeqCst);
    h.run(HOT_WINDOW, true);
    let active = h.captures();
    assert!(active.len() > 100, "{} captures", active.len());
    let gaps = spacing(&active[1..]);
    assert!(gaps.iter().all(|gap| *gap == DRAIN_POLL), "{gaps:?}");

    // Still since: asked once a period, as often as the grid would ask.
    h.run(Duration::from_secs(1), true);
    let still = h.captures().split_off(active.len());
    assert!((60..=61).contains(&still.len()), "{} captures", still.len());
    let gaps = spacing(&still);
    assert!(gaps.iter().all(|gap| *gap == period), "{gaps:?}");

    // A repeat of the unchanged picture, as the encoder's liveness frame, is
    // no sign of activity: after the pacer's floor, a period apart again.
    h.fake.duplicate.store(true, Ordering::SeqCst);
    h.fake.still.store(false, Ordering::SeqCst);
    let repeated = h.next_capture();
    h.fake.still.store(true, Ordering::SeqCst);
    h.fake.duplicate.store(false, Ordering::SeqCst);
    h.run(Duration::from_millis(100), true);
    let after = captures_since(&h, repeated);
    assert_eq!(after[1].0 - repeated, period * 3 / 4);
    let gaps = spacing(&after[1..]);
    assert!(gaps.iter().all(|gap| *gap == period), "{gaps:?}");

    // A new picture is: every drain interval again after the floor.
    h.fake.still.store(false, Ordering::SeqCst);
    let changed = h.next_capture();
    h.fake.still.store(true, Ordering::SeqCst);
    h.run(Duration::from_millis(50), true);
    let after = captures_since(&h, changed);
    assert_eq!(after[1].0 - changed, period * 3 / 4);
    let gaps = spacing(&after[1..]);
    assert!(gaps.iter().all(|gap| *gap == DRAIN_POLL), "{gaps:?}");

    // While active the tick stays armed: the next picture goes out at the
    // next poll, rather than at the next tick.
    let moved = h.now();
    h.fake.still.store(false, Ordering::SeqCst);
    let taken = h.next_capture();
    assert!(taken - moved <= DRAIN_POLL, "{:?}", taken - moved);
    assert_eq!(h.sent().len(), 1);
}

#[test]
fn a_faster_pace_brings_a_still_desktops_poll_in() {
    let mut h = Harness::new(true, None);
    h.shared.targets.pace_fps.store(15, Ordering::Release);
    h.step();
    h.fake.still.store(true, Ordering::SeqCst);
    h.run(HOT_WINDOW * 2, true);
    // Still at 15 fps, the next poll is a 15 fps period away. At 60 fps the
    // armed tick is asked at once, then a 60 fps period apart.
    let polled = h.next_capture();
    *h.now.lock() += Duration::from_millis(1);
    let raised = h.now();
    h.shared.targets.pace_fps.store(60, Ordering::Release);
    assert_eq!(h.next_capture(), raised);
    assert!(raised - polled < Duration::from_secs(1) / 15);
    let next = h.next_capture();
    assert_eq!(next - raised, Duration::from_secs(1) / 60);
}

#[test]
fn a_new_picture_collected_by_a_capture_with_nothing_new_makes_it_active() {
    let mut h = Harness::new(true, None);
    let period = Duration::from_secs(1) / 60;
    h.step();
    h.fake.still.store(true, Ordering::SeqCst);
    h.run(HOT_WINDOW * 2, true);
    // A change, whose unit leaves the encoder just as the next tick comes:
    // that tick's capture finds nothing new, but collects it.
    *h.fake.latency.lock() = period * 3 / 4;
    h.fake.still.store(false, Ordering::SeqCst);
    let changed = h.next_capture();
    h.fake.still.store(true, Ordering::SeqCst);
    h.run(Duration::from_millis(30), true);
    let after = captures_since(&h, changed);
    assert_eq!(after[1].0 - changed, period * 3 / 4);
    assert_eq!(after[2].0 - after[1].0, DRAIN_POLL);
}

#[test]
fn an_injected_input_brings_a_still_desktops_poll_in_and_keeps_it_active() {
    let mut h = Harness::new(true, None);
    let period = Duration::from_secs(1) / 60;
    h.send(LaneCommand::Control { enabled: true });
    h.step();
    h.present();
    h.fake.still.store(true, Ordering::SeqCst);
    h.run(HOT_WINDOW * 2, true);
    let polled = h.next_capture();
    // An input a millisecond after a still desktop's poll: the next poll
    // comes a drain interval after the input, not a period after the last,
    // and they go on at that interval while the input's answer may appear.
    *h.now.lock() += Duration::from_millis(1);
    let injected = h.now();
    h.input(MOVE);
    h.run(HOT_WINDOW, true);
    assert_eq!(h.inputs(), 1);
    let active = captures_since(&h, injected);
    assert_eq!(active[0].0, injected + DRAIN_POLL);
    assert!(active[0].0 < polled + period);
    assert!(active.len() > 100, "{} captures", active.len());
    let gaps = spacing(&active);
    assert!(gaps.iter().all(|gap| *gap == DRAIN_POLL), "{gaps:?}");

    // Nothing came of it: once a period again.
    h.run(Duration::from_millis(200), true);
    let still = captures_since(&h, injected + HOT_WINDOW);
    assert!(still.len() >= 12, "{} captures", still.len());
    let gaps = spacing(&still);
    assert!(gaps.iter().all(|gap| *gap == period), "{gaps:?}");
}

/// The capture that submitted the unit after `first`'s, on a serial encoder
/// whose unit from `first` is ready at `ready`: the first capture that
/// started then or later.
fn next_submit_after(h: &Harness, ready: Instant) -> Instant {
    captures_since(h, ready)
        .first()
        .map(|(started, ..)| *started)
        .unwrap()
}

/// An encoder that asks for input only once it has output its last unit, as
/// some Windows MFTs do, taking a period and a half per unit. A tick that
/// finds it still holding one stays armed, and thread C asks again every
/// poll interval, also on a desktop that was still, so the next picture goes
/// in within a poll of the encoder freeing up rather than at the tick after.
#[test]
fn an_encoder_that_has_not_asked_for_input_is_asked_again_at_the_next_poll() {
    let mut h = Harness::new(true, None);
    let period = Duration::from_secs(1) / 60;
    h.step();
    h.fake.still.store(true, Ordering::SeqCst);
    h.run(HOT_WINDOW * 2, true);
    let latency = period * 3 / 2;
    *h.fake.latency.lock() = latency;
    h.fake.serial.store(true, Ordering::SeqCst);
    h.fake.still.store(false, Ordering::SeqCst);
    let first = h.next_capture();
    h.run(period * 3, true);
    let armed = captures_since(&h, first + Duration::from_micros(1));
    assert!(
        armed[0].0 >= first + period * 3 / 4,
        "{:?}",
        armed[0].0 - first
    );
    let ready = first + latency;
    let taken = next_submit_after(&h, ready);
    assert!(taken - ready <= DRAIN_POLL, "{:?}", taken - ready);
    assert!(taken < first + period * 2, "{:?}", taken - first);
    // Each armed ask came a poll after the last.
    let waiting: Vec<_> = armed
        .iter()
        .take_while(|(started, ..)| *started < ready)
        .cloned()
        .collect();
    assert!(waiting.len() >= 3, "{} asks", waiting.len());
    let gaps = spacing(&waiting);
    assert!(gaps.iter().all(|gap| *gap == DRAIN_POLL), "{gaps:?}");
    // Waiting for input is no backpressure: no tick was skipped for it.
    assert_eq!(h.state().skipped_ticks, 0);
}

/// The same encoder, pushing its output (its event watcher wakes thread C)
/// while its capture is pulled: while it waits for input it names a retry a
/// poll later, and its request, which wakes thread C, is answered at once,
/// between polls, rather than at the next poll or tick.
#[test]
fn a_pushing_encoder_waiting_for_input_is_asked_as_its_request_wakes_thread_c() {
    let mut h = Harness::new(true, None);
    let period = Duration::from_secs(1) / 60;
    h.fake.push_drain.store(true, Ordering::SeqCst);
    h.step();
    h.fake.still.store(true, Ordering::SeqCst);
    h.run(HOT_WINDOW * 2, true);
    // Ready off the poll grid, so the wake and a poll cannot coincide.
    let latency = period * 3 / 2 + Duration::from_micros(700);
    *h.fake.latency.lock() = latency;
    h.fake.serial.store(true, Ordering::SeqCst);
    h.fake.still.store(false, Ordering::SeqCst);
    let first = h.next_capture();
    let ready = first + latency;
    h.run(ready - h.now() - Duration::from_micros(1), true);
    let waiting = captures_since(&h, first + Duration::from_micros(1));
    assert!(waiting.len() >= 3, "{} asks", waiting.len());
    let gaps = spacing(&waiting);
    assert!(gaps.iter().all(|gap| *gap == DRAIN_POLL), "{gaps:?}");
    // The unit is out and the encoder asks for input: thread C is woken.
    *h.now.lock() = ready;
    h.step();
    assert_eq!(next_submit_after(&h, ready), ready);
    assert_eq!(h.fake.encoding.lock().len(), 1, "the next unit went in");
    assert_eq!(h.sent().len(), 1);
}

/// The same, with the request landing after the capture that found the
/// encoder waiting drained it, and before thread C chose when to ask again:
/// it is answered at once all the same, rather than at the next poll.
#[test]
fn an_input_request_that_lands_as_a_waiting_capture_returns_is_answered_at_once() {
    let mut h = Harness::new(true, None);
    let period = Duration::from_secs(1) / 60;
    h.fake.push_drain.store(true, Ordering::SeqCst);
    h.step();
    h.fake.still.store(true, Ordering::SeqCst);
    h.run(HOT_WINDOW * 2, true);
    *h.fake.latency.lock() = period * 3;
    h.fake.serial.store(true, Ordering::SeqCst);
    h.fake.still.store(false, Ordering::SeqCst);
    let first = h.next_capture();
    h.run(period + DRAIN_POLL * 2, true);
    assert!(
        h.fake.waiting.lock().is_some(),
        "a capture found the encoder waiting for input"
    );
    h.fake.asks_late.store(true, Ordering::SeqCst);
    let waiting = h.next_capture();
    assert!(waiting > first + period);
    assert_eq!(h.fake.encoding.lock().len(), 1);
    assert_eq!(h.next_capture(), waiting, "answered at once");
    assert_eq!(h.fake.encoding.lock().len(), 1, "the next unit went in");
    assert_eq!(h.sent().len(), 1);
}

/// A source whose encoder pushes (`drain_poll` is `None`) while its capture
/// is pulled (`capture_poll` is `Some`), as the Windows encoder with its
/// event watcher: its armed ticks are still asked again every poll interval
/// while the desktop is active, and once a period while it is still.
#[test]
fn a_pushing_encoder_with_a_pulled_capture_still_polls_armed_ticks_while_active() {
    let mut h = Harness::new(true, None);
    let period = Duration::from_secs(1) / 60;
    h.fake.push_drain.store(true, Ordering::SeqCst);
    h.step();
    assert!(h.sent()[0].keyframe);
    h.fake.still.store(true, Ordering::SeqCst);
    h.run(HOT_WINDOW, true);
    let active = h.captures();
    assert!(active.len() > 100, "{} captures", active.len());
    let gaps = spacing(&active[1..]);
    assert!(gaps.iter().all(|gap| *gap == DRAIN_POLL), "{gaps:?}");
    h.run(Duration::from_secs(1), true);
    let still = h.captures().split_off(active.len());
    assert!((60..=61).contains(&still.len()), "{} captures", still.len());
    let gaps = spacing(&still);
    assert!(gaps.iter().all(|gap| *gap == period), "{gaps:?}");
}

/// A capture thread that thread C arms, as the Windows encoder's, never
/// polled: thread C's first tick arms it and takes the first picture as
/// the thread publishes it. On a still desktop thread C then calls only to
/// arm it again after each 250 ms repeat, never spinning; a present the
/// armed thread publishes is taken the moment it lands; and one published
/// right after a repeat waits for the next tick, which, as it waited, arms
/// the thread to look past it first and sends it once the look answered.
#[test]
fn an_armed_capture_thread_is_taken_as_it_publishes_and_never_polled() {
    use crate::codec::pipeline::LIVENESS_INTERVAL;
    let mut h = Harness::new(true, None);
    let period = Duration::from_secs(1) / 60;
    let start = h.now();
    *h.fake.armed.lock() = Some(Armed::new(start));
    let calls = |h: &Harness| {
        h.fake
            .armed
            .lock()
            .as_ref()
            .map(|armed| armed.calls.clone())
            .unwrap()
    };
    let last = |h: &Harness| calls(h).last().copied();
    let publish = |h: &Harness| h.fake.armed.lock().as_mut().unwrap().publish(h.now());

    // Armed by the first tick, until the first picture's deadline.
    assert!(h.step() > start);
    assert_eq!(calls(&h), [(start, Call::Arm)]);
    let first = start + Duration::from_millis(40);
    *h.now.lock() = first;
    publish(&h);
    h.step();
    assert_eq!(last(&h), Some((first, Call::Fresh)));
    assert!(h.sent()[0].keyframe);

    // Still: an arming after each repeat, the repeats 250 ms apart.
    h.run(Duration::from_secs(1), true);
    let spell: Vec<(Instant, Call)> = calls(&h)
        .into_iter()
        .filter(|(at, _)| *at > first)
        .collect();
    let kinds: Vec<Call> = spell.iter().map(|(_, call)| *call).collect();
    assert_eq!(kinds, [Call::Arm, Call::Repeat].repeat(4), "{spell:?}");
    let repeats: Vec<Instant> = spell
        .iter()
        .filter(|(_, call)| *call == Call::Repeat)
        .map(|(at, _)| *at)
        .collect();
    assert_eq!(repeats[0], first + LIVENESS_INTERVAL);
    assert!(
        repeats
            .windows(2)
            .all(|pair| pair[1] - pair[0] == LIVENESS_INTERVAL)
    );

    // Armed again after the last repeat: a present that lands between
    // thread C's wakes is taken at once.
    let armed = h.next_capture();
    assert_eq!(last(&h), Some((armed, Call::Arm)));
    let landed = armed + Duration::from_micros(30_003);
    *h.now.lock() = landed;
    publish(&h);
    h.step();
    assert_eq!(last(&h), Some((landed, Call::Fresh)));
    assert!(!h.sent()[0].duplicate);

    // A repeat spends the tick: a present published right after it waits
    // for the next, which looks past it before it sends it, at that tick.
    let armed = h.next_capture();
    assert_eq!(last(&h), Some((armed, Call::Arm)));
    let repeated = h.next_capture();
    assert_eq!(last(&h), Some((repeated, Call::Repeat)));
    assert_eq!(repeated, landed + LIVENESS_INTERVAL);
    let late = repeated + Duration::from_millis(1);
    *h.now.lock() = late;
    publish(&h);
    let taken = h.next_capture();
    assert!(
        taken > late && taken <= repeated + period,
        "{:?}",
        taken - repeated
    );
    assert_eq!(last(&h), Some((taken, Call::Arm)));
    assert_eq!(h.next_capture(), taken);
    assert_eq!(last(&h), Some((taken, Call::Fresh)));
    assert!(!h.sent().last().unwrap().duplicate);
}

/// An armed capture thread whose encoder refines a still picture, as the
/// Windows encoder does where its GPU earned it: once a picture whose unit
/// filled its budget has stood still `REFINE_AFTER`, thread C sends its
/// refinement repeats a period apart, each leaving the tick and the thread
/// armed, until two small outputs after `REFINE_MIN` end the burst, and the
/// liveness repeat follows 250 ms later. A present that lands right after a
/// refinement repeat goes at once, where one after a liveness repeat waits
/// for the next tick.
#[test]
fn a_refinement_burst_keeps_the_tick_armed_for_the_next_present() {
    use crate::codec::{
        pipeline::LIVENESS_INTERVAL,
        refine::{REFINE_AFTER, REFINE_MIN},
    };
    let mut h = Harness::new(true, None);
    let period = Duration::from_secs(1) / 60;
    let start = h.now();
    let mut armed = Armed::new(start);
    // Its 8-byte units fill an 8-byte budget (3 840 bit/s at a nominal
    // 60), and as repeats are under `REFINE_DONE_BYTES`.
    armed.repeats = Repeats::new(true, 3_840, 60, 60);
    *h.fake.armed.lock() = Some(armed);
    let calls = |h: &Harness| {
        h.fake
            .armed
            .lock()
            .as_ref()
            .map(|armed| armed.calls.clone())
            .unwrap()
    };
    let last = |h: &Harness| calls(h).last().copied();
    let publish = |h: &Harness| h.fake.armed.lock().as_mut().unwrap().publish(h.now());
    let after = |h: &Harness, from: Instant| -> Vec<(Instant, Call)> {
        calls(h).into_iter().filter(|(at, _)| *at > from).collect()
    };

    h.step();
    let first = start + Duration::from_millis(40);
    *h.now.lock() = first;
    publish(&h);
    h.step();
    assert_eq!(last(&h), Some((first, Call::Fresh)));
    h.run(Duration::from_secs(1), true);
    let spell = after(&h, first);
    let refined: Vec<Instant> = spell
        .iter()
        .filter(|(_, call)| *call == Call::Refine)
        .map(|(at, _)| *at)
        .collect();
    let expected: Vec<Instant> = (0..u32::from(REFINE_MIN))
        .map(|n| first + REFINE_AFTER + period * n)
        .collect();
    assert_eq!(refined, expected, "{spell:?}");
    // Armed once after the picture, then the burst, then liveness only.
    let kinds: Vec<Call> = spell.iter().map(|(_, call)| *call).take(6).collect();
    assert_eq!(
        kinds,
        [
            Call::Arm,
            Call::Refine,
            Call::Refine,
            Call::Refine,
            Call::Repeat,
            Call::Arm
        ],
        "{spell:?}"
    );
    let ended = *refined.last().unwrap();
    assert_eq!(spell[4].0, ended + LIVENESS_INTERVAL);

    // A new picture that fills its budget refines in turn; a present that
    // lands just after its first refinement repeat is taken at once.
    publish(&h);
    h.run(period * 3, true);
    let (second, _) = after(&h, ended)
        .into_iter()
        .find(|(_, call)| *call == Call::Fresh)
        .unwrap();
    let refine = second + REFINE_AFTER;
    let to = refine + Duration::from_millis(1);
    h.run(to - h.now(), true);
    assert_eq!(last(&h), Some((refine, Call::Refine)));
    publish(&h);
    h.step();
    assert_eq!(last(&h), Some((to, Call::Fresh)));
    assert!(!h.sent().last().unwrap().duplicate);
}

#[test]
fn the_backend_hears_of_a_pause_once_each_way_and_not_while_a_viewer_watches() {
    let mut h = Harness::new(true, None);
    let paused = |h: &Harness| h.fake.log.lock().paused.clone();
    h.run(Duration::from_millis(50), true);
    assert!(paused(&h).is_empty());
    // The only viewer pauses: once, however long; resuming says so before
    // the capture that resumes.
    h.shared.targets.paused.store(true, Ordering::Release);
    h.run(Duration::from_millis(200), true);
    let captured = h.captures().len();
    assert_eq!(paused(&h), [(true, captured)]);
    h.shared.targets.paused.store(false, Ordering::Release);
    h.run(Duration::from_millis(50), true);
    assert_eq!(paused(&h), [(true, captured), (false, captured)]);
    assert!(h.captures().len() > captured);

    // One of two viewers pausing pauses nothing; the second does.
    let watcher = h.join_watcher(60);
    h.run(Duration::from_millis(50), true);
    watcher.targets.paused.store(true, Ordering::Release);
    h.run(Duration::from_millis(100), true);
    assert_eq!(paused(&h).len(), 2);
    h.shared.targets.paused.store(true, Ordering::Release);
    h.run(Duration::from_millis(100), true);
    watcher.targets.paused.store(false, Ordering::Release);
    h.run(Duration::from_millis(100), true);
    let heard: Vec<bool> = paused(&h).iter().map(|(paused, _)| *paused).collect();
    assert_eq!(heard, [true, false, true, false]);
}

/// A display presenting a little faster than the pace, or at the pace with
/// a clock 100 ppm fast, is captured as each present lands, whatever its
/// phase against the first tick once the timeline has crept onto it, and no
/// present is replaced before a capture takes it. On an even grid both
/// would wait for the tick, ever longer, until one was replaced.
#[test]
fn a_dated_display_at_the_pace_is_captured_as_it_presents() {
    let period = Duration::from_secs(1) / 60;
    for hz in [60.05, 60.0 * (1.0 + 100e-6)] {
        for phase in [period / 10, period / 2, period * 9 / 10] {
            let mut h = Synth::<true>::new(Some((hz, phase)));
            let sent = h.run(Duration::from_secs(10));
            assert!(sent.len() >= 599, "{hz} Hz: {} units", sent.len());
            let waits = h.waits(64);
            assert!(waits.len() >= 530, "{hz} Hz: {} takes", waits.len());
            assert!(
                waits.iter().all(|wait| wait.is_zero()),
                "{hz} Hz, phase {phase:?}: {:?}",
                waits.iter().max()
            );
            assert_eq!(h.probe.replaced(), 0, "{hz} Hz, phase {phase:?}");
        }
    }
}

/// A display at the pace whose presents land a millisecond before the grid's
/// ticks: from the second picture on, each is captured as it lands, where
/// the grid made each wait the millisecond.
#[test]
fn a_present_a_millisecond_before_the_tick_is_captured_as_it_lands() {
    let period = Duration::from_secs(1) / 60;
    let mut h = Synth::<true>::new(Some((60.0, period - Duration::from_millis(1))));
    h.run(Duration::from_secs(2));
    let takes = h.probe.takes();
    let (presented, taken) = takes[0];
    let first = taken - presented;
    assert!(first.abs_diff(Duration::from_millis(1)) < Duration::from_micros(1));
    let waits = h.waits(1);
    assert!(waits.len() >= 115, "{} takes", waits.len());
    assert!(waits.iter().all(|wait| wait.is_zero()), "{waits:?}");
}

/// Thread C over the privileged helper's pipe to the worker's loop
/// (protocol 12), on a display whose source dates its pictures, in real
/// time: each present reaches the viewer as the worker tells thread C of
/// it, with no drain request and no poll, and its capture is dated by the
/// present; once the display stands still, thread C asks the worker for
/// little more than the liveness repeats. It runs beside the rest of the
/// suite, so it bounds counts and structure, and a scheduler's stall may
/// only slow it down: the wakes themselves are `oop::client`'s tests'.
#[test]
fn thread_c_over_the_helper_takes_each_present_without_polling() {
    use crate::oop::{client::tests::synthetic, proto::Request};
    /// Iterate thread C at its deadlines, its wakes and, while `presenting`,
    /// at each present, until `end` or `done`: the units B-send took, and
    /// the presents the captures were dated by, as the helper's answers
    /// dated them.
    fn drive(
        engine: &mut Engine<crate::oop::client::RemoteBackend, Monotonic>,
        waiter: &Waiter,
        probe: &Probe,
        shared: &SessionShared,
        (end, done): (Instant, &dyn Fn() -> bool),
        presenting: bool,
    ) -> (usize, Vec<Instant>) {
        let (mut units, mut dated) = (0, Vec::new());
        while Instant::now() < end && !done() {
            if presenting {
                probe.land(Instant::now());
            }
            let deadline = match engine.iterate() {
                Step::Wait(deadline) => deadline,
                Step::Exit(exit) => panic!("thread C exited: {exit:?}"),
            };
            units += std::iter::from_fn(|| shared.outgoing.pop()).count();
            if let Some(picture) = engine.backend.submitted_picture()
                && dated.last() != Some(&picture.at)
            {
                dated.push(picture.at);
            }
            let present = presenting
                .then(|| probe.next_present(Instant::now()))
                .flatten();
            let next = present.map_or(deadline, |present| present.min(deadline));
            waiter.wait(next.min(end)).unwrap();
        }
        (units, dated)
    }
    const TAKES: usize = 20;
    let probe = Probe::default();
    probe.date(60.0, Instant::now(), Arc::new(Instant::now));
    let journal = pb_mapper_core::test_support::TempPath::new("desktop-helper-thread-c");
    let captures = Arc::new(Mutex::new(Vec::new()));
    let asked = captures.clone();
    let (backend, helper) = synthetic::<true>(
        &probe,
        journal.to_path_buf(),
        |_| None,
        move |request| {
            if matches!(request, Request::Video { .. }) {
                asked.lock().push(Instant::now());
            }
        },
    );
    let shared = session(true);
    let mut engine = Engine::start(&shared, backend, config(None), Monotonic).unwrap();
    let waiter = Waiter::new(&engine.room.wake).unwrap();
    // A third of a second of presents, however long a loaded machine takes.
    let taken = || probe.takes().len() >= TAKES;
    let cap = Instant::now() + Duration::from_secs(10);
    let (presented, dated) = drive(&mut engine, &waiter, &probe, &shared, (cap, &taken), true);
    let takes = probe.takes();
    assert!(takes.len() >= TAKES, "{} pictures in 10 s", takes.len());
    // Each picture dated by its present, a little after it as the answer's
    // way through the pipe puts it, which anchors thread C's pacing there.
    assert!(dated.len() + 1 >= takes.len(), "{} dated", dated.len());
    let late: Vec<Duration> = dated
        .iter()
        .map(|at| {
            let present = takes
                .iter()
                .map(|(present, _)| *present)
                .filter(|present| present <= at)
                .max()
                .expect("a date at or after a present");
            *at - present
        })
        .collect();
    let close = late
        .iter()
        .filter(|late| **late < Duration::from_millis(50))
        .count();
    assert!(
        close * 4 >= late.len() * 3,
        "dated after the present: {late:?}"
    );
    let still = Instant::now();
    let end = still + Duration::from_millis(600);
    let (repeated, _) = drive(
        &mut engine,
        &waiter,
        &probe,
        &shared,
        (end, &|| false),
        false,
    );
    // Every picture taken reached B-send, with no drain request.
    assert!(
        presented + repeated >= takes.len(),
        "{presented} + {repeated} units"
    );
    let asked_still = captures
        .lock()
        .iter()
        .filter(|at| **at >= still + Duration::from_millis(50))
        .count();
    // Two captures per liveness repeat (the repeat, then the tick that
    // finds nothing new), every 250 ms: a poll would ask hundreds of times.
    assert!(
        asked_still <= 12,
        "{asked_still} captures of a still display"
    );
    drop(engine);
    helper.join().unwrap();
}
