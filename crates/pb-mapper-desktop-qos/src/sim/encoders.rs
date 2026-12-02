//! The loop with each encoder and picture: one that lags, one that budgets per second, a still or light picture, and a lowered start.
use super::*;

#[test]
fn a_lagging_encoder_is_not_cut_again_while_it_catches_up() {
    // An encoder whose output trails its bitrate by 0.7 s, on a link that
    // falls to 3 Mbit/s: a cut holds until what the link delivers falls, so
    // cuts never stack while the encoder lags.
    let mut sim = Sim::new(
        Encoder::Lagging {
            tau: 700 * MS,
            idr: 4.0,
        },
        20,
        true,
    );
    sim.change(6 * S, Change::Rate(3_000_000));
    sim.run(20);
    sim.dump("lagging");
    let first = sim.span(5, 6)[0].cuts;
    let cuts = sim.span(6, 8).last().map_or(0, |second| second.cuts) - first;
    assert!(cuts == 1, "{:?}", sim.span(5, 12));
    // A lagging encoder is no longer route: nothing rebases.
    assert!(sim.span(6, 20).iter().all(|second| second.rebase.is_none()));
    // What it settles at is near the link, not far below it, at 60 FPS.
    let settled = sim.span(10, 20);
    assert!(
        settled.iter().all(|second| second.pace_min >= 55),
        "{settled:?}"
    );
    let expected = mean(settled.iter().map(|second| second.expected_bps as f64));
    assert!(expected >= 2_000_000.0, "{settled:?}");
}

#[test]
fn a_per_second_encoder_sheds_bandwidth_through_bits_per_frame() {
    // An encoder that budgets per second, at the nominal model: a cut of the
    // pace sheds nothing, a cut of bits per frame sheds it all.
    let mut sim = Sim::new(Encoder::PerSecond { idr: 4.0 }, 20, true);
    sim.change(6 * S, Change::Rate(3_000_000));
    sim.run(20);
    sim.dump("per_second");
    let limited = sim.span(10, 20);
    let encoder = mean(limited.iter().map(|second| f64::from(second.encoder_bps)));
    assert!(encoder <= 3_000_000.0, "{limited:?}");
    let received = mean(limited.iter().map(|second| f64::from(second.received)));
    assert!(received >= 50.0, "{limited:?}");
    assert!(
        limited.iter().all(|second| second.queue_max < ms(150)),
        "{limited:?}"
    );
}

#[test]
fn a_still_picture_never_raises() {
    let mut sim = Sim::new(Encoder::Still, 20, true);
    sim.run(20);
    sim.dump("still");
    // The first probe may only lower bits per frame; nothing raises them.
    assert!(
        sim.seconds.iter().all(|second| second.bpf <= START),
        "{:?}",
        sim.seconds
    );
}

#[test]
fn quality_cuts_to_half_its_start_then_the_pace_then_its_floor() {
    let mut sim = Sim::with(
        typical(),
        20,
        true,
        QualityPreset::Quality,
        RateModel::Nominal,
    );
    // Quality paces at 30 at most: its cut floor of 100 000 bits carries
    // 3 Mbit/s there, and 0.8 at its minimum of 8 FPS.
    sim.change(6 * S, Change::Rate(2_000_000));
    sim.change(16 * S, Change::Rate(500_000));
    sim.run(26);
    sim.dump("quality");
    let fps_cut = sim.span(9, 16);
    assert!(
        fps_cut
            .iter()
            .all(|second| (second.bpf - 100_000.0).abs() < 1.0
                && second.rate_fps.is_some_and(|fps| (8..30).contains(&fps))),
        "{fps_cut:?}"
    );
    let floor = sim.span(19, 26);
    assert!(
        floor.iter().all(|second| second.rate_fps == Some(8)
            && second.bpf < 100_000.0
            && second.bpf >= 50_000.0 - 1.0),
        "{floor:?}"
    );
    assert!(
        mean(floor.iter().map(|second| second.bpf)) < 70_000.0,
        "{floor:?}"
    );
}

#[test]
fn an_encoder_at_its_content_floor_sheds_through_the_pace_and_recovers() {
    // Frames never below 3750 bytes, 1.8 × Balanced's floor: lower bits per
    // frame shed nothing on a 1.2 Mbit/s link, so the pace carries what the
    // frames the host measured cost.
    let mut sim = Sim::new(Encoder::Floor { bytes: 3750 }, 20, true);
    sim.change(6 * S, Change::Rate(1_200_000));
    sim.change(20 * S, Change::Rate(0));
    sim.run(40);
    sim.dump("floor");
    let limited = sim.span(10, 20);
    assert!(
        limited
            .iter()
            .all(|second| second.queue_max < ms(100) && second.rate_fps.is_some()),
        "{limited:?}"
    );
    let received = mean(limited.iter().map(|second| f64::from(second.received)));
    assert!(received >= 33.0, "{limited:?}");
    // Once the link is clear, raises lift the cap and then bits per frame,
    // though the encoder sends more than it is asked for.
    let back = sim.first(20, |second| {
        second.rate_fps.is_none() && second.expected_bps >= START_BPS
    });
    assert!(
        back.is_some_and(|back| back <= 20 + 6),
        "{:?}",
        sim.span(20, 40)
    );
    let last = sim.seconds.last().copied().unwrap_or_default();
    assert!(last.bpf >= MAX - 1.0, "{last:?}");
}

#[test]
fn a_light_picture_lifts_the_pace_cap_once_the_link_clears() {
    // The picture turns still during a 500 kbit/s limit, which capped the
    // pace: a light picture never raises bits per frame, but lifts the cap.
    let mut sim = Sim::new(typical(), 20, true);
    sim.change(6 * S, Change::Rate(500_000));
    sim.change(10 * S, Change::Picture(Encoder::Still));
    sim.change(14 * S, Change::Rate(0));
    sim.run(30);
    sim.dump("light_limit");
    assert!(
        sim.span(7, 10)
            .iter()
            .any(|second| second.rate_fps.is_some()),
        "{:?}",
        sim.span(6, 14)
    );
    let clear = sim.span(15, 30);
    assert!(
        clear
            .iter()
            .all(|second| second.pace_min >= 55 && second.rate_fps.is_none()),
        "{clear:?}"
    );
    assert!(clear.iter().all(|second| second.bpf <= FLOOR + 1.0));
}

#[test]
fn a_light_picture_behind_a_queue_it_did_not_cause_keeps_its_pace() {
    for one_way in [true, false] {
        // A still picture, 144 kbit/s, behind 60 ms more toward the viewer:
        // the busy rate is its own. Cuts sized by what its frames cost lower
        // the pace a step each, the queue stays, and the baseline moves.
        let mut sim = Sim::new(Encoder::Still, 20, one_way);
        sim.change(
            8 * S,
            Change::Delay {
                forward: 70,
                reverse: 10,
            },
        );
        sim.change(
            20 * S,
            Change::Delay {
                forward: 10,
                reverse: 10,
            },
        );
        sim.run(40);
        sim.dump(if one_way {
            "light_queue"
        } else {
            "light_route"
        });
        let queued = sim.span(8, 20);
        assert!(
            queued.iter().all(|second| second.pace_min >= 40),
            "{queued:?}"
        );
        assert!(queued.iter().any(|second| second.rebase.is_some()));
        assert!(
            sim.span(12, 40)
                .iter()
                .all(|second| second.pace_min >= 55 && second.cuts <= 2),
            "{:?}",
            sim.span(8, 40)
        );
    }
}

#[test]
fn a_start_a_closed_session_lowered_climbs_back_on_a_clear_link() {
    for (case, encoder) in [
        ("remembered", typical()),
        ("remembered_still", Encoder::Still),
    ] {
        let mut sim = Sim::after_closing(encoder, 20, true, FLOOR);
        sim.run(20);
        sim.dump(case);
        let first = sim.span(0, 1)[0];
        assert!(first.bpf < 1.5 * FLOOR, "{first:?}");
        // Back at the preset's start within 5 s, a still picture's too, which
        // climbs no further: from there a light picture raises as any does.
        let back = sim.first(0, |second| second.bpf >= START - 1.0);
        assert!(back.is_some_and(|back| back < 5), "{:?}", sim.span(0, 8));
        if matches!(encoder, Encoder::Still) {
            assert!(sim.seconds.iter().all(|second| second.bpf <= START + 1.0));
        }
        assert!(sim.seconds.iter().all(|second| second.cuts == 0));
    }
}

#[test]
fn a_start_a_closed_session_lowered_on_its_slow_link_climbs_until_its_first_cut() {
    let run = |remembered: bool| {
        let mut sim = if remembered {
            Sim::after_closing(typical(), 40, true, FLOOR)
        } else {
            Sim::new(typical(), 40, true)
        };
        sim.change(0, Change::Rate(1_000_000));
        sim.run(20);
        sim.dump(if remembered {
            "slow_remembered"
        } else {
            "slow_cold"
        });
        sim
    };
    let (cold, again) = (run(false), run(true));
    // Started at the floor its last session ended at, a reconnect over the
    // same 1 Mbit/s link queues little more than its IDR's own transfer in
    // its first two seconds, where a cold start's IDR and startup second
    // queued several times as long ...
    let queued = |sim: &Sim| {
        sim.span(0, 2)
            .iter()
            .map(|second| second.queue_max)
            .max()
            .unwrap_or_default()
    };
    assert!(queued(&again) < ms(100), "{:?}", again.span(0, 4));
    assert!(queued(&cold) > ms(250), "{:?}", cold.span(0, 4));
    // ... and its first cut ends the climb back to the preset's start: from
    // there it runs as the cold start does, at the floor.
    assert!(!again.qos.restoring);
    assert!(
        again
            .span(4, 20)
            .iter()
            .all(|second| second.bpf < 1.2 * FLOOR),
        "{:?}",
        again.span(4, 20)
    );
}
