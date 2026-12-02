//! The pointer and its shapes: what is read, when, and what is reported.
use super::*;

#[test]
fn watcher_replaces_the_host_pointer_while_a_controller_moves_it() {
    let mut h = Harness::new(true, None);
    let watcher = h.join_watcher(60);
    let cursor = || watcher.cursor.borrow().as_ref().unwrap().cursor;
    h.send(LaneCommand::Control { enabled: true });
    h.present();
    assert!(cursor().visible);

    h.input(Input::Move { x: 6, y: 5 });
    h.run(Duration::from_millis(20), true);
    let peer = watcher.peer_cursors.borrow().entries[0];
    assert!(peer.visible);
    assert_eq!((peer.x, peer.y), (6, 5));
    assert!(!cursor().visible);

    *h.fake.pointer.lock() = (2, 1);
    h.run(Duration::from_millis(20), true);
    assert!(cursor().visible);
    assert_eq!((cursor().x, cursor().y), (2, 1));

    // The host moved away. If re-aiming fails, a click cannot land there.
    h.fake.fail_move.store(true, Ordering::Release);
    let before = h.inputs();
    h.input(Input::Button {
        button: crate::Button::Left,
        down: true,
        drag_start: false,
    });
    h.step();
    assert_eq!(h.inputs(), before);
    assert_eq!(h.state().record.reason, Some(StateReason::InputFailed));
}

/// A scroll, as a click or a wheel's notch, lands where its controller
/// last put the pointer: when the host's pointer moved away meanwhile,
/// thread C moves it back first, and a scroll it cannot move back for is
/// not injected.
#[test]
fn a_scroll_returns_the_pointer_to_its_controller_first() {
    let mut h = Harness::new(true, None);
    let _watcher = h.join_watcher(60);
    h.send(LaneCommand::Control { enabled: true });
    h.present();
    h.input(Input::Move { x: 6, y: 5 });
    h.run(Duration::from_millis(20), true);
    let scroll = Input::Scroll {
        horizontal: 0,
        vertical: 30,
        continuous: true,
    };
    let injected_since = |h: &Harness, from: usize| {
        let log = h.fake.log.lock();
        log.inputs[from..]
            .iter()
            .map(|(_, input)| input.clone())
            .collect::<Vec<_>>()
    };

    *h.fake.pointer.lock() = (2, 1);
    h.run(Duration::from_millis(20), true);
    let before = h.inputs();
    h.input(scroll.clone());
    h.step();
    let injected = injected_since(&h, before);
    assert!(
        matches!(
            injected.as_slice(),
            [
                Input::Move { x: 6, y: 5 },
                Input::Scroll {
                    horizontal: 0,
                    vertical: 30,
                    continuous: true
                }
            ]
        ),
        "{injected:?}"
    );
    // A sample that finds the pointer where the move back put it.
    h.run(Duration::from_millis(20), true);

    *h.fake.pointer.lock() = (2, 1);
    h.run(Duration::from_millis(20), true);
    h.fake.fail_move.store(true, Ordering::Release);
    let before = h.inputs();
    h.input(scroll);
    h.step();
    assert_eq!(h.inputs(), before);
    assert_eq!(h.state().record.reason, Some(StateReason::InputFailed));
}

#[test]
fn the_cursor_reports_every_change_but_the_controllers_own_move() {
    let mut h = Harness::new(true, None);
    let reported = |h: &Harness| {
        h.shared.cursor.borrow().as_ref().map(|report| {
            let cursor = report.cursor;
            (report.serial, cursor.generation, cursor.x, cursor.y)
        })
    };
    // The last sequence C had taken when it sampled the last report.
    let taken = |h: &Harness| h.shared.cursor.borrow().as_ref().unwrap().input_sequence;
    h.send(LaneCommand::Control { enabled: true });
    h.step();
    h.present();
    // The first sample of a generation is reported.
    let (first, generation, ..) = reported(&h).unwrap();
    assert_eq!(reported(&h), Some((first, generation, 3, 3)));
    // The controller's own moves come back at each sample: none is reported.
    for x in 4..8 {
        h.input(Input::Move { x, y: 3 });
        h.run(Duration::from_millis(20), true);
    }
    assert_eq!(h.inputs(), 4);
    assert_eq!(reported(&h), Some((first, generation, 3, 3)));
    // A move C takes but does not apply, for a frame newer than the one
    // presented, counts as taken all the same.
    h.presented.1 += 1;
    h.input(MOVE);
    h.presented.1 -= 1;
    h.run(Duration::from_millis(20), true);
    assert_eq!(h.inputs(), 4);
    // Someone else moves it: reported at the next sample, without a hold;
    // and back to where the controller left it, which is their move too.
    for (x, serial) in [(1, first + 1), (7, first + 2)] {
        *h.fake.pointer.lock() = (x, 3);
        h.run(Duration::from_millis(20), true);
        assert_eq!(reported(&h), Some((serial, generation, x, 3)));
        assert_eq!(taken(&h), h.sequence);
    }
    // A move the OS stops short is reported where the pointer stopped, though
    // the pointer did not move since the last sample; and after each later
    // move it stops there too, at that move's sequence, since the viewer sets
    // aside a report older than its last move.
    *h.fake.clip.lock() = Some(8);
    for x in [8, 9] {
        h.input(Input::Move { x, y: 3 });
        h.run(Duration::from_millis(20), true);
    }
    assert_eq!(reported(&h), Some((first + 3, generation, 8, 3)));
    h.input(Input::Move { x: 9, y: 3 });
    h.run(Duration::from_millis(20), true);
    assert_eq!(reported(&h), Some((first + 4, generation, 8, 3)));
    assert_eq!(taken(&h), h.sequence);
    // Hiding is reported, and the controller's next move, which shows the
    // pointer again, is still its own.
    h.fake.hidden.store(true, Ordering::SeqCst);
    h.run(Duration::from_millis(20), true);
    assert_eq!(reported(&h), Some((first + 5, generation, 0, 0)));
    h.fake.hidden.store(false, Ordering::SeqCst);
    h.input(Input::Move { x: 6, y: 3 });
    h.run(Duration::from_millis(20), true);
    assert_eq!(reported(&h), Some((first + 5, generation, 0, 0)));
    // A new generation reports where the pointer is, though it did not move.
    h.input(Input::Move { x: 5, y: 5 });
    h.run(Duration::from_millis(20), true);
    assert_eq!(reported(&h), Some((first + 5, generation, 0, 0)));
    h.fake.width.store(11, Ordering::SeqCst);
    h.run(Duration::from_millis(300), true);
    let (serial, moved, x, y) = reported(&h).unwrap();
    assert!(serial > first + 5 && moved > generation);
    assert_eq!((x, y), (5, 5));
}

/// The shape is no position: a new one is reported where the controller's
/// own move left the pointer, which the echo rule would otherwise hold back,
/// and an equal one read under a new handle is no change. A session whose
/// viewer reads no shapes never asks the backend for one.
#[test]
fn a_new_shape_is_reported_even_at_the_controllers_own_move() {
    let ibeam =
        crate::CursorShape::new(crate::CursorKind::Ibeam, 1, 2, (0, 1), vec![1; 8]).unwrap();
    for shapes in [false, true] {
        let mut h = Harness::with(
            true,
            WorkerConfig {
                cursor_shapes: shapes,
                ..config(None)
            },
        );
        let report = |h: &Harness| h.shared.cursor.borrow().clone().unwrap();
        h.send(LaneCommand::Control { enabled: true });
        h.step();
        h.present();
        h.input(Input::Move { x: 4, y: 3 });
        h.run(Duration::from_millis(20), true);
        let before = report(&h);
        *h.fake.shape.lock() = Some(ibeam.clone());
        h.run(Duration::from_millis(20), true);
        let after = report(&h);
        if !shapes {
            assert_eq!(after.serial, before.serial);
            assert_eq!(h.fake.shape_reads.load(Ordering::SeqCst), 0);
            continue;
        }
        assert_eq!(after.serial, before.serial + 1);
        assert_eq!((after.cursor.x, after.cursor.y), (4, 3));
        assert_eq!(after.shape.as_ref(), Some(&ibeam));
        // The same image under another handle.
        *h.fake.shape.lock() = Some(ibeam.clone());
        h.run(Duration::from_millis(20), true);
        assert_eq!(report(&h).serial, after.serial);
    }
}

/// While the pointer is hidden, or on a display the viewer does not see
/// (both read as `confine` gives them: hidden at 0, 0), its shape is not
/// read: nothing of it reaches the viewer, which keeps the last shape. Back
/// on the shared display, the shape it took meanwhile is reported.
#[test]
fn no_shape_is_read_while_the_pointer_is_away() {
    let ibeam =
        crate::CursorShape::new(crate::CursorKind::Ibeam, 1, 2, (0, 1), vec![1; 8]).unwrap();
    let mut h = Harness::with(
        true,
        WorkerConfig {
            cursor_shapes: true,
            ..config(None)
        },
    );
    let report = |h: &Harness| h.shared.cursor.borrow().clone().unwrap();
    h.step();
    h.present();
    let reads = h.fake.shape_reads.load(Ordering::SeqCst);
    assert!(reads > 0);
    h.fake.hidden.store(true, Ordering::SeqCst);
    *h.fake.shape.lock() = Some(ibeam.clone());
    h.run(Duration::from_millis(100), true);
    let away = report(&h);
    assert!(!away.cursor.visible && away.shape.is_none());
    assert_eq!(h.fake.shape_reads.load(Ordering::SeqCst), reads);
    h.fake.hidden.store(false, Ordering::SeqCst);
    h.run(Duration::from_millis(20), true);
    let back = report(&h);
    assert!(back.cursor.visible);
    assert_eq!(back.shape.as_ref(), Some(&ibeam));
}

/// A controlling viewer, reading shapes as `shapes` says, beside a watcher
/// that reads them when `watcher` is set; its picture presented, and the
/// pointer sampled at the instant returned, so that the next sample is a
/// whole interval away.
fn shape_session(shapes: bool, watcher: bool) -> (Harness, Instant) {
    let mut h = Harness::with(
        true,
        WorkerConfig {
            cursor_shapes: shapes,
            ..config(None)
        },
    );
    if watcher {
        h.join_viewer(60, true);
    }
    h.send(LaneCommand::Control { enabled: true });
    h.step();
    h.present();
    let sampled = h.sampled();
    (h, sampled)
}

/// The shapes the tests give the pointer.
fn hand_and_ibeam() -> (crate::CursorShape, crate::CursorShape) {
    let shape = |kind, fill| crate::CursorShape::new(kind, 1, 2, (0, 1), vec![fill; 8]).unwrap();
    (
        shape(crate::CursorKind::Hand, 2),
        shape(crate::CursorKind::Ibeam, 1),
    )
}

/// The shape an app gives the pointer for the controller's move (a hand
/// over a link) reaches the viewer 2 ms after the move, not at the next
/// sample, up to 16 ms later. An app slower than that is looked at once
/// more, 8 ms after the move; each look reports a new shape, at the
/// pointer's position, and starts the clock again.
#[test]
fn a_shape_the_controllers_move_brings_is_reported_2_ms_after_it() {
    let ms = Duration::from_millis;
    let (hand, ibeam) = hand_and_ibeam();
    for (app, shape, seen) in [(ms(1), &hand, ms(2)), (ms(5), &ibeam, ms(8))] {
        let (mut h, moved) = shape_session(true, false);
        let report = |h: &Harness| h.shared.cursor.borrow().clone().unwrap();
        h.input(Input::Move { x: 4, y: 3 });
        h.step();
        let before = report(&h).serial;
        h.run(app, true);
        assert_eq!(h.now(), moved + app);
        *h.fake.shape.lock() = Some(shape.clone());
        let reported = h.reported();
        assert_eq!(reported, moved + seen);
        let after = report(&h);
        assert_eq!(after.serial, before + 1);
        assert_eq!(after.shape.as_ref(), Some(shape));
        assert_eq!((after.cursor.x, after.cursor.y), (4, 3));
        // The late look still runs, and finds nothing new; the next sample
        // is an interval after the look that reported, not after the one
        // before it.
        h.run(ms(17), true);
        let late = Some(moved + ms(8)).filter(|late| *late > reported);
        let reads: Vec<_> = late.into_iter().chain([reported + ms(16)]).collect();
        assert_eq!(h.cursor_reads_after(reported), reads);
        assert_eq!(report(&h).serial, after.serial);
    }
}

/// A look that finds the shape unchanged reports nothing. Moves closer
/// together than 2 ms never put a look off: the first comes 2 ms after the
/// first move, the newest move's own 2 ms and 8 ms after it, and nothing
/// more until the next sample.
#[test]
fn an_unchanged_shape_after_a_move_reports_nothing() {
    let ms = Duration::from_millis;
    let (mut h, moved) = shape_session(true, false);
    let serial = h.shared.cursor.borrow().as_ref().unwrap().serial;
    let shapes = h.fake.shape_reads.load(Ordering::SeqCst);
    for x in 4..8 {
        h.input(Input::Move { x, y: 3 });
        h.step();
        *h.now.lock() += Duration::from_micros(500);
    }
    h.run(ms(13), true);
    let last = moved + Duration::from_micros(1500);
    assert_eq!(
        h.cursor_reads_after(moved),
        [moved + ms(2), last + ms(2), last + ms(8)]
    );
    assert_eq!(h.fake.shape_reads.load(Ordering::SeqCst), shapes + 3);
    assert_eq!(h.shared.cursor.borrow().as_ref().unwrap().serial, serial);
}

/// A shape that answers an earlier move, whether a look or a sample finds
/// it, leaves the newest move its own looks: the shape the app gives the
/// pointer for that move still comes 2 ms or 8 ms after it, not at the next
/// sample.
#[test]
fn a_shape_for_an_earlier_move_keeps_the_newest_moves_looks() {
    let ms = Duration::from_millis;
    let (hand, ibeam) = hand_and_ibeam();
    let shown = |h: &Harness| h.shared.cursor.borrow().as_ref().unwrap().shape.clone();

    // The app answers each of two moves 4 ms apart a millisecond after the
    // second: the first move's answer at the second's first look, the
    // second's at its late look.
    let (mut h, start) = shape_session(true, false);
    h.input(Input::Move { x: 4, y: 3 });
    h.step();
    h.run(ms(4), true);
    h.input(Input::Move { x: 5, y: 3 });
    h.step();
    h.run(ms(1), true);
    *h.fake.shape.lock() = Some(ibeam.clone());
    assert_eq!(h.reported(), start + ms(6));
    assert_eq!(shown(&h), Some(ibeam.clone()));
    h.run(ms(3), true);
    *h.fake.shape.lock() = Some(hand.clone());
    assert_eq!(h.reported(), start + ms(12));
    assert_eq!(shown(&h), Some(hand.clone()));

    // The sample finds the answer to a move whose look found nothing, just
    // after a newer move; the newer move's answer comes at its first look.
    let (mut h, start) = shape_session(true, false);
    h.run(ms(10), true);
    h.input(Input::Move { x: 4, y: 3 });
    h.step();
    h.run(ms(5), true);
    h.input(Input::Move { x: 5, y: 3 });
    h.step();
    h.run(Duration::from_micros(500), true);
    *h.fake.shape.lock() = Some(hand.clone());
    assert_eq!(h.reported(), start + ms(16));
    h.run(Duration::from_micros(500), true);
    *h.fake.shape.lock() = Some(ibeam.clone());
    assert_eq!(h.reported(), start + ms(17));
    assert_eq!(shown(&h), Some(ibeam));
}

/// A move taken after the look owed an earlier one fell due (thread C was
/// busy past it) still gets its own look 2 ms after it: the overdue look
/// runs at once, for the earlier move, and does not stand in for the newer
/// move's.
#[test]
fn a_move_after_an_overdue_look_gets_its_own() {
    let ms = Duration::from_millis;
    let (_, ibeam) = hand_and_ibeam();
    let (mut h, start) = shape_session(true, false);
    h.input(Input::Move { x: 4, y: 3 });
    h.step();
    *h.now.lock() = start + ms(3);
    h.input(Input::Move { x: 5, y: 3 });
    h.step();
    assert_eq!(h.cursor_reads_after(start), [start + ms(3)]);
    h.run(ms(1), true);
    *h.fake.shape.lock() = Some(ibeam);
    assert_eq!(h.reported(), start + ms(5));
}

/// Only a controller that reads shapes earns a look: in a session whose
/// viewers read none, and beside a watcher that reads them, the
/// controller's move has the pointer read at the sample alone.
#[test]
fn no_look_without_a_controller_that_reads_shapes() {
    for watcher in [false, true] {
        let (mut h, moved) = shape_session(false, watcher);
        assert_eq!(h.engine.cursor_shapes, watcher);
        let shape_reads = h.fake.shape_reads.load(Ordering::SeqCst);
        h.input(Input::Move { x: 4, y: 3 });
        h.step();
        assert_eq!(h.inputs(), 1);
        h.run(Duration::from_millis(15), true);
        assert!(h.cursor_reads_after(moved).is_empty(), "watcher {watcher}");
        assert_eq!(h.fake.shape_reads.load(Ordering::SeqCst), shape_reads);
    }
}

/// While capturing, the pointer is sampled once a period at 120 FPS, so a
/// pointer the viewer does not draw itself moves at the session's rate, and
/// every 16 ms at 60 FPS or less.
#[test]
fn the_pointer_is_sampled_at_the_pace_down_to_8_ms() {
    for (pace, gap) in [
        (120, Duration::from_secs(1) / 120),
        (60, Duration::from_millis(16)),
        (30, Duration::from_millis(16)),
    ] {
        let mut h = Harness::with(
            true,
            WorkerConfig {
                limits: VideoLimits {
                    max_fps: pace,
                    ..LIMITS
                },
                ..config(None)
            },
        );
        h.shared.targets.pace_fps.store(pace, Ordering::Release);
        h.run(Duration::from_millis(50), true);
        let from = h.now();
        h.run(Duration::from_millis(200), true);
        let reads = h.cursor_reads_after(from);
        assert!(reads.len() >= 12, "{pace}: {} samples", reads.len());
        assert!(
            reads.windows(2).all(|pair| pair[1] - pair[0] == gap),
            "{pace}: {reads:?}"
        );
    }
}

/// A backend told of the pointer, as the privileged helper's is by its
/// worker's push, is sampled as soon as it says the pointer changed,
/// between two samples of the clock, which starts again from that reading;
/// it is not sampled again until the clock or another change says so.
#[test]
fn a_pointer_the_backend_is_told_of_is_sampled_at_once() {
    let mut h = Harness::new(true, None);
    h.run(Duration::from_millis(50), true);
    let sampled = h.sampled();
    let told = sampled + Duration::from_millis(5);
    *h.now.lock() = told;
    *h.fake.pointer.lock() = (7, 6);
    h.fake.told_cursor.store(true, Ordering::SeqCst);
    let deadline = h.step();
    assert_eq!(h.cursor_reads_after(sampled), [told]);
    let report = h.shared.cursor.borrow().as_ref().map(|report| {
        let cursor = report.cursor;
        (cursor.x, cursor.y)
    });
    assert_eq!(report, Some((7, 6)));
    assert!(deadline <= told + CURSOR_INTERVAL);
    h.step();
    assert_eq!(h.cursor_reads_after(sampled), [told], "read once a change");
    h.run(CURSOR_INTERVAL, true);
    assert_eq!(
        h.cursor_reads_after(sampled),
        [told, told + CURSOR_INTERVAL]
    );
}
