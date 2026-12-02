//! Display modes and switching the shared display.
use super::*;

/// A viewer's display mode command is refused with a notice while it does
/// not control, before the backend is asked; the owner's restore needs no
/// control, and with nothing changed it says nothing.
#[test]
fn a_display_mode_change_needs_control_but_the_owners_restore_does_not() {
    let mut h = Harness::new(true, None);
    h.present();
    h.send(LaneCommand::DisplayMode(ModeCommand::Set(crate::Mode {
        width: 10,
        height: 10,
    })));
    h.step();
    let (code, _, serial) = h.state().notice.unwrap();
    assert_eq!(code, NoticeCode::DisplayModeFailed);
    h.engine.room.request_restore();
    h.step();
    assert_eq!(h.state().notice.map(|notice| notice.2), Some(serial));
}

/// Owner restores coalesce independently of a full viewer input lane.
#[test]
fn an_overflowing_lane_still_runs_the_owners_restore() {
    let mut h = Harness::new(true, None);
    h.present();
    h.engine.room.request_restore();
    while h.shared.lane.push(LaneCommand::Release) {}
    h.engine.room.request_restore();
    h.step();
    assert_eq!(h.fake.log.lock().restores, 1);
    assert_eq!(h.state().record.reason, Some(StateReason::InputCongestion));
}

/// An overflow drain checks a viewer's display mode change against control
/// as the lane leaves it, as a drain does: one after the viewer's own
/// release or pause is refused with a notice, never run.
#[test]
fn an_overflow_drain_refuses_a_mode_change_after_the_viewers_release() {
    let shown = crate::Mode {
        width: 10,
        height: 10,
    };
    let asked = crate::Mode {
        width: 8,
        height: 8,
    };
    let mut h = Harness::new(true, None);
    *h.fake.modes.lock() = Some(crate::ModeList {
        current: shown,
        original: shown,
        supported: vec![shown, asked],
    });
    h.present();
    for release in [
        LaneCommand::Control { enabled: false },
        LaneCommand::EndControl,
    ] {
        h.send(LaneCommand::Control { enabled: true });
        h.step();
        assert!(h.state().record.controlling);
        let before = h.state().notice.map(|notice| notice.2);
        // A drain ran what the overflowing lane held; the next overflow
        // drain takes only what came since.
        while h.shared.lane.push(LaneCommand::Release) {}
        h.shared.lane.drain_into(&mut VecDeque::new());
        h.send(release);
        h.send(LaneCommand::DisplayMode(ModeCommand::Set(asked)));
        h.step();
        assert_eq!(h.fake.log.lock().modes_set, []);
        let (code, _, serial) = h.state().notice.unwrap();
        assert_eq!(code, NoticeCode::DisplayModeFailed);
        assert_ne!(Some(serial), before);
        assert_eq!(h.state().record.reason, Some(StateReason::InputCongestion));
    }
}

/// The fake's own display, as it shows now, and another beside it.
fn own_and_other(h: &Harness) -> (Display, Display) {
    let own = Display {
        id: 1,
        name: "fake".into(),
        x: 0,
        y: 0,
        width: h.fake.width.load(Ordering::SeqCst),
        height: 10,
    };
    let other = Display {
        id: 2,
        name: "other".into(),
        x: 10,
        y: 0,
        width: 16,
        height: 12,
    };
    (own, other)
}

/// A viewer's display switch is refused with a notice, the backend never
/// asked, unless it controls and names a display the host listed; the
/// display shared now needs nothing. A switch puts the display's mode back
/// first, then shares the other display in a new generation, from an IDR,
/// with held input released, for every viewer of the room.
#[test]
fn a_display_switch_needs_control_and_a_listed_display() {
    let mut h = Harness::with(
        true,
        WorkerConfig {
            display_switch: true,
            ..config(None)
        },
    );
    let (own, other) = own_and_other(&h);
    *h.fake.displays.lock() = Some(vec![own.clone(), other.clone()]);
    let watcher = h.join_watcher(60);
    h.present();
    assert_eq!(listed(&h.state()), Some(vec![own.clone(), other.clone()]));
    let refused = |h: &mut Harness, id| {
        let before = h.state().notice.map(|notice| notice.2);
        h.send(LaneCommand::SelectDisplay(id));
        h.step();
        let (code, _, serial) = h.state().notice.unwrap();
        assert_eq!(code, NoticeCode::DisplaySwitchFailed);
        assert_ne!(Some(serial), before);
    };
    refused(&mut h, other.id);
    h.send(LaneCommand::Control { enabled: true });
    h.step();
    refused(&mut h, 3);
    let notice = h.state().notice.map(|notice| notice.2);
    h.send(LaneCommand::SelectDisplay(own.id));
    h.step();
    assert_eq!(h.state().notice.map(|notice| notice.2), notice);
    assert!(h.fake.log.lock().selected.is_empty());

    let generation = h.state().record.generation;
    let (restores, releases, captures) = {
        let log = h.fake.log.lock();
        (log.restores, log.releases, log.captures.len())
    };
    h.send(LaneCommand::SelectDisplay(other.id));
    h.step();
    {
        let log = h.fake.log.lock();
        assert_eq!(log.selected, [other.id]);
        assert_eq!(log.restores, restores + 1);
        assert!(log.releases > releases);
    }
    let state = h.state();
    assert_eq!(state.record.display.as_ref(), Some(&other));
    assert!(state.record.generation > generation);
    assert_eq!(watcher.state.borrow().record.display.as_ref(), Some(&other));
    h.run(Duration::from_millis(50), true);
    let (_, keyframe, _) = h.captures()[captures];
    assert!(keyframe, "the new display starts from an IDR");
}

/// While a mode change settles, a switch is refused and the display shared
/// now needs nothing. A switch the backend fails (the display was unplugged
/// since the host listed it) keeps the display, says so, and lists the
/// displays again.
#[test]
fn a_refused_or_failed_display_switch_keeps_the_display() {
    let mut h = Harness::with(
        true,
        WorkerConfig {
            display_switch: true,
            ..config(None)
        },
    );
    let (own, other) = own_and_other(&h);
    let shown = crate::Mode {
        width: own.width,
        height: own.height,
    };
    let asked = crate::Mode {
        width: 8,
        height: 8,
    };
    *h.fake.modes.lock() = Some(crate::ModeList {
        current: shown,
        original: shown,
        supported: vec![shown, asked],
    });
    *h.fake.displays.lock() = Some(vec![own.clone(), other.clone()]);
    h.send(LaneCommand::Control { enabled: true });
    h.step();
    h.present();
    h.send(LaneCommand::DisplayMode(ModeCommand::Set(asked)));
    h.step();
    assert_eq!(h.fake.log.lock().modes_set, [asked]);
    h.send(LaneCommand::SelectDisplay(other.id));
    h.step();
    let (code, _, refused) = h.state().notice.unwrap();
    assert_eq!(code, NoticeCode::DisplaySwitchFailed);
    h.send(LaneCommand::SelectDisplay(own.id));
    h.step();
    assert_eq!(h.state().notice.map(|notice| notice.2), Some(refused));
    assert!(h.fake.log.lock().selected.is_empty());

    h.run(crate::modes::SETTLE, true);
    let generation = h.state().record.generation;
    *h.fake.displays.lock() = Some(vec![own.clone()]);
    h.send(LaneCommand::SelectDisplay(other.id));
    h.step();
    let state = h.state();
    let (code, _, failed) = state.notice.clone().unwrap();
    assert_eq!(code, NoticeCode::DisplaySwitchFailed);
    assert_ne!(failed, refused);
    assert_eq!(h.fake.log.lock().selected, [other.id]);
    assert_eq!(state.record.display.as_ref(), Some(&own));
    assert_eq!(state.record.generation, generation);
    assert_eq!(listed(&state), Some(vec![own]));
}

/// A viewer can always leave a display that shows nothing. Unplugged, its
/// mode went with it: the displays are still read on their timer, so the
/// one left reaches the record, and switching to it brings the picture
/// back. Switched to one that cannot be read yet (still waking), the
/// display shared before is opened again on request, never taken as the
/// one shared now.
#[test]
fn a_viewer_can_always_leave_a_display_that_shows_nothing() {
    let mut h = Harness::with(
        true,
        WorkerConfig {
            display_switch: true,
            ..config(None)
        },
    );
    let (own, other) = own_and_other(&h);
    *h.fake.displays.lock() = Some(vec![own.clone(), other.clone()]);
    h.send(LaneCommand::Control { enabled: true });
    h.step();
    h.present();
    let generation = h.state().record.generation;

    h.fake.lost.store(own.id, Ordering::SeqCst);
    *h.fake.displays.lock() = Some(vec![other.clone()]);
    h.run(DISPLAYS_REFRESH + Duration::from_millis(200), true);
    let state = h.state();
    assert_eq!(state.record.reason, Some(StateReason::DisplayLost));
    assert_eq!(listed(&state), Some(vec![other.clone()]));
    assert!(state.record.controlling);
    h.send(LaneCommand::SelectDisplay(other.id));
    h.step();
    let state = h.state();
    assert_eq!(state.record.display.as_ref(), Some(&other));
    assert_eq!(state.record.reason, None);
    assert!(state.record.generation > generation);

    *h.fake.displays.lock() = Some(vec![own.clone(), other.clone()]);
    h.run(DISPLAYS_REFRESH + Duration::from_millis(200), true);
    h.send(LaneCommand::SelectDisplay(own.id));
    h.step();
    assert_eq!(h.state().record.reason, Some(StateReason::DisplayLost));
    h.send(LaneCommand::SelectDisplay(other.id));
    h.step();
    let state = h.state();
    assert_eq!(h.fake.log.lock().selected, [other.id, own.id, other.id]);
    assert_eq!(state.record.display.as_ref(), Some(&other));
    assert_eq!(state.record.reason, None);
}

/// The displays are read as the context changes and again every
/// `DISPLAYS_REFRESH`, so a display plugged in meanwhile reaches the
/// record, and only while a viewer reads them: a session whose viewers read
/// none asks the backend nothing.
#[test]
fn the_displays_are_read_only_while_a_viewer_reads_them() {
    for reads in [false, true] {
        let mut h = Harness::with(
            true,
            WorkerConfig {
                display_switch: reads,
                ..config(None)
            },
        );
        let (own, other) = own_and_other(&h);
        *h.fake.displays.lock() = Some(vec![own.clone()]);
        h.run(Duration::from_millis(100), true);
        assert_eq!(h.fake.log.lock().display_reads, u32::from(reads));
        *h.fake.displays.lock() = Some(vec![own.clone(), other.clone()]);
        h.run(DISPLAYS_REFRESH * 2, true);
        if reads {
            assert!(h.fake.log.lock().display_reads >= 2);
            assert_eq!(listed(&h.state()), Some(vec![own, other]));
        } else {
            assert_eq!(h.fake.log.lock().display_reads, 0);
            assert_eq!(listed(&h.state()), None);
        }
    }
}
