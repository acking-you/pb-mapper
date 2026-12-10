//! Control and input: what admits a viewer's input.
use super::*;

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
