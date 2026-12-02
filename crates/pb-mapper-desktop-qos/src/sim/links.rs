//! The loop on a changing link: drops, stalls, a longer route, a queue on the way back, and IDRs near capacity.
use super::*;

#[test]
fn a_clear_path_reaches_the_ceiling_and_the_presets_maximum() {
    let mut sim = Sim::new(typical(), 20, true);
    sim.run(20);
    sim.dump("clear");
    // The pace is at the ceiling once the startup cap's second is over ...
    assert!(sim.span(0, 20).iter().all(|second| second.pace == 60));
    // ... and bits per frame raise to the preset's maximum within seconds.
    let max = sim.first(0, |second| second.bpf >= MAX - 1.0);
    assert!(max.is_some_and(|max| max <= 8), "{max:?}");
    let last = sim.seconds.last().copied().unwrap_or_default();
    assert_eq!((last.cuts, last.rate_fps), (0, None));
    assert!(sim.seconds.iter().all(|second| second.queue_max < ms(10)));
}

#[test]
fn a_drop_to_3_mbit_keeps_60_fps() {
    for one_way in [true, false] {
        let mut sim = Sim::new(typical(), 20, one_way);
        sim.change(6 * S, Change::Rate(3_000_000));
        sim.run(20);
        sim.dump("3mbit");
        let limited = sim.span(7, 20);
        // Bits per frame take the drop from 8 Mbit/s: the pace stays at 60
        // and the viewer receives 60 FPS from 1 s in ...
        assert!(
            limited
                .iter()
                .all(|second| second.pace_min >= 55 && second.received >= 55),
            "{limited:?}"
        );
        // ... at about what the link carries, probing it now and then ...
        let expected = mean(limited.iter().map(|second| second.expected_bps as f64));
        assert!(
            (2_400_000.0..=3_000_000.0).contains(&expected),
            "{expected}"
        );
        // ... and the queue the drop left is gone within 2 s, as is each a
        // probe leaves.
        assert!(
            sim.span(8, 20)
                .iter()
                .all(|second| second.queue_max < ms(100)),
            "{:?}",
            sim.span(6, 20)
        );
    }
}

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

#[test]
fn an_isolated_stall_cuts_nothing() {
    for one_way in [true, false] {
        let mut sim = Sim::new(typical(), 20, one_way);
        for at in [8, 14, 20] {
            sim.change(at * S, Change::Stall(600 * MS));
        }
        sim.run(26);
        sim.dump("stall");
        let last = sim.seconds.last().copied().unwrap_or_default();
        assert_eq!(last.cuts, 0, "{:?}", sim.span(7, 26));
        // Bits per frame never fall for one, nor does the pace by half.
        let stalls = sim.span(7, 26);
        assert!(
            stalls
                .iter()
                .zip(stalls.iter().skip(1))
                .all(|(before, after)| after.bpf >= before.bpf && after.pace_min >= 30),
            "{stalls:?}"
        );
    }
}

#[test]
fn recurring_stalls_cut_twice_then_are_excused() {
    let mut sim = Sim::new(typical(), 20, true);
    for n in 0..10 {
        sim.change((8 + n) * S, Change::Stall(300 * MS));
    }
    sim.run(26);
    sim.dump("recurring");
    let before = sim.span(7, 8)[0];
    let stalls = sim.span(8, 18);
    let cuts = stalls.last().map_or(0, |second| second.cuts) - before.cuts;
    // Stalls that recur are congestion: the encoder bitrate falls ...
    assert!((1..=2).contains(&cuts), "{stalls:?}");
    assert!(
        stalls
            .iter()
            .any(|second| second.encoder_bps < before.encoder_bps),
        "{stalls:?}"
    );
    // ... but cuts that leave them as they were stop, and the rate comes back
    // once they end.
    let last = sim.seconds.last().copied().unwrap_or_default();
    assert!(
        last.expected_bps >= before.expected_bps,
        "{:?}",
        sim.span(7, 26)
    );
}

#[test]
fn a_longer_route_rebases_after_at_most_two_cuts() {
    for one_way in [true, false] {
        let mut sim = Sim::new(typical(), 20, one_way);
        // 60 ms more each way, with the bits per frame at their maximum.
        sim.change(
            12 * S,
            Change::Delay {
                forward: 70,
                reverse: 70,
            },
        );
        sim.run(40);
        sim.dump("route");
        let before = sim.span(11, 12)[0];
        let after = sim.span(12, 40);
        let cuts = after.last().map_or(0, |second| second.cuts) - before.cuts;
        assert!(cuts <= 2, "{after:?}");
        // The probes read the longer route against the rebase, so the pace
        // never falls, and the credit window covers it, so the viewer
        // receives the pace from 2 s on ...
        assert!(
            after.iter().all(|second| second.pace_min >= 55),
            "{after:?}"
        );
        assert!(
            sim.span(14, 40).iter().all(|second| second.received >= 55),
            "{after:?}"
        );
        // ... and the bitrate is back within 15 s.
        let back = sim.first(13, |second| second.expected_bps >= before.expected_bps);
        assert!(back.is_some_and(|back| back <= 12 + 15), "{after:?}");
        // The cuts end in a rebase, on the queue toward the viewer that
        // arrival times read as on the round trip.
        assert!(
            after.iter().any(|second| second.rebase.is_some()),
            "{after:?}"
        );
    }
}

#[test]
fn a_queue_on_the_way_back_alone_cuts_nothing_with_arrival_times() {
    let mut sim = Sim::new(typical(), 20, true);
    sim.change(
        8 * S,
        Change::Delay {
            forward: 10,
            reverse: 310,
        },
    );
    sim.run(24);
    sim.dump("reverse");
    let before = sim.span(7, 8)[0];
    let after = sim.span(9, 24);
    assert!(
        after
            .iter()
            .all(|second| second.cuts == before.cuts && second.pace_min >= 55),
        "{after:?}"
    );
}

#[test]
fn idrs_four_times_a_frame_near_capacity_never_run_the_rate_down() {
    // IDRs every 2 s on a link 10% above Balanced's start: each IDR's units,
    // and the units written behind it, decide nothing.
    let mut sim = Sim::new(typical(), 20, true);
    sim.idr_every(2 * S);
    sim.change(0, Change::Rate(4_400_000));
    sim.run(30);
    sim.dump("idr");
    let settled = sim.span(10, 30);
    assert!(
        settled.iter().all(|second| second.pace_min >= 55),
        "{settled:?}"
    );
    let expected = mean(settled.iter().map(|second| second.expected_bps as f64));
    assert!(expected >= 2_500_000.0, "{settled:?}");
    assert!(
        settled.iter().all(|second| second.queue_max < ms(250)),
        "{settled:?}"
    );
}
