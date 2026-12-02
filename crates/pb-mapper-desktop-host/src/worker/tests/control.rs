//! Control and input: the lane, admission, gates, held input and unlocking.
use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn input_lane_runs_before_capture_and_never_after_stop() {
    let shared = session(true);
    let (started, starts) = std::sync::mpsc::sync_channel(64);
    let mut fake = Fake::new(Arc::new(Instant::now));
    let capture = Duration::from_millis(30);
    fake.delay = capture;
    fake.started = Some(started);
    let log = fake.log.clone();
    let mut worker = prepare(move || Ok(fake), false).start(shared.clone(), config(None));
    let wait_for = |what: &str, done: &dyn Fn() -> bool| {
        let until = Instant::now() + Duration::from_secs(2);
        while !done() {
            assert!(Instant::now() < until, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    let control = || assert!(shared.lane.push(LaneCommand::Control { enabled: true }));
    // B-send writes every unit; the viewer presents the newest one.
    let written = Arc::new(Mutex::new((0, 0)));
    let sender = {
        let (shared, written) = (shared.clone(), written.clone());
        std::thread::spawn(move || {
            while !shared.cancel.is_cancelled() {
                while let Some(unit) = shared.outgoing.pop() {
                    *written.lock() = (unit.generation, unit.frame_id);
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        })
    };
    let present = || {
        let generation = shared.state.borrow().record.generation;
        wait_for("video", &|| written.lock().0 == generation);
        let (generation, frame_id) = *written.lock();
        assert!(
            shared
                .auth
                .lock()
                .on_presented(generation, frame_id, Instant::now())
        );
        (generation, frame_id)
    };
    let mut sequence = 0;
    let mut input = |(generation, frame_id): (u64, u64), x| {
        sequence += 1;
        shared.lane.push(LaneCommand::Input(InputEvent {
            generation,
            frame_id,
            sequence,
            input: Input::Move { x, y: 1 },
        }))
    };
    let next_capture = || {
        while starts.try_recv().is_ok() {}
        starts.recv_timeout(Duration::from_secs(2)).unwrap();
    };
    control();
    wait_for("control", &|| shared.state.borrow().record.controlling);
    let frame = present();

    // Input queued during a 30 ms capture runs right after it, in order, and
    // before the next capture starts: sooner than another capture would take,
    // however busy the machine is otherwise.
    next_capture();
    for x in 1..=3 {
        assert!(input(frame, x));
    }
    wait_for("input", &|| log.lock().inputs.len() == 3);
    {
        let log = log.lock();
        let injected: Vec<_> = log.inputs.iter().map(|(at, _)| *at).collect();
        let finished = log
            .captures
            .iter()
            .map(|(_, finished, ..)| *finished)
            .filter(|finished| *finished <= injected[0])
            .max()
            .unwrap();
        assert!(injected[0] - finished < capture);
        let order = log.inputs.iter().map(|(_, input)| match input {
            Input::Move { x, .. } => *x,
            _ => 0,
        });
        assert!(order.eq(1..=3));
        assert!(
            log.captures
                .iter()
                .all(|(started, ..)| *started < finished || *started >= injected[2])
        );
    }

    // A full lane ends control rather than inject a late burst.
    next_capture();
    for _ in 0..LANE_CAPACITY {
        assert!(shared.lane.push(LaneCommand::Release));
    }
    assert!(!shared.lane.push(LaneCommand::Release));
    wait_for("congestion", &|| {
        let state = shared.state.borrow();
        !state.record.controlling && state.record.reason == Some(StateReason::InputCongestion)
    });

    // Nothing queued before a stop runs.
    control();
    wait_for("control", &|| shared.state.borrow().record.controlling);
    let frame = present();
    next_capture();
    assert!(input(frame, 4));
    shared.cancel.cancel();
    assert_eq!(worker.exited().await, WorkerExit::Cancelled);
    assert_eq!(log.lock().inputs.len(), 3);
    sender.join().unwrap();
}

#[test]
fn input_requires_control_current_geometry_and_unique_sequence() {
    let mut h = Harness::new(true, None);
    h.present();
    h.input(MOVE);
    h.step();
    assert_eq!(h.inputs(), 0, "viewing grants no input");

    h.send(LaneCommand::Control { enabled: true });
    h.step();
    // The grant started a new generation: the old presentation admits
    // nothing until a frame of the new one is presented.
    h.input(MOVE);
    h.step();
    assert_eq!(h.inputs(), 0);
    h.present();
    h.input(MOVE);
    h.step();
    assert_eq!(h.inputs(), 1);
    // Between context checks, only the injection boundary reads the desktop.
    let reads = h.fake.log.lock().contexts;
    h.input(MOVE);
    h.step();
    assert_eq!(h.inputs(), 2);
    assert_eq!(h.fake.log.lock().contexts, reads + 1);
    // A repeated sequence, and a frame newer than the presented one.
    h.sequence -= 1;
    h.input(MOVE);
    h.presented.1 += 1;
    h.input(MOVE);
    h.presented.1 -= 1;
    h.step();
    assert_eq!(h.inputs(), 2);

    // A different desktop at the same position invalidates input too. The
    // boundary sees it before any check is due: the event is dropped, a new
    // generation starts, and control stays.
    h.fake.width.store(11, Ordering::SeqCst);
    let releases = h.fake.log.lock().releases;
    let generation = h.state().record.generation;
    h.input(MOVE);
    h.step();
    assert_eq!(h.inputs(), 2);
    assert!(h.fake.log.lock().releases > releases);
    assert!(h.state().record.generation > generation);
    assert!(h.state().record.controlling);

    // View-only: the host's revoke ends control at once.
    h.present();
    h.shared.policy.set(false);
    h.input(MOVE);
    h.step();
    assert!(!h.state().record.controlling);
    assert!(!h.state().record.control_allowed);
    assert_eq!(h.inputs(), 2);
}

#[test]
fn native_input_failure_ends_control_and_survives_new_video() {
    let mut h = Harness::new(true, None);
    h.send(LaneCommand::Control { enabled: true });
    h.step();
    h.present();
    h.fake.fail_input.store(true, Ordering::SeqCst);
    h.input(Input::Button {
        button: crate::Button::Left,
        down: true,
        drag_start: false,
    });
    h.step();
    let failed = h.state().record;
    assert!(!failed.controlling);
    assert_eq!(failed.reason, Some(StateReason::InputFailed));
    // New video does not hide why control ended, and a queued input is
    // never replayed.
    h.input(MOVE);
    h.run(Duration::from_millis(200), true);
    assert_eq!(h.state().record.reason, Some(StateReason::InputFailed));
    assert_eq!(h.state().record.message, failed.message);

    h.fake.fail_input.store(false, Ordering::SeqCst);
    h.send(LaneCommand::Control { enabled: true });
    h.step();
    assert_eq!(h.state().record.reason, None);
    h.present();
    h.input(MOVE);
    h.step();
    assert!(h.state().record.controlling);
    assert_eq!(h.inputs(), 1);
}

/// A standby that takes a slot paused, as when its pair's session lost its
/// connection, costs the viewers watching no keyframe. One its viewer
/// resumed takes over the control the session it replaces had, and the
/// admission lease with it, which is never let go meanwhile; the replaced
/// session's held input is released all the same. A session that merely
/// takes a slot over takes no control.
#[test]
fn a_standby_keeps_its_pairs_control_and_a_paused_one_costs_no_keyframe() {
    struct Admission(Arc<AtomicU64>, Arc<AtomicU64>);
    struct Lease(Arc<AtomicU64>);
    impl ControlAdmission for Admission {
        fn acquire(&self) -> Result<Box<dyn ControlLease>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            self.1.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(Lease(self.1.clone())))
        }
    }
    impl Drop for Lease {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
    let (acquired, held) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
    let admission = Admission(acquired.clone(), held.clone());
    let mut h = Harness::new(true, Some(Arc::new(admission)));
    h.present();
    h.send(LaneCommand::Control { enabled: true });
    h.step();
    assert!(h.state().record.controlling);
    h.join_watcher(60);
    h.run(Duration::from_millis(300), true);
    let keyframes = |h: &Harness| {
        h.fake
            .log
            .lock()
            .captures
            .iter()
            .filter(|capture| capture.2)
            .count()
    };
    let before = keyframes(&h);

    let take = |h: &Harness, index: usize, conn_id: u64, paused: bool, succeeds| {
        let room = &h.engine.room;
        let slot = PeerSlot::new(index).unwrap();
        let shared = Arc::new(SessionShared::new_in_room(
            slot,
            room.wake.clone(),
            room.peer_cursors.clone(),
            room.policy.clone(),
            room.cancel.child_token(),
            Targets::new(60, 4_000_000, 10),
        ));
        shared.targets.paused.store(paused, Ordering::Release);
        room.set_slot(
            slot,
            conn_id,
            RoomSlotConfig {
                shared: shared.clone(),
                color: PeerColor::new(index).unwrap(),
                limits: LIMITS,
                cursor_shapes: false,
                peer_cursors: false,
                display_switch: false,
                succeeds,
            },
        );
        shared
    };
    // The watcher's place, taken paused.
    let paused = take(&h, 1, 3, true, None);
    h.run(Duration::from_millis(300), true);
    assert_eq!(keyframes(&h), before);
    assert_eq!(paused.state.borrow().record.state, SessionState::Paused);

    // The controller's place, taken by its resumed standby.
    let releases = h.fake.log.lock().releases;
    let promoted = take(&h, 0, 4, false, Some(1));
    h.step();
    assert!(promoted.state.borrow().record.controlling);
    assert!(h.fake.log.lock().releases > releases);
    assert_eq!(acquired.load(Ordering::SeqCst), 1);
    assert_eq!(held.load(Ordering::SeqCst), 1);

    // Taken over by a session that is no standby of its pair: no control,
    // and the lease goes.
    let other = take(&h, 0, 5, false, None);
    h.step();
    assert!(!other.state.borrow().record.controlling);
    assert_eq!(held.load(Ordering::SeqCst), 0);
}

#[test]
fn observation_never_acquires_write_admission_and_revocation_releases_it() {
    struct Admission(Arc<AtomicU64>);
    struct Lease(Arc<AtomicU64>);
    impl ControlAdmission for Admission {
        fn acquire(&self) -> Result<Box<dyn ControlLease>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(Lease(self.0.clone())))
        }
    }
    impl Drop for Lease {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
    let writers = Arc::new(AtomicU64::new(0));
    let mut h = Harness::new(false, Some(Arc::new(Admission(writers.clone()))));
    // Capture, cursor sampling and presentation acquire nothing.
    h.present();
    h.run(Duration::from_millis(200), true);
    assert_eq!(writers.load(Ordering::SeqCst), 0);
    h.send(LaneCommand::Control { enabled: true });
    h.step();
    assert_eq!(writers.load(Ordering::SeqCst), 0);
    assert_eq!(h.state().record.reason, Some(StateReason::ControlDenied));

    h.shared.policy.set(true);
    h.send(LaneCommand::Control { enabled: true });
    h.step();
    assert_eq!(writers.load(Ordering::SeqCst), 1);
    // A repeated grant keeps the lease and the generation.
    let generation = h.state().record.generation;
    h.send(LaneCommand::Control { enabled: true });
    h.step();
    assert_eq!(writers.load(Ordering::SeqCst), 1);
    assert_eq!(h.state().record.generation, generation);
    h.send(LaneCommand::EndControl);
    h.step();
    assert_eq!(writers.load(Ordering::SeqCst), 0);
    h.send(LaneCommand::Control { enabled: true });
    h.step();
    assert_eq!(writers.load(Ordering::SeqCst), 1);
    drop(h);
    assert_eq!(writers.load(Ordering::SeqCst), 0);
}

#[test]
fn lock_is_control_gated_and_failure_keeps_control() {
    let mut h = Harness::new(false, None);
    // View-only: the lock never reaches the backend.
    h.present();
    h.input(Input::Lock {});
    h.step();
    assert_eq!(h.inputs(), 0);
    assert!(h.state().notice.is_none());

    h.shared.policy.set(true);
    h.send(LaneCommand::Control { enabled: true });
    h.step();
    h.present();
    h.fake.fail_lock.store(true, Ordering::SeqCst);
    h.input(Input::Lock {});
    h.step();
    let failed = h.state();
    assert!(failed.record.controlling, "a failed lock held nothing down");
    let (code, message, serial) = failed.notice.unwrap();
    assert_eq!(code, NoticeCode::LockFailed);
    assert!(message.contains("rejected"));
    // The notice shows for 5 s.
    h.run(Duration::from_millis(4900), true);
    assert_eq!(h.state().notice.map(|notice| notice.2), Some(serial));
    h.run(Duration::from_millis(200), true);
    assert!(h.state().notice.is_none());
    assert!(h.state().record.controlling);

    h.fake.fail_lock.store(false, Ordering::SeqCst);
    h.present();
    h.input(Input::Lock {});
    h.step();
    let (code, _, locked) = h.state().notice.unwrap();
    assert_eq!(code, NoticeCode::Locked);
    assert!(locked > serial);
    assert_eq!(h.inputs(), 1);
}

#[test]
fn drag_start_press_waits_out_the_double_click_time() {
    fn left(down: bool, drag_start: bool) -> Input {
        Input::Button {
            button: crate::Button::Left,
            down,
            drag_start,
        }
    }
    /// Control, a fresh presentation, a click, and 100 ms later a drag start
    /// and a move, which are held.
    fn hold(h: &mut Harness) -> usize {
        if !h.state().record.controlling {
            h.send(LaneCommand::Control { enabled: true });
            h.step();
        }
        h.present();
        h.input(MOVE);
        h.input(left(true, false));
        h.input(left(false, false));
        h.step();
        *h.now.lock() += Duration::from_millis(100);
        let injected = h.inputs();
        h.input(left(true, true));
        h.input(Input::Move { x: 4, y: 4 });
        h.step();
        assert_eq!(h.inputs(), injected);
        injected
    }
    let ms = Duration::from_millis;
    let mut h = Harness::new(true, None);
    *h.fake.guard.lock() = Some(crate::DoubleClickGuard {
        time_ms: 500,
        half_box: (2, 2),
    });
    let peer = h.join_watcher(60);
    assert!(peer.lane.push(LaneCommand::Control { enabled: true }));
    h.send(LaneCommand::Control { enabled: true });
    h.step();
    h.present();

    // A peer clicks at t0. The drag uses the same system pointer, even
    // though its commands arrive in a different lane.
    let (generation, frame_id) = h.presented;
    assert!(peer.auth.lock().on_presented(generation, frame_id, h.now()));
    for (seq, input) in [MOVE, left(true, false), left(false, false)]
        .into_iter()
        .enumerate()
    {
        assert!(peer.lane.push(LaneCommand::Input(InputEvent {
            generation,
            frame_id,
            sequence: seq as u64 + 1,
            input,
        })));
    }
    h.step();
    let t0 = h.now();
    *h.now.lock() = t0 + ms(200);
    h.input(left(true, true));
    h.input(Input::Move { x: 4, y: 4 });
    let deadline = h.step();
    assert_eq!(h.inputs(), 3);
    assert!(deadline <= t0 + ms(520));
    h.run(ms(400), true);
    {
        let log = h.fake.log.lock();
        assert_eq!(log.inputs.len(), 5);
        let (pressed, press) = &log.inputs[3];
        assert!(*pressed >= t0 + ms(520));
        assert!(matches!(press, Input::Button { down: true, .. }));
        let (moved, motion) = &log.inputs[4];
        assert!(moved >= pressed);
        assert!(matches!(motion, Input::Move { x: 4, y: 4 }));
    }

    // A press without the flag is never held.
    h.input(left(false, false));
    h.input(left(true, false));
    h.input(left(false, false));
    h.step();
    *h.now.lock() += ms(100);
    let injected = h.inputs();
    h.input(left(true, false));
    h.step();
    assert_eq!(h.inputs(), injected + 1);
    h.input(left(false, false));
    h.step();

    // A release, a policy change or a stale presentation during the hold:
    // nothing held is injected, ever.
    let injected = hold(&mut h);
    h.send(LaneCommand::Release);
    h.run(ms(700), true);
    assert_eq!(h.inputs(), injected);

    let injected = hold(&mut h);
    h.shared.policy.set(true);
    h.run(ms(700), true);
    assert_eq!(h.inputs(), injected);
    assert!(!h.state().record.controlling);

    let injected = hold(&mut h);
    let (generation, now) = (h.state().record.generation, h.now());
    assert!(!h.shared.auth.lock().on_presented(generation, u64::MAX, now));
    h.run(ms(700), true);
    assert_eq!(h.inputs(), injected);
}

/// Switching between concurrent controllers forgets any fractional scroll
/// carry left by the previous controller so neither consumes the other's.
#[test]
fn switching_controllers_forgets_fractional_scroll_carry() {
    let mut h = Synth::<false>::new(None);
    let second = h.join(LIMITS);
    let _ = h.shared.lane.push(LaneCommand::Control { enabled: true });
    let _ = second.lane.push(LaneCommand::Control { enabled: true });
    let sent = h.run(Duration::from_millis(300));
    let last = sent.last().unwrap();
    let (generation, frame_id) = (last.generation, last.frame_id);
    let now = h.now();
    assert!(h.shared.auth.lock().on_presented(generation, frame_id, now));
    assert!(second.auth.lock().on_presented(generation, frame_id, now));
    let scroll = |shared: &SessionShared, seq: u64, vertical: i32| {
        let _ = shared.lane.push(LaneCommand::Input(InputEvent {
            sequence: seq,
            generation,
            frame_id,
            input: Input::Scroll {
                horizontal: 0,
                vertical,
                continuous: false,
            },
        }));
    };
    let baseline = h.probe.scroll_forgets();

    scroll(&h.shared, 1, 60);
    scroll(&h.shared, 2, 60);
    h.run(Duration::from_millis(20));
    assert_eq!(h.probe.scroll_forgets(), baseline);

    scroll(&second, 1, 60);
    h.run(Duration::from_millis(20));
    assert_eq!(h.probe.scroll_forgets(), baseline + 1);
    assert_eq!(h.probe.scrolls().len(), 3);
}

#[test]
fn unlock_works_during_secure_desktop_unavailable_and_reports_refusals() {
    let mut h = Harness::new(false, None);
    *h.fake.locked_secret.lock() = Some("CorrectHorse1!".into());
    h.run(Duration::from_millis(50), false);
    assert_eq!(h.state().record.state, SessionState::CaptureUnavailable);
    assert_eq!(h.state().record.reason, Some(StateReason::SecureDesktop));

    let secret = |pw: &str| crate::protocol::UnlockSecret::new(pw.into()).unwrap();
    // View-only host refuses unlock with `NoticeCode::UnlockFailed`.
    h.send(LaneCommand::Unlock(secret("CorrectHorse1!")));
    h.step();
    assert_eq!(
        h.state().notice.map(|(code, _, _)| code),
        Some(NoticeCode::UnlockFailed)
    );
    assert!(h.fake.locked_secret.lock().is_some());

    // Control allowed, wrong password -> `NoticeCode::UnlockFailed` with backend message.
    h.shared.policy.set(true);
    h.send(LaneCommand::Unlock(secret("wrong")));
    h.step();
    let notice = h.state().notice.unwrap();
    assert_eq!(notice.0, NoticeCode::UnlockFailed);
    assert!(notice.1.contains("incorrect Mac login password"));

    // Correct password unlocks the screen and resumes streaming immediately.
    h.send(LaneCommand::Unlock(secret("CorrectHorse1!")));
    h.run(Duration::from_millis(250), false);
    assert!(h.fake.locked_secret.lock().is_none());
    assert_eq!(h.state().record.state, SessionState::Streaming);
    assert_eq!(h.state().record.desktop, crate::DesktopKind::Ordinary);
}
