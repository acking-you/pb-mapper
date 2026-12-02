//! The synthetic asynchronous encoder, and the simulated decoders and
//! presenters the cases put behind a viewer.
use super::*;

#[derive(Default)]
pub(super) struct Probe {
    pub(super) captures: AtomicU64,
    pub(super) configured: AtomicU32,
    pub(super) expired: AtomicU32,
    pub(super) held: AtomicBool,
    /// Each pace the encoder was asked for, from the capture that first asked.
    pub(super) paces: Mutex<Vec<(Instant, u32)>>,
    /// When each picture was captured: the one of presentation time
    /// `(n + 1) × PTS_STEP_US` at `n`.
    pub(super) captured: Mutex<Vec<Instant>>,
}

/// The synthetic encoder's presentation time per picture.
pub(super) const PTS_STEP_US: u64 = 16_667;

/// What the synthetic encoder's pictures weigh.
#[derive(Clone, Copy)]
pub(super) enum Sizes {
    /// The per-frame budget `bitrate / nominal_fps`, and an IDR `idr` times it.
    Budget { idr: usize },
    /// A per-second budget, spent as an encoder that rates by presentation
    /// time spends it: `bitrate` over the time since the previous capture, at
    /// most `PER_SECOND_GAP`, so a picture after idle carries the idle's bits
    /// too; an IDR `idr` times that.
    PerSecond { idr: usize },
    /// Every picture, IDR or not.
    Fixed(usize),
}

/// A desktop's usual IDR, four times a P-frame.
pub(super) const TYPICAL: Sizes = Sizes::Budget { idr: 4 };

/// The same desktop from an encoder that budgets per second.
pub(super) const PER_SECOND: Sizes = Sizes::PerSecond { idr: 4 };

pub(super) const PER_SECOND_GAP: Duration = Duration::from_secs(1);

/// A synthetic asynchronous H.264 encoder at 1080p, run as thread C runs the
/// Windows MFT: each capture submits one picture, whose output is ready
/// `latency` later and must be drained; an output left in it longer than
/// `ENCODER_EXPIRY` is lost. A `serial` one, as an MFT slower than the pace
/// that still takes input, starts each picture once the one before it is
/// out, so `latency` is its service time. No decoder reads the bytes.
pub(super) struct SyntheticEncoder {
    pub(super) probe: Arc<Probe>,
    pub(super) sizes: Sizes,
    pub(super) latency: Duration,
    pub(super) serial: bool,
    pub(super) nominal_fps: u32,
    pub(super) frames: u64,
    pub(super) last_capture: Option<Instant>,
    /// `(submitted, ready, unit)`.
    pub(super) pending: VecDeque<(Instant, Instant, EncodedFrame)>,
}

impl SyntheticEncoder {
    pub(super) fn ready(&mut self) -> Option<EncodedFrame> {
        while let Some((submitted, ready, _)) = self.pending.front() {
            if Instant::now() < *ready {
                return None;
            }
            let age = submitted.elapsed();
            let (_, _, mut frame) = self.pending.pop_front()?;
            if age <= ENCODER_EXPIRY {
                // Submit to output, as the Windows encoder reports it.
                frame.format.encode_us = u32::try_from(age.as_micros()).unwrap_or(u32::MAX);
                return Some(frame);
            }
            self.probe.expired.fetch_add(1, Ordering::Relaxed);
        }
        None
    }
}

impl Backend for SyntheticEncoder {
    fn configure_video(&mut self, limits: VideoLimits, nominal_fps: u32) -> Result<()> {
        self.pending.clear();
        self.last_capture = None;
        limits.validate()?;
        self.nominal_fps = nominal_fps;
        self.probe.configured.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
    fn display(&mut self) -> Result<Display> {
        Ok(Display {
            id: 1,
            name: "synthetic transport load".into(),
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        })
    }
    fn capture(&mut self) -> Result<Vec<u8>> {
        Err(error("the synthetic encoder produces H.264 only"))
    }
    fn capture_video(
        &mut self,
        _: &DesktopContext,
        _: VideoCodec,
        keyframe: bool,
        rate: VideoRate,
    ) -> Result<Option<EncodedFrame>> {
        let ready = self.ready();
        let now = Instant::now();
        self.frames += 1;
        self.probe.captures.fetch_add(1, Ordering::Relaxed);
        self.probe.captured.lock().unwrap().push(now);
        {
            let mut paces = self.probe.paces.lock().unwrap();
            if paces.last().is_none_or(|(_, pace)| *pace != rate.pace_fps) {
                paces.push((now, rate.pace_fps));
            }
        }
        let nominal_period = Duration::from_secs(1) / self.nominal_fps.max(1);
        let gap = self
            .last_capture
            .replace(now)
            .map_or(nominal_period, |last| now - last)
            .min(PER_SECOND_GAP);
        let budget = rate.bitrate as usize / self.nominal_fps.max(1) as usize / 8;
        let per_second = (f64::from(rate.bitrate) * gap.as_secs_f64() / 8.0) as usize;
        let bytes = match self.sizes {
            Sizes::Budget { idr } if keyframe => idr * budget,
            Sizes::Budget { .. } => budget,
            Sizes::PerSecond { idr } if keyframe => idr * per_second,
            Sizes::PerSecond { .. } => per_second,
            Sizes::Fixed(bytes) => bytes,
        }
        .clamp(256, wire::MAX_PAYLOAD);
        let frame = EncodedFrame {
            format: VideoFormat {
                codec: VideoCodec::H264,
                width: 1920,
                height: 1080,
                keyframe,
                pts_us: self.frames * PTS_STEP_US,
                ..VideoFormat::default()
            },
            bytes: vec![0x65; bytes],
        };
        let submitted = Instant::now();
        let start = match self.pending.back() {
            Some((_, ready, _)) if self.serial => submitted.max(*ready),
            _ => submitted,
        };
        self.pending
            .push_back((submitted, start + self.latency, frame));
        Ok(ready)
    }
    fn drain_video(&mut self, _: &DesktopContext, _: Duration) -> Result<Option<EncodedFrame>> {
        Ok(self.ready())
    }
    fn pending_video(&self) -> usize {
        self.pending.len()
    }
    fn input(&mut self, _: &Input) -> Result<()> {
        self.probe.held.store(true, Ordering::Release);
        Ok(())
    }
    fn release(&mut self) {
        self.probe.held.store(false, Ordering::Release);
    }
}

/// A thread that traces into the case's `Trace`, as a native consumer's
/// thread is outside the runtime.
pub(super) fn traced_thread(body: impl FnOnce() + Send + 'static) -> std::thread::JoinHandle<()> {
    let dispatch = tracing::dispatcher::get_default(tracing::Dispatch::clone);
    std::thread::spawn(move || tracing::dispatcher::with_default(&dispatch, body))
}

/// One stall of a `Decoder`: when it began and ended, and when the first unit
/// received after it began was presented.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Stall {
    pub(super) began: Option<Instant>,
    pub(super) ended: Option<Instant>,
    pub(super) first_fresh: Option<Instant>,
}

/// How a `Decoder` takes its units; a case may change it while it runs.
#[derive(Default)]
pub(super) struct Pace {
    /// Each unit's decode time, in µs.
    pub(super) decode_us: AtomicU64,
    /// A stall to take once, holding the next unit, in µs.
    pub(super) stall_us: AtomicU64,
    pub(super) stall: Mutex<Stall>,
}

impl Pace {
    pub(super) fn new(decode: Duration) -> Arc<Self> {
        let pace = Arc::new(Self::default());
        pace.set(decode);
        pace
    }
    pub(super) fn set(&self, decode: Duration) {
        self.decode_us
            .store(decode.as_micros() as u64, Ordering::Relaxed);
    }
    pub(super) fn stall(&self, stall: Duration) {
        self.stall_us
            .store(stall.as_micros() as u64, Ordering::Release);
    }
    pub(super) fn stalled(&self) -> Stall {
        *self.stall.lock().unwrap()
    }
}

/// The first unit a `Decoder` presented: when, its bytes, and whether it was
/// an IDR.
#[derive(Clone, Copy, Debug)]
pub(super) struct FirstPresented {
    pub(super) at: Instant,
    pub(super) bytes: usize,
    pub(super) keyframe: bool,
}

/// A simulated decoder on its own thread, as a native consumer runs: it pulls
/// a unit, spends its `Pace` on it, then presents it.
pub(super) struct Decoder {
    pub(super) stop: Arc<AtomicBool>,
    pub(super) sizes: Arc<Mutex<BTreeSet<(u32, u32)>>>,
    pub(super) first: Arc<Mutex<Option<FirstPresented>>>,
    pub(super) thread: Option<std::thread::JoinHandle<()>>,
}

impl Decoder {
    pub(super) fn start(viewer: &Viewer, decode: Duration) -> Self {
        Self::paced(viewer, Pace::new(decode))
    }
    pub(super) fn paced(viewer: &Viewer, pace: Arc<Pace>) -> Self {
        let consumer = viewer.video_sink().attach().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let sizes = Arc::new(Mutex::new(BTreeSet::new()));
        let first = Arc::new(Mutex::new(None));
        let (done, seen, shown) = (stop.clone(), sizes.clone(), first.clone());
        let thread = traced_thread(move || {
            while !done.load(Ordering::Acquire) {
                match consumer.next(Duration::from_millis(50), wire::MAX_PAYLOAD) {
                    Pull::Unit(unit) => {
                        seen.lock().unwrap().insert((unit.width, unit.height));
                        let stall = pace.stall_us.swap(0, Ordering::AcqRel);
                        if stall > 0 {
                            let began = Instant::now();
                            std::thread::sleep(Duration::from_micros(stall));
                            *pace.stall.lock().unwrap() = Stall {
                                began: Some(began),
                                ended: Some(Instant::now()),
                                first_fresh: None,
                            };
                        }
                        std::thread::sleep(Duration::from_micros(
                            pace.decode_us.load(Ordering::Relaxed),
                        ));
                        if consumer.presented(unit.generation, unit.frame_id) {
                            shown.lock().unwrap().get_or_insert(FirstPresented {
                                at: Instant::now(),
                                bytes: unit.bytes.len(),
                                keyframe: unit.keyframe,
                            });
                            let mut stall = pace.stall.lock().unwrap();
                            if stall.first_fresh.is_none()
                                && stall.began.is_some_and(|began| unit.received_at >= began)
                            {
                                stall.first_fresh = Some(Instant::now());
                            }
                        }
                    }
                    Pull::Closed => break,
                    _ => {}
                }
            }
        });
        Self {
            stop,
            sizes,
            first,
            thread: Some(thread),
        }
    }
    pub(super) fn sizes(&self) -> Vec<(u32, u32)> {
        self.sizes.lock().unwrap().iter().copied().collect()
    }
    pub(super) fn first(&self) -> Option<FirstPresented> {
        *self.first.lock().unwrap()
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap();
        }
    }
}

/// A simulated decoder that queues inside itself, as the Linux runner's
/// GStreamer pipeline does: one thread pulls a unit only while fewer than
/// `depth` are inside, another decodes them in order, `decode` each, and
/// presents them.
pub(super) struct Pipelined {
    pub(super) stop: Arc<AtomicBool>,
    pub(super) threads: Vec<std::thread::JoinHandle<()>>,
}

impl Pipelined {
    pub(super) fn start(viewer: &Viewer, depth: usize, decode: Duration) -> Self {
        let consumer = Arc::new(viewer.video_sink().attach().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let inside = Arc::new((Mutex::new(0usize), Condvar::new()));
        let (units, queued) = mpsc::channel::<VideoUnit>();
        let feeder = {
            let (consumer, stop, inside) = (consumer.clone(), stop.clone(), inside.clone());
            traced_thread(move || {
                let (count, room) = &*inside;
                while !stop.load(Ordering::Acquire) {
                    let full = {
                        let count = count.lock().unwrap();
                        let (count, _) = room
                            .wait_timeout_while(count, Duration::from_millis(50), |count| {
                                *count >= depth
                            })
                            .unwrap();
                        *count >= depth
                    };
                    if full {
                        continue;
                    }
                    match consumer.next(Duration::from_millis(50), wire::MAX_PAYLOAD) {
                        Pull::Unit(unit) => {
                            *count.lock().unwrap() += 1;
                            if units.send(unit).is_err() {
                                break;
                            }
                        }
                        Pull::Closed => break,
                        _ => {}
                    }
                }
            })
        };
        let decoder = {
            let stop = stop.clone();
            traced_thread(move || {
                let (count, room) = &*inside;
                while !stop.load(Ordering::Acquire) {
                    let Ok(unit) = queued.recv_timeout(Duration::from_millis(50)) else {
                        continue;
                    };
                    std::thread::sleep(decode);
                    consumer.presented(unit.generation, unit.frame_id);
                    *count.lock().unwrap() -= 1;
                    room.notify_one();
                }
            })
        };
        Self {
            stop,
            threads: vec![feeder, decoder],
        }
    }
}

impl Drop for Pipelined {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        for thread in self.threads.drain(..) {
            thread.join().unwrap();
        }
    }
}

/// One wait for an IDR: from the request until the IDR reached the sink, and
/// the predicted frames that reached it first.
#[derive(Clone, Copy, Debug)]
pub(super) struct Resync {
    pub(super) waited: Duration,
    pub(super) frames_first: u32,
    /// The viewer's limiter held the request back, to send it later.
    pub(super) held: bool,
}

/// What a case and its `Resyncing` decoder share.
#[derive(Default)]
pub(super) struct ResyncRounds {
    pub(super) stop: AtomicBool,
    /// When the case began a round the decoder has yet to take up.
    pub(super) begun: Mutex<Option<Instant>>,
    pub(super) done: Mutex<Vec<Resync>>,
}

/// A simulated decoder like `Decoder`, without the decode time, that waits for
/// the next IDR in each round a case begins. One that `asks` requests it, as a
/// decoder missing a reference does, and discards the predicted frames that
/// arrive first; one that does not times an IDR asked for elsewhere and
/// presents what comes before it.
pub(super) struct Resyncing {
    pub(super) rounds: Arc<ResyncRounds>,
    pub(super) thread: Option<std::thread::JoinHandle<()>>,
}

impl Resyncing {
    pub(super) fn start(viewer: &Viewer, asks: bool) -> Self {
        let consumer = viewer.video_sink().attach().unwrap();
        let rounds = Arc::new(ResyncRounds::default());
        let shared = rounds.clone();
        let thread = std::thread::spawn(move || {
            // The round under way: since when, its predicted frames, and
            // whether its request was held back.
            let mut open: Option<(Instant, u32, bool)> = None;
            while !shared.stop.load(Ordering::Acquire) {
                let pulled = consumer.next(Duration::from_millis(5), wire::MAX_PAYLOAD);
                // Taken up after the pull, so a unit received before the
                // round began never counts toward it.
                if open.is_none() {
                    let begun = shared.begun.lock().unwrap().take();
                    open = begun.map(|begun| {
                        if asks {
                            let asked = Instant::now();
                            (asked, 0, !consumer.keyframe(KeyframeReason::Gap))
                        } else {
                            (begun, 0, false)
                        }
                    });
                }
                match pulled {
                    Pull::Unit(unit) => {
                        if let Some((since, frames_first, held)) = &mut open
                            && unit.received_at >= *since
                        {
                            if unit.keyframe {
                                shared.done.lock().unwrap().push(Resync {
                                    waited: unit.received_at - *since,
                                    frames_first: *frames_first,
                                    held: *held,
                                });
                                open = None;
                            } else {
                                *frames_first += 1;
                                if asks {
                                    continue;
                                }
                            }
                        }
                        consumer.presented(unit.generation, unit.frame_id);
                    }
                    Pull::Closed => break,
                    _ => {}
                }
            }
        });
        Self {
            rounds,
            thread: Some(thread),
        }
    }
    /// `RESYNC_ROUNDS` rounds `RESYNC_SPACING` apart. Each begins just before
    /// `begin` runs and waits up to `RESYNC_LIMIT` for its IDR; the first that
    /// waits longer ends them. Returns the rounds answered.
    pub(super) async fn run(&self, begin: impl Fn()) -> Vec<Resync> {
        for _ in 0..RESYNC_ROUNDS {
            tokio::time::sleep(RESYNC_SPACING).await;
            let answered = self.rounds.done.lock().unwrap().len();
            *self.rounds.begun.lock().unwrap() = Some(Instant::now());
            begin();
            let waited = tokio::time::timeout(RESYNC_LIMIT, async {
                while self.rounds.done.lock().unwrap().len() == answered {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await;
            if waited.is_err() {
                break;
            }
        }
        self.rounds.done.lock().unwrap().clone()
    }
}

impl Drop for Resyncing {
    fn drop(&mut self) {
        self.rounds.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap();
        }
    }
}
