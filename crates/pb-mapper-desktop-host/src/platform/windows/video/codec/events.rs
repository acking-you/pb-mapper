//! The encoder's events, counted: by a watcher thread that waits for them
//! and wakes thread C, until the encoder's shutdown ends its wait, or by
//! thread C when it polls them.
use super::*;

/// Take one from a count only thread C takes from, so that a count it read
/// above zero stays so until it does.
pub(super) fn take(count: &AtomicU32) {
    let _ = count.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1));
}

/// Why the encoder's events failed: thread C's next drain returns it, and
/// every one after.
#[derive(Debug)]
pub(super) enum Fault {
    /// An event carried a failure, or the wait for one failed.
    Failed(windows::core::Error),
    /// The encoder announced more than it may: an input request beyond
    /// `MAX_INPUT_REQUESTS`, or an output beyond `MAX_IN_FLIGHT`.
    Overflow,
}

impl Fault {
    pub(super) fn error(&self) -> std::io::Error {
        match self {
            Self::Failed(failure) => error(failure.clone()),
            Self::Overflow => error("invalid hardware encoder event queue"),
        }
    }
}

/// The encoder's events, counted: by its watcher, or by thread C when it
/// polls them. Thread C takes a request when it submits and an output when
/// it collects one.
pub(super) struct Events {
    pub(super) need_input: AtomicU32,
    pub(super) have_output: AtomicU32,
    /// Thread C found no input request and waits for one: the watcher wakes
    /// it at the next.
    pub(super) awaiting_input: AtomicBool,
    /// When each output was announced, in microseconds since `epoch`, at
    /// its sequence number modulo `OUTPUT_TIMES`.
    pub(super) announced: [AtomicU64; OUTPUT_TIMES],
    pub(super) epoch: Instant,
    /// The first failure.
    pub(super) fault: OnceLock<Fault>,
    /// Set before the codec shuts the encoder down, so that its watcher
    /// takes the shutdown for its end rather than for a failure.
    pub(super) stopping: AtomicBool,
}

impl Events {
    pub(super) fn new() -> Self {
        Self {
            need_input: AtomicU32::new(0),
            have_output: AtomicU32::new(0),
            awaiting_input: AtomicBool::new(false),
            announced: [const { AtomicU64::new(0) }; OUTPUT_TIMES],
            epoch: Instant::now(),
            fault: OnceLock::new(),
            stopping: AtomicBool::new(false),
        }
    }

    /// Count `event`, with the announcement time of the `announced`th
    /// output. Whether thread C needs waking for it: for an output, and for
    /// an input request it waits for.
    pub(super) fn observe(
        &self,
        event: &IMFMediaEvent,
        announced: &mut u64,
    ) -> std::result::Result<bool, Fault> {
        // SAFETY: COM calls on an event this thread holds.
        unsafe { event.GetStatus() }
            .and_then(|status| status.ok())
            .map_err(Fault::Failed)?;
        // SAFETY: as above.
        let kind = unsafe { event.GetType() }.map_err(Fault::Failed)?;
        if kind == METransformNeedInput.0 as u32 {
            if self.need_input.fetch_add(1, Ordering::SeqCst) >= MAX_INPUT_REQUESTS {
                return Err(Fault::Overflow);
            }
            // After the count, as thread C sets this before it reads the
            // count.
            Ok(self.awaiting_input.swap(false, Ordering::SeqCst))
        } else if kind == METransformHaveOutput.0 as u32 {
            let slot = (*announced % OUTPUT_TIMES as u64) as usize;
            if let Some(at) = self.announced.get(slot) {
                let since = u64::try_from(self.epoch.elapsed().as_micros()).unwrap_or(u64::MAX);
                at.store(since, Ordering::Relaxed);
            }
            *announced += 1;
            // Release: the time above is stored before the output counts.
            if self.have_output.fetch_add(1, Ordering::Release) >= MAX_IN_FLIGHT as u32 {
                return Err(Fault::Overflow);
            }
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub(super) fn fail(&self, fault: Fault) {
        let _ = self.fault.set(fault);
    }

    pub(super) fn check(&self) -> Result<()> {
        self.fault.get().map_or(Ok(()), |fault| Err(fault.error()))
    }
}

/// Where a watcher waits for events: the encoder's own generator, or a
/// test's event queue.
pub(super) trait EventSource: Send + 'static {
    /// The next event, waiting for one.
    fn next_event(&self) -> windows::core::Result<IMFMediaEvent>;
}

/// The encoder's event generator, moved to its watcher.
pub(super) struct Generator(pub(super) IMFMediaEventGenerator);
// SAFETY: Media Foundation's objects, its hardware encoders included, are
// free-threaded, and both threads that call this one, thread C and the
// watcher, joined the process's multithreaded apartment, where an interface
// pointer serves every thread without marshaling. An asynchronous MFT's
// event generator is made to be waited on by a thread other than the one
// that feeds the MFT.
unsafe impl Send for Generator {}

impl EventSource for Generator {
    fn next_event(&self) -> windows::core::Result<IMFMediaEvent> {
        // SAFETY: a COM call on an interface this watcher holds; without
        // `MF_EVENT_FLAG_NO_WAIT` it waits for the next event.
        unsafe { self.0.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0)) }
    }
}

/// The thread that waits for the encoder's events.
pub(super) struct Watcher {
    pub(super) thread: JoinHandle<()>,
    /// Disconnects once the thread is done with COM.
    pub(super) ended: mpsc::Receiver<()>,
}

impl Watcher {
    pub(super) fn spawn<S: EventSource>(
        source: S,
        counts: Arc<Events>,
        waker: Waker,
    ) -> std::io::Result<Self> {
        let (exit, ended) = mpsc::sync_channel::<()>(0);
        let thread = std::thread::Builder::new()
            .name("pb-mapper-mft-events".into())
            .spawn(move || {
                watch(source, &counts, &waker);
                drop(exit);
            })?;
        Ok(Self { thread, ended })
    }

    /// Once the encoder was shut down: wait, at most `WATCHER_EXIT`, for
    /// the thread to end. Whether it did; one that did not is left behind,
    /// and later encoders poll their events (`WATCHER_STUCK`).
    pub(super) fn join(self) -> bool {
        match self.ended.recv_timeout(WATCHER_EXIT) {
            Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                let _ = self.thread.join();
                true
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                WATCHER_STUCK.store(true, Ordering::Release);
                tracing::warn!(
                    target: "pb_mapper_desktop::session",
                    event = "windows_encoder_watcher_stuck",
                    "the encoder's shutdown did not end its event wait; later encoders poll theirs",
                );
                false
            }
        }
    }
}

/// The watcher: wait for each event, count it and wake thread C, until the
/// encoder shuts down, or an event or the wait fails, which wakes thread C
/// too.
pub(super) fn watch<S: EventSource>(source: S, counts: &Events, waker: &Waker) {
    // SAFETY: balanced below, on this thread, when it succeeded.
    if let Err(failure) = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok() {
        counts.fail(Fault::Failed(failure));
        waker.wake();
        return;
    }
    let mut announced = 0;
    loop {
        let fault = match source.next_event() {
            Ok(event) => match counts.observe(&event, &mut announced) {
                Ok(wake) => {
                    if wake {
                        waker.wake();
                    }
                    continue;
                }
                Err(fault) => fault,
            },
            Err(e) if e.code() == MF_E_SHUTDOWN && counts.stopping.load(Ordering::Acquire) => {
                break;
            }
            Err(e) => Fault::Failed(e),
        };
        counts.fail(fault);
        waker.wake();
        break;
    }
    // Its last interface goes before COM does.
    drop(source);
    // SAFETY: balances the `CoInitializeEx` above.
    unsafe { CoUninitialize() };
}
