//! The credit window and the controller: what a clamped or blocked window does, and what reaches the QoS.
use super::*;

/// What the controller and the ledger read: the queue delay, the ack queue,
/// and with arrival times the median queue on the way back.
fn read_queues(session: &Session, now: Instant) -> (Option<u32>, Duration, Option<Duration>) {
    let (delay, base) = {
        let qos = session.qos.lock();
        (qos.view(now).delay_ms, qos.base_rtt().unwrap_or_default())
    };
    let mut credit = session.credit.lock();
    let reverse = credit.one_way_queues(now).and_then(|(_, reverse)| reverse);
    (delay, credit.ack_queue(base, now), reverse)
}

/// A clamped window that refuses a unit, with no IDR in flight, marks the
/// session blocked; the next receipt hands that to the controller and clears
/// it. A window that is only full, unclamped, marks nothing.
#[test]
fn a_clamped_window_that_refuses_a_unit_blocks_until_the_next_receipt() {
    let session = session_listing(&[]);
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    const UNIT: usize = 5 * 1024;
    // A 20 ms base.
    session.qos.lock().probe_sent(1, t0, false);
    session
        .handle(
            ViewerMessage::ProbeEcho {
                nonce: 1,
                at_us: None,
            },
            at(20),
        )
        .unwrap();
    // A full window, unclamped: nothing is blocked.
    let mut booked = Vec::new();
    while session.admissible(UNIT, false, at(30)) {
        booked.push(session.credit.lock().book(UNIT, false, at(30)));
    }
    assert!(!booked.is_empty());
    assert!(!session.blocked.load(Ordering::Acquire));
    for seq in booked.drain(..) {
        session
            .handle(ViewerMessage::Received { seq, at_us: None }, at(50))
            .unwrap();
    }
    // Receipts 170 ms after their units for longer than a delivery window:
    // a 150 ms ack queue, and a window that follows the delivery rate.
    let mut last = at(50);
    for n in 0..30 {
        let sent = 100 + n * 20;
        let seq = session.credit.lock().book(UNIT, false, at(sent));
        last = at(sent + 170);
        session
            .handle(ViewerMessage::Received { seq, at_us: None }, last)
            .unwrap();
    }
    while session.admissible(UNIT, false, last) {
        booked.push(session.credit.lock().book(UNIT, false, last));
    }
    assert!(session.blocked.load(Ordering::Acquire));
    // The next receipt takes it.
    let seq = booked.first().copied().unwrap();
    session
        .handle(ViewerMessage::Received { seq, at_us: None }, last)
        .unwrap();
    assert!(!session.blocked.load(Ordering::Acquire));
    // Waiting behind an IDR in flight is not congestion.
    let idr = session.credit.lock().book(64 * UNIT, true, last);
    while session.admissible(UNIT, false, last) {
        session.credit.lock().book(UNIT, false, last);
    }
    assert!(!session.blocked.load(Ordering::Acquire));
    assert!(idr > seq);
}

/// B-recv hands `blocked` to the receipts' controller with each receipt: a
/// standing queue of about 20 ms, under `QUEUE_HIGH`, cuts only when a
/// clamped window refused a unit since the last receipt.
#[test]
fn a_blocked_window_makes_a_small_queue_cut() {
    let cuts = |blocked: bool| {
        let session = session_listing(&[]);
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        // A 20 ms base, past the startup cap: Balanced at 60.
        session.qos.lock().probe_sent(1, at(1100), false);
        session
            .handle(
                ViewerMessage::ProbeEcho {
                    nonce: 1,
                    at_us: None,
                },
                at(1120),
            )
            .unwrap();
        // 4250 bytes every 17 ms, each 57 ms from its write to its receipt:
        // 2 Mbit/s, and 20 ms of queue once its own transfer is taken off.
        let mut last = at(1200);
        for n in 0..40 {
            let sent = 1200 + 17 * n;
            let seq = session.credit.lock().book(4250, false, at(sent));
            session.blocked.store(blocked, Ordering::Release);
            last = at(sent + 57);
            session
                .handle(ViewerMessage::Received { seq, at_us: None }, last)
                .unwrap();
        }
        session.qos.lock().receipt_view(last).cuts
    };
    assert_eq!(cuts(false), 0);
    assert_eq!(cuts(true), 1);
}

/// Thread C's cap at its encoder's throughput reaches the controller at its
/// next update, the QoS tick's included: the pace it expects, reports and
/// sizes the credit window by takes it, while the pace thread C is asked
/// for, and the preset's least pace below which C never caps, are published
/// as before.
#[test]
fn the_encoder_cap_reaches_the_controller_at_its_next_update() {
    let session = session_listing(&[]);
    let now = Instant::now() + crate::qos::STARTUP_HOLD + Duration::from_millis(100);
    session.tick(now);
    let targets = &session.shared.targets;
    // Balanced at 60 starts at 45, and goes no lower than 10.
    assert_eq!(targets.pace_fps.load(Ordering::Acquire), 45);
    assert_eq!(targets.min_fps.load(Ordering::Acquire), 10);
    session.shared.encoder_cap.store(30, Ordering::Release);
    assert_eq!(session.qos.lock().pace_fps(now), 45);
    session.tick(now);
    let view = session.qos.lock().view(now);
    assert_eq!((view.pace_fps, view.encoder_cap), (30, Some(30)));
    assert_eq!(targets.pace_fps.load(Ordering::Acquire), 45);
    session.shared.encoder_cap.store(0, Ordering::Release);
    session.tick(now);
    assert_eq!(session.qos.lock().pace_fps(now), 45);
}

/// Only a session its transport ended leaves its rate for the next: not one
/// still running, and not one the host ended, though its transport closes
/// after the host's decision. The record is the session's bits per frame at
/// 1080p under its preset, the preset it ended on.
#[test]
fn only_a_transport_end_leaves_a_closing_rate() {
    let t0 = Instant::now();
    let closed = session_listing(&[]);
    assert_eq!(closed.closing_rate(t0), None);
    closed.update_qos(t0, |qos| {
        qos.set_preset(QualityPreset::Smooth, t0, Default::default());
    });
    closed.close();
    let record = closed.closing_rate(t0).unwrap();
    assert_eq!(
        (record.preset, record.ended),
        (QualityPreset::Smooth, t0),
        "{record:?}"
    );
    // Smooth's start, at the viewer's 4K bounds and back.
    assert!((record.bpf - 50_000.0).abs() < 1e-6, "{record:?}");
    let ended = session_listing(&[]);
    ended.end(StopReason::HostEnded, stop_message(StopReason::HostEnded));
    ended.close();
    assert_eq!(ended.closing_rate(t0), None);
}

/// A rebase the receipts made reaches the credit ledger through B-recv: the
/// longer route is no ack queue, and the window's time covers it.
#[test]
fn a_rebase_reaches_the_credit_ledger() {
    let session = session_listing(&[]);
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    let base = Duration::from_millis(20);
    session.qos.lock().probe_sent(1, at(1100), false);
    session
        .handle(
            ViewerMessage::ProbeEcho {
                nonce: 1,
                at_us: None,
            },
            at(1120),
        )
        .unwrap();
    // Every unit 120 ms later than the base, sized as the controller asks:
    // the cuts change nothing, and the receipts rebase.
    let mut last = at(1200);
    for n in 0..400 {
        let sent = at(1200 + 17 * n);
        let bytes = (session.qos.lock().expected_bps(sent) / 60 / 8) as usize;
        let seq = session.credit.lock().book(bytes, false, sent);
        last = sent + Duration::from_millis(140);
        session
            .handle(ViewerMessage::Received { seq, at_us: None }, last)
            .unwrap();
        if session.qos.lock().rebase_offset() > Duration::ZERO {
            break;
        }
    }
    let rebase = session.qos.lock().rebase_offset();
    assert!(rebase >= Duration::from_millis(80), "{rebase:?}");
    assert_eq!(
        session.credit.lock().ack_queue(base, last),
        Duration::from_millis(120) - rebase
    );
}

/// B-recv hands a viewer's arrival times to the controller and the ledger
/// when both ends listed `arrival_time`: 300 ms held on the viewer's uplink
/// lengthens every round trip, which a session without them reads as a
/// 300 ms queue, and moves neither the delay nor the ack queue, while the
/// way back shows it. A new path, and a resume, forget the one-way minima.
#[test]
fn arrival_times_reach_the_controller_and_a_new_path_forgets_them() {
    let one_way = session_listing(&[CAPABILITY_ARRIVAL_TIME]);
    let rtt = session_listing(&[]);
    // After the sessions began: the host times its sends from then.
    let t0 = Instant::now();
    let ms = Duration::from_millis;
    let mut now = t0;
    for session in [&one_way, &rtt] {
        answer(session, t0, 0, 6, 10, 10);
        now = answer(session, t0, 3_000, 6, 10, 310);
    }
    assert_eq!(read_queues(&rtt, now), (Some(300), ms(300), None));
    assert_eq!(read_queues(&one_way, now), (Some(0), ms(0), Some(ms(300))));

    // A new path: the queue the uplink still holds is the new least.
    one_way
        .handle(
            ViewerMessage::Path {
                route: Route::Direct,
            },
            now,
        )
        .unwrap();
    assert_eq!(read_queues(&one_way, now).2, None);
    let now = answer(&one_way, t0, 6_000, 3, 10, 310);
    assert_eq!(read_queues(&one_way, now).2, Some(ms(0)));
    // It drains, then queues again; a resume forgets that too.
    answer(&one_way, t0, 7_500, 3, 10, 10);
    let now = answer(&one_way, t0, 9_000, 3, 10, 310);
    assert_eq!(read_queues(&one_way, now).2, Some(ms(300)));
    one_way.handle(ViewerMessage::Resume {}, now).unwrap();
    assert_eq!(read_queues(&one_way, now).2, None);

    // On a 2 ms path, shorter than the RTT floor, 154 ms queued toward the
    // viewer reads as the round trip read it: the floor hides as much of it
    // from the arrival times.
    let one_way = session_listing(&[CAPABILITY_ARRIVAL_TIME]);
    let rtt = session_listing(&[]);
    let t0 = Instant::now();
    let mut now = t0;
    for session in [&one_way, &rtt] {
        answer(session, t0, 0, 6, 1, 1);
        now = answer(session, t0, 3_000, 6, 155, 1);
    }
    assert_eq!(read_queues(&rtt, now), (Some(146), ms(146), None));
    assert_eq!(
        read_queues(&one_way, now),
        (Some(146), ms(146), Some(ms(0)))
    );
}
