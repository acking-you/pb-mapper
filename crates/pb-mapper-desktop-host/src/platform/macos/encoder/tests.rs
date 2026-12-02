use super::*;
use crate::{codec::resubmit::MAX_RESUBMITS, scheduler::Wake};

/// A session's shared state with no session behind it: the test hands
/// units over as `encode` does and reports their outputs as
/// VideoToolbox's callback would.
struct Detached {
    shared: Shared,
    next_token: u64,
}

impl Detached {
    fn new() -> Self {
        Self {
            shared: Shared {
                state: Mutex::new(State::default()),
                signal: Condvar::new(),
                waker: Waker(Wake::new()),
                codec: VideoCodec::H264,
                frame: Frame::exact(640, 360),
                gop: 0,
                capped: true,
                quality: false,
            },
            next_token: 0,
        }
    }

    /// Hand a `unit` over, as `encode` does: its token.
    fn hand(&mut self, unit: Unit) -> u64 {
        self.next_token += 1;
        let token = self.next_token;
        let mut state = self.shared.state.lock();
        state.hand(token, Instant::now(), unit, false, token);
        token
    }

    /// VideoToolbox dropped unit `token`: whether thread C is woken.
    fn dropped(&self, token: u64) -> bool {
        receive(
            &self.shared,
            token,
            0,
            VTEncodeInfoFlags::FrameDropped,
            None,
        )
    }

    /// What `take_resubmit` gives thread C.
    fn take(&self) -> bool {
        self.shared.state.lock().resubmit.take()
    }
}

/// The output callback wakes thread C for a resubmit when VideoToolbox
/// drops the last unit handed over, not while a later one, the
/// mailbox's included, is pending; at most twice a picture, and not for
/// the liveness repeat after. It counts every drop.
#[test]
fn a_dropped_last_unit_wakes_thread_c_for_a_resubmit() {
    let mut feed = Detached::new();
    let only = feed.hand(Unit::Fresh);
    assert!(feed.dropped(only) && feed.take());
    // One in VideoToolbox, one in the mailbox.
    let (first, second) = (feed.hand(Unit::Fresh), feed.hand(Unit::Fresh));
    assert!(!feed.dropped(first) && !feed.take());
    assert!(feed.dropped(second) && feed.take());
    for made in 1..=MAX_RESUBMITS {
        let again = feed.hand(Unit::Resubmit);
        assert_eq!(feed.dropped(again), made < MAX_RESUBMITS, "{made}");
        assert_eq!(feed.take(), made < MAX_RESUBMITS);
    }
    let repeat = feed.hand(Unit::Repeat);
    assert!(!feed.dropped(repeat) && !feed.take());
    let state = feed.shared.state.lock();
    assert_eq!(state.dropped, 6);
    assert!(state.pending.is_empty() && state.failure.is_none());
}

/// A drop reported after thread C took the flag and before it handed
/// the next unit over leaves nothing due once that unit is handed over.
#[test]
fn a_unit_handed_over_after_a_drop_cancels_its_resubmit() {
    let mut feed = Detached::new();
    let dropped = feed.hand(Unit::Fresh);
    assert!(!feed.take());
    assert!(feed.dropped(dropped));
    feed.hand(Unit::Fresh);
    assert!(!feed.take());
    assert!(!feed.shared.state.lock().resubmit.due());
}
