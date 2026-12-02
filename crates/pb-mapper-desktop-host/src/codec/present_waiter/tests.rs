use super::*;
use crate::scheduler::{Waiter, Wake};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    thread::ThreadId,
};

/// What the stub display does next.
enum Event {
    Present(u32),
    /// A present whose conversion takes this long.
    Slow(u32, Duration),
    Pointer,
    Fail,
}

/// What the stub saw: the thread it started and was dropped on, and
/// each look's wait, logged as the look begins.
#[derive(Default)]
struct Log {
    started: Option<ThreadId>,
    looks: Vec<Duration>,
    dropped: Option<ThreadId>,
}

/// A display whose presents a test sends, a look waiting at most `MS`
/// for each; a present is converted by writing its number into the
/// target, and a held picture folds into the next by going before it.
struct Stub<const MS: u64> {
    events: mpsc::Receiver<Event>,
    log: Arc<Mutex<Log>>,
    fail_start: bool,
}
impl<const MS: u64> PresentSource for Stub<MS> {
    type Target = Vec<u32>;
    type Picture = Vec<u32>;
    const WAIT: Duration = Duration::from_millis(MS);
    const ASKED_WITHIN: Duration = Duration::from_millis(MS * 8);
    fn start(&mut self) -> Result<()> {
        self.log.lock().started = Some(std::thread::current().id());
        if self.fail_start {
            return Err(error("no desktop"));
        }
        Ok(())
    }
    fn next(
        &mut self,
        wait: Duration,
        take: impl FnOnce() -> Option<Vec<u32>>,
    ) -> Result<Option<Vec<u32>>> {
        self.log.lock().looks.push(wait);
        let (present, converting) = match self.events.recv_timeout(wait) {
            Ok(Event::Present(n)) => (n, Duration::ZERO),
            Ok(Event::Slow(n, converting)) => (n, converting),
            Ok(Event::Pointer) | Err(mpsc::RecvTimeoutError::Timeout) => return Ok(None),
            Ok(Event::Fail) => return Err(error("access lost")),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                std::thread::sleep(wait);
                return Ok(None);
            }
        };
        let mut target = take().ok_or_else(|| error("armed without a target"))?;
        std::thread::sleep(converting);
        target.push(present);
        Ok(Some(target))
    }
    fn fold(older: Vec<u32>, newer: &mut Vec<u32>) {
        newer.splice(0..0, older);
    }
}
impl<const MS: u64> Drop for Stub<MS> {
    fn drop(&mut self) {
        self.log.lock().dropped = Some(std::thread::current().id());
    }
}

struct Rig<const MS: u64> {
    waiter: PresentWaiter<Stub<MS>>,
    display: mpsc::Sender<Event>,
    log: Arc<Mutex<Log>>,
    woken: Waiter,
    /// Before anything was published: thread C taking a picture as of
    /// then takes it the moment its publish woke it.
    start: Instant,
}
impl<const MS: u64> Rig<MS> {
    fn new(fail_start: bool) -> Self {
        let start = Instant::now();
        let (display, events) = mpsc::channel();
        let log = Arc::new(Mutex::new(Log::default()));
        let wake = Wake::new();
        let woken = Waiter::new(&wake).unwrap();
        let stub = Stub {
            events,
            log: log.clone(),
            fail_start,
        };
        let waiter = PresentWaiter::spawn("present-waiter-test", stub, Waker(wake)).unwrap();
        Self {
            waiter,
            display,
            log,
            woken,
            start,
        }
    }
    fn looks(&self) -> usize {
        self.log.lock().looks.len()
    }
    fn parks(&self) -> u64 {
        self.waiter.shared.state.lock().parks
    }
    /// What thread C takes as its publish wakes it.
    fn take(&mut self) -> Option<Vec<u32>> {
        self.waiter.next_picture(self.start, LOOK)
    }
}
const LOOK: Duration = Duration::from_secs(1);
fn soon() -> Instant {
    Instant::now() + Duration::from_secs(5)
}
/// Wait for `done`, which another thread makes true.
fn until(done: impl Fn() -> bool) {
    let deadline = soon();
    while !done() {
        assert!(Instant::now() < deadline, "timed out");
        std::thread::yield_now();
    }
}
/// A target, counting how many were made.
fn target(made: &mut u32) -> impl FnOnce() -> Result<Option<Vec<u32>>> + '_ {
    move || {
        *made += 1;
        Ok(Some(Vec::new()))
    }
}

/// Unarmed, the thread never looks, and a present waits; armed, its
/// first look takes that present at once, converts it into the target
/// thread C handed over, publishes it, disarms and wakes thread C. Each
/// picture takes a new target; none is made while one waits, nor while
/// a picture waits to be taken, and an empty pool leaves it unarmed.
#[test]
fn an_armed_thread_publishes_the_next_present_and_wakes_thread_c() {
    let mut rig = Rig::<16>::new(false);
    rig.display.send(Event::Present(1)).unwrap();
    until(|| rig.parks() > 0);
    assert_eq!(rig.looks(), 0, "unarmed, it never looks");
    assert!(rig.take().is_none());
    assert_eq!(rig.waiter.status(), Status::default());

    let mut made = 0;
    assert_eq!(
        rig.waiter.arm(false, target(&mut made)).unwrap(),
        Arm::Armed
    );
    assert!(rig.woken.wait(soon()).unwrap());
    let status = rig.waiter.status();
    assert!(status.published && status.armed.is_none());
    assert_eq!(rig.waiter.peek(Vec::clone), Some(vec![1]));
    assert_eq!(rig.log.lock().looks, [Duration::ZERO]);
    assert_eq!(
        rig.waiter.arm(false, target(&mut made)).unwrap(),
        Arm::Published
    );
    assert_eq!(made, 1);
    assert_eq!(rig.take(), Some(vec![1]));
    assert!(!rig.waiter.status().published);
    rig.waiter.failed().unwrap();

    assert_eq!(
        rig.waiter.arm(false, target(&mut made)).unwrap(),
        Arm::Armed
    );
    assert_eq!(
        rig.waiter.arm(false, target(&mut made)).unwrap(),
        Arm::Armed
    );
    assert_eq!(made, 2);
    rig.display.send(Event::Present(2)).unwrap();
    assert!(rig.woken.wait(soon()).unwrap());
    assert_eq!(rig.take(), Some(vec![2]));
    assert_eq!(rig.waiter.arm(false, || Ok(None)).unwrap(), Arm::Empty);
    assert_eq!(rig.waiter.status().armed, None);
}

/// A look that finds nothing new, or only the pointer, marks the thread
/// idle and publishes nothing, and wakes thread C only when asked to.
/// Disarmed, the thread ends the look under way and looks no more; a
/// new arming looks at once again.
#[test]
fn a_look_that_finds_nothing_marks_the_thread_idle_and_answers_only_when_asked() {
    let mut rig = Rig::<5_000>::new(false);
    let mut made = 0;
    rig.display.send(Event::Pointer).unwrap();
    until(|| rig.parks() > 0);
    rig.waiter.arm(false, target(&mut made)).unwrap();
    until(|| rig.waiter.status().idle);
    let status = rig.waiter.status();
    assert!(!status.published && status.armed.is_some());
    assert!(!rig.woken.wait(Instant::now()).unwrap(), "nobody asked");
    // Armed on, it waits a whole look at a time.
    until(|| rig.looks() == 2);
    assert_eq!(
        rig.log.lock().looks,
        [Duration::ZERO, Duration::from_secs(5)]
    );

    rig.waiter.disarm();
    assert_eq!(rig.waiter.status(), Status::default());
    rig.display.send(Event::Pointer).unwrap();
    until(|| rig.parks() > 1);
    assert_eq!(rig.looks(), 2, "disarmed, it looks no more");

    // Asked for the answer, the new arming's first look wakes thread C.
    rig.waiter.arm(true, target(&mut made)).unwrap();
    assert!(rig.woken.wait(soon()).unwrap());
    assert!(rig.waiter.status().idle);
    assert_eq!(rig.log.lock().looks.get(2), Some(&Duration::ZERO));
    assert_eq!(made, 1, "the target waits for the next picture");
    rig.display.send(Event::Present(7)).unwrap();
    assert!(rig.woken.wait(soon()).unwrap());
    assert_eq!(rig.take(), Some(vec![7]));
}

/// A present found by the look under way when thread C disarmed the
/// thread is still converted and published rather than lost: the
/// display shows it, and no later look would find it again.
#[test]
fn a_present_found_after_a_disarm_is_still_published() {
    let mut rig = Rig::<5_000>::new(false);
    let mut made = 0;
    rig.waiter.arm(false, target(&mut made)).unwrap();
    until(|| rig.looks() == 2);
    rig.waiter.disarm();
    rig.display.send(Event::Present(3)).unwrap();
    assert!(rig.woken.wait(soon()).unwrap());
    assert_eq!(rig.take(), Some(vec![3]));
    assert_eq!(made, 1);
}

/// A picture that waited `FRESH_FOR` before thread C takes it (skipped
/// ticks, a pause) is held back while the thread, armed again, looks
/// past it: with nothing newer it goes once that look answers, and a
/// newer present goes instead, carrying the held picture's presents.
#[test]
fn a_picture_that_waited_goes_only_once_the_thread_looked_past_it() {
    /// Arm the thread, and take the present it publishes `FRESH_FOR`
    /// after the wake.
    fn stale(rig: &mut Rig<5_000>, made: &mut u32, present: u32) {
        rig.waiter.arm(false, target(made)).unwrap();
        rig.display.send(Event::Present(present)).unwrap();
        assert!(rig.woken.wait(soon()).unwrap());
        let late = Instant::now() + FRESH_FOR;
        assert_eq!(rig.waiter.next_picture(late, LOOK), None);
        let status = rig.waiter.status();
        assert!(status.held && !status.published && status.armed.is_none());
        // Unarmed, nothing answers.
        assert_eq!(rig.waiter.next_picture(late + LOOK, LOOK), None);
    }
    let mut rig = Rig::<5_000>::new(false);
    let mut made = 0;

    // Nothing newer: the look's answer wakes thread C, which takes the
    // held picture, then nothing.
    stale(&mut rig, &mut made, 1);
    rig.waiter.arm(true, target(&mut made)).unwrap();
    assert!(rig.woken.wait(soon()).unwrap());
    let status = rig.waiter.status();
    assert!(status.held && status.idle && !status.published);
    // The picture thread C would take next, without taking it.
    assert_eq!(rig.waiter.peek(Vec::clone), Some(vec![1]));
    assert_eq!(rig.take(), Some(vec![1]));
    assert_eq!(rig.take(), None);
    assert!(!rig.waiter.status().held);
    assert_eq!(rig.waiter.peek(Vec::clone), None);

    // A newer present came meanwhile: the look takes it at once, and it
    // goes in the held one's place, however late it is taken.
    rig.waiter.disarm();
    stale(&mut rig, &mut made, 2);
    rig.display.send(Event::Present(3)).unwrap();
    rig.waiter.arm(true, target(&mut made)).unwrap();
    assert!(rig.woken.wait(soon()).unwrap());
    let late = Instant::now() + FRESH_FOR;
    assert_eq!(rig.waiter.next_picture(late, LOOK), Some(vec![2, 3]));
    assert_eq!(rig.waiter.status(), Status::default());

    // A held picture the thread cannot look past goes as it is.
    stale(&mut rig, &mut made, 4);
    assert_eq!(rig.waiter.take_held(), Some(vec![4]));
    assert!(!rig.waiter.status().held);
}

/// A present the thread found and is converting keeps a due repeat
/// waiting: the thread is no longer idle, and `look` counts from the
/// conversion's start, not from the arming long before. No second
/// target is handed to a thread converting into its own.
#[test]
fn a_due_repeat_waits_for_the_present_the_thread_is_converting() {
    let mut rig = Rig::<5_000>::new(false);
    let mut made = 0;
    rig.waiter.arm(false, target(&mut made)).unwrap();
    until(|| rig.waiter.status().idle);
    let armed = rig.waiter.status().armed.unwrap();
    until(|| rig.looks() == 2);
    let look = Duration::from_millis(200);
    let converting = Instant::now();
    rig.display
        .send(Event::Slow(5, Duration::from_millis(500)))
        .unwrap();
    until(|| !rig.waiter.status().idle);
    let status = rig.waiter.status();
    let since = status.armed.unwrap();
    assert!(since > armed && since >= converting, "{status:?}");
    assert!(!status.answered(since, look));
    let repeat = Idle {
        waiting: None,
        status,
        created: armed,
        last_submit: Some(armed),
        keyframe: true,
        look,
        repeats: Repeats::default(),
    };
    assert!(repeat.repeat_due(since) && !repeat.repeat_now(since));
    assert_eq!(repeat.until(since, None), Some(since + look));
    // Asked again meanwhile, it is armed, with no new target.
    assert_eq!(rig.waiter.arm(true, || Ok(None)).unwrap(), Arm::Armed);
    assert!(rig.woken.wait(soon()).unwrap());
    assert_eq!(rig.take(), Some(vec![5]));
    assert_eq!(made, 1);
}

/// An armed thread that thread C does not ask again within its
/// source's `ASKED_WITHIN` stops looking, as when its caller went or
/// paused without saying so; the next arming looks at once again.
#[test]
fn an_armed_thread_not_asked_again_stops_looking() {
    let rig = Rig::<16>::new(false);
    let mut made = 0;
    until(|| rig.parks() > 0);
    rig.waiter.arm(false, target(&mut made)).unwrap();
    until(|| rig.looks() >= 2);
    until(|| rig.parks() > 1);
    assert_eq!(rig.waiter.status(), Status::default());
    let looks = rig.looks();
    assert!(
        looks as u128 <= 2 + Stub::<16>::ASKED_WITHIN.as_millis() / 16,
        "{looks}"
    );
    rig.waiter.arm(false, target(&mut made)).unwrap();
    until(|| rig.looks() > looks);
    assert_eq!(rig.log.lock().looks.get(looks), Some(&Duration::ZERO));
    assert_eq!(made, 1);
}

/// A thread kept armed after each of its looks (thread C sending a
/// burst of refinement repeats) goes on looking well past its source's
/// `ASKED_WITHIN`, and stops on its own once nothing asks it again.
/// Unarmed, keeping it armed arms nothing.
#[test]
fn an_armed_thread_kept_armed_goes_on_looking() {
    let rig = Rig::<32>::new(false);
    let mut made = 0;
    until(|| rig.parks() > 0);
    rig.waiter.keep_armed();
    assert_eq!(rig.waiter.status(), Status::default());
    rig.waiter.arm(false, target(&mut made)).unwrap();
    let armed = rig.waiter.status().armed;
    assert!(armed.is_some());
    // Twice the looks that `ASKED_WITHIN` allows unasked.
    let past = 2 * (2 + Stub::<32>::ASKED_WITHIN.as_millis() / 32) as usize;
    while rig.looks() < past {
        let looks = rig.looks();
        rig.waiter.keep_armed();
        until(|| rig.looks() > looks);
        assert_eq!(rig.waiter.status().armed, armed);
    }
    until(|| rig.waiter.status().armed.is_none());
    assert_eq!(made, 1);
}

/// A failure is published and wakes thread C, ends the thread, and
/// fails every later call; a source that cannot start fails at once,
/// unarmed.
#[test]
fn a_failure_is_published_once_and_every_later_call_fails() {
    let rig = Rig::<16>::new(false);
    let mut made = 0;
    rig.waiter.arm(false, target(&mut made)).unwrap();
    rig.display.send(Event::Fail).unwrap();
    assert!(rig.woken.wait(soon()).unwrap());
    assert!(rig.waiter.status().published);
    assert_eq!(rig.waiter.failed().unwrap_err().to_string(), "access lost");
    assert!(rig.waiter.failed().is_err());
    assert_eq!(
        rig.waiter.arm(false, target(&mut made)).unwrap(),
        Arm::Published
    );
    until(|| rig.log.lock().dropped.is_some());

    let unstarted = Rig::<16>::new(true);
    assert!(unstarted.woken.wait(soon()).unwrap());
    assert_eq!(
        unstarted.waiter.failed().unwrap_err().to_string(),
        "no desktop"
    );
    assert_eq!(unstarted.looks(), 0);
}

/// Dropping the waiter stops its thread, armed or not, and joins it:
/// its source is dropped on that thread before the drop returns.
#[test]
fn dropping_the_waiter_stops_and_joins_its_thread() {
    for armed in [false, true] {
        let rig = Rig::<16>::new(false);
        until(|| rig.parks() > 0);
        if armed {
            let mut made = 0;
            rig.waiter.arm(false, target(&mut made)).unwrap();
            until(|| rig.looks() >= 2);
        }
        drop(rig.waiter);
        let log = rig.log.lock();
        let ran = log.started.unwrap();
        assert_eq!(log.dropped, Some(ran), "joined, its source dropped on it");
        assert_ne!(ran, std::thread::current().id());
    }
}

/// A target, a picture, or a picture held back, left with the waiter
/// goes with it.
#[test]
fn what_waits_with_the_waiter_goes_with_it() {
    struct Counted(Arc<AtomicBool>);
    impl Drop for Counted {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    /// Converts a present at its first look when `publish`, and finds
    /// nothing otherwise.
    struct Holder {
        publish: bool,
    }
    impl PresentSource for Holder {
        type Target = Counted;
        type Picture = Counted;
        const WAIT: Duration = Duration::from_millis(1);
        fn start(&mut self) -> Result<()> {
            Ok(())
        }
        fn next(
            &mut self,
            wait: Duration,
            take: impl FnOnce() -> Option<Counted>,
        ) -> Result<Option<Counted>> {
            if std::mem::take(&mut self.publish) {
                return Ok(take());
            }
            std::thread::sleep(wait);
            Ok(None)
        }
        fn fold(_: Counted, _: &mut Counted) {}
    }
    for (publish, hold) in [(true, false), (true, true), (false, false)] {
        let wake = Wake::new();
        let woken = Waiter::new(&wake).unwrap();
        let mut waiter =
            PresentWaiter::spawn("present-waiter-test", Holder { publish }, Waker(wake)).unwrap();
        let dropped = Arc::new(AtomicBool::new(false));
        // Asked for the look's answer: woken for the picture, or for
        // the look that found nothing with the target waiting.
        let arm = waiter.arm(true, || Ok(Some(Counted(dropped.clone()))));
        assert_eq!(arm.unwrap(), Arm::Armed);
        assert!(woken.wait(soon()).unwrap());
        assert_eq!(waiter.status().published, publish);
        if hold {
            let late = Instant::now() + FRESH_FOR;
            assert!(waiter.next_picture(late, LOOK).is_none());
            assert!(waiter.status().held);
        }
        assert!(!dropped.load(Ordering::SeqCst));
        drop(waiter);
        assert!(
            dropped.load(Ordering::SeqCst),
            "publish={publish} hold={hold}"
        );
    }
}

/// Thread C's rule for when it needs the source: never `None` while
/// nothing can be done at its tick, so it never spins, and never later
/// than the wake, the liveness repeat or a keyframe it waits for.
#[test]
fn thread_c_comes_back_at_the_tick_only_when_there_is_something_to_do() {
    let t0 = Instant::now();
    let ms = Duration::from_millis;
    let look = ms(32);
    let armed = Status {
        armed: Some(t0 + ms(330)),
        ..Status::default()
    };
    let base = Idle {
        waiting: None,
        status: armed,
        created: t0,
        last_submit: Some(t0 + ms(90)),
        keyframe: false,
        look,
        repeats: Repeats::default(),
    };
    let at = |idle: Idle, now: Duration| idle.until(t0 + now, None);

    // An encoder without an input request: a poll until it asks, then
    // at once.
    let waiting = |requested| Idle {
        waiting: Some((t0 + ms(120), requested)),
        ..base
    };
    assert_eq!(at(waiting(false), ms(120)), Some(t0 + ms(120) + DRAIN_POLL));
    assert_eq!(at(waiting(true), ms(121)), Some(t0 + ms(120)));
    // Something to take, or an unarmed thread to arm: the tick.
    let published = Status {
        published: true,
        ..armed
    };
    let with = |status| Idle { status, ..base };
    assert_eq!(at(with(published), ms(120)), None);
    assert_eq!(at(with(Status::default()), ms(120)), None);
    // Armed before the first picture: the first picture's deadline.
    let first = Idle {
        last_submit: None,
        keyframe: true,
        ..base
    };
    assert_eq!(at(first, ms(120)), Some(t0 + FIRST_SUBMIT_WAIT));
    assert!(!first.repeat_now(t0 + ms(5_000)));
    // Armed, nothing due: liveness, or a keyframe due sooner.
    assert_eq!(at(base, ms(120)), Some(t0 + ms(90) + LIVENESS_INTERVAL));
    assert_eq!(
        base.until(t0 + ms(120), Some(t0 + ms(150))),
        Some(t0 + ms(150))
    );
    assert!(!base.repeat_due(t0 + ms(120)));
    // A repeat due: the look's answer first, `look` after the arming at
    // the latest.
    let due = ms(90) + LIVENESS_INTERVAL;
    assert!(base.repeat_due(t0 + due) && !base.repeat_now(t0 + due));
    assert_eq!(at(base, due), Some(t0 + ms(330) + look));
    assert!(base.repeat_now(t0 + ms(330) + look));
    assert_eq!(at(base, ms(330) + look), None);
    let idle = Status {
        idle: true,
        ..armed
    };
    assert!(with(idle).repeat_now(t0 + due));
    assert_eq!(at(with(idle), due), None);
    // A keyframe asked for is a repeat due now.
    let keyframe = Idle {
        keyframe: true,
        ..base
    };
    assert_eq!(at(keyframe, ms(120)), Some(t0 + ms(330) + look));
    let answered = Idle {
        status: idle,
        ..keyframe
    };
    assert_eq!(at(answered, ms(120)), None);
    // A picture held back waits for the look's answer as a repeat
    // does, before the first picture too, and goes instead of one.
    let held = Status {
        held: true,
        ..armed
    };
    for last_submit in [None, Some(t0 + ms(90))] {
        let rule = Idle {
            status: held,
            last_submit,
            ..keyframe
        };
        assert!(rule.wants_answer(t0 + ms(120)));
        assert_eq!(at(rule, ms(120)), Some(t0 + ms(330) + look));
        assert_eq!(at(rule, ms(330) + look), None);
        assert!(!rule.repeat_now(t0 + ms(330) + look));
    }
    assert_eq!(at(with(Status { idle: true, ..held }), ms(120)), None);
    assert!(!base.refines(t0 + ms(330) + look));
    // Whatever the state, a refinement burst due or not, `None` leaves
    // something to do at the tick, and an instant already past never
    // comes without it.
    let statuses = [Status::default(), armed, published, idle]
        .map(|status| [false, true].map(|held| Status { held, ..status }));
    let mut refining = Repeats::new(true, 4_000_000, 60, 60);
    refining.fresh(t0 + ms(80));
    refining.output(1, false, false, 100_000, None);
    for status in statuses.into_iter().flatten() {
        for last_submit in [None, Some(t0 + ms(90))] {
            for keyframe in [false, true] {
                for repeats in [Repeats::default(), refining] {
                    let rule = Idle {
                        status,
                        last_submit,
                        keyframe,
                        repeats,
                        ..base
                    };
                    for now in [ms(95), ms(120), due, ms(290), ms(330) + look, ms(400)] {
                        let now = t0 + now;
                        let something = status.published
                            || status.armed.is_none()
                            || rule.repeat_now(now)
                            || (status.held && status.answered(now, look));
                        match rule.until(now, None) {
                            None => assert!(something, "{rule:?} at {now:?}"),
                            Some(until) => assert!(until > now || something, "{rule:?}"),
                        }
                    }
                }
            }
        }
    }
}

/// A refinement burst's repeat is due at its own time, before
/// liveness: thread C comes back for it, it waits for the thread's
/// look as any repeat does, and it refines, leaving the tick armed;
/// a keyframe asked for goes instead, and spends the tick.
#[test]
fn a_refinement_repeat_comes_before_liveness_and_leaves_the_tick_armed() {
    use crate::codec::refine::REFINE_AFTER;
    let t0 = Instant::now();
    let ms = Duration::from_millis;
    let look = ms(32);
    // A unit that filled its budget, submitted at t0.
    let mut repeats = Repeats::new(true, 4_000_000, 60, 60);
    repeats.fresh(t0);
    repeats.output(1, false, false, 100_000, None);
    let idle = Status {
        armed: Some(t0 + ms(17)),
        idle: true,
        ..Status::default()
    };
    let rule = Idle {
        waiting: None,
        status: idle,
        created: t0,
        last_submit: Some(t0),
        keyframe: false,
        look,
        repeats,
    };
    let refine = t0 + REFINE_AFTER;
    assert_eq!(rule.until(t0 + ms(20), None), Some(refine));
    assert!(!rule.repeat_due(refine - ms(1)));
    assert!(rule.repeat_now(refine) && rule.refines(refine));
    assert_eq!(rule.until(refine, None), None);
    // A look under way, since an arming just before, is waited for.
    let looking = Idle {
        status: Status {
            armed: Some(t0 + ms(190)),
            ..Status::default()
        },
        ..rule
    };
    assert!(looking.repeat_due(refine) && !looking.repeat_now(refine));
    assert_eq!(looking.until(refine, None), Some(t0 + ms(190) + look));
    // A keyframe asked for is due now, and does not refine.
    let keyframe = Idle {
        keyframe: true,
        ..rule
    };
    assert!(keyframe.repeat_now(t0 + ms(20)) && !keyframe.refines(refine));
    // Without the burst, liveness.
    let liveness = Idle {
        repeats: Repeats::default(),
        ..rule
    };
    let alive = t0 + LIVENESS_INTERVAL;
    assert_eq!(liveness.until(t0 + ms(20), None), Some(alive));
    assert!(!liveness.repeat_due(refine));
    assert!(liveness.repeat_now(alive) && !liveness.refines(alive));
}
