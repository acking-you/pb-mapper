use super::*;

fn video(generation: u64, frame_id: u64, keyframe: bool, received_at: Instant) -> VideoUnit {
    VideoUnit {
        seq: frame_id,
        generation,
        frame_id,
        codec: VideoCodec::H264,
        width: 16,
        height: 16,
        keyframe,
        duplicate: false,
        discontinuity: false,
        pts_us: 0,
        bytes: bytes::Bytes::from(vec![0; 10]),
        received_at,
    }
}

fn unit(generation: u64, frame_id: u64, len: usize) -> VideoUnit {
    VideoUnit {
        bytes: bytes::Bytes::from(vec![0; len]),
        ..video(generation, frame_id, frame_id == 1, Instant::now())
    }
}

fn pull(consumer: &VideoConsumer) -> VideoUnit {
    match consumer.next(Duration::ZERO, 1 << 20) {
        Pull::Unit(unit) => unit,
        other => panic!("expected a unit, got {other:?}"),
    }
}

#[test]
fn single_consumer_need_capacity_keeps_unit_and_close_wakes() {
    let sink = VideoSink::detached_for_test();
    let consumer = sink.attach().unwrap();
    assert_eq!(sink.attach().err(), Some(AttachError::AlreadyAttached));

    sink.push(unit(1, 1, 1000));
    sink.push(unit(1, 2, 10));
    assert!(matches!(
        consumer.next(Duration::ZERO, 999),
        Pull::NeedCapacity(1000)
    ));
    assert!(matches!(
        consumer.next(Duration::ZERO, 1000),
        Pull::Unit(VideoUnit { frame_id: 1, .. })
    ));
    assert!(matches!(
        consumer.next(Duration::ZERO, 1000),
        Pull::Unit(VideoUnit { frame_id: 2, .. })
    ));
    assert!(matches!(
        consumer.next(Duration::from_millis(5), 1000),
        Pull::Timeout
    ));

    // Detaching frees the sink for the next consumer.
    drop(consumer);
    let consumer = sink.attach().unwrap();

    // A consumer blocked in `next` returns once the sink closes, long
    // before its 5 s timeout.
    let blocked = std::thread::spawn(move || {
        let started = Instant::now();
        let pulled = consumer.next(Duration::from_secs(5), 1000);
        (pulled, started.elapsed())
    });
    std::thread::sleep(Duration::from_millis(50));
    let closed_at = Instant::now();
    sink.close();
    let (pulled, _) = blocked.join().unwrap();
    assert!(matches!(pulled, Pull::Closed));
    assert!(closed_at.elapsed() < Duration::from_secs(1));
    assert_eq!(sink.attach().err(), Some(AttachError::Closed));
}

#[test]
fn presentation_requires_handed_current_fresh_monotonic() {
    let sink = VideoSink::detached_for_test();
    let consumer = sink.attach().unwrap();
    for frame_id in 1..=3 {
        sink.push(unit(1, frame_id, 10));
    }
    let first = pull(&consumer);
    assert!(first.keyframe && first.discontinuity);
    // Never handed out.
    assert!(!consumer.presented(1, 2));
    pull(&consumer);
    pull(&consumer);
    assert!(consumer.presented(1, 2));
    // Not newer than the last accepted presentation.
    assert!(!consumer.presented(1, 2));
    assert!(!consumer.presented(1, 1));
    assert!(consumer.presented(1, 3));

    // Received longer than PRESENTED_FRESH ago.
    let mut old = unit(1, 4, 10);
    old.received_at = Instant::now()
        .checked_sub(PRESENTED_FRESH + Duration::from_millis(1))
        .unwrap();
    sink.push(old);
    pull(&consumer);
    assert!(!consumer.presented(1, 4));

    // An older generation: its frames were handed but are not current.
    sink.push(unit(1, 5, 10));
    pull(&consumer);
    sink.on_state(2, true);
    assert!(!consumer.presented(1, 5));

    // Paused: nothing is accepted, not even a frame handed just before.
    sink.push(unit(2, 1, 10));
    pull(&consumer);
    sink.pause();
    assert!(!consumer.presented(2, 1));
    sink.resume();
    assert!(consumer.presented(2, 1));
    assert!(
        sink.presented()
            .is_some_and(|p| (p.generation, p.frame_id) == (2, 1))
    );
}

/// A sink on a synthetic clock, streaming generation 1, and its consumer.
struct Clocked {
    sink: Arc<VideoSink>,
    consumer: VideoConsumer,
    start: Instant,
}
impl Clocked {
    fn new() -> Self {
        let sink = VideoSink::detached_for_test();
        let consumer = sink.attach().unwrap();
        let start = Instant::now();
        sink.on_state_at(1, true, start);
        Self {
            sink,
            consumer,
            start,
        }
    }
    fn at(&self, millis: u64) -> Instant {
        self.start + Duration::from_millis(millis)
    }
    /// A unit received at `millis`, pushed then.
    fn push(&self, frame_id: u64, keyframe: bool, millis: u64) {
        let at = self.at(millis);
        self.sink.push_at(video(1, frame_id, keyframe, at), at);
    }
    fn pull(&self, millis: u64) -> Option<VideoUnit> {
        match self.consumer.pull_at(self.at(millis), 1 << 20) {
            Some(Pull::Unit(unit)) => Some(unit),
            None => None,
            Some(other) => panic!("expected a unit, got {other:?}"),
        }
    }
    fn pulled(&self, millis: u64) -> Option<u64> {
        self.pull(millis).map(|unit| unit.frame_id)
    }
    fn presented(&self, frame_id: u64, millis: u64) -> bool {
        self.consumer.presented_at(1, frame_id, self.at(millis))
    }
    fn tick(&self, millis: u64) -> Option<u32> {
        self.sink
            .tick(self.at(millis), true, true, QualityPreset::Balanced)
    }
    /// Backlog episodes and drops, and keyframes asked for.
    fn counts(&self) -> (u64, u64) {
        let stats = self.sink.snapshot(self.start);
        (stats.backlog_drops, stats.keyframes_requested)
    }
    /// The awaited IDR, if any, was presented.
    fn live(&self) -> bool {
        self.sink.state.lock().recovery.live()
    }
}

/// A consumer that fell behind drains the queue in order while the IDR
/// asked for is on its way, instead of freezing until it lands; the IDR
/// then supersedes what is left. One request and one word to the fps cap
/// per episode.
#[test]
fn an_age_backlog_drains_while_one_idr_is_asked_for() {
    let clock = Clocked::new();

    // Streaming, with the first IDR shown.
    clock.push(1, true, 0);
    assert!(clock.pull(0).is_some_and(|unit| unit.discontinuity));
    assert!(clock.presented(1, 0));
    assert!(clock.live());

    // A burst of fresh units is not a backlog, however many.
    for frame_id in 2..=9 {
        clock.push(frame_id, false, 1000);
    }
    for frame_id in 2..=9 {
        assert_eq!(clock.pulled(1010), Some(frame_id));
    }
    assert!(clock.presented(9, 1010));

    // Within IDR_GRACE of handing out an IDR, old units wait for the
    // consumer; once it passed, a backlog episode opens at push: an IDR
    // is asked for, and the queue is kept.
    clock.push(10, true, 2000);
    assert_eq!(clock.pulled(2000), Some(10));
    assert!(clock.presented(10, 2000));
    clock.push(11, false, 2000);
    clock.push(12, false, 2000);
    clock.push(13, false, 2300);
    assert_eq!(clock.counts(), (0, 0));
    clock.push(14, false, 2600);
    assert_eq!(clock.counts(), (1, 1));
    // Units go on queueing behind it, and none asks again.
    clock.push(15, false, 2650);
    assert_eq!(clock.counts(), (1, 1));
    // The fps cap learned of it.
    assert_eq!(clock.tick(3099), Some(30));

    // The consumer drains the queue in order. Its pictures are accepted,
    // but they do not end the recovery, which waits for the IDR.
    assert_eq!(clock.pulled(3100), Some(11));
    assert!(clock.presented(11, 3100));
    assert!(!clock.live());
    clock.push(16, false, 3150);
    assert_eq!(clock.counts(), (1, 1));

    // The IDR supersedes what is left and says so, which ends the
    // episode; presenting it ends the recovery.
    clock.push(17, true, 3200);
    let idr = clock.pull(3200).unwrap();
    assert!(idr.frame_id == 17 && idr.keyframe && idr.discontinuity);
    assert_eq!(clock.pulled(3200), None);
    assert!(!clock.live());
    assert!(clock.presented(17, 3210));
    assert!(clock.live());
    // The fps cap was told once: nothing lowers it again.
    assert_eq!(clock.tick(4100), None);

    // The age rule also runs when the consumer pulls, from IDR_GRACE
    // after the IDR: a second episode and a second request, and the
    // consumer still gets the head.
    for frame_id in 18..=20 {
        clock.push(frame_id, false, 4200);
    }
    clock.push(21, false, 4790);
    assert_eq!(clock.pulled(4800), Some(18));
    assert_eq!(clock.counts(), (2, 2));
    // It ends once the head is younger than half the backlog age, so the
    // next backlog is another episode; its request waits for the
    // limiter.
    assert_eq!(clock.pulled(4800), Some(19));
    assert_eq!(clock.pulled(4800), Some(20));
    clock.push(22, false, 4800);
    clock.push(23, false, 4800);
    assert_eq!(clock.pulled(5100), Some(21));
    assert_eq!(clock.counts(), (3, 2));
}

/// The queue's bound is unchanged: past 32 units it drops to the next
/// IDR, discards predicted frames until one comes, and asks again after
/// 0.5, 1, 2, 4 and 4 s.
#[test]
fn overflow_drops_to_the_next_idr_with_limiter_backoff() {
    let clock = Clocked::new();
    clock.push(1, true, 0);
    assert!(clock.pull(0).is_some());
    assert!(clock.presented(1, 0));

    for frame_id in 2..=33 {
        clock.push(frame_id, false, 1000);
    }
    assert_eq!(clock.counts(), (0, 0));
    clock.push(34, false, 1000);
    assert_eq!(clock.counts(), (1, 1));
    assert_eq!(clock.pulled(1000), None);
    clock.push(35, false, 1050);
    assert_eq!(clock.pulled(1050), None);
    assert_eq!(clock.counts(), (1, 1));
    // The drop also capped fps.
    assert_eq!(clock.tick(1499), Some(30));
    for (quiet, due) in [
        (1499, 1500),
        (2499, 2500),
        (4499, 4500),
        (8499, 8500),
        (12_499, 12_500),
    ] {
        let (_, before) = clock.counts();
        clock.tick(quiet);
        assert_eq!(clock.counts().1, before);
        clock.tick(due);
        assert_eq!(clock.counts().1, before + 1);
    }

    clock.push(36, true, 12_600);
    let idr = clock.pull(12_600).unwrap();
    assert!(idr.frame_id == 36 && idr.discontinuity);
    assert!(!clock.live());
    assert!(clock.presented(36, 12_610));
    assert!(clock.live());
}

/// Under backlog the cap follows what the consumer takes, measured from
/// its pulls, rather than halving from what it presented: 25 fps
/// arriving, a consumer that takes one unit every 125 ms and presents it
/// 120 ms later.
#[test]
fn the_cap_follows_what_the_consumer_takes_under_backlog() {
    let clock = Clocked::new();
    let mut presenting = VecDeque::new();
    let mut caps = Vec::new();
    for millis in 0..=1500u64 {
        if millis.is_multiple_of(40) {
            clock.push(millis / 40 + 1, millis == 0, millis);
        }
        if presenting.front().is_some_and(|(_, due)| *due == millis)
            && let Some((frame_id, _)) = presenting.pop_front()
        {
            assert!(clock.presented(frame_id, millis));
        }
        if millis.is_multiple_of(125) {
            let unit = clock.pull(millis).unwrap();
            presenting.push_back((unit.frame_id, millis + 120));
        }
        if millis.is_multiple_of(250) && millis > 0 {
            caps.push(clock.tick(millis));
        }
    }
    // The consumer is judged from 500 ms, where the take opened a
    // backlog episode: presentations halve the cap, with nothing measured
    // yet. A second of busy pulls (8 a second) then takes it to 90% of
    // that, where presentations alone could only halve it again, to 15.
    assert_eq!(
        caps,
        [None, Some(30), None, None, None, Some(7)],
        "{caps:?}"
    );
}

/// What the consumer took of one picture is not held against another:
/// after a new picture size, or a new generation whether its `State` or
/// its first unit comes first, raises take full steps again instead of
/// probing just above the capacity measured before.
#[test]
fn a_new_picture_or_generation_forgets_the_capacity() {
    #[derive(Clone, Copy, Debug)]
    enum Change {
        None,
        Resize,
        State,
        Unit,
    }
    /// The consumer above until the cap is 7, for a capacity of 8 a
    /// second; then from 1510 ms an IDR with `change` and units at 8 a
    /// second, each taken at once and presented 120 ms later. The first
    /// raise after that, and when.
    fn first_raise(change: Change) -> (u64, u32) {
        let clock = Clocked::new();
        let (generation, size) = match change {
            Change::None => (1, 16),
            Change::Resize => (1, 32),
            Change::State | Change::Unit => (2, 16),
        };
        let mut presenting = VecDeque::new();
        for millis in 0..=6000u64 {
            if millis < 1510 && millis.is_multiple_of(40) {
                clock.push(millis / 40 + 1, millis == 0, millis);
            }
            if millis == 1510 && matches!(change, Change::State) {
                clock.sink.on_state_at(2, true, clock.at(millis));
            }
            let changed = millis
                .checked_sub(1510)
                .filter(|since| since.is_multiple_of(125));
            if let Some(since) = changed {
                let at = clock.at(millis);
                let mut unit = video(generation, 100 + since / 125, since == 0, at);
                (unit.width, unit.height) = (size, size);
                clock.sink.push_at(unit, at);
            }
            if presenting.front().is_some_and(|(_, _, due)| *due == millis)
                && let Some((generation, frame_id, _)) = presenting.pop_front()
            {
                clock
                    .consumer
                    .presented_at(generation, frame_id, clock.at(millis));
            }
            let pull = if millis < 1510 {
                millis.is_multiple_of(125)
            } else {
                changed.is_some()
            };
            if pull {
                let unit = clock.pull(millis).unwrap();
                presenting.push_back((unit.generation, unit.frame_id, millis + 120));
                if millis >= 1510 {
                    // It keeps up: the next pull finds nothing.
                    assert!(clock.pull(millis).is_none());
                }
            }
            if millis.is_multiple_of(250) && millis > 0 {
                let cap = clock.tick(millis);
                if millis == 1500 {
                    assert_eq!(cap, Some(7), "{change:?}");
                } else if millis > 1500
                    && let Some(cap) = cap
                {
                    return (millis, cap);
                }
            }
        }
        panic!("no raise after {change:?}");
    }

    // The same picture keeps the capacity: 3 s after the queue is short,
    // a probe of a tenth of it.
    assert_eq!(first_raise(Change::None), (4750, 8));
    // Another forgets it: a full step at a ceiling of 60.
    for change in [Change::Resize, Change::State, Change::Unit] {
        assert_eq!(first_raise(change), (4750, 17), "{change:?}");
    }
}

/// A unit that both overflows the queue and finds its head too old is one
/// overflow: the queue goes, and no backlog episode opens over it.
#[test]
fn an_overflow_is_not_also_a_backlog_episode() {
    let clock = Clocked::new();
    clock.push(1, true, 0);
    assert!(clock.pull(0).is_some());
    // Within IDR_GRACE of the IDR, 32 units queue behind its decode.
    for frame_id in 2..=33 {
        clock.push(frame_id, false, 100);
    }
    assert_eq!(clock.counts(), (0, 0));
    // Past it, the next overflows with the head 500 ms old.
    clock.push(34, false, 600);
    assert_eq!(clock.counts(), (1, 1));
    assert_eq!(clock.pulled(600), None);
}

/// Which requests come while predicted frames are thrown away until the
/// next IDR: an age backlog's only while the sink itself waits for one,
/// as after an overflow; a user's never.
#[test]
fn requests_that_drop_predicted_frames_are_told_apart() {
    use KeyframeReason::{Backlog, DecoderError, Gap, Stall, User};
    let mut state = SinkState::new(Instant::now(), 60, false);
    assert!(state.wait_key);
    for (reason, discarding) in [
        (Gap, true),
        (DecoderError, true),
        (Stall, true),
        (Backlog, true),
        (User, false),
    ] {
        assert_eq!(state.discarding(reason), discarding, "{reason:?}");
    }
    state.wait_key = false;
    assert!(!state.discarding(Backlog));
    assert!(!state.discarding(User));
    assert!(state.discarding(Gap) && state.discarding(Stall));
}

/// The session streams before its consumer attaches, and the consumer's
/// decoder takes a while to start: neither is the consumer falling behind.
#[test]
fn a_starting_consumer_has_no_backlog() {
    // 60 fps from an IDR at 0 ms. The consumer attaches at `attach` ms and
    // takes the IDR, starts its decoder for `start` ms, then takes a unit
    // every 8 ms, twice the rate. Returns the backlog drops, and what the
    // ticks up to 1 s capped.
    fn run(attach: u64, start: u64) -> (u64, Vec<Option<u32>>) {
        let sink = VideoSink::detached_for_test();
        let begin = Instant::now();
        let at = |millis: u64| begin + Duration::from_millis(millis);
        sink.on_state_at(1, true, at(0));
        let mut consumer = None;
        let mut caps = Vec::new();
        for millis in 0..=1000u64 {
            if millis.is_multiple_of(16) {
                let frame_id = millis / 16 + 1;
                sink.push_at(video(1, frame_id, frame_id == 1, at(millis)), at(millis));
            }
            if millis == attach {
                let attached = sink.attach().unwrap();
                assert!(attached.pull_at(at(millis), 1 << 20).is_some());
                consumer = Some(attached);
            } else if let Some(consumer) = &consumer
                && millis >= attach + start
                && (millis - attach - start).is_multiple_of(8)
            {
                consumer.pull_at(at(millis), 1 << 20);
            }
            if millis.is_multiple_of(250) && millis > 0 {
                caps.push(sink.tick(at(millis), true, true, QualityPreset::Balanced));
            }
        }
        (sink.snapshot(begin).backlog_drops, caps)
    }

    // Attached 450 ms late behind 28 units, none dropped for their age;
    // they are still queued on two ticks while it catches up.
    assert_eq!(run(450, 60), (0, vec![None; 4]));
    // A decoder starting for 350 ms overflows the queue late in its grace.
    assert_eq!(run(200, 350), (1, vec![None; 4]));
}
