//! The I/O thread (`Link`): it writes each call's request and reads every
//! record the worker writes, the call's answer and the pushes between answers,
//! keeping what was pushed for thread C (`Pushed`) in the order it came.
use super::*;

/// The I/O thread, and what it shares with thread C.
pub(super) struct Link {
    pub(super) shared: Arc<Mutex<Pushed>>,
    pub(super) calls: tokio::sync::mpsc::Sender<Call>,
    pub(super) stop: CancellationToken,
    pub(super) thread: Option<std::thread::JoinHandle<()>>,
}

impl Link {
    /// Start the I/O thread, which drives `pipe` on `runtime`.
    pub(super) fn start<T: Transport>(runtime: tokio::runtime::Runtime, pipe: T) -> Result<Self> {
        let shared = Arc::new(Mutex::new(Pushed::default()));
        // One call at a time: thread C waits on each.
        let (calls, incoming) = tokio::sync::mpsc::channel(1);
        let stop = CancellationToken::new();
        let thread = std::thread::Builder::new()
            .name("pb-mapper-helper-link".into())
            .spawn({
                let (shared, stop) = (shared.clone(), stop.clone());
                move || runtime.block_on(run(pipe, incoming, &shared, &stop))
            })?;
        Ok(Self {
            shared,
            calls,
            stop,
            thread: Some(thread),
        })
    }

    /// Stop the I/O thread and wait for it, which ends at once: nothing it
    /// waits on outlives the stop.
    pub(super) fn close(&mut self) {
        self.stop.cancel();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.close();
    }
}

/// One call, handed to the I/O thread.
pub(super) struct Call {
    pub(super) request: Request,
    pub(super) owed: Owed,
    pub(super) reply: mpsc::SyncSender<Delivered>,
}

/// What the answer to a call changes as the I/O thread receives it, in its
/// order among the pushes.
#[derive(Clone, Copy)]
pub(super) struct Owed {
    pub(super) reports_context: bool,
    pub(super) observes_cursor: bool,
    pub(super) input: bool,
    /// A capture of the desktop of this generation: its answer ends the
    /// arming that a fresh picture answered, and a unit it carries is
    /// queued for that desktop.
    pub(super) capture: Option<u64>,
    /// `ConfigureVideo`: what the worker pushed before goes unless its
    /// answer says its encoder stayed open (`retuned: Some(true)`).
    pub(super) configures_video: bool,
}

/// An answer, as the I/O thread received it.
pub(super) struct Delivered {
    pub(super) response: Response,
    pub(super) image: Vec<u8>,
    pub(super) received: Instant,
}

/// What the worker pushed, kept by the I/O thread for thread C.
#[derive(Default)]
pub(super) struct Pushed {
    /// Units and failures, in order, until thread C takes them.
    pub(super) queue: VecDeque<Queued>,
    /// The units the worker's encoder holds, as its latest record said.
    pub(super) reported: usize,
    /// The worker's source wants the tick the last capture left armed.
    pub(super) fresh: bool,
    /// The desktop the worker last reported, inside whose display a pushed
    /// pointer must lie.
    pub(super) context: Option<DesktopContext>,
    pub(super) cursor: Option<CursorPosition>,
    /// The newest shape's number the worker reported.
    pub(super) shape_serial: u64,
    /// A pushed pointer changed `cursor` or `shape_serial` since thread C
    /// last read the pointer.
    pub(super) cursor_changed: bool,
    /// Thread C's wake, once it bound the backend.
    pub(super) waker: Option<Waker>,
    /// The link ended: the pipe closed, or the worker broke the protocol.
    pub(super) lost: bool,
}

impl Pushed {
    /// Queue `queued`, which the worker pushed, and wake thread C for it.
    pub(super) fn push(&mut self, queued: Queued) -> Result<()> {
        if self.queue.len() >= QUEUED_MAX {
            return Err(error("the helper pushed more units than its encoder holds"));
        }
        self.queue.push_back(queued);
        self.wake();
        Ok(())
    }
    pub(super) fn wake(&self) {
        if let Some(waker) = &self.waker {
            waker.wake();
        }
    }
}

/// A unit or a failure the worker pushed.
pub(super) enum Queued {
    Unit {
        generation: u64,
        frame: EncodedFrame,
    },
    Failed {
        error: String,
        failure: Option<FailureKind>,
    },
}

/// The I/O thread: write each call's request, read every record, until
/// `stop`, the backend's end, a lost pipe or a broken record; then the link
/// is lost, thread C is woken, and a call still waiting fails.
pub(super) async fn run<T: Transport>(
    pipe: T,
    mut calls: tokio::sync::mpsc::Receiver<Call>,
    shared: &Mutex<Pushed>,
    stop: &CancellationToken,
) {
    let (mut reader, mut writer) = tokio::io::split(pipe);
    // The calls written and not yet answered, oldest first: one at a time.
    let owed = RefCell::new(VecDeque::new());
    let requests = async {
        while let Some(Call {
            request,
            owed: effect,
            reply,
        }) = calls.recv().await
        {
            owed.borrow_mut().push_back((effect, reply));
            ipc::write_json(&mut writer, &request).await?;
        }
        Ok::<_, std::io::Error>(())
    };
    let ended: Result<()> = tokio::select! {
        biased;
        () = stop.cancelled() => Ok(()),
        ended = requests => ended,
        ended = read(&mut reader, &owed, shared) => ended,
    };
    let mut pushed = shared.lock();
    pushed.lost = true;
    pushed.wake();
    drop(pushed);
    if let Err(failure) = ended {
        tracing::debug!(
            target: "pb_mapper_desktop::session",
            event = "desktop_helper_link_lost",
            detail = %failure,
        );
    }
}

/// Read the worker's records, each checked as it comes, and keep what each
/// says in `shared`, until one fails.
pub(super) async fn read<R: tokio::io::AsyncRead + Unpin>(
    reader: &mut R,
    owed: &RefCell<VecDeque<(Owed, mpsc::SyncSender<Delivered>)>>,
    shared: &Mutex<Pushed>,
) -> Result<()> {
    let mut stats = PushStats::new(Instant::now());
    loop {
        let record: Record = ipc::read_json(reader).await?;
        let received = Instant::now();
        match record {
            Record::Reply(mut response) => {
                let mut image = ipc::read_bytes(reader, ipc::MAX_FRAME).await?;
                let (effect, reply) = owed
                    .borrow_mut()
                    .pop_front()
                    .ok_or_else(|| error("an answer to no request"))?;
                let pending = checked(response.pending)?;
                let mut pushed = shared.lock();
                pushed.reported = pending;
                if response.error.is_none() {
                    if effect.reports_context && pushed.context != response.context {
                        pushed.context.clone_from(&response.context);
                    }
                    if effect.observes_cursor || effect.input && response.cursor.is_some() {
                        pushed.cursor = response.cursor;
                    }
                    if effect.observes_cursor
                        && let Some(serial) = response.shape_serial
                    {
                        pushed.shape_serial = serial;
                    }
                }
                if effect.configures_video && response.retuned != Some(true) {
                    pushed.queue.clear();
                }
                if let Some(generation) = effect.capture {
                    // Any fresh picture told before this answer is the one
                    // this capture took, or found it had taken.
                    pushed.fresh = false;
                    // The unit the worker drained before it submitted: the
                    // next in order.
                    if let Some(format) = response.video.take() {
                        let bytes = std::mem::take(&mut image);
                        pushed.push(Queued::Unit {
                            generation,
                            frame: EncodedFrame { format, bytes },
                        })?;
                    }
                }
                drop(pushed);
                stats.replies += 1;
                // A call that timed out meanwhile no longer listens.
                let _ = reply.send(Delivered {
                    response: *response,
                    image,
                    received,
                });
            }
            Record::Unit {
                generation,
                video,
                pending,
                collected_unix_us,
            } => {
                let bytes = ipc::read_bytes(reader, ipc::MAX_FRAME).await?;
                let pending = checked(pending)?;
                stats.unit(collected_unix_us);
                let mut pushed = shared.lock();
                pushed.reported = pending;
                pushed.push(Queued::Unit {
                    generation,
                    frame: EncodedFrame {
                        format: video,
                        bytes,
                    },
                })?;
            }
            Record::Failed {
                error,
                failure,
                pending,
            } => {
                let pending = checked(pending)?;
                let mut pushed = shared.lock();
                pushed.reported = pending;
                pushed.push(Queued::Failed { error, failure })?;
            }
            Record::Pending { pending } => {
                let pending = checked(pending)?;
                let mut pushed = shared.lock();
                let freed = pending < pushed.reported;
                pushed.reported = pending;
                if freed {
                    pushed.wake();
                }
            }
            Record::Fresh {
                presented_ago_us,
                presented_count: _,
            } => {
                // Thread C dates what it submits by the capture's answer.
                stats.fresh(presented_ago_us);
                let mut pushed = shared.lock();
                pushed.fresh = true;
                pushed.wake();
            }
            Record::Pointer {
                cursor,
                shape_serial,
            } => {
                let mut pushed = shared.lock();
                let fits = cursor.is_none_or(|cursor| {
                    pushed
                        .context
                        .as_ref()
                        .is_some_and(|context| inside(&cursor, &context.display))
                });
                if fits {
                    let serial = shape_serial.unwrap_or(pushed.shape_serial);
                    // Thread C samples a change at once, as it would have
                    // read it in process.
                    if pushed.cursor != cursor || pushed.shape_serial != serial {
                        pushed.cursor = cursor;
                        pushed.shape_serial = serial;
                        pushed.cursor_changed = true;
                        pushed.wake();
                    }
                    stats.pointers += 1;
                } else {
                    // Read for the desktop the worker reported, which
                    // confines it: a worker that sends one outside is broken,
                    // and its pointer is not shown.
                    stats.refused += 1;
                }
            }
        }
        stats.roll(received);
    }
}

/// `pending` as an answer or a push gave it, within `PENDING_MAX`.
pub(super) fn checked(pending: u32) -> Result<usize> {
    if pending > PENDING_MAX {
        return Err(error(
            "the helper reported more pending units than it may hold",
        ));
    }
    Ok(pending as usize)
}
