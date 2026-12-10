//! The loop on a changing link: drops, stalls, a longer route, and IDRs near capacity.
use super::*;

#[test]
fn a_drop_to_1_mbit_caps_the_pace_from_the_delivery_rate_then_recovers() {
    let mut sim = Sim::new(typical(), 20, true);
    sim.change(6 * S, Change::Rate(1_000_000));
    sim.change(14 * S, Change::Rate(0));
    sim.run(30);
    sim.dump("1mbit");
    // A drop from 8 Mbit/s leaves a second's queue; then bits per frame sit
    // at Balanced's floor, and the pace follows what the link delivers at
    // it, far above the preset's minimum of 10 ...
    let limited = sim.span(8, 14);
    assert!(
        limited.iter().all(|second| second.bpf < 1.1 * FLOOR
            && second.pace_min >= 45
            && second.received >= 45),
        "{limited:?}"
    );
    assert!(
        limited.iter().any(|second| second.rate_fps.is_some()),
        "{limited:?}"
    );
    // ... with a queue bounded near the cut's ...
    assert!(
        sim.span(9, 14)
            .iter()
            .all(|second| second.queue_max < ms(150)),
        "{limited:?}"
    );
    // ... and the pace, then the bitrate, back once the link is: 80% of the
    // start within 5 s.
    let back = sim.first(14, |second| second.expected_bps * 5 >= START_BPS * 4);
    assert!(
        back.is_some_and(|back| back < 14 + 5),
        "{:?}",
        sim.span(14, 30)
    );
    assert!(
        sim.span(16, 30)
            .iter()
            .all(|second| second.rate_fps.is_none())
    );
}
